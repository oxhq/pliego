//! Read-only CSS pixel geometry from the job's own prepared print layout.
use crate::{Assets, CssMediaType, DomTree, Geometry, NodeId, Value, document_canvas, ob};
use pliego_runtime::{Failure, Settled};
use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

fn prepare(
    tree: &DomTree,
    assets: &mut Assets,
    geo: Geometry,
    ms: u64,
) -> Result<ob::PreparedRender, String> {
    let sample = ms as f32;
    if sample as u64 != ms {
        return Err("print clock cannot represent the requested sample".into());
    }
    let layout =
        ob::prepare_dom_with_dynamic_fonts_and_stylesheet_cache_for_media_with_animation_state(
            tree,
            geo.viewport(),
            Some(&assets.entry_url),
            &mut assets.cache,
            &[],
            &mut Default::default(),
            CssMediaType::Print,
            ob::AnimationSample::document(sample),
            &mut Default::default(),
        )
        .ok_or("layout failed")?;
    assets.check()?;
    Ok(layout)
}

fn border_box(
    tree: &DomTree,
    owner: NodeId,
    prepared: &ob::PreparedRender,
) -> Result<ob::Rect, Failure> {
    let layout = prepared.layout();
    if prepared.has_active_css_animations()
        || layout.transforms.contains_key(&owner)
        || layout.translates.contains_key(&owner)
    {
        return Err(Failure::terminal("UnsupportedSource"));
    }
    // The restricted document VM has no author scrolling. Sticky/fixed
    // nodes still use a distinct position basis; don't guess their bounds.
    for ancestor in std::iter::successors(Some(owner), |id| {
        tree.with_node(*id, |n| n.parent).flatten()
    }) {
        if let Some(style) = layout.styles.get(&ancestor)
            && (style.position_fixed || style.position_sticky)
        {
            return Err(Failure::terminal("UnsupportedSource"));
        }
    }
    // Includes the union of each non-replaced inline's fragment border-boxes.
    // An owner with no box (e.g. display:none) has a zero DOMRect.
    Ok(layout.rects.get(&owner).copied().unwrap_or_default())
}

pub(super) fn settle(
    tree: DomTree,
    req: &Value,
    man: &Value,
    blobs: &BTreeMap<String, Vec<u8>>,
    assets: Assets,
    geo: Geometry,
) -> Result<(Settled, ob::PreparedRender, Assets), Failure> {
    let assets = Rc::new(RefCell::new(assets));
    let bounds_assets = Rc::clone(&assets);
    let mut prepared = None;
    let mut bounds = None;
    let document = pliego_runtime::settle_with_bounds(
        tree,
        req,
        man,
        blobs,
        |tree, ms, observer| {
            let mut assets = assets.borrow_mut();
            let mut frame = prepare(tree, &mut assets, geo, ms)?;
            let contentful = if let Some(surfaces) = observer {
                document_canvas::contentful(
                    tree,
                    &mut frame,
                    &mut assets.cache,
                    surfaces,
                    geo.viewport(),
                )?
            } else {
                false
            };
            assets.check()?;
            prepared = Some(frame);
            Ok(contentful)
        },
        move |tree, id, ms| {
            let generation = (
                tree.mutation_generation(),
                tree.external_stylesheet_generation(),
                ms,
            );
            if bounds.as_ref().is_none_or(|(key, _)| *key != generation) {
                let mut assets = bounds_assets.borrow_mut();
                let layout = prepare(tree, &mut assets, geo, ms).map_err(|message| Failure {
                    code: "RESOURCE_DENIED".into(),
                    message,
                })?;
                bounds = Some((generation, layout));
            }
            border_box(tree, id, &bounds.as_ref().unwrap().1)
        },
    )?;
    let assets = Rc::try_unwrap(assets)
        .map_err(|_| "unexpected layout resource owner")?
        .into_inner();
    Ok((document, prepared.ok_or("no settled print layout")?, assets))
}
