/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// The returned function is retained by the host only. No event loop,
// credentials, filesystem loader or native bridge is installed on window.
((op, raw) => {
    "use strict";
    const config = JSON.parse(raw);
    const encode = JSON.stringify, decode = JSON.parse;
    const expose = (name, value) => Object.defineProperty(globalThis, name, {
        configurable: false, writable: false, value
    });
    const unsupported = function () { op("unsupported"); };
    const denied = function () { op("denied"); };
    const robust = target => new Proxy(target, {
        set(obj, key, value) {
            if (!Object.hasOwn(obj, key)) return unsupported();
            return Reflect.set(obj, key, value);
        }
    });
    let now = 0;
    expose("window", globalThis);
    expose("self", globalThis);
    expose("navigator", Object.freeze({ language: config.locale }));
    expose("performance", Object.freeze({ now: () => now, timeOrigin: config.epoch }));
    const RealDate = Date, proto = RealDate.prototype;
    const wall = () => {
        const epoch = config.epoch + now;
        return Math.abs(epoch) > 8640000000000000 ? NaN : epoch;
    };
    // Keep ICU document-local. Neither the process timezone nor the system
    // locale is mutated. Raw DateTimeFormat.format() and formatToParts()
    // otherwise consult V8's wall clock when the argument is omitted.
    const RawDTF = Intl.DateTimeFormat;
    const formats = RawDTF.prototype;
    const rawParts = formats.formatToParts;
    const rawFormat = Object.getOwnPropertyDescriptor(formats, "format").get;
    const formatterCache = new WeakMap();
    Object.defineProperty(formats, "format", {get() {
        if (!formatterCache.has(this)) {
            const fn = rawFormat.call(this);
            formatterCache.set(this, (date=wall()) => fn(date));
        }
        return formatterCache.get(this);
    }});
    formats.formatToParts = function (date=wall()) { return rawParts.call(this,date); };
    function locale(locales) {
        if (locales === undefined) return config.locale;
        // The last choice prevents ICU from falling back to the process locale.
        return [...Intl.getCanonicalLocales(locales),config.locale];
    }
    for (const key of ["DateTimeFormat","NumberFormat","Collator","PluralRules","RelativeTimeFormat",
            "DurationFormat","ListFormat","Segmenter","DisplayNames"]) {
        const Native = Intl[key];
        if (!Native) continue;
        function Localized(locales, options) {
            if (key === "DateTimeFormat") {
                options = {...options};
                if (options.timeZone === undefined) options.timeZone = config.timezone;
            }
            return new Native(locale(locales), options);
        }
        Localized.prototype = Native.prototype;
        Object.defineProperty(Native.prototype, "constructor", {value:Localized});
        Object.defineProperty(Localized, "supportedLocalesOf", {value: Native.supportedLocalesOf.bind(Native)});
        Intl[key] = Localized;
    }
    for (const [target,name] of [
        [Number.prototype,"toLocaleString"],[BigInt.prototype,"toLocaleString"],
        [String.prototype,"toLocaleLowerCase"],[String.prototype,"toLocaleUpperCase"]
    ]) {
        const fn = target[name];
        target[name] = function (locales, ...rest) { return fn.call(this,locale(locales),...rest); };
    }
    const compare = String.prototype.localeCompare;
    String.prototype.localeCompare = function (other,locales,options) {
        return compare.call(this,other,locale(locales),options);
    };
    const zoneFormatter = new RawDTF("en-US", {timeZone:config.timezone, timeZoneName:"longOffset"});
    function offset(ms) {
        if (!Number.isFinite(ms)) return NaN;
        if (config.timezone === "UTC") return 0;
        const name = rawParts.call(zoneFormatter, ms).find(p=>p.type==="timeZoneName")?.value;
        if (name === "GMT") return 0;
        const match = /^GMT([+-])(\d\d):(\d\d)$/.exec(name);
        if (!match) return unsupported();
        return (match[1]==="+"?-1:1)*(Number(match[2])*60+Number(match[3]));
    }
    function shifted(d) {
        const ms=d.getTime();
        return new RealDate(ms-offset(ms)*60000);
    }
    function dateFromLocal(ms) {
        if (config.timezone==="UTC" || !Number.isFinite(ms)) return new RealDate(ms);
        // Refuse a skipped or repeated hour rather than resolve it from the host.
        const choices = new Set([offset(ms-86400000),offset(ms+86400000)]);
        const matches = [...choices].filter(o=>offset(ms+o*60000)===o);
        if (matches.length!==1) return unsupported();
        return new RealDate(ms+matches[0]*60000);
    }
    function parse(value) {
        const str = String(value);
        if (!/^\d{4}-\d\d-\d\d(?:T\d\d:\d\d(?::\d\d(?:\.\d{1,3})?)?(?:Z|[+-]\d\d:\d\d))?$/.test(str)) {
            return unsupported();
        }
        return RealDate.parse(str);
    }
    function DocumentDate(...args) {
        if (!new.target) return new RealDate(wall()).toString();
        if (!args.length) return new RealDate(wall());
        if (args.length > 1) { return dateFromLocal(RealDate.UTC(...args)); }
        const a = args[0];
        if (a instanceof RealDate) return new RealDate(a.getTime());
        if (typeof a === "object" && a !== null) return unsupported();
        return new RealDate(typeof a === "string" ? parse(a) : Number(a));
    }
    DocumentDate.prototype = proto;
    Object.defineProperty(proto, "constructor", {value: DocumentDate});
    Object.assign(DocumentDate, { now: wall, UTC: RealDate.UTC, parse });
    for (const field of ["FullYear", "Month", "Date", "Day", "Hours", "Minutes", "Seconds", "Milliseconds"]) {
        const get = proto["getUTC"+field], set = proto["setUTC"+field];
        proto["get"+field] = function () { return get.call(shifted(this)); };
        if (set) proto["set"+field] = function (...args) {
            return this.setTime(dateFromLocal(set.apply(shifted(this),args)).getTime());
        };
    }
    proto.getTimezoneOffset = function () { return offset(this.getTime()); };
    proto.toDateString = function () {
        if (Number.isNaN(this.getTime())) return "Invalid Date";
        const [day,num,month,year] = shifted(this).toUTCString().split(" ");
        return [day.slice(0,3),month,num,year].join(" ");
    };
    const zoneName = new RawDTF("en-US",{timeZone:config.timezone,timeZoneName:"long"});
    proto.toTimeString = function () {
        if (Number.isNaN(this.getTime())) return "Invalid Date";
        const d=this.getTimezoneOffset(), n=Math.abs(d);
        const name=rawParts.call(zoneName,this).find(p=>p.type==="timeZoneName").value;
        const pad=x=>String(x).padStart(2,"0");
        return shifted(this).toUTCString().split(" ")[4]+" GMT"+(d<=0?"+":"-")+pad(Math.floor(n/60))+pad(n%60)+" ("+name+")";
    };
    proto.toString = function () {
        return Number.isNaN(this.getTime()) ? "Invalid Date" : this.toDateString() + " " + this.toTimeString();
    };
    for (const name of ["toLocaleDateString", "toLocaleString", "toLocaleTimeString"]) {
        const method=proto[name];
        proto[name] = function (locales,options) {
            options={...options};
            if (options.timeZone===undefined) options.timeZone=config.timezone;
            return method.call(this,locale(locales),options);
        };
    }
    proto.getYear = function () { return this.getFullYear()-1900; };
    proto.setYear = unsupported;
    expose("Date", DocumentDate);
    // Only bounded authored console calls. No shell console or host timestamps.
    const consoleMessage = level => (...args) => {
        if (args.length > 32 || args.some(v => v != null && (typeof v === "object" || typeof v === "function"))) {
            return unsupported();
        }
        op("console",0,args.map(String).join(" "),level+":"+(config.epoch+now));
    };
    expose("console",Object.freeze(Object.fromEntries(
        ["log","info","warn","error","debug"].map(level=>[level,consoleMessage(level)])
    )));
    expose("Temporal", new Proxy({}, {get:unsupported}));
    for (const name of ["Worker","SharedWorker","WebAssembly","SharedArrayBuffer","Atomics","WeakRef","FinalizationRegistry","Audio","MutationObserver","FontFace","MessageChannel"]) {
        expose(name, unsupported);
    }
    for (const name of ["fetch", "XMLHttpRequest", "WebSocket", "EventSource", "Image", "importScripts"]) expose(name, denied);
    Math.random = unsupported;
    const listeners = new Map([["DOMContentLoaded",new Set()],["load",new Set()]]);
    function listen(name, callback) {
        if (!listeners.has(name) || typeof callback !== "function") return unsupported();
        listeners.get(name).add(callback);
    }
    function unlisten(name, callback) { listeners.get(name)?.delete(callback); }
    function dispatch(type) {
        for (const callback of [...listeners.get(type)]) {
            op("task");
            callback.call(globalThis, Object.freeze({type}));
        }
        listeners.get(type).clear();
    }
    expose("addEventListener", listen);
    expose("removeEventListener", unlisten);
    // Use the renderer's real declaration/condition probes. Unknown properties
    // have no computed value. Known properties need an actual CSSOM flush,
    // which this restricted profile does not perform during script execution.
    const supports = (name, value) => op("supports",0,String(name),String(value));
    expose("CSS",Object.freeze({
        supports(...args) {
            if (!args.length) throw new TypeError("missing CSS condition");
            return args.length === 1 ? op("condition",0,String(args[0])) : supports(...args);
        }
    }));
    const elements = new WeakSet();
    expose("getComputedStyle", (element,pseudo) => {
        if (!elements.has(element)) throw new TypeError("expected a document element");
        if (pseudo != null && pseudo !== "") return unsupported();
        const known = name => name.startsWith("--") || supports(name,"initial");
        return new Proxy(Object.freeze({
            getPropertyValue(name) { return known(String(name)) ? unsupported() : ""; }
        }), {
            get(obj,name) {
                if (typeof name !== "string" || Reflect.has(obj,name)) return Reflect.get(obj,name);
                const property = name.replace(/[A-Z]/g,c=>"-"+c.toLowerCase());
                if (known(property) || ["length","item","parentRule","cssText","getPropertyPriority"].includes(name)) {
                    return unsupported();
                }
                return undefined;
            }
        });
    });
    // Only an actual contentful paint observed by the host can dispatch
    // this entry. No timer or document.readyState fabricates one.
    const paintObservers = new Map();
    let painted = false, paintAt = null, probed = false;
    class PaintObserver {
        constructor(callback) {
            if (typeof callback !== "function") return unsupported();
            this.callback = callback;
        }
        observe(options) {
            if (options.type !== "paint" || options.buffered) return unsupported();
            paintObservers.set(this,this.callback);
        }
        disconnect() { paintObservers.delete(this); }
    }
    expose("PerformanceObserver",PaintObserver);
    function firstContentfulPaint() {
        const entry = Object.freeze({name:"first-contentful-paint",entryType:"paint",startTime:now,duration:0});
        const list = Object.freeze({getEntries:()=>[entry]});
        for (const [observer,callback] of [...paintObservers]) {
            if (!paintObservers.has(observer)) continue;
            op("task");
            callback.call(observer,list,observer);
        }
    }
    function context2d(id) {
        let fill = "#000000";
        function rect(x,y,w,h) {
            const args=[x,y,w,h].map(Number);
            if (!args.every(v=>Number.isInteger(v) && v>=-2147483648 && v<=2147483647)) return unsupported();
            return args.join(",");
        }
        return robust({
            // Transform/clip state is outside this retained-surface profile.
            save:unsupported, restore:unsupported, beginPath:unsupported,
            rect:unsupported, clip:unsupported,
            get fillStyle() {return fill;},
            set fillStyle(value) { fill=String(value); },
            fillRect(x,y,w,h) { op("fill",id,rect(x,y,w,h),fill); },
            getImageData(x,y,w,h) {
                const data=op("read",id,rect(x,y,w,h));
                return Object.freeze({width:Math.abs(w),height:Math.abs(h),data,colorSpace:"srgb"});
            }
        });
    }
    function inlineStyle(id) {
        const write=(name,v)=>op("style",id,name,String(v));
        return robust({
            get background() {return unsupported();},
            set background(v) {write("background",v);},
            get backgroundColor() {return unsupported();},
            set backgroundColor(v) {write("background-color",v);},
            get color() {return unsupported();},
            set color(v) {write("color",v);}
        });
    }
    const objects = new Map();
    function wrap(id) {
        if (id === null) return null;
        if (objects.has(id)) return objects.get(id);
        const get = name => op("attr",id,String(name).toLowerCase());
        const set = (name, value) => op("set",id,String(name).toLowerCase(),String(value));
        const classes = () => new Set((get("class") || "").split(/\s+/).filter(Boolean));
        const datasetKey = key => "data-" + String(key).replace(/[A-Z]/g,c=>"-"+c.toLowerCase());
        let dimensions,context,style;
        const size=()=>dimensions??=op("surface",id).split(",").map(Number);
        const element = robust({
            get textContent() { return op("get",id); },
            set textContent(v) { op("text",id,v==null ? "" : String(v)); },
            get className() { return get("class") || ""; },
            set className(v) { set("class",v); },
            getAttribute: get,
            setAttribute: set,
            removeAttribute: name => op("unset",id,String(name).toLowerCase()),
            classList: Object.freeze({
                add(...names) { const s=classes(); for(const n of names) s.add(String(n)); set("class",[...s].join(" ")); },
                remove(...names) { const s=classes(); for(const n of names) s.delete(String(n)); set("class",[...s].join(" ")); },
                contains(name){ return classes().has(String(name)); }
            }),
            dataset: new Proxy({},{
                get: (_,name)=>get(datasetKey(name)) ?? undefined,
                set: (_,name,v)=>{set(datasetKey(name),v);return true;}
            }),
            get width(){return size()[0];},
            get height(){return size()[1];},
            getContext(kind) {
                if(kind !== "2d")return unsupported();
                size();
                return context??=context2d(id);
            },
            get style(){ return style??=inlineStyle(id); },
            getBoundingClientRect() {
                const [x,y,width,height] = decode(op("bounds",id,String(now)));
                const values={x,y,width,height,top:y,right:x+width,bottom:y+height,left:x};
                return Object.freeze({...values,toJSON:()=>({...values})});
            },
            get innerHTML(){ return unsupported(); },
            set innerHTML(_){ unsupported(); }
        });
        elements.add(element);
        objects.set(id,element);
        return element;
    }
    let readyState = "loading", fontsReady;
    const ready = new Promise(resolve => { fontsReady = resolve; });
    const querySelector = selector => wrap(op("query",0,String(selector)));
    expose("document", robust({
        querySelector,
        getElementById: value => wrap(op("id",0,String(value))),
        get documentElement() { return querySelector("html"); },
        get body() { return querySelector("body"); },
        get readyState() { return readyState; },
        fonts: Object.freeze({ ready }),
        addEventListener:listen, removeEventListener:unlisten,
        createElement:unsupported, write:unsupported
    }));
    let serial = 0, nesting = 0, lastFrame = null;
    // Controlled rendering, not a host-vsync approximation. Startup has a
    // t=0 opportunity followed by the initial 20 ms render; an idle animation
    // tick targets 30 ms after the last opportunity, never before 'now'.
    function renderingDeadline() {
        const initial = 20, idle = 30;
        if (lastFrame === null && now === 0) return 0;
        if (lastFrame === null && now <= initial) return initial;
        if (lastFrame === 0 && now < initial) return initial;
        const due = (lastFrame || initial) + idle;
        // A timer can run at an already admitted opportunity's deadline;
        // it cannot join the batch whose callback list was just sealed.
        if (now === due) for (const job of queue.values()) {
            if (job.frame && job.when === now) return now + idle;
        }
        return Math.max(now, due);
    }
    const queue = new Map();
    function schedule(frame,callback,delay,args) {
        if (typeof callback !== "function") return unsupported();
        if (queue.size >= 65536) return op("persistent");
        const ms = Number(delay);
        if (!Number.isFinite(ms)) return unsupported();
        const depth = frame ? 0 : nesting + 1;
        const minimum = nesting > 5 ? 4 : 0;
        const when = frame ? renderingDeadline() : now + Math.max(minimum, Math.trunc(ms));
        const id = ++serial;
        queue.set(id,{frame,when,id,callback,args,depth});
        return id;
    }
    expose("setTimeout",(fn,delay=0,...args)=>schedule(false,fn,delay,args));
    expose("clearTimeout",id=>{if(!queue.get(id)?.frame) queue.delete(id);});
    expose("setInterval",()=>op("persistent"));
    expose("clearInterval",clearTimeout);
    expose("requestAnimationFrame",fn=>schedule(true,fn,0,[]));
    expose("cancelAnimationFrame",id=>{if(queue.get(id)?.frame) queue.delete(id);});
    expose("queueMicrotask",fn=>{
        if (typeof fn !== "function") return unsupported();
        Promise.resolve().then(()=>{fn();});
    });
    return command => {
        if (command === "parsed") { readyState = "interactive"; dispatch("DOMContentLoaded"); return ""; }
        if (command === "painted") { painted = true; firstContentfulPaint(); return ""; }
        if (command === "loaded") { readyState = "complete"; fontsReady(); dispatch("load"); return ""; }
        if (command === "readiness") return encode(window.__pliegoReadiness);
        if (command !== "step") return unsupported();
        // The readiness bootstrap hides the document with test-wait until
        // the font barrier and author signal complete. The first eligible
        // present can be at startup, the initial 20 ms update, or immediately
        // after a later mutation. This clock never supplies the ink verdict.
        if (painted || !paintObservers.size || window.__pliegoReadiness.status !== "ready") paintAt = null;
        else if (paintAt === null && !probed) paintAt = now > 0 && now < 20 ? 20 : now;
        let first;
        for (const job of queue.values()) {
            if (!first || job.when < first.when) first=job;
            if (job.when !== first.when || job.frame === first.frame) continue;
            // Initial due timers run before rendering. Once an opportunity
            // starts, its remaining callbacks form one batch.
            const timer = job.frame ? first : job;
            const frame = job.frame ? job : first;
            if ((job.when === 0 && lastFrame === null && timer.depth === 1)
                || (job.when > 20 && job.when !== lastFrame && timer.id < frame.id)) first=timer;
            else first=frame;
        }
        // Keep author rAF callbacks in the already-admitted frame before
        // layout and paint. The private candidate is not an author timer.
        if (paintAt !== null &&
            (!first || first.when > paintAt || (first.when === paintAt && !first.frame && paintAt > 0))) {
            if (paintAt > config.span) return op("span");
            now = paintAt;
            if (lastFrame !== now) op("frame");
            lastFrame = now;
            paintAt = null;
            probed = true;
            return "paint:"+now;
        }
        if (!first) return "idle";
        probed = false;
        if (!Number.isSafeInteger(first.when) || first.when > config.span) return op("span");
        if (first.frame) {
            if (lastFrame !== first.when) op("frame");
            lastFrame = first.when;
        } else op("task");
        now=first.when;
        queue.delete(first.id);
        nesting = first.depth;
        try { first.callback.apply(globalThis,first.frame?[now]:first.args); }
        finally { nesting = 0; }
        return String(now);
    };
})

