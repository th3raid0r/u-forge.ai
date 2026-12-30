// Shared async graph environment for saved and provider-issued scripts.
(async (source, tools, console, makeHelp, bindings, fitsSource, trackGraph) => {
    "use strict";
    const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
    const encode = JSON.stringify;
    const decode = JSON.parse;
    // Keep the raw text interface for existing programs. Only
    // decode operations whose successful replies are always JSON.
    const structured = call => async args => decode(await call(args));
    const read = structured(tools.read);
    const identity = (ref, batch = false) => {
        const id = typeof ref === "string" ? ref : ref?.id;
        // Let the host report malformed strings per row, including "".
        if (!id && !(batch && id === "")) throw new Error(
            "Expected a UUID or ref with id. Await the lookup first; use a unique match, chosen candidate or search hit. After create pass receipt.node_id, not the receipt. See help('graph.resolve').");
        return id;
    };
    const node = ref => read({op: "node", id: identity(ref)});
    // Endpoints are canonical, but callers can also supply simple, braced
    // and urn:uuid: spellings. Filter after paging: even an empty filtered
    // page may have a continuation for this owner.
    const uuidKey = id => id.toLowerCase().replace("urn:uuid:", "").replace("{", "").replace("}", "").replaceAll("-", "");
    const relative = (id, page, {edge_type, direction} = {}) => {
        if (!page) return null;
        const owner = uuidKey(id);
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
    const nextOffset = (page, offset) => {
        if (!page) throw new Error("Missing relationship owner");
        const next = page.next_offset;
        if (next !== null && (!Number.isSafeInteger(next) || next <= offset)) {
            throw new Error("Invalid or repeated relationship offset");
        }
        return next;
    };
    globalThis.graph = {
        read, node,
        search: structured(tools.search),
        nodes: (refs, properties = []) => read({op: "nodes", ids: refs.map(ref => identity(ref, true)), properties}),
        inventory: cursor => read({op: "inventory", cursor}),
        async inventoryPages(visit) {
            const seen = new Set();
            let cursor, revision;
            do {
                const page = await graph.inventory(cursor);
                revision ??= page.revision;
                if (!revision || page.revision !== revision) throw new Error("Inventory changed");
                cursor = page.next_cursor;
                if (cursor !== null) {
                    if (typeof cursor !== "string" || !cursor || seen.has(cursor)) {
                        throw new Error("Invalid or repeated inventory cursor");
                    }
                    seen.add(cursor);
                }
                if (await visit(page) === false) return false;
            } while (cursor !== null);
            // The last visitor may itself have read or edited the world.
            if ((await graph.inventory()).revision !== revision) throw new Error("Inventory changed");
            return true;
        },
        viewpoint: structured(tools.viewpoint),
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
            try {
                return relative(id, await read({op: "edges", id, offset}));
            } catch (error) {
                // Pi validates the read schema before Forge can explain a label here.
                if (typeof offset === "string") throw new Error("graph.related(ref, offset) takes a numeric offset starting at 0, not a label. Filter page.items by edge_type and direction in JS.");
                throw error;
            }
        },
        async relatedPages(ref, visit) {
            const id = identity(ref);
            let offset = 0;
            do {
                const page = await graph.related(id, offset);
                offset = nextOffset(page, offset);
                if (await visit(page) === false) return false;
            } while (offset !== null);
            return true;
        },
        async relatedManyPages(refs, visit, {edge_type, direction} = {}) {
            // Keep input positions, not just IDs: duplicate owners are independent.
            let pending = refs.map((ref, index) => ({index, id: identity(ref, true), offset: 0}));
            const errors = [];
            while (pending.length) {
                let rows;
                try {
                    rows = await graph.relatedMany(pending, {edge_type, direction});
                } catch (error) {
                    for (const input of pending) errors.push({...input, error: String(error)});
                    break;
                }
                const next = [];
                for (const [i, input] of pending.entries()) {
                    const row = rows[i];
                    let offset;
                    try {
                        if (row?.error) throw new Error(row.error);
                        if (!row || uuidKey(row.id) !== uuidKey(input.id)) throw new Error("Unexpected relationship owner");
                        offset = nextOffset(row.value, input.offset);
                    } catch (error) {
                        errors.push({...input, error: error.message});
                        continue;
                    }
                    if (await visit(row.value, input.index, row.id) === false) {
                        return {complete: false, stopped: true, errors};
                    }
                    if (offset !== null) next.push({index: input.index, id: row.id, offset});
                }
                pending = next;
            }
            return {complete: !errors.length, stopped: false, errors};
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
    if (bindings?.documents) {
        const search = structured(tools.search_documents);
        globalThis.documents = {
            list: structured(tools.list_documents),
            fts: args => search({...args, mode:"fts"}),
            semantic: args => search({...args, mode:"semantic"}),
            hybrid: args => search({...args, mode:"hybrid"})
        };
    }
    if (trackGraph) {
        for (const surface of [graph, globalThis.documents ?? {}]) {
            for (const [name, call] of Object.entries(surface)) {
                surface[name] = (...args) => trackGraph(call(...args));
            }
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
