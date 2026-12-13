// Offline research harness. No browser or host resources.
mod cli;
mod session;
mod ua;
mod document;
mod document_canvas;
mod document_geometry;
mod motion;
use document::{Assets, Geometry};
use serde_json::Value;
use std::collections::BTreeMap;
mod api2;
mod paint;
mod links;
use base64::{Engine, engine::general_purpose::STANDARD};
use obscura_dom::{
    tree::{DomTree, NodeId},
    tree_sink::parse_html,
};
use obscura_render::{self as ob, CssMediaType, DomLayout, RenderResourceCache};
use pliego::{Color, DocumentScene, Glyph, Operation, Page, Size, Utf8Range, capture::*};
use sha2::{Digest, Sha256};
fn sha(b: &[u8]) -> String {
    format!(
        "sha256:{}",
        Sha256::digest(b)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    )
}
fn au(px: f32) -> i32 {
    assert!(px.is_finite() && px.abs() < 1_000_000.);
    (px * 60.).round() as i32
}
fn px(u: i32) -> f64 {
    f64::from(u) / 60.
}
fn page(c: &mut SceneCapture, geo: Geometry) {
    let a = &mut c.fixed_point_authority;
    a.pages.push(CapturedPageAuthority {
        index: a.pages.len(),
        style_source: Some(CapturedPageStyleSource::RequestDefaults),
        app_units: Some(geo.authority()),
    });
    a.page_operations.push(vec![]);
    c.scene.pages.push(Page {
        size: Size {
            width: px(geo.width),
            height: px(geo.height),
        },
        operations: vec![],
    });
}
fn emit(
    c: &mut SceneCapture,
    l: &DomLayout,
    fragment: ob::document_pages::Fragment,
    assets: &Assets,
    geo: Geometry,
    paint: &mut paint::Order,
    tagged: bool,
) -> Result<(), String> {
    let id = fragment.owner;
    let shift = geo.top + fragment.shift;
    for original_ix in items(l, id) {
        let ix = fragment.generated.unwrap_or(original_ix);
        for r in l.text_engine.proof_runs(ix, fragment.lines, tagged) {
            let font = assets.retain(c, &r.bytes, r.face_index)?;
            let size = au(r.size);
            let mut glyphs = vec![];
            let mut exact = vec![];
            for g in r.glyphs {
                // Sole rounding boundary. Build both ledgers from the same fixed-point value.
                let a = CapturedGlyphAppUnits {
                    x: au(g.x) + geo.left,
                    y: au(g.y) + shift,
                    advance: au(g.advance),
                };
                assert!(
                    a.x >= geo.left
                        && a.x + a.advance <= geo.width - geo.right
                        && (if fragment.fixed {
                            0..=geo.height
                        } else {
                            geo.top..=geo.height - geo.bottom
                        })
                        .contains(&a.y),
                    "glyph outside page {:?}",
                    a
                );
                glyphs.push(Glyph {
                    id: g.id,
                    x: px(a.x),
                    y: px(a.y),
                    advance: px(a.advance),
                    text_range: Some(Utf8Range {
                        start: g.start,
                        end: g.end,
                    }),
                });
                exact.push(a);
            }
            let [red, g, b, a] = r.color.map(|v| f64::from(v) / 255.);
            let op = Operation::Text {
                text: r.text,
                font,
                font_size: px(size),
                color: Color { r: red, g, b, a },
                glyphs,
                meta: Default::default(),
            };
            paint.glyph_item(c,id,original_ix,r.inline_owner)?;
            c.scene.pages.last_mut().unwrap().operations.push(op);
            c.fixed_point_authority
                .page_operations
                .last_mut()
                .unwrap()
                .push(Some(CapturedOperationAuthority::Text {
                    font_size_app_units: size,
                    glyphs: exact,
                }));
        }
        if fragment.generated.is_some() {
            break;
        }
    }
    Ok(())
}
fn items(l: &DomLayout, id: NodeId) -> impl Iterator<Item = usize> + '_ {
    l.ifc_items
        .get(&id)
        .into_iter()
        .chain(l.run_ifc_items.get(&id).into_iter().flatten())
        .chain(l.word_ifc_items.get(&id).into_iter().flatten())
        .copied()
}
fn paginate(
    tree: &DomTree,
    l: &mut DomLayout,
    assets: &Assets,
    geo: Geometry,
    tagged: bool,
    images: &document::ImageRefs,
) -> Result<SceneCapture, pliego_runtime::Failure> {
    if !l.transforms.is_empty() || !l.translates.is_empty() {
        return Err("unsupported transform".into());
    }
    for (owner, words) in &l.text_runs {
        // Collapsed inter-block whitespace carries no ink and no retained run.
        if words.iter().any(|(_, text)| !text.trim().is_empty())
            && l.word_ifc_items.get(owner).map(Vec::len) != Some(words.len())
        {
            return Err("unshaped word in layout".into());
        }
    }
    let plan = ob::document_pages::plan(tree, l, geo.inner_height()).map_err(|message| {
        if message.starts_with("unsupported-table-rowspan-pagination:")
            || message.starts_with("collapsed-table-borders:")
            || message.starts_with("paged-fixed-content:")
            || message.starts_with("unresolved-page-counter:")
        {
            pliego_runtime::Failure { code: "SCENE_ENCODING_FAILED".into(), message }
        } else {
            message.into()
        }
    })?;
    let mut paint = paint::Order::with_page_counters(tree,l,&plan.counter_hosts,images)?;

    let mut c = SceneCapture {
        scene: DocumentScene {
            schema: pliego::SCHEMA.into(),
            version: pliego::SCHEMA_VERSION,
            pages: vec![],
        },
        font_resources: vec![],
        font_instances: vec![],
        fixed_point_authority: Default::default(),
        canvas_resources: vec![],
        embedded_image_resources: vec![],
        canvas_diagnostics: vec![],
        font_selections: vec![],
        font_warnings: vec![],
        unsupported_events: vec![],
        text_mapping_gaps: vec![],
        document_semantics: None,
    };
    for fragments in &plan.pages {
        page(&mut c, geo);
        for &fragment in fragments {
            let (w,t,h)=if fragment.fixed{
                (geo.width-geo.left,0,geo.height)
            } else {
                (geo.inner_width(),geo.top,geo.inner_height())
            };
            paint.place(&mut c,fragment.owner,geo.left,geo.top+fragment.shift,w,t,h)?;
            if items(l, fragment.owner).next().is_some() {
                emit(&mut c, l, fragment, assets, geo, &mut paint, tagged)?;
            }
        }
        if c.scene.pages.last().unwrap().operations.is_empty() {
            return Err("empty document page".into());
        }
    }
    let mut owners = paint.finish(&mut c)?;
    links::append(tree, l, &plan, geo, &mut c, &mut owners)
        .map_err(|message| pliego_runtime::Failure { code: "SCENE_CAPTURE_FAILED".into(), message })?;
    if tagged { c.document_semantics = Some(ua::retain(tree, &c.scene, &owners)); }
    c.scene
        .validate()
        .map_err(|e| format!("invalid scene: {e:?}"))?;
    Ok(c)
}

