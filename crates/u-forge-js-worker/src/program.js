// Native counterpart of Rig's worker_bootstrap.js. The synchronous pipe
// rendezvous keeps even Promise.all at one outstanding host call. Tool
// replies are text, not implicitly parsed JSON. Authority stays in Rig.
(async (source, invoke, log) => {
    "use strict";
    const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
    const encode = JSON.stringify;
    const decode = JSON.parse;
    const text = value => typeof value === "string" ? value : encode(value) ?? String(value);
    let id = 0;
    const tools = new Proxy(Object.create(null), {
        get(_, name) {
            if (typeof name !== "string") return undefined;
            return async (args = {}) => {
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
    const value = await new AsyncFunction("tools", "console", source)(tools, console);
    return value === undefined ? "" : text(value);
})
