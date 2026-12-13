use obscura_dom::tree::{DomTree, NodeId};
use std::collections::{BTreeSet, HashMap};
// Job-scoped page and font authorities for the offline Obscura adapter.
use super::{RenderResourceCache, sha};
use base64::{Engine, engine::general_purpose::STANDARD};
use pliego::capture::{
    CapturedFontInstance, CapturedFontResource, CapturedPageAppUnits, SceneCapture,
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone)]
pub(crate) enum ImageSource {
    Raster(String),
    Vector(Arc<obscura_render::document_svg::DocumentSvg>),
}
pub(crate) type ImageRefs = HashMap<NodeId, ImageSource>;

#[derive(Copy, Clone, Debug)]
pub(crate) struct Geometry {
    pub width: i32,
    pub height: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub left: i32,
}

impl Geometry {
    // The API 2 decoder checks the request first. Never round-trip its page
    // authority through viewport floats, or let an author @page override it.
    pub fn from_request(req: &Value) -> Result<Self, String> {
        let page = &req["page"];
        if page["geometry_authority"] != "request-only-v1" {
            return Err("unsupported page authority".into());
        }
        let units = |v: &Value| {
            v.as_u64()
                .and_then(|v| i32::try_from(v).ok())
                .ok_or("invalid page dimension")
        };
        let size = &page["size"];
        let (width, height) = match size.get("name") {
            Some(name) if name == "A4" => (47_622, 67_351),
            None => (
                units(&size["width_app_units"])?,
                units(&size["height_app_units"])?,
            ),
            _ => return Err("unsupported page name".into()),
        };
        let m = &page["margins_app_units"];
        let g = Geometry {
            width,
            height,
            top: units(&m["top"])?,
            right: units(&m["right"])?,
            bottom: units(&m["bottom"])?,
            left: units(&m["left"])?,
        };
        if width - g.left <= g.right || height - g.top <= g.bottom {
            return Err("margins consume page".into());
        }
        // Avoid silent loss of app units at the f32 engine boundary.
        if width > 8_000_000 || height > 8_000_000 {
            return Err("unsupported viewport precision".into());
        }
        Ok(g)
    }
    pub fn inner_width(self) -> i32 {
        self.width - self.left - self.right
    }
    pub fn inner_height(self) -> i32 {
        self.height - self.top - self.bottom
    }
    pub fn viewport(self) -> (f32, f32) {
        (
            self.inner_width() as f32 / 60.,
            self.inner_height() as f32 / 60.,
        )
    }
    pub fn authority(self) -> CapturedPageAppUnits {
        CapturedPageAppUnits {
            width: self.width,
            height: self.height,
            margin_top: self.top,
            margin_right: self.right,
            margin_bottom: self.bottom,
            margin_left: self.left,
            available_inline_size: self.inner_width(),
            available_block_size: self.inner_height(),
        }
    }
}

pub(crate) struct Assets {
    pub entry_url: String,
    pub html: String,
    fonts: BTreeMap<String, Vec<u8>>,
    pub cache: RenderResourceCache,
    font_urls: BTreeSet<String>,
    allow_inline: bool,
    allow_bundled: bool,
    declared_urls: BTreeSet<String>,
    images: BTreeMap<String, ImageSource>,
    styles: BTreeMap<String, String>,
    denied: Arc<AtomicBool>,
}