pub(crate) fn capture(
    req: &Value,
    man: &Value,
    blobs: &BTreeMap<String, Vec<u8>>,
) -> Result<(SceneCapture,Value,Option<document_canvas::LegacyTrace>), pliego_runtime::Failure> {
    let geo = Geometry::from_request(req)?;
    let mut assets = Assets::materialize(req, man, blobs)?;
    let tree = parse_html(&assets.html);
    assets.author_styles(&tree).map_err(|message| {
        if message.starts_with("resource is absent from the frozen pliego-input authority: ")
            || message.starts_with("undeclared resource")
        {
            pliego_runtime::Failure { code: "RESOURCE_DENIED".into(), message }
        } else {
            message.into()
        }
    })?;
    if tree
        .query_selector("base, picture, svg, video, iframe, object, embed")
        .unwrap()
        .is_some()
    {
        return Err("unsupported element".into());
    }
    let (settled, prepared, mut assets) = document_geometry::settle(tree, req, man, blobs, assets, geo)?;
    settled.validate()?;
    let mut prepared = motion::settle_print(prepared, req, &settled, &mut assets, geo)?;
    let mut images = assets.image_refs(&settled.tree, &prepared)?;
    let canvases = document_canvas::bind(&settled.tree,&settled.canvases,&mut images)?;
    let legacy = if req["legacy_wait_for_fonts"] == true {
        Some(document_canvas::observe_legacy(&settled.tree,&mut prepared,&mut assets.cache,
            &settled.canvases,&images,&settled.console)?)
    } else {None};
    let mut scene = paginate(&settled.tree, &mut prepared.into_document_layout(), &assets, geo, !req["profile"].is_null(), &images)?;
    settled.validate()?;
    scene.canvas_resources = canvases;
    Ok((scene, settled.readiness, legacy))
}


fn main() -> std::process::ExitCode { cli::run() }
