/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Synchronous execution on the Obscura tree that is later consumed by print.
//! No navigation, networking, worker runtime or shell APIs are linked here.
//! For trusted, bounded classic document scripts, not a hostile-input sandbox.

use obscura_dom::{DomTree, NodeId};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{Once, mpsc},
    time::Duration,
};
mod canvas;
mod scripts;
pub use canvas::{Canvas, Canvases};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub code: String,
    pub message: String,
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for Failure {}
impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self {
            code: "CAPTURE_FAILED".into(),
            message,
        }
    }
}
impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        Self::new("CAPTURE_FAILED", message)
    }
}
impl Failure {
    fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_owned(),
            message: message.to_owned(),
        }
    }
    pub fn terminal(reason: &str) -> Self {
        Self::new(
            "SETTLEMENT_FAILED",
            &format!("capture preparation failed closed: [{reason}]"),
        )
    }
    fn script() -> Self {
        Self::new("SCRIPT_FAILED", "document script did not complete")
    }
    fn denied() -> Self {
        Self::new("RESOURCE_DENIED", "document resource not authorized")
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    pub ordinary_tasks: u64,
    pub microtasks: u64,
    pub mutations: u64,
    pub rendering_opportunities: u64,
}

pub struct Settled {
    pub canvases: Canvases,
    pub tree: DomTree,
    pub time_ms: u64,
    pub readiness: Value,
    pub counters: Counters,
    pub console: Vec<Value>,
    generation: (u64, u64),
}

fn generation(tree: &DomTree) -> (u64, u64) {
    (
        tree.mutation_generation(),
        tree.external_stylesheet_generation(),
    )
}

impl Settled {
    /// Check again after layout/capture, before allowing any public output.
    pub fn validate(&self) -> Result<(), Failure> {
        if generation(&self.tree) != self.generation {
            Err(Failure::terminal("StaleDocument"))
        } else {
            Ok(())
        }
    }
}

type Bounds = Box<dyn FnMut(&DomTree, NodeId, u64) -> Result<obscura_render::Rect, Failure>>;

struct State {
    canvases: Canvases,
    read_pixels: usize,
    paint_pixels: usize,
    surface_pixels: usize,
    tree: DomTree,
    budget: Counters,
    counts: Counters,
    unhandled: usize,
    console: Vec<Value>,
    console_bytes: usize,
    bounds: Option<Bounds>,
    bounds_reads: usize,
    terminal: Option<Failure>,
}
impl State {
    fn charge(&mut self, kind: &str) -> Result<(), Failure> {
        let (n, max, reason) = match kind {
            "microtask" => (
                &mut self.counts.microtasks,
                self.budget.microtasks,
                "MicrotaskLimit",
            ),
            "task" => (
                &mut self.counts.ordinary_tasks,
                self.budget.ordinary_tasks,
                "TaskLimit",
            ),
            "mutation" => (
                &mut self.counts.mutations,
                self.budget.mutations,
                "MutationLimit",
            ),
            "frame" => (
                &mut self.counts.rendering_opportunities,
                self.budget.rendering_opportunities,
                "RenderingLimit",
            ),
            _ => return Err(Failure::terminal("UnsupportedSource")),
        };
        if *n >= max {
            return Err(Failure::terminal(reason));
        }
        *n += 1;
        Ok(())
    }
    fn check(&self) -> Result<(), Failure> {
        if let Some(e) = &self.terminal {
            return Err(e.clone());
        }
        if self.unhandled > 0 {
            return Err(Failure::script());
        }
        Ok(())
    }
}

