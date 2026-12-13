/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */
use super::*;
use sha2::{Digest, Sha256};
use url::Url;

fn materialized<'a>(
    src: &str,
    req: &Value,
    man: &Value,
    blobs: &'a BTreeMap<String, Vec<u8>>,
) -> Result<&'a str, Failure> {
    let entry = req["input"]["entrypoint"]
        .as_str()
        .ok_or_else(Failure::denied)?;
    let root = Url::parse("pliego-input:///").unwrap();
    let url = root
        .join(entry)
        .and_then(|base| base.join(src))
        .map_err(|_| Failure::denied())?;
    if man["url_root"] != root.as_str()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.scheme() != root.scheme()
        || url.host().is_some()
    {
        return Err(Failure::denied());
    }
    let path = url
        .as_str()
        .strip_prefix(root.as_str())
        .ok_or_else(Failure::denied)?;
    let mut candidates = man["entries"]
        .as_array()
        .ok_or_else(Failure::denied)?
        .iter()
        .filter(|m| m["path"] == path);
    let meta = candidates.next().ok_or_else(Failure::denied)?;
    let bytes = blobs.get(path).ok_or_else(Failure::denied)?;
    if candidates.next().is_some()
        || meta["bytes"] != bytes.len()
        || meta["sha256"]
            != format!(
                "sha256:{}",
                Sha256::digest(bytes)
                    .iter()
                    .map(|v| format!("{v:02x}"))
                    .collect::<String>()
            )
        || !matches!(
            meta["media_type"].as_str(),
            Some(
                "text/javascript"
                    | "text/javascript;charset=utf-8"
                    | "application/javascript"
                    | "application/javascript;charset=utf-8"
            )
        )
    {
        return Err(Failure::denied());
    }
    std::str::from_utf8(bytes).map_err(|_| Failure::denied())
}

pub(super) fn collect(
    tree: &DomTree,
    req: &Value,
    man: &Value,
    blobs: &BTreeMap<String, Vec<u8>>,
) -> Result<Vec<String>, Failure> {
    let mut scripts = Vec::new();
    let mut bytes = 0usize;
    for id in tree.descendants(tree.document()) {
        let Some(node) = tree.borrow_node(id) else {
            continue;
        };
        let Some(element) = node.as_element() else {
            continue;
        };
        if node
            .attrs()
            .unwrap_or_default()
            .iter()
            .any(|a| a.name.local.as_ref().starts_with("on"))
            || matches!(
                element.local.as_ref(),
                "base"
                    | "iframe"
                    | "object"
                    | "embed"
                    | "audio"
                    | "video"
                    | "animate"
                    | "animateTransform"
                    | "animateMotion"
            )
        {
            return Err(Failure::terminal("UnsupportedSource"));
        }
        if element.local.as_ref() != "script" {
            continue;
        }
        let kind = node
            .get_attribute("type")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        match kind.as_str() {
            "text/php" | "application/json" | "application/ld+json" => continue,
            "" | "text/javascript" | "application/javascript" => {}
            _ => return Err(Failure::terminal("UnsupportedSource")),
        }
        if ["async", "defer", "integrity", "nomodule", "crossorigin"]
            .iter()
            .any(|name| node.get_attribute(name).is_some())
        {
            return Err(Failure::terminal("UnsupportedSource"));
        }
        let source = if let Some(src) = node.get_attribute("src") {
            materialized(src, req, man, blobs)?.to_owned()
        } else {
            tree.text_content(id)
        };
        bytes = bytes.saturating_add(source.len());
        if scripts.len() >= 256 || bytes > 8 * 1024 * 1024 {
            return Err(Failure::terminal("ScriptLimit"));
        }
        scripts.push(source);
    }
    Ok(scripts)
}
