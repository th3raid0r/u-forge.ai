// Optional SDK smoke, not part of Cargo tests. See docs/scratch-authoring.md.
import assert from 'node:assert/strict'
import { execFileSync, spawn } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { pathToFileURL } from 'node:url'

// This function's source runs INSIDE Pi codemode. No access to the host SDK.
async function village() {
  await api('village')
  async function call(name, args = {}, expectedError) {
    const result = await tools['mcp__village__' + name](args)
    const value = result.structuredContent
    if (!value || value.error?.code !== expectedError || !!result.isError !== !!expectedError)
      throw Error(name + ': ' + JSON.stringify(result.content))
    return value
  }
  const base = await call('status')
  const expected_revision = base.revision
  await call('types')
  await call('describe', {object_type: 'npc'})
  const location = {expected_revision, object_type: 'location', name: 'Ford', properties: {}}
  const npc = {expected_revision, object_type: 'npc', name: 'Iva', properties: {}}
  const {committed: to} = await call('insert', location)
  const {committed: from} = await call('insert', npc)
  await call('connect', {expected_revision, from, to, edge_type: 'lives_in'})
  const intent = {...npc, name: 'Ash', properties: {on_duty: true}}
  const rejected = await call('insert', intent, 'invalid_node')
  if (rejected.error.fields[0].key !== 'on_duty' || rejected.error.fields[0].code !== 'unknown_property')
    throw Error('Unexpected rejection')
  let {draft} = await call('start_draft', {expected_revision, version: 2})
  // The watch starts today: nobody from the old roster is on duty yet.
  for (const change of [
    {kind: 'property', object: 'npc', field: 'on_duty', declaration: {type: 'boolean', required: true}},
    {kind: 'rules', rules: [{operation: 'default_if_absent', object: 'npc', field: 'on_duty', value: false}]},
    {kind: 'icon', object: 'npc', key: 'watch', points: [[0,0], [128,255], [255,0]]},
  ]) draft = (await call('edit_draft', {draft, change})).draft
  const diff = await call('inspect_draft', {draft})
  const {target} = await call('validate_draft', {draft})
  const {preview, report} = await call('preview_draft', {draft})
  const [step] = report.steps
  if (!diff.current || report.installed.sha256 !== base.package.sha256 || report.target.sha256 !== target.sha256 ||
      step.conflicts.length || step.nodes.length !== 1 || step.nodes[0].id !== from || step.nodes[0].after.on_duty !== false)
    throw Error('Declined: unexpected preview')
  await call('apply_draft', {draft, preview})
  const active = await call('status')
  if (active.package.sha256 !== target.sha256) throw Error('Unexpected activation')
  const rules = await call('describe', {object_type: 'npc'})
  const original = await call('node', {id: from})
  const edges = await call('edges', {id: from})
  if (rules.icon !== 'watch' || !rules.required_in_properties.includes('on_duty') || original.properties.on_duty !== false ||
      !edges.items.some(e => e.from === from && e.to === to && e.edge_type === 'lives_in')) throw Error('Lost facts or rules')
  const stale = await call('insert', intent, 'stale_revision')
  const current = {expected_revision: active.revision}
  const missing = await call('insert', {...npc, ...current}, 'invalid_node')
  const bad = await call('insert', {...intent, ...current, properties: {on_duty: 'true'}}, 'invalid_node')
  if (missing.error.fields[0].code !== 'missing_required' || bad.error.fields[0].code !== 'type_mismatch')
    throw Error('Unexpected v2 diagnostics')
  const added = await call('insert', {...intent, ...current})
  const {exported} = await call('export_release', current)
  return {to, from, rejected: rejected.error.fields, repair: step.nodes[0], icon: rules.icon, stale: stale.error.code,
    missing: missing.error.fields, bad: bad.error.fields, added, exported}
}