// Only inert scalar data crosses the op boundary. Do not invoke user JS
// (including conversion hooks) while an Obscura tree borrow is active.
enum Output {
    Bytes(Vec<u8>),
    Bool(bool),
    Id(NodeId),
    Text(String),
    Null,
}
fn op(state: &mut State, action: &str, id: NodeId, a: &str, b: &str) -> Result<Output, Failure> {
    match action {
        "task" | "frame" => state.charge(action)?,
        "supports" => {
            return Ok(Output::Bool(obscura_render::style::supports_declaration(
                a, b,
            )));
        }
        "condition" => {
            return Ok(Output::Bool(
                obscura_render::css::supports_condition_applies(a),
            ));
        }
        "console" => {
            const LIMIT: usize = 64 * 1024;
            if state.console.len() >= 256
                || a.len() + b.len() > 4096
                || state.console_bytes + a.len() + b.len() > LIMIT
            {
                return Err(Failure::terminal("ConsoleLimit"));
            }
            let (level, stamp) = b.split_once(':').ok_or_else(Failure::script)?;
            if !matches!(level, "log" | "info" | "warn" | "error" | "debug") {
                return Err(Failure::script());
            }
            let timestamp_ms = stamp.parse::<i64>().map_err(|_| Failure::script())?;
            state.console_bytes += a.len() + b.len();
            state.console.push(
                serde_json::json!({"level": level, "timestamp_ms": timestamp_ms, "message": a}),
            );
        }
        "bounds" => {
            let sample = a.parse::<u64>().map_err(|_| Failure::script())?;
            if state.bounds_reads >= 64 {
                return Err(Failure::terminal("LayoutReadLimit"));
            }
            state.bounds_reads += 1;
            let bounds = state
                .bounds
                .as_mut()
                .ok_or_else(|| Failure::terminal("UnsupportedSource"))?;
            let before = generation(&state.tree);
            let rect = bounds(&state.tree, id, sample)?;
            if generation(&state.tree) != before {
                return Err(Failure::terminal("StaleDocument"));
            }
            let values = [rect.x, rect.y, rect.width, rect.height];
            if !values.iter().all(|value| value.is_finite()) || rect.width < 0. || rect.height < 0.
            {
                return Err(Failure::terminal("UnsupportedSource"));
            }
            return serde_json::to_string(&values)
                .map(Output::Text)
                .map_err(|_| Failure::script());
        }
        "style" => return canvas::write_style(state, id, a, b),
        "surface" | "read" | "fill" => return canvas::command(state, id, action, a, b),
        "query" => {
            return state
                .tree
                .query_selector(a)
                .map(|id| id.map_or(Output::Null, Output::Id))
                .map_err(|_| Failure::script());
        }
        "id" => {
            return Ok(state
                .tree
                .get_element_by_id(a)
                .map_or(Output::Null, Output::Id));
        }
        "denied" => return Err(Failure::denied()),
        "unsupported" => return Err(Failure::terminal("UnsupportedSource")),
        "persistent" => return Err(Failure::terminal("OpenEndedSource")),
        "span" => return Err(Failure::terminal("VirtualSpanLimit")),
        "get" | "attr" | "text" | "set" | "unset" => {
            let tag = state
                .tree
                .with_node(id, |node| {
                    node.as_element().map(|name| name.local.to_string())
                })
                .flatten()
                .ok_or_else(Failure::script)?;
            if action == "get" {
                return Ok(Output::Text(state.tree.text_content(id)));
            }
            if action == "attr" {
                let v = state
                    .tree
                    .with_node(id, |n| n.get_attribute(a).map(str::to_string))
                    .flatten();
                return Ok(v.map_or(Output::Null, Output::Text));
            }
            // Resource and script producers cannot change behind the barrier.
            if matches!(
                tag.as_str(),
                "base" | "link" | "style" | "script" | "iframe" | "object" | "embed"
            ) {
                return Err(Failure::terminal("UnsupportedSource"));
            }
            state.charge("mutation")?;
            if action == "text" {
                for child in state.tree.children(id) {
                    state.tree.remove_child(child);
                }
                if !a.is_empty() {
                    state.tree.append_text(id, a);
                }
            } else {
                if !(matches!(a, "class" | "title" | "lang" | "dir" | "hidden")
                    || a.starts_with("data-")
                    || a.starts_with("aria-"))
                {
                    return Err(Failure::terminal("UnsupportedSource"));
                }
                state.tree.with_node_mut(id, |node| {
                    if action == "unset" {
                        node.remove_attribute_ns("", a);
                    } else {
                        node.set_attribute(a, b.to_owned());
                    }
                });
            }
        }
        _ => return Err(Failure::terminal("UnsupportedSource")),
    }
    Ok(Output::Null)
}

fn stop(scope: &mut v8::PinScope, failure: Failure) {
    if let Some(state) = scope.get_slot_mut::<State>() {
        state.terminal.get_or_insert(failure);
    }
    scope.terminate_execution();
}

fn host(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue) {
    let action = args.get(0).to_rust_string_lossy(scope);
    let id = NodeId::new(args.get(1).uint32_value(scope).unwrap_or(0));
    let a = args.get(2).to_rust_string_lossy(scope);
    let b = args.get(3).to_rust_string_lossy(scope);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let state = scope.get_slot_mut::<State>().ok_or_else(Failure::script)?;
        op(state, &action, id, &a, &b)
    }))
    .unwrap_or_else(|_| Err(Failure::script()));
    match result {
        Ok(Output::Bytes(bytes)) => {
            let len = bytes.len();
            let store = v8::ArrayBuffer::new_backing_store_from_vec(bytes).make_shared();
            let array = v8::ArrayBuffer::with_backing_store(scope, &store);
            match v8::Uint8ClampedArray::new(scope, array, 0, len) {
                Some(data) => rv.set(data.into()),
                None => stop(scope, Failure::script()),
            }
        }
        Ok(Output::Bool(value)) => rv.set_bool(value),
        Ok(Output::Id(id)) => rv.set_uint32(id.raw()),
        Ok(Output::Text(text)) => match v8::String::new(scope, &text) {
            Some(v) => rv.set(v.into()),
            None => stop(scope, Failure::script()),
        },
        Ok(Output::Null) => rv.set_null(),
        Err(f) => stop(scope, f),
    }
}

