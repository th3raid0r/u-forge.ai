// Native counterpart of Rig's worker_bootstrap.js. The synchronous pipe
// rendezvous keeps even Promise.all at one outstanding host call. Tool
// replies are text, not implicitly parsed JSON. Authority stays in Rig.
(async (source, invoke, log, names, makeHelp, bindings, fitsSource) => {
    "use strict";
    const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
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
                const encoded = encode(args);
                const {result} = decode(invoke(name, encoded, ++id));
                if (result.status === "ok") return result.text;
                throw new Error(result.message);
            };
        }
    });
    // Keep the raw text interface for existing programs and search. Only
    // decode operations whose successful replies are always JSON.
    const structured = call => async args => decode(await call(args));
    const read = structured(tools.read);
    const identity = ref => {
        const id = typeof ref === "string" ? ref : ref?.id;
        if (!id) throw new Error("Expected a UUID, record, candidate or unique match");
        return id;
    };
    const node = ref => read({op: "node", id: identity(ref)});
    globalThis.graph = {
        read, node,
        viewpoint: structured(tools.viewpoint),
        upsert_node: structured(tools.upsert_node),
        upsert_edge: structured(tools.upsert_edge),
        edit: structured(tools.edit),
        async resolve(name, offset = 0) {
            const hit = await read({op: "exact", name, offset});
            if (hit.outcome === "unique" && hit.candidates.items.length) {
                hit.id = hit.candidates.items[0].id;
            }
            return hit;
        },
        async items(ref, collection) {
            const owner = ref?.properties ? ref : await node(ref);
            if (!owner) return null;
            const schema = await read({op: "object_schema", name: owner.object_type, schema: owner.schema_name});
            const key = schema?.anchors?.[collection]?.key;
            if (!key) throw new Error("Unknown keyed collection: " + collection);
            return (owner.properties[collection] ?? []).map(value => ({
                id: owner.id, anchor: {collection, key: value[key]}, value
            }));
        },
        async related(ref, offset = 0) {
            const id = identity(ref);
            const page = await read({op: "edges", id, offset});
            if (!page) return null;
            // The host accepts simple, hyphenated, braced and URN UUIDs,
            // but serializes endpoints as lowercase hyphenated UUIDs.
            const lower = id.toLowerCase();
            const uuid = lower.startsWith("urn:uuid:") ? lower.slice(9) : lower;
            const owner = uuid.replaceAll("{", "").replaceAll("}", "").replaceAll("-", "");
            for (const edge of page.items) {
                const outgoing = edge.from.replaceAll("-", "") === owner;
                edge.direction = edge.from === edge.to ? "self" : outgoing ? "out" : "in";
                edge.other = outgoing ? edge.to : edge.from;
            }
            return page;
        }
    };
    const {macros = [], params} = decode(bindings) ?? {};
    globalThis.help = makeHelp(tools, globalThis.graph, macros);
    const print = (...values) => log(values.map(text).join(" "));
    const console = Object.freeze({log: print, info: print, warn: print, error: print, debug: print});
    globalThis.console = console;
    const runMacro = (code, params) => {
        // Bind data outside the original function body. A saved script can
        // still declare its own local params, just as it did in the transcript.
        const bind = new Function("params", `return async function(tools, console) {\n${code}\n}`);
        return bind(params)(tools, console);
    };
    globalThis.macro = async (name, input = {}) => {
        const saved = macros.find(m => m.name === name);
        if (!saved) throw new Error("Unknown macro: " + name);
        // Nested bodies arrive as data, not as the checked exec source.
        if (!fitsSource(saved.code)) throw new Error("Macro exceeds 64 KiB of UTF-8 JavaScript");
        return runMacro(saved.code, {...decode(encode(saved.params)), ...input});
    };
    const value = params == null
        ? await new AsyncFunction("tools", "console", source)(tools, console)
        : await runMacro(source, params);
    return value === undefined ? "" : text(value);
})
