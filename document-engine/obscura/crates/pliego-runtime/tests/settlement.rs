use obscura_dom::{DomTree, parse_html};
use pliego_runtime::{Failure, Settled, settle};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn policy() -> Value {
    json!({
        "input":{"entrypoint":"index.html"},
        "environment":{"locale":"en-US","timezone":"UTC"},
        "time":{"policy_version":1,"epoch_unix_ms":946684800000i64,"initial_offset_ns":0},
        "resources":{"network":"deny","host_fonts":"deny"},
        "settlement":{"policy_version":1,"infinite_source_policy":"fail","empty_checkpoints":2,
            "limits":{"virtual_span_ms":86400000,"ordinary_tasks":128,"microtasks":128,
                "mutations":128,"rendering_opportunities":16,"host_wall_ms":3000}}
    })
}
fn execute(
    js: &str,
    req: &Value,
    barrier: impl FnMut(&DomTree, u64) -> Result<(), String>,
) -> Result<Settled, Failure> {
    let tree = parse_html(&format!(
        "<!doctype html><p id='marker'>pending</p><script>{js}</script>"
    ));
    settle(
        tree,
        req,
        &json!({"url_root":"pliego-input:///","entries":[]}),
        &BTreeMap::new(),
        barrier,
    )
}
fn text(tree: &DomTree) -> String {
    tree.text_content(tree.get_element_by_id("marker").unwrap())
}
fn rejected(js: &str, req: &Value) -> Failure {
    execute(js, req, |_, _| Ok(()))
        .err()
        .expect("expected a typed rejection")
}
#[test]
fn controlled_dom_clock_and_native_promises() {
    let mut checks = vec![];
    let result = execute(
        r##"
        window.pliego.defer();
        const node=document.querySelector("#marker");
        setTimeout(()=>{ node.textContent=Date.now()+":"+performance.now();
            queueMicrotask(()=> Promise.resolve().then(()=>{
                node.textContent += ":"+new Date().toISOString();
                window.pliego.ready({done:true});
            }));
        },5);
    "##,
        &policy(),
        |tree, ms| {
            checks.push((text(tree), ms));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(result.time_ms, 5);
    assert_eq!(
        text(&result.tree),
        "946684800005:5:2000-01-01T00:00:00.005Z"
    );
    assert_eq!(
        result.readiness,
        json!({"status":"ready","font_status":"not-waited","payload":{"done":true}})
    );
    assert_eq!(checks.last(), Some(&(text(&result.tree), 5)));
    result.validate().unwrap();
    result
        .tree
        .append_text(result.tree.get_element_by_id("marker").unwrap(), "stale");
    assert_eq!(result.validate().unwrap_err().code, "SETTLEMENT_FAILED");
}
#[test]
fn terminal_before_or_after_readiness_never_publishes() {
    let req = policy();
    for js in [
        "pliego.defer();setInterval(()=>{}, 2)",
        "pliego.ready({});try{setInterval(()=>{}, 3)}catch(e){}",
    ] {
        let failure = rejected(js, &req);
        assert_eq!(failure.code, "SETTLEMENT_FAILED");
        assert_eq!(
            failure.message,
            "capture preparation failed closed: [OpenEndedSource]"
        );
    }
    assert_eq!(rejected("pliego.defer()", &req).code, "READINESS_TIMEOUT");
    assert_eq!(
        rejected("pliego.fail({code:'DOC_FAILED', message:'Oops'})", &req).code,
        "DOC_FAILED"
    );
    assert_eq!(
        rejected("try{fetch('https://example.invalid')}catch(e){}", &req).code,
        "RESOURCE_DENIED"
    );
}

#[test]
fn css_capabilities_use_renderer_supports_and_unknown_computed_properties_are_empty() {
    let result = execute(
        r#"
        const node=document.getElementById('marker');
        const computed=getComputedStyle(node);
        pliego.ready([
            CSS.supports("direction","ltr"),
            CSS.supports("display","not_a_real_display"),
            CSS.supports("(direction: rtl)"),
            CSS.supports("writing-mode","vertical-rl"),
            computed.getPropertyValue("writing-mode"),
            computed.getPropertyValue("bogus-property"),
            computed.getPropertyValue(""),
            computed.bogusProperty === undefined,
        ]);
    "#,
        &policy(),
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(
        result.readiness["payload"],
        json!([true, false, true, false, "", "", "", true])
    );
    for expr in [
        "getComputedStyle(document.body).getPropertyValue('color')",
        "getComputedStyle(document.body).fontSize",
        "getComputedStyle(document.body).getPropertyValue('--custom')",
        "getComputedStyle(document.body,'::before')",
    ] {
        assert_eq!(
            rejected(expr, &policy()).message,
            "capture preparation failed closed: [UnsupportedSource]"
        );
    }
}

#[test]
fn timeclip_from_epoch_never_leaks_host_time() {
    for (epoch, expected) in [
        (-1i64, 4i64),
        (0, 5),
        (8_639_999_999_999_995, 8_640_000_000_000_000),
    ] {
        let mut req = policy();
        req["time"]["epoch_unix_ms"] = json!(epoch);
        let result=execute(r#"
            pliego.defer();
            setTimeout(() => {
                const C = Object.getPrototypeOf(new Date()).constructor;
                pliego.ready([Date.now(),new C().getTime(),new Date().getTime(),performance.now(),performance.timeOrigin]);
            },5);
        "#,&req,|_,_|Ok(())).unwrap();
        assert_eq!(
            result.readiness["payload"],
            json!([expected, expected, expected, 5, epoch])
        );
    }
    let mut req = policy();
    req["time"]["epoch_unix_ms"] = json!(8_640_000_000_000_000i64);
    let result = execute(
        "pliego.defer();setTimeout(()=>pliego.ready([isNaN(Date.now()),isNaN(+new Date())]),1)",
        &req,
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(result.readiness["payload"], json!([true, true]));
}
#[test]
fn load_event_and_font_barrier_precede_first_observation() {
    let mut order = Vec::new();
    let result = execute(
        r#"
        pliego.defer();
        const n=document.getElementById("marker");
        document.addEventListener("DOMContentLoaded",()=>{n.textContent="parsed"});
        document.fonts.ready.then(()=>{n.textContent += "-font"; pliego.ready(n.textContent);});
    "#,
        &policy(),
        |tree, _| {
            order.push(text(tree));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(order, vec!["parsed", "parsed-font"]);
    assert_eq!(result.readiness["payload"], "parsed-font");
    let failed = execute("pliego.ready({})", &policy(), |_, _| {
        Err("font missing".into())
    })
    .err()
    .unwrap();
    assert_eq!(failed.code, "RESOURCE_DENIED");
    let stale = execute("pliego.ready({})", &policy(), |tree, _| {
        tree.append_text(tree.document(), "changed");
        Ok(())
    })
    .err()
    .unwrap();
    assert!(stale.message.contains("StaleDocument"));
}
#[test]
fn external_classic_script_is_bound_to_the_declared_bytes() {
    use sha2::{Digest, Sha256};
    let mut blobs = BTreeMap::new();
    let js =
        b"document.documentElement.dataset.localLoaded='true'; pliego.ready({local_loaded:true});";
    let sha = Sha256::digest(js)
        .iter()
        .map(|v| format!("{v:02x}"))
        .collect::<String>();
    let manifest = json!({"url_root":"pliego-input:///","entries":[{"path":"local.js","bytes":js.len(),"media_type":"text/javascript;charset=utf-8","sha256":format!("sha256:{sha}")}]});
    let req = policy();
    let run = |src: &str, inputs: &BTreeMap<String, Vec<u8>>| {
        settle(
            parse_html(&format!("<script src='{src}'></script>")),
            &req,
            &manifest,
            inputs,
            |_, _| Ok(()),
        )
    };
    blobs.insert("local.js".to_owned(), js.to_vec());
    let doc = run("local.js", &blobs).unwrap();
    assert_eq!(doc.readiness["payload"], json!({"local_loaded":true}));
    assert!(
        doc.tree
            .query_selector("[data-local-loaded=true]")
            .unwrap()
            .is_some()
    );
    for src in [
        "file:///local.js",
        "https://example.invalid/local.js",
        "pliego-input://host/local.js",
        "local.js?x",
        "local.js#x",
        "missing.js",
    ] {
        assert_eq!(run(src, &blobs).err().unwrap().code, "RESOURCE_DENIED");
    }
    blobs.get_mut("local.js").unwrap()[0] = b'X';
    assert_eq!(
        run("local.js", &blobs).err().unwrap().code,
        "RESOURCE_DENIED"
    );
}
#[test]
fn finite_frames_and_timers_finish_even_after_ready() {
    let result = execute(
        r#"
        const n=document.getElementById("marker");
        let trace=[];
        const skip=setTimeout(()=>{ throw Error("cancel failed"); },0);
        clearTimeout(skip);
        window.pliego.ready({initial:true});
        setTimeout(()=>{trace.push("one");queueMicrotask(()=>trace.push("micro"));},5);
        setTimeout((arg)=>trace.push(arg),5,"two");
        requestAnimationFrame(ms=>{
            trace.push(ms);
            requestAnimationFrame(next=>{trace.push(next);n.textContent=trace.join(":");});
        });
    "#,
        &policy(),
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(text(&result.tree), "0:one:micro:two:20");
    assert_eq!(result.time_ms, 20);
    assert_eq!(result.counters.rendering_opportunities, 2);
    assert!(result.counters.microtasks >= 1);
}
#[test]
fn bounded_work_and_unhandled_rejections_fail_closed() {
    for (limit, js, reason) in [
        (
            "ordinary_tasks",
            "function loop(){setTimeout(loop,0)};loop()",
            "TaskLimit",
        ),
        (
            "microtasks",
            "function loop(){queueMicrotask(loop)};loop()",
            "MicrotaskLimit",
        ),
        (
            "microtasks",
            "async function loop(){while(true)await 1};loop()",
            "MicrotaskLimit",
        ),
        (
            "rendering_opportunities",
            "function loop(){requestAnimationFrame(loop)};loop()",
            "RenderingLimit",
        ),
        (
            "mutations",
            "for(let i=0;i<100;++i)document.body.textContent=i",
            "MutationLimit",
        ),
        (
            "virtual_span_ms",
            "pliego.defer();setTimeout(()=>pliego.ready(),50)",
            "VirtualSpanLimit",
        ),
    ] {
        let mut req = policy();
        req["settlement"]["limits"][limit] = json!(8);
        let f = rejected(js, &req);
        assert_eq!(f.code, "SETTLEMENT_FAILED", "{limit} {f:?}");
        assert!(f.message.contains(reason), "{limit} {f:?}");
    }
    for js in [
        "Promise.reject('no')",
        "throw Error('no')",
        "queueMicrotask(()=>{throw 1;})",
        "setTimeout(()=>{throw 1},5)",
    ] {
        assert_eq!(rejected(js, &policy()).code, "SCRIPT_FAILED");
    }
    let ok = execute(
        "Promise.reject(1).catch(()=>pliego.ready('caught'));",
        &policy(),
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(ok.readiness["payload"], "caught");
}
#[test]
fn stalled_synchronous_code_has_only_a_host_abort_fence() {
    let mut req = policy();
    req["settlement"]["limits"]["host_wall_ms"] = json!(100);
    let f = rejected("for(;;){}", &req);
    assert!(f.message.contains("HostWallLimit"), "{f:?}");
    let next = execute("pliego.ready(Date.now())", &policy(), |_, _| Ok(())).unwrap();
    assert_eq!(next.readiness["payload"], json!(946684800000i64));
}

#[test]
fn local_clock_pins_date_and_intl_even_for_an_implicit_now() {
    let mut req = policy();
    for (locale, zone, winter, summer) in
        [("es-MX", "America/Tijuana", 4, 5), ("en-US", "UTC", 12, 12)]
    {
        req["environment"] = json!({"locale":locale,"timezone":zone});
        let result=execute(r#"
            const jan=new Date(Date.UTC(2024,0,15,12));
            const jul=new Date(Date.UTC(2024,6,15,12));
            const dt=new Intl.DateTimeFormat(undefined,{dateStyle:"full",timeStyle:"long"});
            const got=dt.resolvedOptions();
            const parts=x=>JSON.stringify(dt.formatToParts(x));
            const ctor=Object.getPrototypeOf(dt).constructor;
            const fallback=new ctor();
            pliego.ready({
                hour:[jan.getHours(),jul.getHours()],
                defaultClock:dt.format()===dt.format(Date.now()) && parts()===parts(Date.now()),
                constructorClock:fallback.format()===fallback.format(Date.now()),
                language:navigator.language,locale:got.locale,zone:got.timeZone,
                fixedFormat:dt.format(jan)===jan.toLocaleString(undefined,{dateStyle:"full",timeStyle:"long"}),
                explicit:new Intl.DateTimeFormat("en-US",{timeZone:"UTC"}).resolvedOptions().timeZone
            });
        "#,&req,|_,_|Ok(())).unwrap();
        assert_eq!(
            result.readiness["payload"],
            json!({
                "hour":[winter,summer],"defaultClock":true,"constructorClock":true,
                "language":locale,"locale":locale,"zone":zone,"fixedFormat":true,"explicit":"UTC"
            })
        );
    }
}

#[test]
fn invalid_unbound_clock_and_ambiguous_local_dates_fail_closed() {
    let mut req = policy();
    req["environment"] = Value::Null;
    assert_eq!(
        rejected("pliego.ready(Date.now())", &req).code,
        "INVALID_REQUEST"
    );
    req["environment"] = json!({"locale":"es-MX","timezone":"America/Tijuana"});
    for expr in ["new Date(2024,2,10,2,30)", "new Date(2024,10,3,1,30)"] {
        assert_eq!(
            rejected(expr, &req).message,
            "capture preparation failed closed: [UnsupportedSource]"
        );
    }
    let local = execute(
        r#"
        const d=new Date(2024,0,15,4,30);
        const winter=[d.toISOString(),d.getTimezoneOffset(),d.getDay()];
        d.setMonth(6);
        const summer=[d.toISOString(),d.getTimezoneOffset(),d.getDay()];
        const numbers=new Intl.NumberFormat().resolvedOptions();
        const plain=new Intl.DateTimeFormat([]).resolvedOptions();
        pliego.ready([winter,summer,numbers.locale,plain.locale,plain.timeZone]);
    "#,
        &req,
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(
        local.readiness["payload"],
        json!([
            ["2024-01-15T12:30:00.000Z", 480, 1],
            ["2024-07-15T11:30:00.000Z", 420, 1],
            "es-MX",
            "es-MX",
            "America/Tijuana"
        ])
    );
}
#[test]
fn document_frames_group_callbacks_and_honor_timer_boundaries() {
    let mut req = policy();
    req["settlement"]["limits"]["rendering_opportunities"] = json!(3);
    let result = execute(
        r#"
        pliego.defer();
        const a=[];
        requestAnimationFrame(t=>{
            a.push("A:"+t);
            queueMicrotask(()=>a.push("micro"));
            requestAnimationFrame(s=>{a.push("next:"+s);requestAnimationFrame(q=>{
                a.push("third:"+q);
                pliego.ready(a);
            })});
        });
        requestAnimationFrame(t=>a.push("B:"+t));
        const id=requestAnimationFrame(()=>{throw new Error("uncancelled")});
        cancelAnimationFrame(id);
        setTimeout(()=>a.push("timer"),0);
    "#,
        &req,
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(
        result.readiness["payload"],
        json!(["timer", "A:0", "micro", "B:0", "next:20", "third:50"])
    );
    assert_eq!(result.counters.rendering_opportunities, 3);
    for (delay, due) in [(5, 20), (27, 50), (114, 114)] {
        let result=execute(&format!("pliego.defer();setTimeout(()=>requestAnimationFrame(t=>pliego.ready([t,Date.now()])),{delay})"),&req,|_,_|Ok(())).unwrap();
        assert_eq!(
            result.readiness["payload"],
            json!([due, 946684800000i64 + due])
        );
    }
}

#[test]
fn deeply_nested_timers_use_the_document_minimum_delay() {
    let result = execute(
        r#"
        pliego.defer();
        const a=[];
        setTimeout(function next(){
            a.push(performance.now());
            if (a.length<10) setTimeout(next,0); else pliego.ready(a);
        },0);
    "#,
        &policy(),
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(
        result.readiness["payload"],
        json!([0, 0, 0, 0, 0, 0, 4, 8, 12, 16])
    );
}
#[test]
fn canvas_readback_copies_underlying_pixels_and_clips_rectangles() {
    let html = r##"<body><canvas id="surface" width="4" height="2"></canvas><script>
        const c=document.getElementById("surface");
        const g=c.getContext("2d");
        g.fillStyle="#FF0033";
        g.fillRect(-2,0,5,2);
        const before=g.getImageData(2,0,3,1);
        g.fillStyle="rgb(10, 44, 238)";
        g.fillRect(3,2,-2,-1);
        const now=g.getImageData(0,1,4,1);
        document.body.style.background = "rgb(5, 6, 7)";
        pliego.ready([c.width,c.height,c.getContext("2d")===g,
          before.data instanceof Uint8ClampedArray, Array.from(before.data),Array.from(now.data)]);
        now.data.fill(128);
        </script>"##;
    let settled = settle(
        parse_html(html),
        &policy(),
        &json!({"url_root":"pliego-input:///","entries":[]}),
        &BTreeMap::new(),
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(
        settled.readiness["payload"],
        json!([
            4,
            2,
            true,
            true,
            [255, 0, 51, 255, 0, 0, 0, 0, 0, 0, 0, 0],
            [
                255, 0, 51, 255, 10, 44, 238, 255, 10, 44, 238, 255, 0, 0, 0, 0
            ]
        ])
    );
}
#[test]
fn style_mutation_cannot_introduce_a_resource() {
    assert_eq!(
        rejected(
            r#"document.body.style.background='url("missing.png")'"#,
            &policy()
        )
        .code,
        "RESOURCE_DENIED"
    );
}
#[test]
fn observer_depends_on_actual_renderer_evidence_and_fonts_depend_on_barrier() {
    let mut req = policy();
    req["legacy_wait_for_fonts"] = json!(true);
    for observed in [false, true] {
        let html = r#"<body><p>hello</p><script>
          pliego.defer();
          let log=[];
          const perf=new PerformanceObserver(list=>{
            const e=list.getEntries()[0];
            log.push(e.name,e.startTime,e.duration);
            perf.disconnect();
          });
          perf.observe({type:"paint"});
          requestAnimationFrame(t=>log.push(t));
          setTimeout(()=>pliego.ready(log),5);
        </script>"#;
        let mut calls = vec![];
        let result = pliego_runtime::settle_with_paint(
            parse_html(html),
            &req,
            &json!({"url_root":"pliego-input:///","entries":[]}),
            &BTreeMap::new(),
            |_, ms, canvas| {
                calls.push((ms, canvas.is_some()));
                Ok(observed && canvas.is_some())
            },
        )
        .unwrap();
        assert_eq!(
            result.readiness["payload"],
            if observed {
                json!([0, "first-contentful-paint", 20, 0])
            } else {
                json!([0])
            }
        );
        assert_eq!(result.readiness["font_status"], "loaded");
        assert_eq!(calls, [(0, false), (20, true), (20, false)]);
    }
}

#[test]
fn admitted_paint_is_after_readiness_and_can_recheck_new_pixels() {
    let mut req = policy();
    req["legacy_wait_for_fonts"] = json!(true);
    for (delay, paints, fcp) in [
        (0, vec![0], 0),
        (5, vec![20], 20),
        (20, vec![20], 20),
        (21, vec![21], 21),
        (27, vec![27], 27),
        (50, vec![50], 50),
        (51, vec![51], 51),
    ] {
        let html = format!(
            r#"<body><p id="marker">before</p><script>
        pliego.defer();
        const n=document.getElementById("marker");
        new PerformanceObserver(list=>{{
            const p=list.getEntries()[0];
            n.textContent="painted:"+p.startTime;
            console.info(p.name,p.startTime,performance.now());
        }}).observe({{type:"paint"}});
        requestAnimationFrame(t=>console.log("raf",t));
        setTimeout(()=>{{n.textContent="ready:"+performance.now();
            pliego.ready({{text:n.textContent}});}}, {delay});
        </script>"#
        );
        let mut observed = vec![];
        let result = pliego_runtime::settle_with_paint(
            parse_html(&html),
            &req,
            &json!({"url_root":"pliego-input:///","entries":[]}),
            &BTreeMap::new(),
            |tree, ms, canvas| {
                if canvas.is_some() {
                    assert_eq!(text(tree), format!("ready:{delay}"));
                    observed.push(ms);
                }
                Ok(canvas.is_some())
            },
        )
        .unwrap();
        assert_eq!(observed, paints);
        assert_eq!(
            result.readiness["payload"]["text"],
            format!("ready:{delay}")
        );
        assert_eq!(text(&result.tree), format!("painted:{fcp}"));
        assert_eq!(
            result.console,
            vec![
                json!({"level":"log","timestamp_ms":946684800000i64,"message":"raf 0"}),
                json!({"level":"info","timestamp_ms":946684800000i64 + fcp,
                  "message":format!("first-contentful-paint {fcp} {fcp}")})
            ]
        );
    }
    let html = r#"<script>
       new PerformanceObserver(l=>console.info(l.getEntries()[0].startTime)).observe({type:"paint"});
       setTimeout(()=>console.info("draw"),21);
       pliego.ready();
    </script>"#;
    let mut observed = vec![];
    let result = pliego_runtime::settle_with_paint(
        parse_html(html),
        &req,
        &json!({"url_root":"pliego-input:///","entries":[]}),
        &BTreeMap::new(),
        |_, ms, canvas| {
            if canvas.is_some() {
                observed.push(ms);
            }
            Ok(canvas.is_some() && ms == 21)
        },
    )
    .unwrap();
    assert_eq!(observed, vec![0, 21]);
    assert_eq!(result.console[0]["message"], "draw");
    assert_eq!(result.console[1]["message"], "21");
}
#[test]
fn legacy_diagnostics_keep_private_clock_timeout_and_explicit_failures() {
    let mut req = policy();
    req["environment"]["timezone"] = json!("PST8PDT");
    assert_eq!(rejected("new Date()", &req).code, "INVALID_REQUEST");
    req["legacy_wait_for_fonts"] = json!(true);
    let result = execute(
        "pliego.ready([new Date().getTimezoneOffset(),Intl.DateTimeFormat().resolvedOptions().timeZone]);",
        &req,
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(
        result.readiness["payload"],
        json!([480, "America/Los_Angeles"])
    );
    let f = rejected(
        r#"new PerformanceObserver(()=>pliego.ready()).observe({type:"paint"});pliego.defer()"#,
        &req,
    );
    assert_eq!(f.code, "READINESS_TIMEOUT");
    assert_eq!(f.message, "Document readiness timed out after 10000 ms");
    let f = rejected(
        "pliego.fail({code:'FIXTURE_READINESS_FAILED',message:'expected explicit failure'})",
        &req,
    );
    assert_eq!(f.code, "FIXTURE_READINESS_FAILED");
    assert_eq!(f.message, "expected explicit failure");
    let f = rejected("console.info('x'.repeat(8192))", &req);
    assert!(f.message.contains("ConsoleLimit"));
}

#[test]
fn geometry_binding_observes_tree_generation_and_document_clock() {
    let observed = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let called = observed.clone();
    let req = policy();
    let html = r#"<p id="marker">before</p><script>
       const n=document.getElementById('marker');
       pliego.defer();
       const initial=n.getBoundingClientRect().toJSON();
       setTimeout(()=>{n.textContent="after";
         const latest=n.getBoundingClientRect();
         pliego.ready([initial,latest.toJSON(),latest.bottom===latest.y+latest.height]);
       },5);
    </script>"#;
    let result = pliego_runtime::settle_with_bounds(
        parse_html(html),
        &req,
        &json!({"url_root":"pliego-input:///","entries":[]}),
        &BTreeMap::new(),
        |_, _, _| Ok(false),
        move |tree, owner, ms| {
            assert_eq!(Some(owner), tree.get_element_by_id("marker"));
            called.borrow_mut().push((ms, text(tree)));
            Ok(obscura_render::Rect {
                x: 4.,
                y: 8.,
                width: 10.,
                height: (ms + 10) as f32,
            })
        },
    )
    .unwrap();
    assert_eq!(
        *observed.borrow(),
        [(0, "before".into()), (5, "after".into())]
    );
    assert_eq!(
        result.readiness["payload"],
        json!([
            { "x":4, "y":8, "width":10,"height":10, "top":8, "right":14, "bottom":18, "left":4 },
            { "x":4, "y":8, "width":10,"height":15, "top":8, "right":14, "bottom":23, "left":4 },
            true
        ])
    );
    assert_eq!(
        rejected(
            "document.getElementById('marker').getBoundingClientRect()",
            &req
        )
        .message,
        "capture preparation failed closed: [UnsupportedSource]"
    );
}
