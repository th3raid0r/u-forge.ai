// Optional SDK smoke, not part of Cargo tests. See docs/scratch-authoring.md.
import { shelter } from './scratch-search.mjs'
import assert from 'node:assert/strict'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'

// These functions run INSIDE Pi codemode. No access to the host SDK or filesystem.
async function call(name, args = {}, expectedError) {
  const result = await tools['mcp__world_author__' + name](args)
  const value = result.structuredContent
  if (!value || value.error?.code !== expectedError || !!result.isError !== !!expectedError)
    throw Error(name + ': ' + JSON.stringify(result.content))
  return value
}

// Brief: on a coast of moving islands, who lights each beacon, and what is its signal?
async function create(call) {
  await call('status', {}, 'not_created')
  const ontology = 'drift-coast'
  const keeper = {name: 'add_keeper', properties: {
    lamp: {type: 'string', relationship: {edgeType: 'lights', targetType: 'beacon'}}
  }}
  const beacon = {name: 'add_beacon', properties: {signal: {type: 'string', required: true}}}
  const bad = await call('validate_world', {ontology, definitions: {keeper}}, 'invalid_ontology')
  if (!bad.error.message.includes('keeper.lamp')) throw Error('Missing field diagnostic')
  const {package: target} = await call('validate_world', {ontology, definitions: {keeper, beacon}})
  const created = await call('create_world', {sha256: target.sha256})
  const base = await call('status')
  if (target.ontology !== ontology || target.version !== 1 || !target.sha256 ||
      base.package.sha256 !== target.sha256 || base.package.ontology !== ontology || base.package.version !== 1 ||
      !base.revision || base.revision !== created.revision || created.node_count !== 0 || created.edge_count !== 0)
    throw Error('Expected the validated package and an empty world')

  const types = (await call('types')).items.map(t => t.kind + ':' + t.name).sort()
  const rules = await call('describe', {object_type: 'beacon'})
  const edge = await call('relationship', {edge_type: 'lights'})
  const targets = await call('targets', {source_type: 'keeper', edge_type: 'lights'})
  if (types.join() !== 'edge:lights,object:beacon,object:keeper' || !rules.required_in_properties.includes('signal') ||
      edge.definition.allowed_source_types.join() !== 'keeper' || targets.items.join() !== 'beacon')
    throw Error('Unexpected active rules')

  const expected_revision = base.revision
  const {committed: to} = await call('insert', {expected_revision, object_type: 'beacon',
    name: 'Low Star', properties: {signal: 'two amber pulses'}})
  const {committed: from} = await call('insert', {expected_revision, object_type: 'keeper', name: 'Orra', properties: {}})
  await call('connect', {expected_revision, from, to, edge_type: 'lights'})
  return {created, types, targets: targets.items, from, to}
}

async function verify(call, {created, from, to}) {
  const base = await call('status')
  const keeper = await call('node', {id: from})
  const beacon = await call('node', {id: to})
  const edges = await call('edges', {id: from})
  if (base.revision !== created.revision || base.package.sha256 !== created.package.sha256 ||
      keeper.name !== 'Orra' || beacon.name !== 'Low Star' || beacon.properties.signal !== 'two amber pulses' ||
      !edges.items.some(e => e.from === from && e.to === to && e.edge_type === 'lights'))
    throw Error('Lost package or facts on reopen')
  return {keeper: keeper.name, beacon: beacon.name, signal: beacon.properties.signal, edges: edges.items}
}

