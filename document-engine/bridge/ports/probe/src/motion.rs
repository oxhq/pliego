//! Final print sampling, never browser playback. A captured effect cannot
//! advance after we release its document. Failure must precede publication.
use crate::{Assets, CssMediaType, Geometry, Value, ob};
use pliego_runtime::{Failure, Settled};

pub(super) fn settle_print(
    prepared: ob::PreparedRender,
    req: &Value,
    document: &Settled,
    assets: &mut Assets,
    geo: Geometry,
) -> Result<ob::PreparedRender, Failure> {
    let mut motion = ob::document_css::Motion::default();
    let tree = &document.tree;
    for id in tree.descendants(tree.document()) {
        let node = tree.get_node(id).ok_or("missing CSS owner")?;
        let Some(el) = node.as_element() else {
            continue;
        };
        if let Some(inline) = node.get_attribute("style") {
            motion.inspect(inline);
        }
        if el.local.as_ref() == "style" {
            motion.inspect(&tree.text_content(id));
        }
    }
    for sheet in tree.external_stylesheets().values() {
        for source in &sheet.sources {
            motion.inspect(source);
        }
    }
    if motion.unsupported || (motion.transition && document.counters.mutations != 0) {
        return Err(Failure::terminal("UnsupportedSource"));
    }
    // The original document checks open-ended sources before changing
    // media type to print. A screen-only infinite animation still matters.
    if motion.media && motion.animation {
        let screen =
            ob::prepare_dom_with_dynamic_fonts_and_stylesheet_cache_for_media_with_animation_state(
                tree,
                geo.viewport(),
                Some(&assets.entry_url),
                &mut assets.cache,
                &[],
                &mut Default::default(),
                CssMediaType::Screen,
                ob::AnimationSample::document(document.time_ms as f32),
                &mut Default::default(),
            )
            .ok_or("screen animation check failed")?;
        assets.check()?;
        document.validate()?;
        if screen.has_active_css_animations()
            && screen.layout().styles.values().any(|s| {
                s.animation_has_render_effect
                    && s.animation_timing.iteration_count.is_infinite()
                    && s.animation_timing.play_state == ob::AnimationPlayState::Running
                    && s.animation_timing.duration_ms > 0.0
            })
        {
            return Err(Failure::terminal("OpenEndedSource"));
        }
    }
    if !prepared.has_active_css_animations() {
        return Ok(prepared);
    }
    let mut remaining = 0.0f32;
    for style in prepared.layout().styles.values() {
        let timing = style.animation_timing;
        if style.animation_name.is_none()
            || !style.animation_has_render_effect
            || timing.play_state == ob::AnimationPlayState::Paused
            || timing.duration_ms <= 0.0
            || timing.iteration_count <= 0.0
        {
            continue;
        }
        if timing.iteration_count.is_infinite() {
            return Err(Failure::terminal("OpenEndedSource"));
        }
        let end = timing.delay_ms + timing.duration_ms * timing.iteration_count;
        remaining = remaining.max(end - style.animation_local_time_ms);
    }
    // Resampling from t=0 is sound only for static start times. Dynamic
    // restarts need actual per-mutation timeline history, not a guess.
    if document.counters.mutations != 0 || remaining <= 0.0 {
        return Err(Failure::terminal("UnsupportedSource"));
    }
    let limits = &req["settlement"]["limits"];
    let end = document.time_ms.saturating_add(remaining.ceil() as u64);
    if !remaining.is_finite() || end > limits["virtual_span_ms"].as_u64().unwrap_or(0) {
        return Err(Failure::terminal("VirtualSpanLimit"));
    }
    if document.counters.rendering_opportunities
        >= limits["rendering_opportunities"].as_u64().unwrap_or(0)
    {
        return Err(Failure::terminal("RenderingLimit"));
    }
    let sample = end as f32;
    if sample as u64 != end {
        return Err(Failure::terminal("UnsupportedSource"));
    }
    drop(prepared);
    let last =
        ob::prepare_dom_with_dynamic_fonts_and_stylesheet_cache_for_media_with_animation_state(
            &document.tree,
            geo.viewport(),
            Some(&assets.entry_url),
            &mut assets.cache,
            &[],
            &mut Default::default(),
            CssMediaType::Print,
            ob::AnimationSample::document(sample),
            &mut Default::default(),
        )
        .ok_or("layout failed at final animation sample")?;
    assets.check()?;
    document.validate()?;
    if last.has_active_css_animations() {
        return Err(Failure::terminal("UnsupportedSource"));
    }
    Ok(last)
}