impl Assets {
    pub fn materialize(
        req: &Value,
        man: &Value,
        blobs: &BTreeMap<String, Vec<u8>>,
    ) -> Result<Self, String> {
        let entry = req["input"]["entrypoint"]
            .as_str()
            .ok_or("missing entrypoint")?;
        let entries = man["entries"].as_array().ok_or("missing entries")?;
        if man["url_root"] != "pliego-input:///" || entries.len() != blobs.len() {
            return Err("input set does not match validated manifest".into());
        }
        let mut styles = BTreeMap::new();
        let mut declared_urls = BTreeSet::new();
        let mut images = BTreeMap::new();
        let mut image_bytes = BTreeMap::new();
        let mut fonts = BTreeMap::new();
        let mut allowed = BTreeMap::new();
        let mut decoded_total = 0usize;
        for meta in entries {
            let path = meta["path"].as_str().ok_or("missing path")?;
            let bytes = blobs.get(path).ok_or("missing declared resource")?;
            let digest = sha(bytes);
            if meta["bytes"] != bytes.len() || meta["sha256"] != digest {
                return Err("registered hash mismatch".into());
            }
            declared_urls.insert(format!("pliego-input:///{path}"));
            if path == entry {
                continue;
            }
            let media = meta["media_type"].as_str().ok_or("missing media type")?;
            if media == "text/css;charset=utf-8" || media == "text/css" {
                let css =
                    String::from_utf8(bytes.clone()).map_err(|_| "invalid stylesheet utf-8")?;
                styles.insert(format!("pliego-input:///{path}"), css);
                continue;
            }
            if media == "image/svg+xml" {
                // Flattened vector fills cannot claim semantic Figure ownership.
                // Preflight the complete source before exposing bytes to sizing.
                if req["profile"].is_null() {
                    if let Some(vector) = obscura_render::document_svg::DocumentSvg::parse(bytes) {
                        let url = format!("pliego-input:///{path}");
                        images.insert(url.clone(), ImageSource::Vector(Arc::new(vector)));
                        image_bytes.insert(url, bytes.clone());
                    }
                }
                continue;
            }
            if matches!(media, "image/png" | "image/jpeg") {
                // The original bytes stay in the API 2 ResourceStore. Only
                // declared, bounded PNG/JPEG inputs reach intrinsic sizing.
                if valid_image(media, bytes) {
                    let url = format!("pliego-input:///{path}");
                    images.insert(url.clone(), ImageSource::Raster(digest));
                    image_bytes.insert(url, bytes.clone());
                }
                continue;
            }
            // The API 2 executable fixture declares its raw sfnt as octet-stream.
            // Recognize signatures, not file suffixes or host font names.
            let media = if media == "application/octet-stream" {
                match bytes.get(..4) {
                    Some(b"\0\x01\0\0") => "font/ttf",
                    Some(b"OTTO") => "font/otf",
                    Some(b"wOFF") => "font/woff",
                    Some(b"wOF2") => "font/woff2",
                    _ => continue,
                }
            } else {
                media
            };
            if !media.starts_with("font/") {
                continue;
            }
            if bytes.len() > 8 * 1024 * 1024 || fonts.len() >= 16 {
                return Err("unsupported font budget".into());
            }
            if matches!(media, "font/woff2" | "font/woff") {
                let len = bytes.get(16..20).ok_or("truncated WOFF")?;
                if u32::from_be_bytes(len.try_into().unwrap()) > 32 * 1024 * 1024 {
                    return Err("font expands beyond budget".into());
                }
            }
            let decoded = match (media, bytes.get(..4)) {
                ("font/ttf", Some(b"\0\x01\0\0")) | ("font/otf", Some(b"OTTO")) => bytes.clone(),
                ("font/woff2", Some(b"wOF2")) => {
                    wuff::decompress_woff2(bytes).map_err(|_| "invalid WOFF2")?
                }
                ("font/woff", Some(b"wOFF")) => {
                    wuff::decompress_woff1(bytes).map_err(|_| "invalid WOFF")?
                }
                _ => return Err("unsupported font bytes or media type".into()),
            };
            decoded_total += decoded.len();
            if decoded.len() > 32 * 1024 * 1024 || decoded_total > 64 * 1024 * 1024 {
                return Err("decoded fonts exceed budget".into());
            }
            fonts.insert(sha(&decoded), decoded);
            allowed.insert(format!("pliego-input:///{path}"), bytes.clone());
        }
        let html = String::from_utf8(blobs.get(entry).ok_or("missing entrypoint")?.clone())
            .map_err(|_| "invalid entrypoint utf-8")?;
        let denied = Arc::new(AtomicBool::new(false));
        let refused = Arc::clone(&denied);
        let font_urls = allowed.keys().cloned().collect();
        allowed.append(&mut image_bytes);
        let cache = RenderResourceCache::with_loader(move |url: &str| {
            if let Some(bytes) = allowed.get(url) {
                return Some(bytes.clone());
            }
            refused.store(true, Ordering::Relaxed);
            None
        });
        Ok(Self {
            entry_url: format!("pliego-input:///{entry}"),
            html,
            styles,
            font_urls,
            allow_inline: req["legacy_wait_for_fonts"] == true,
            allow_bundled: false,
            declared_urls,
            images,
            fonts,
            cache,
            denied,
        })
    }
    fn require_url(
        base: &url::Url,
        raw: &str,
        declared: &BTreeSet<String>,
    ) -> Result<url::Url, String> {
        if raw.trim().is_empty() || raw.trim_start().starts_with("//") {
            return Err("undeclared resource".into());
        }
        let key = base.join(raw).map_err(|_| "undeclared resource")?;
        if !declared.contains(key.as_str()) {
            let local = key.scheme() == "pliego-input"
                && key.host().is_none()
                && key.query().is_none()
                && key.fragment().is_none()
                && key.path().starts_with('/')
                && key.path().len() <= 241
                && key
                    .path()
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b));
            if local {
                return Err(format!(
                    "resource is absent from the frozen pliego-input authority: {key}"
                ));
            }
            return Err("undeclared resource".into());
        }
        Ok(key)
    }
    pub fn author_styles(&mut self, tree: &DomTree) -> Result<(), String> {
        let mut author = obscura_render::document_css::AuthorFonts::default();
        let base = url::Url::parse(&self.entry_url).map_err(|_| "invalid manifest url")?;
        for id in tree.descendants(tree.document()) {
            let n = tree.get_node(id).ok_or("missing DOM owner")?;
            let Some(el) = n.as_element() else { continue };
            if let Some(style) = n.get_attribute("style") {
                obscura_render::document_css::validate(
                    style,
                    &base,
                    &self.font_urls,
                    self.allow_inline,
                    &mut author,
                )?;
            }
            match el.local.as_ref() {
                "style" => obscura_render::document_css::validate(
                    &tree.text_content(id),
                    &base,
                    &self.font_urls,
                    self.allow_inline,
                    &mut author,
                )?,
                // Check resource authority before rejecting unsupported paint.
                // Never perform I/O or include remote URLs in a diagnostic.
                "img" => {
                    let src = n.get_attribute("src").ok_or("missing image source")?;
                    let key = Self::require_url(&base, src, &self.declared_urls)?;
                    if n.get_attribute("srcset").is_some()
                        || !self.images.contains_key(key.as_str())
                    {
                        return Err("unsupported image source, format or dimensions".into());
                    }
                }
                "link" => {
                    let rel = n.get_attribute("rel").ok_or("link without rel")?;
                    if !rel.trim().eq_ignore_ascii_case("stylesheet") {
                        return Err("unsupported link relation".into());
                    }
                    if n.get_attribute("disabled").is_some() {
                        continue;
                    }
                    let href = n.get_attribute("href").ok_or("missing stylesheet href")?;
                    let key = Self::require_url(&base, href, &self.declared_urls)?;
                    let css = self
                        .styles
                        .get(key.as_str())
                        .ok_or("undeclared resource: stylesheet")?;
                    obscura_render::document_css::validate(
                        css,
                        &key,
                        &self.font_urls,
                        self.allow_inline,
                        &mut author,
                    )?;
                    if !tree.replace_external_stylesheet(id, css.clone(), true) {
                        return Err("missing stylesheet owner".into());
                    }
                }
                _ => {}
            }
        }
        // Only the legacy compatibility adapter accepts embedded WOFF2.
        // Record what the engine is actually permitted to select. An authored
        // face that fails to resolve may not silently turn into a bundled one.
        self.allow_bundled = !author.declared;
        let mut total: usize = self.fonts.values().map(Vec::len).sum();
        for (declared, encoded) in author.embedded_fonts {
            let bytes = STANDARD
                .decode(encoded)
                .map_err(|_| "invalid inline font")?;
            if bytes.len() > 8 * 1024 * 1024 || self.fonts.len() >= 16 {
                return Err("oversized inline font".into());
            }
            let decoded = match (declared, bytes.get(..4)) {
                ("ttf", Some(b"\0\x01\0\0")) => bytes,
                ("woff2", Some(b"wOF2")) => {
                    let length = bytes.get(16..20).ok_or("truncated inline WOFF2")?;
                    let advertised = u32::from_be_bytes(length.try_into().unwrap()) as usize;
                    if advertised > 32 * 1024 * 1024 || total + advertised > 64 * 1024 * 1024 {
                        return Err("inline WOFF2 expands beyond budget".into());
                    }
                    wuff::decompress_woff2(&bytes).map_err(|_| "invalid inline WOFF2")?
                }
                _ => return Err("incorrect inline font signature".into()),
            };
            total += decoded.len();
            if decoded.len() > 32 * 1024 * 1024 || total > 64 * 1024 * 1024 {
                return Err("decoded fonts exceed budget".into());
            }
            self.fonts.insert(sha(&decoded), decoded);
        }
        Ok(())
    }
    /// Resolve again after settlement: script mutations may change a source.
    /// Bind existing content addresses; never re-encode a raster or resolve
    /// a fresh file path during paint.
    pub fn image_refs(
        &self,
        tree: &DomTree,
        prepared: &obscura_render::PreparedRender,
    ) -> Result<ImageRefs, String> {
        let mut result = ImageRefs::new();
        let base = url::Url::parse(&self.entry_url).map_err(|_| "invalid manifest url")?;
        for id in tree.descendants(tree.document()) {
            let node = tree.get_node(id).ok_or("missing DOM owner")?;
            if !node
                .as_element()
                .is_some_and(|el| el.local.as_ref() == "img")
            {
                continue;
            }
            let src = node.get_attribute("src").ok_or("missing image source")?;
            let key = Self::require_url(&base, src, &self.declared_urls)?;
            let image = prepared
                .selected_image(id)
                .ok_or("missing image selection")?;
            if image.resolved_url != key.as_str()
                || image.density != 1.
                || node.get_attribute("srcset").is_some()
            {
                return Err("unsupported responsive image".into());
            }
            let resource = self
                .images
                .get(key.as_str())
                .ok_or("unsupported image source, format or dimensions")?;
            result.insert(id, resource.clone());
        }
        Ok(result)
    }

    pub fn check(&self) -> Result<(), String> {
        if self.denied.load(Ordering::Relaxed) {
            return Err("undeclared resource".into());
        }
        Ok(())
    }
    // Register only faces actually selected by the engine; never replay a
    // declared family's bytes in place of the final selected face.
    pub fn retain(&self, c: &mut SceneCapture, bytes: &[u8], index: u32) -> Result<String, String> {
        if index != 0 {
            return Err("unsupported font collection".into());
        }
        let key = if let Some((key, _)) =
            self.fonts.iter().find(|(_, data)| data.as_slice() == bytes)
        {
            key.clone()
        } else if self.allow_bundled && obscura_render::inline::is_bundled_document_face(bytes) {
            sha(bytes)
        } else {
            return Err(format!(
                "unexpected fallback: unregistered face {}",
                sha(bytes)
            ));
        };
        if let Some(i) = c.font_instances.iter().find(|i| i.resource == key) {
            return Ok(i.id.clone());
        }
        let id = format!("retained-{}", c.font_instances.len());
        c.font_resources.push(CapturedFontResource {
            resource: key.clone(),
            bytes_base64: STANDARD.encode(bytes),
        });
        c.font_instances.push(CapturedFontInstance {
            id: id.clone(),
            resource: key.clone(),
            face_index: index,
            synthetic_bold: false,
            variations: vec![],
        });
        Ok(id)
    }
}