async function migrate(call, {from, to}) {
  const base = await call('status')
  const expected_revision = base.revision
  const keeper = {expected_revision, object_type: 'keeper', name: 'Venn', properties: {}}
  const intent = {...keeper, properties: {on_duty: true}}
  const rejected = await call('insert', intent, 'invalid_node')
  if (rejected.error.fields[0].key !== 'on_duty' || rejected.error.fields[0].code !== 'unknown_property')
    throw Error('Unexpected rejection')
  let {draft} = await call('start_draft', {expected_revision, version: 2})
  // The watch starts today: nobody from the old roster is on duty yet.
  for (const change of [
    {kind: 'property', object: 'keeper', field: 'on_duty', declaration: {type: 'boolean', required: true}},
    {kind: 'rules', rules: [{operation: 'default_if_absent', object: 'keeper', field: 'on_duty', value: false}]},
    {kind: 'icon', object: 'keeper', key: 'watch', points: [[0,0], [128,255], [255,0]]},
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
  const rules = await call('describe', {object_type: 'keeper'})
  const original = await call('node', {id: from})
  const edges = await call('edges', {id: from})
  if (rules.icon !== 'watch' || !rules.required_in_properties.includes('on_duty') || original.properties.on_duty !== false ||
      !edges.items.some(e => e.from === from && e.to === to && e.edge_type === 'lights')) throw Error('Lost facts or rules')
  const stale = await call('insert', intent, 'stale_revision')
  const current = {expected_revision: active.revision}
  const missing = await call('insert', {...keeper, ...current}, 'invalid_node')
  const bad = await call('insert', {...intent, ...current, properties: {on_duty: 'true'}}, 'invalid_node')
  if (missing.error.fields[0].code !== 'missing_required' || bad.error.fields[0].code !== 'type_mismatch')
    throw Error('Unexpected v2 diagnostics')
  const added = await call('insert', {...intent, ...current})
  const {exported} = await call('export_release', current)
  return {to, from, rejected: rejected.error.fields, repair: step.nodes[0], icon: rules.icon, stale: stale.error.code,
    missing: missing.error.fields, bad: bad.error.fields, added, exported}
}

async function verifyMigration(call, {from, added, exported}) {
  const active = await call('status')
  const original = await call('node', {id: from})
  const next = await call('node', {id: added.committed})
  if (active.package.sha256 !== exported.sha256 || original.properties.on_duty !== false ||
      next.properties.on_duty !== true) throw Error('Lost migration on reopen')
  return {active: active.package}
}

async function replay(call, {from, exported}) {
  const {revision: expected_revision} = await call('status')
  const {draft} = await call('start_draft', {expected_revision, version: 2, exported_sha256: exported.sha256})
  const {report, preview} = await call('preview_draft', {draft})
  const [step] = report.steps
  if (report.target.sha256 !== exported.sha256 || step.conflicts.length || step.nodes.length !== 1 ||
      step.nodes[0].id !== from || step.nodes[0].after.on_duty !== false) throw Error('Unexpected replay preview')
  await call('apply_draft', {draft, preview})
  const original = await call('node', {id: from})
  const rules = await call('describe', {object_type: 'keeper'})
  if (original.properties.on_duty !== false || rules.icon !== 'watch') throw Error('Replay failed')
  return {replayed: from}
}

assert.deepEqual(Object.keys(process.env), ['PATH'], 'Run with env -i PATH=/usr/bin:/bin')
const server = resolve(process.argv[3] ?? 'target/debug/u-forge-author-mcp')
const launcher = resolve(import.meta.dirname, 'world-author-mcp.sh')
const sdk = pathToFileURL(resolve(process.argv[2], 'dist/index.js'))
const home = mkdtempSync(join(tmpdir(), 'scratch-pi-'))
process.env.HOME = home
process.chdir(home)
const output = join(home, 'export')
const root = join(home, 'data', 'world-author')

async function demonstrate([command, ...args], program, input) {
  const pi = await import(sdk)
  const agentDir = join(home, '.pi/agent')
  mkdirSync(agentDir, {recursive: true})
  writeFileSync(join(home, '.pi/mcp.json'), JSON.stringify({mcpServers: {world_author: {command, args}}}))
  const resourceLoader = new pi.DefaultResourceLoader({cwd: home, agentDir,
    extensionFactories: [pi.createCodemodeExtension({mode: 'on', models: false}), pi.createMcpExtension()]})
  await resourceLoader.reload()
  const {session} = await pi.createAgentSession({cwd: home, agentDir, resourceLoader,
    sessionManager: pi.SessionManager.inMemory(), tools: ['+codemode']})
  try {
    await session.bindExtensions({})
    const tool = session.agent.state.tools.find(t => t.name === 'codemode')
    const args = {code: `await api('world_author'); return await (${program})(${call}, ${JSON.stringify(input)})`}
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

try {
  const check = await demonstrate([server, '--create-workspace', join(home, 'refuges')], shelter)
  assert.equal(check.foundEvidence, true)
  assert.deepEqual(check.lists[0].hits.map(h => h.object_id), [check.safe])
  assert.ok(check.lists[1].hits.some(h => h.object_id === check.distractor))
  assert.equal(check.objects.length, 2)

  mkdirSync(join(home, 'data'))
  const registration = [launcher, server, root]
  const proof = await demonstrate(registration, create)
  await demonstrate(registration, verify, proof)

  mkdirSync(output)
  const migration = await demonstrate([server, '--workspace', root, '--author-schema', output], migrate, proof)
  await demonstrate(registration, verifyMigration, migration)
  const other = join(home, 'replay')
  const {from} = await demonstrate([server, '--create-workspace', other], create)
  assert.notEqual(from, proof.from)
  await demonstrate([server, '--workspace', other, '--author-schema', output], replay, {from, exported: migration.exported})
} finally {
  process.chdir(tmpdir())
  rmSync(home, {recursive: true, force: true})
}
