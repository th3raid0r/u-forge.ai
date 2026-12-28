// Shared async script environment. Both hosts supply text-returning tools.
(async (source, tools, console, makeHelp, bindings, fitsSource, trackGraph) => {
    "use strict";
    const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
    const encode = JSON.stringify;
    const decode = JSON.parse;
    // Keep the raw text interface for existing programs and search. Only
    // decode operations whose successful replies are always JSON.
    const structured = call => async args => decode(await call(args));
    const read = structured(tools.read);
    const viewpoint = structured(tools.viewpoint);
    const identity = (ref, batch = false) => {
        const id = typeof ref === "string" ? ref : ref?.id;
        // Let the host report malformed strings per row, including "".
        if (!id && !(batch && id === "")) throw new Error("Expected a UUID, record, candidate or unique match");
        return id;
    };
    const node = ref => read({op: "node", id: identity(ref)});
    // Endpoints are canonical, but callers can also supply simple, braced
    // and urn:uuid: spellings. Filter after paging: even an empty filtered
    // page may have a continuation for this owner.
    const relative = (id, page, {edge_type, direction} = {}) => {
        if (!page) return null;
        const owner = id.toLowerCase().replace("urn:uuid:", "").replace("{", "").replace("}", "").replaceAll("-", "");
        for (const edge of page.items) {
            const outgoing = edge.from.replaceAll("-", "") === owner;
            edge.direction = edge.from === edge.to ? "self" : outgoing ? "out" : "in";
            edge.other = outgoing ? edge.to : edge.from;
        }
        if (edge_type !== undefined || direction !== undefined) {
            page.items = page.items.filter(edge =>
                (edge_type === undefined || edge.edge_type === edge_type) &&
                (direction === undefined || edge.direction === direction));
        }
        return page;
    };
    globalThis.graph = {
        read, node,
        nodes: (refs, properties = []) => read({op: "nodes", ids: refs.map(ref => identity(ref, true)), properties}),
        inventory: cursor => read({op: "inventory", cursor}),
        async viewpoint(args) {
            if (typeof args === "string") {
                throw new Error("Use one object: await graph.viewpoint({viewpoint_id:viewer.id,subject_id:subject.id}), not positional UUIDs.");
            }
            return viewpoint(args);
        },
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
            if (!key) throw new Error("Unknown keyed collection: " + collection +
                ". graph.items reads a declared node array. For relationships use await graph.related(ref, 0), filter page.items by edge_type and direction, and follow next_offset.");
            return (owner.properties[collection] ?? []).map(value => ({
                id: owner.id, anchor: {collection, key: value[key]}, value
            }));
        },
        async related(ref, offset = 0) {
            const id = identity(ref);
            return relative(id, await read({op: "edges", id, offset}));
        },
        async relatedMany(refs, filters) {
            const inputs = refs.map(ref => ({id: identity(ref, true), offset: ref.offset ?? 0}));
            const rows = await read({op: "edges_many", inputs});
            for (const row of rows) {
                if (row.value) relative(row.id, row.value, filters);
            }
            return rows;
        }
    };
    for (const key of ["upsert_node", "upsert_edge", "edit"]) {
        if (tools[key]) graph[key] = structured(tools[key]);
    }
    if (trackGraph) {
        for (const [name, call] of Object.entries(graph)) {
            graph[name] = (...args) => trackGraph(call(...args));
        }
    }
    const {macros = [], params} = bindings ?? {};
    globalThis.help = makeHelp(tools, globalThis.graph, macros);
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
    return params == null
        ? new AsyncFunction("tools", "console", source)(tools, console)
        : runMacro(source, params);
})