// V8's before-hook counts actual promise jobs, including async/await. It
// runs inside the drain, so a self-enqueuing microtask cannot evade limits.
fn before_promise(scope: &mut v8::PinScope, _: v8::FunctionCallbackArguments, _: v8::ReturnValue) {
    if let Some(state) = scope.get_slot_mut::<State>()
        && let Err(f) = state.charge("microtask")
    {
        stop(scope, f);
    }
}

extern "C" fn rejected(message: v8::PromiseRejectMessage) {
    // SAFETY: V8 invokes this callback synchronously on the current isolate.
    // Neither the message nor the callback scope escapes this function.
    v8::callback_scope!(unsafe scope, &message);
    if let Some(state) = scope.get_slot_mut::<State>() {
        match message.get_event() {
            v8::PromiseRejectEvent::PromiseRejectWithNoHandler => {
                state.unhandled = state.unhandled.saturating_add(1)
            }
            v8::PromiseRejectEvent::PromiseHandlerAddedAfterReject => {
                state.unhandled = state.unhandled.saturating_sub(1)
            }
            _ => {}
        }
    }
}

fn eval<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: &str,
) -> Result<v8::Local<'s, v8::Value>, Failure> {
    let text = v8::String::new(scope, source).ok_or_else(Failure::script)?;
    let result = v8::Script::compile(scope, text, None).and_then(|script| script.run(scope));
    result.ok_or_else(|| failure(scope))
}

fn failure(scope: &v8::PinScope) -> Failure {
    scope
        .get_slot::<State>()
        .and_then(|state| state.terminal.clone())
        .unwrap_or_else(Failure::script)
}

fn drain(scope: &mut v8::PinScope) -> Result<(), Failure> {
    scope.perform_microtask_checkpoint();
    scope
        .get_slot::<State>()
        .ok_or_else(Failure::script)?
        .check()?;
    if scope.is_execution_terminating() {
        return Err(failure(scope));
    }
    Ok(())
}

fn checked_policy(req: &Value) -> Result<(Counters, u64), Failure> {
    let invalid = || {
        Failure::new(
            "INVALID_REQUEST",
            "unsupported document clock or settlement policy",
        )
    };
    let time = &req["time"];
    let policy = &req["settlement"];
    let limits = &policy["limits"];
    if time["policy_version"] != 1
        || time["initial_offset_ns"] != 0
        || !matches!(
            req["environment"]["locale"].as_str(),
            Some("en-US" | "es-MX")
        )
        || !(matches!(
            req["environment"]["timezone"].as_str(),
            Some("UTC" | "America/Tijuana")
        ) || req["legacy_wait_for_fonts"] == true
            && req["environment"]["timezone"] == "PST8PDT")
        || !(-8_640_000_000_000_000..=8_640_000_000_000_000i64)
            .contains(&time["epoch_unix_ms"].as_i64().ok_or_else(invalid)?)
        || policy["policy_version"] != 1
        || policy["infinite_source_policy"] != "fail"
        || policy["empty_checkpoints"] != 2
        || req["resources"]["network"] != "deny"
        || req["resources"]["host_fonts"] != "deny"
        || !(1..=9_007_199_254_740_991)
            .contains(&limits["virtual_span_ms"].as_u64().ok_or_else(invalid)?)
    {
        return Err(invalid());
    }
    let limit = |key: &str| {
        limits[key]
            .as_u64()
            .filter(|n| (1..=u32::MAX as u64).contains(n))
            .ok_or_else(invalid)
    };
    Ok((
        Counters {
            ordinary_tasks: limit("ordinary_tasks")?,
            microtasks: limit("microtasks")?,
            mutations: limit("mutations")?,
            rendering_opportunities: limit("rendering_opportunities")?,
        },
        limit("host_wall_ms")?,
    ))
}

