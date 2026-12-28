// Keep the RC text contract for saved programs, not Pi's result envelope.
const text = async reply => {
    const result = await reply;
    try {
        return result.content[0].text;
    } finally {
        // Large replies are lazy host references. Inline results release as a no-op.
        tools.release(result);
    }
};
const bindings = JSON.parse(await text(tools.saved_script({})));
// Keep sequential dispatch order, including Promise.all.
// A refused call must not prevent the next requested operation.
let pending = Promise.resolve();
const raw = Object.create(null);
const names = ["read", "viewpoint", "search", "search_fts", "search_hybrid", "search_semantic", "upsert_node", "upsert_edge", "edit"];
if (bindings.documents) names.push("list_documents", "search_documents");
for (const name of names) {
    raw[name] = (args = {}) => {
        // Native Pi rejects non-objects before the Forge child can give guidance.
        if (name === "viewpoint" && typeof args === "string") {
            return Promise.reject(new Error("Use one object: await graph.viewpoint({viewpoint_id:viewer.id,subject_id:subject.id}), not positional UUIDs."));
        }
        // Return the queued promise itself, but keep capture errors asynchronous.
        let input;
        try {
            input = JSON.parse(JSON.stringify(args));
        } catch (error) {
            return Promise.reject(error);
        }
        // Pi requires an object. Let Forge see and account for every write
        // argument, including null and arrays, before deciding validity.
        const request = ["upsert_node", "upsert_edge", "edit"].includes(name) ? {input} : input;
        const next = pending.then(() => text(tools[name](request)));
        pending = next.catch(() => {});
        return next;
    };
}
// Public helpers can span multiple raw calls. Observe their actual settlement
// without retaining results or changing the promise returned to the caller.
const helpers = new Set();
const trackGraph = result => {
    const done = () => helpers.delete(completion);
    const completion = result.then(done, done);
    helpers.add(completion);
    return result;
};
const fitsSource = code => unescape(encodeURIComponent(code)).length <= 65536;
const savedConsole = Object.freeze({...console, debug: console.log});
try {
    // Keep discovery private to the real helper and this wrapper. Guest
    // return values, even objects shaped like our envelope, are text only.
    const result = {__proto__: null, value: ""};
    const discover = key => { (result.discovery ??= {__proto__: null})[key] = true; };
    const value = await run(bindings.code, raw, savedConsole, makeHelp(discover), bindings, fitsSource, trackGraph);
    if (value !== undefined) result.value = typeof value === "string" ? value : JSON.stringify(value) ?? String(value);
    return result;
} finally {
    // A sibling of a rejected Promise.all can enqueue more work as it settles.
    // Wait for both the raw queue and public helpers, then drain any new calls.
    let tail;
    do {
        tail = pending;
        await Promise.all([tail, ...helpers]);
    } while (tail !== pending || helpers.size);
}
