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
// Keep the worker's sequential dispatch order, including Promise.all.
// A refused call must not prevent the next requested operation.
let pending = Promise.resolve();
const raw = Object.create(null);
for (const name of ["read", "viewpoint", "upsert_node", "upsert_edge", "edit"]) {
    raw[name] = (args = {}) => {
        // Return the queued promise itself, but keep capture errors asynchronous.
        let input;
        try {
            input = JSON.parse(JSON.stringify(args));
        } catch (error) {
            return Promise.reject(error);
        }
        // Pi requires an object. Let Forge see and account for every write
        // argument, including null and arrays, before deciding validity.
        const request = name === "read" || name === "viewpoint" ? input : {input};
        const next = pending.then(() => text(tools[name](request)));
        pending = next.catch(() => {});
        return next;
    };
}
const fitsSource = code => unescape(encodeURIComponent(code)).length <= 65536;
const savedConsole = Object.freeze({...console, debug: console.log});
try {
    const value = await run(bindings.code, raw, savedConsole, makeHelp, bindings, fitsSource);
    if (value === undefined) return {value: ""};
    return {value: typeof value === "string" ? value : JSON.stringify(value) ?? String(value)};
} finally {
    // A sibling of a rejected Promise.all can enqueue more work as it settles.
    // Drain each new tail without replacing the script's original outcome.
    let tail;
    do {
        tail = pending;
        await tail;
        // program.js decodes raw text in an async graph helper. Let its
        // caller receive that result before testing whether the tail changed.
        await Promise.resolve();
    } while (tail !== pending);
}