assert.deepEqual(Object.keys(process.env), ['PATH'], 'Run with env -i PATH=/usr/bin:/bin')
const bin = resolve('target/debug/u-forge-author')
const fixture = resolve('crates/u-forge-author/tests/fixtures/village')
const sdk = pathToFileURL(resolve(process.argv[2], 'dist/index.js'))
const home = mkdtempSync(join(tmpdir(), 'scratch-pi-'))
process.env.HOME = home
process.chdir(home)
const output = join(home, 'export')
const root = join(home, 'world')
const cli = (path, op, args) => JSON.parse(execFileSync(bin, ['--workspace', path, op, ...(args ? [JSON.stringify(args)] : [])]))

async function demonstrate() {
  const pi = await import(sdk)
  const agentDir = join(home, '.pi/agent')
  mkdirSync(agentDir, {recursive: true})
  writeFileSync(join(agentDir, 'mcp.json'), JSON.stringify({mcpServers: {village: {
    command: bin + '-mcp', args: ['--workspace', root, '--author-schema', output]
  }}}))
  const resourceLoader = new pi.DefaultResourceLoader({cwd: home, agentDir,
    extensionFactories: [pi.createCodemodeExtension({mode: 'on', models: false}), pi.createMcpExtension()]})
  await resourceLoader.reload()
  const {session} = await pi.createAgentSession({cwd: home, agentDir, resourceLoader,
    sessionManager: pi.SessionManager.inMemory(), tools: ['+codemode']})
  try {
    await session.bindExtensions({})
    const tool = session.agent.state.tools.find(t => t.name === 'codemode')
    const args = {code: `return await (${village})()`}
    const id = 'synthetic-author'
    session.agent.state.messages.push({role: 'assistant', timestamp: Date.now(), stopReason: 'toolUse',
      content: [{type: 'toolCall', id, name: tool.name, arguments: args}]})
    const result = await tool.execute(id, args, new AbortController().signal)
    const text = result.content.map(c => c.text).join('\n')
    console.log(text)
    assert.match(text, /Script completed/)
    return JSON.parse(text.slice(text.indexOf('{')))
  } finally {
    await session.extensionRunner.emit({type: 'session_shutdown', reason: 'quit'})
    session.dispose()
  }
}

// Independent CLI process: the only input is the exported package and its pins.
async function replay(base, target) {
  const path = join(home, 'replay')
  const {revision} = cli(path, 'init', {source: 'package', directory: output, target: base})
  const child = spawn(bin, ['--workspace', path, 'session', '--author-schema', output])
  const lines = createInterface({input: child.stdout})[Symbol.asyncIterator]()
  async function call(operation, args) {
    child.stdin.write(JSON.stringify({operation, arguments: args}) + '\n')
    const reply = JSON.parse((await lines.next()).value)
    assert(!reply.error, JSON.stringify(reply))
    return reply
  }
  try {
    const {committed: id} = await call('insert', {expected_revision: revision, object_type: 'npc', name: 'Iva', properties: {}})
    const {draft} = await call('start_draft', {expected_revision: revision, version: 2, exported_sha256: target.sha256})
    const {report, preview} = await call('preview_draft', {draft})
    assert.deepEqual(report.target, target)
    assert.equal(report.steps[0].nodes[0].id, id)
    await call('apply_draft', {draft, preview})
    assert.equal(cli(path, 'node', {id}).properties.on_duty, false)
    assert.equal(cli(path, 'describe', {object_type: 'npc'}).icon, 'watch')
    console.log('Offline replay preserved', id)
  } finally {
    child.stdin.end()
  }
}

try {
  mkdirSync(output)
  const base = cli(root, 'init', {source: 'legacy', directory: fixture, ontology: 'village'})
  const proof = await demonstrate()
  assert.deepEqual(cli(root, 'status').package, proof.exported)
  assert.equal(cli(root, 'node', {id: proof.from}).properties.on_duty, false)
  assert.equal(cli(root, 'node', {id: proof.added.committed}).properties.on_duty, true)
  await replay(base.package, proof.exported)
} finally {
  process.chdir(tmpdir())
  rmSync(home, {recursive: true, force: true})
}
