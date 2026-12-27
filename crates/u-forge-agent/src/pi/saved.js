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
const raw = {
    read: args => text(tools.read(args)),
    viewpoint: args => text(tools.viewpoint(args))
};
const fitsSource = code => unescape(encodeURIComponent(code)).length <= 65536;
const savedConsole = Object.freeze({...console, debug: console.log});
const value = await run(bindings.code, raw, savedConsole, makeHelp, bindings, fitsSource);
if (value === undefined) return {value: ""};
return {value: typeof value === "string" ? value : JSON.stringify(value) ?? String(value)};