fn run(
    scope: &mut v8::PinScope,
    req: &Value,
    scripts: &[String],
    mut barrier: impl FnMut(&DomTree, u64, Option<&Canvases>) -> Result<bool, String>,
) -> Result<(u64, Value), Failure> {
    let state = |scope: &v8::PinScope| scope.get_slot::<State>().unwrap().counts;
    let before = v8::Function::new(scope, before_promise).ok_or_else(Failure::script)?;
    scope.set_promise_hooks(None, Some(before), None, None);
    let native = v8::Function::new(scope, host).ok_or_else(Failure::script)?;
    let config = serde_json::json!({
        "epoch": req["time"]["epoch_unix_ms"],
        "span": req["settlement"]["limits"]["virtual_span_ms"],
        "locale":req["environment"]["locale"],
        "timezone":req["environment"]["timezone"],
    });
    let settings = v8::String::new(scope, &config.to_string()).ok_or_else(Failure::script)?;
    let init = v8::Local::<v8::Function>::try_from(eval(scope, include_str!("document.js"))?)
        .map_err(|_| Failure::script())?;
    let receiver = v8::undefined(scope).into();
    let driver = init
        .call(scope, receiver, &[native.into(), settings.into()])
        .ok_or_else(|| failure(scope))?;
    let driver = v8::Local::<v8::Function>::try_from(driver).map_err(|_| Failure::script())?;
    // Match Pliego API 2 start_api2_execution. The private readiness bootstrap
    // is not evidence of font loading. The renderer barrier below owns that.
    let legacy = req["legacy_wait_for_fonts"] == true;
    let readiness = include_str!("readiness.js")
        .replace(
            "__PLIEGO_WAIT_FOR_FONTS__",
            if legacy { "true" } else { "false" },
        )
        .replace(
            "__PLIEGO_TIMEOUT_MS__",
            if legacy { "10000" } else { "1000" },
        );
    eval(scope, &readiness)?;
    for script in scripts {
        scope.get_slot_mut::<State>().unwrap().charge("task")?;
        eval(scope, script)?;
        drain(scope)?;
    }
    let call = |scope: &mut v8::PinScope, command: &str| -> Result<String, Failure> {
        let command = v8::String::new(scope, command).ok_or_else(Failure::script)?;
        let result = driver
            .call(scope, receiver, &[command.into()])
            .ok_or_else(|| failure(scope))?;
        let output = result.to_rust_string_lossy(scope);
        drain(scope)?;
        Ok(output)
    };
    let mut prepare =
        |scope: &mut v8::PinScope, time_ms: u64, observe: bool| -> Result<bool, Failure> {
            let tree = &scope.get_slot::<State>().unwrap().tree;
            let before = generation(tree);
            let ink = barrier(
                tree,
                time_ms,
                observe.then(|| &scope.get_slot::<State>().unwrap().canvases),
            )
            .map_err(|reason| Failure::new("RESOURCE_DENIED", &reason))?;
            if generation(tree) != before {
                return Err(Failure::terminal("StaleDocument"));
            }
            Ok(ink)
        };
    call(scope, "parsed")?;
    prepare(scope, 0, false)?;
    call(scope, "loaded")?;

    let mut now = 0;
    let mut previous = None;
    let mut snapshot = None;
    loop {
        let next = call(scope, "step")?;
        if next != "idle" {
            let (next_time, observe) = match next.strip_prefix("paint:") {
                Some(time) => (time, true),
                None => (next.as_str(), false),
            };
            now = next_time.parse::<u64>().map_err(|_| Failure::script())?;
            if observe && prepare(scope, now, true)? {
                call(scope, "painted")?;
            }
            previous = None;
            snapshot = None;
            continue;
        }
        if snapshot.is_none() {
            // A payload serializer can itself schedule JS. Drain once more
            // and reject payload-side mutation rather than seal stale output.
            let before = generation(&scope.get_slot::<State>().unwrap().tree);
            let serialized = call(scope, "readiness")?;
            if generation(&scope.get_slot::<State>().unwrap().tree) != before {
                return Err(Failure::terminal("StaleDocument"));
            }
            let ready: Value = serde_json::from_str(&serialized).map_err(|_| Failure::script())?;
            if ready["status"] == "failed" {
                return Err(Failure::new(
                    ready["error"]["code"]
                        .as_str()
                        .unwrap_or("READINESS_FAILED"),
                    ready["error"]["message"]
                        .as_str()
                        .unwrap_or("document readiness failed"),
                ));
            }
            if ready["status"] != "ready" {
                return Err(Failure::terminal("ReadinessPending"));
            }
            snapshot = Some(ready);
            prepare(scope, now, false)?;
            continue;
        }
        let observation = (
            generation(&scope.get_slot::<State>().unwrap().tree),
            state(scope),
            now,
        );
        if previous == Some(observation) {
            break;
        }
        previous = Some(observation);
    }
    Ok((now, snapshot.unwrap()))
}

