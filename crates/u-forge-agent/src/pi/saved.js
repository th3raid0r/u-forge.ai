// Keep the RC text contract for saved programs, not Pi's result envelope.
const text = async reply => (await reply).content[0].text;
const bindings = JSON.parse(await text(tools.saved_script({})));
const raw = {
    read: args => text(tools.read(args)),
    viewpoint: args => text(tools.viewpoint(args))
};
const fitsSource = code => unescape(encodeURIComponent(code)).length <= 65536;
const value = await run(bindings.code, raw, console, makeHelp, bindings, fitsSource);
return {value: typeof value === "string" ? value : JSON.stringify(value) ?? ""};
