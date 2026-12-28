// Native counterpart of Rig's worker_bootstrap.js. The synchronous pipe
// rendezvous keeps even Promise.all at one outstanding host call. Tool
// replies are text, not implicitly parsed JSON. Authority stays in Rig.
(async (source, invoke, log, names, assets, bindings, fitsSource) => {
    "use strict";
    const [makeHelp, run] = assets;
    const encode = JSON.stringify;
    const decode = JSON.parse;
    const text = value => typeof value === "string" ? value : encode(value) ?? String(value);
    let id = 0;
    // Enumerate the host declarations, but still forward undeclared calls.
    const declared = Object.create(null);
    for (const name of names) declared[name] = true;
    const tools = new Proxy(declared, {
        get(_, name) {
            if (typeof name !== "string") return undefined;
            return async (args = {}) => {
                // The pipe requires an object. A positional UUID supplies no
                // named fields; let Forge issue the numbered refusal.
                if (name === "viewpoint" && typeof args === "string") args = {};
                const encoded = encode(args);
                const {result} = decode(invoke(name, encoded, ++id));
                if (result.status === "ok") return result.text;
                throw new Error(result.message);
            };
        }
    });
    const print = (...values) => log(values.map(text).join(" "));
    const console = Object.freeze({log: print, info: print, warn: print, error: print, debug: print});
    globalThis.console = console;
    const value = await run(source, tools, console, makeHelp, decode(bindings), fitsSource);
    return value === undefined ? "" : text(value);
})
