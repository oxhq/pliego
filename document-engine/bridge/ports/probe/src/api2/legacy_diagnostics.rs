// SPDX-License-Identifier: MPL-2.0
//! Observed artifacts for the offline API 1 compatibility route.
use super::{Failure, Result};
use crate::{api2::artifacts::EncodedProfileNullScene, document_canvas::LegacyTrace, sha};
use pliego::{Operation, capture::SceneCapture};
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

fn json_bytes(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(value).map_err(|_| {
        Failure::new(
            "ARTIFACT_WRITE_FAILED",
            "cannot serialize retained render evidence",
        )
    })?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub(super) struct Output<'a> {
    pub evidence: BTreeMap<String, Vec<u8>>,
    pub preview_names: Vec<String>,
    pub pdf: &'a [u8],
}

fn descriptor(path: &str, bytes: &[u8]) -> Value {
    json!({"path":path,"sha256":sha(bytes),"bytes":bytes.len()})
}

pub(super) fn prepare<'a>(
    render_id: &str,
    environment: &Value,
    manifest: &Value,
    readiness: &Value,
    encoded: EncodedProfileNullScene,
    capture: &SceneCapture,
    trace: LegacyTrace,
    pdf: &'a [u8],
    output: &Path,
) -> Result<Output<'a>> {
    let previews = crate::api2::artifacts::render_profile_null_preview(&encoded).map_err(|_| {
        Failure::new(
            "SCENE_PREVIEW_FAILED",
            "retained scene could not be rasterized within the preview limits",
        )
    })?;
    let mut map: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut preview_names = vec![];
    let single = previews.len() == 1;
    for (i, preview) in previews.into_iter().enumerate() {
        let name = if single {
            "scene-preview.png".into()
        } else {
            format!("pages/page-{:04}.png", i + 1)
        };
        preview_names.push(name.clone());
        map.insert(name, preview);
    }
    map.insert("render.png".into(), trace.frame);
    map.insert("layout-debug.json".into(), json_bytes(&trace.layout)?);
    let fonts = json!({
        "schema":"pliego.retained-font-inventory","version":1,
        "resources":capture.font_resources.iter().map(|resource| &resource.resource).collect::<Vec<_>>(),
        "instances":capture.font_instances,
        "selections":capture.font_selections,
        "warnings":capture.font_warnings
    });
    map.insert("fonts.json".into(), json_bytes(&fonts)?);
    let structure = pdf_structure(capture, pdf);
    let pages = capture
        .scene
        .pages
        .iter()
        .zip(&preview_names)
        .enumerate()
        .map(|(i, (page, artifact))| {
            json!({
                "index":i,"artifact":artifact,"page_size":page.size,
                "operation_counts":structure["pages"][i]["operation_counts"],
            })
        })
        .collect::<Vec<_>>();
    map.insert(
        "pages.json".into(),
        json_bytes(&json!({
            "schema":"pliego.pages","version":1,"page_count":pages.len(),"pages":pages,
        }))?,
    );
    map.insert("scene-report.json".into(),json_bytes(&json!({
        "scene":{"schema":"pliego.document-scene","version":2,"hash":encoded.sha256,"validation":"valid"},
        "capture":{
            "status":"complete","code":null,
            "unsupported_events":capture.unsupported_events,"text_mapping_gaps":capture.text_mapping_gaps,
            "canvases":trace.canvases
        },
        "preview":{
            "status":"rendered","artifact":preview_names.first(),"page_count":pages.len(),"pages":pages,
        },
        "document_pdf":{"status":"rendered","error":null,"artifact":"document.pdf"},
        "pdf_structure":{"status":"rendered","error":null,"artifact":"pdf-structure.json"},
    }))?);
    map.insert("pdf-structure.json".into(), json_bytes(&structure)?);
    map.insert("scene.json".into(), encoded.bytes);
    for (hash, resource) in encoded.resources {
        crate::api2::content_address(&hash, "resource").map_err(|_| Failure::denied())?;
        map.insert(format!("resources/{}", &hash[7..]), resource.bytes);
    }
    let mut console = Vec::new();
    for entry in trace.console {
        console.extend(json_bytes(&entry)?);
    }
    map.insert("console.jsonl".into(), console);

    let mut entries = map
        .iter()
        .map(|(path, bytes)| descriptor(path, bytes))
        .collect::<Vec<_>>();
    entries.extend([
        descriptor("document.pdf", pdf),
        descriptor("environment.json", &json_bytes(environment)?),
        descriptor("input-manifest.json", &json_bytes(manifest)?),
        descriptor("readiness.json", &json_bytes(readiness)?),
    ]);
    entries.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    let output_path = output.to_str().ok_or_else(Failure::invalid)?;
    map.insert(
        "bundle.json".into(),
        json_bytes(&json!({
            "schema":"pliego.bundle","version":1,"render_id":render_id,"entries":entries,
            "output":descriptor(output_path,pdf)
        }))?,
    );
    Ok(Output {
        evidence: map,
        preview_names,
        pdf,
    })
}

// This is an expected text/structure inventory derived from the exact retained
// scene used by the exporter, not a claim to have parsed or validated the PDF.
fn pdf_structure(captured: &SceneCapture, pdf: &[u8]) -> Value {
    let pages = captured
        .scene
        .pages
        .iter()
        .enumerate()
        .map(|(index, page)| {
            let mut text = String::new();
            let mut faces = Vec::new();
            let [mut tx, mut ve, mut im, mut li] = [0u64; 4];
            for op in &page.operations {
                match op {
                    Operation::Text {
                        text: run,
                        font,
                        glyphs,
                        ..
                    } => {
                        tx += 1;
                        if !glyphs.is_empty() {
                            text.push_str(run);
                            if !faces.contains(&font) {
                                faces.push(font);
                            }
                        }
                    }
                    Operation::Path { .. } => ve += 1,
                    Operation::Image { .. } => im += 1,
                    Operation::Link { .. } => li += 1,
                }
            }
            json!({"index":index,"scene_page_size_css_px":page.size,
            "media_box_pt":[0.,0.,page.size.width*0.75,page.size.height*0.75],
            "expected_extracted_unicode":text,"embedded_font_ids":faces,
            "operation_counts":{"text":tx,"vector":ve,"image":im,"link":li}})
        })
        .collect::<Vec<_>>();
    json!({"schema":"pliego.pdf-structure","version":1,"backend":"krilla",
        "pdf":{"artifact":"document.pdf","sha256":sha(pdf),"bytes":pdf.len()},
        "page_count":pages.len(),"pages":pages})
}