/// Execute an already-authorized materialized document. The callback must
/// prepare print resources synchronously and fail on missing or unowned bytes.
/// No pending VM, timer, or script survives a successful return.
pub fn settle(
    tree: DomTree,
    req: &Value,
    man: &Value,
    blobs: &BTreeMap<String, Vec<u8>>,
    mut barrier: impl FnMut(&DomTree, u64) -> Result<(), String>,
) -> Result<Settled, Failure> {
    settle_with_paint(tree, req, man, blobs, |tree, ms, _| {
        barrier(tree, ms).map(|_| false)
    })
}

/// Like settle, with a synchronous, document-local paint callback. The
/// callback may attest to contentful pixels only from an actual paint.
pub fn settle_with_paint(
    tree: DomTree,
    req: &Value,
    man: &Value,
    blobs: &BTreeMap<String, Vec<u8>>,
    barrier: impl FnMut(&DomTree, u64, Option<&Canvases>) -> Result<bool, String>,
) -> Result<Settled, Failure> {
    settle_capture(tree, req, man, blobs, barrier, None)
}

/// Enable synchronous read-only layout queries using a pinned print
/// renderer. A query uses the current tree and admitted document clock.
pub fn settle_with_bounds(
    tree: DomTree,
    req: &Value,
    man: &Value,
    blobs: &BTreeMap<String, Vec<u8>>,
    barrier: impl FnMut(&DomTree, u64, Option<&Canvases>) -> Result<bool, String>,
    bounds: impl FnMut(&DomTree, NodeId, u64) -> Result<obscura_render::Rect, Failure> + 'static,
) -> Result<Settled, Failure> {
    settle_capture(tree, req, man, blobs, barrier, Some(Box::new(bounds)))
}

fn settle_capture(
    tree: DomTree,
    req: &Value,
    man: &Value,
    blobs: &BTreeMap<String, Vec<u8>>,
    mut barrier: impl FnMut(&DomTree, u64, Option<&Canvases>) -> Result<bool, String>,
    bounds: Option<Bounds>,
) -> Result<Settled, Failure> {
    let (budget, wall) = checked_policy(req)?;
    let scripts = scripts::collect(&tree, req, man, blobs)?;
    if scripts.is_empty() {
        let generation = generation(&tree);
        barrier(&tree, 0, None).map_err(|reason| Failure::new("RESOURCE_DENIED", &reason))?;
        let result = Settled {
            canvases: Default::default(),
            tree,
            time_ms: 0,
            counters: Counters::default(),
            console: Vec::new(),
            generation,
            readiness: serde_json::json!({"status":"ready","font_status": if req["legacy_wait_for_fonts"] == true {"loaded"} else {"not-waited"},"payload":null}),
        };
        result.validate()?;
        return Ok(result);
    }
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let platform = v8::new_default_platform(1, false).make_shared();
        v8::V8::initialize_platform(platform);
        v8::V8::initialize();
    });
    let mut isolate = v8::Isolate::new(v8::CreateParams::default());
    isolate.set_slot(State {
        canvases: Default::default(),
        surface_pixels: 0,
        read_pixels: 0,
        paint_pixels: 0,
        tree,
        budget,
        counts: Counters::default(),
        unhandled: 0,
        console: Vec::new(),
        console_bytes: 0,
        bounds,
        bounds_reads: 0,
        terminal: None,
    });
    isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);
    isolate.set_promise_reject_callback(rejected);
    // Never expose host time to document code. This watchdog only aborts.
    let handle = isolate.thread_safe_handle();
    let (done, rx) = mpsc::channel();
    let safety = std::thread::spawn(move || {
        if let Err(mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(Duration::from_millis(wall)) {
            handle.terminate_execution();
            true
        } else {
            false
        }
    });
    let result = {
        v8::scope!(let scope,&mut isolate);
        let context = v8::Context::new(scope, Default::default());
        let scope = &mut v8::ContextScope::new(scope, context);
        v8::tc_scope!(let scope,scope);
        run(scope, req, &scripts, barrier)
    };
    let _ = done.send(());
    if safety.join().unwrap_or(true) {
        return Err(Failure::terminal("HostWallLimit"));
    }
    let (time_ms, readiness) = result?;
    let state = isolate.remove_slot::<State>().ok_or_else(Failure::script)?;
    state.check()?;
    let generation = generation(&state.tree);
    Ok(Settled {
        canvases: state.canvases,
        tree: state.tree,
        time_ms,
        readiness,
        counters: state.counts,
        console: state.console,
        generation,
    })
}