// Only static PNG and unrotated JPEG can use the original intrinsic axes.
// The downstream encoder still applies its full decode and document budgets.
fn valid_image(media: &str, bytes: &[u8]) -> bool {
    let limit = pliego::IMAGE_LIMITS;
    if bytes.len() as u64 > limit.encoded_bytes {
        return false;
    }
    let Ok(size) = imagesize::blob_size(bytes) else {
        return false;
    };
    let (w, h) = (size.width as u64, size.height as u64);
    if w == 0
        || h == 0
        || w > limit.declared_dimension
        || h > limit.declared_dimension
        || w * h > limit.decoded_pixels
    {
        return false;
    }
    let bpp: u64 = match media {
        "image/png" if bytes.starts_with(b"\x89PNG\r\n\x1a\n") => {
            let Ok(decoder) = image::codecs::png::PngDecoder::new(std::io::Cursor::new(bytes))
            else {
                return false;
            };
            if decoder.is_apng().unwrap_or(true) {
                return false;
            }
            if bytes.get(24) == Some(&16) { 8 } else { 4 }
        }
        "image/jpeg" if bytes.starts_with(b"\xff\xd8\xff") && bytes.ends_with(b"\xff\xd9") => {
            if !matches!(
                pliego::image_orientation::jpeg_orientation(bytes),
                Ok(image::metadata::Orientation::NoTransforms)
            ) {
                return false;
            }
            0
        }
        _ => return false,
    };
    w * h * bpp <= limit.decompressed_bytes
}
