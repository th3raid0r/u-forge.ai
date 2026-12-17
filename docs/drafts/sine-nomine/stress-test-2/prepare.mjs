// Fixture only. No input workspace: every run gets two new private directories.
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'

const server = process.argv[2]
assert(server, 'Pass the path printed by make author-mcp (see README)')
const author = join(dirname(server), 'u-forge-author')
const root = mkdtempSync(join(tmpdir(), 'sine-nomine-trial-'))
const directory = join(root, 'package')
mkdirSync(directory)
const read = path => JSON.parse(readFileSync(new URL(path, import.meta.url), 'utf8'))
const trial = read('../stress-test-readback.json')
const draft4Commit = 'b66c54d111836e8190f33f5f21bdbbc43a1cba82'
const ontology = 'sine-nomine'
const canonical = value => JSON.stringify(value, (_, item) =>
  item && typeof item === 'object' && !Array.isArray(item)
    ? Object.fromEntries(Object.keys(item).sort().map(key => [key, item[key]])) : item, 2) + '\n'

// Pin the entire history, including the original MCP release, before installing it.
function publish(version, origin, definitions, expected) {
  const release = {format: 1, ontology, version, origin, definitions, assets: {icons: {}, polygons: {}}}
  const sha256 = createHash('sha256').update(canonical(release)).digest('hex')
  assert.equal(sha256, expected, `Unexpected v${version} digest`)
  writeFileSync(join(directory, `${ontology}.v${version}.ontology.json`), canonical({release, sha256}))
  return {ontology, version, sha256}
}

function schemasAt(commit) {
  const result = {}
  const path = 'docs/drafts/sine-nomine/schemas'
  const files = execFileSync('git', ['ls-tree', '-r', '--name-only', commit, '--', path], {encoding: 'utf8'})
  for (const file of files.trim().split('\n')) {
    const schema = JSON.parse(execFileSync('git', ['show', `${commit}:${file}`], {encoding: 'utf8'}))
    result[schema.name] = schema
  }
  return result
}
const definitions = schemasAt(trial.schema_commit)
const source = publish(1, 'initial', definitions, trial.created.package.sha256)
assert.deepEqual(source, trial.created.package)

// Bridge: preserve the two old string lists before reusing the field name.
// Top-level package rules cannot assign a different key to each nested item.
const draft4 = schemasAt(draft4Commit)
const bridge = structuredClone(draft4)
const rules = []
for (const object of ['character', 'place']) {
  const fields = bridge[object].properties
  delete fields.rumors
  fields.legacy_rumors = definitions[object].properties.rumors
  rules.push({operation: 'rename', object, from: 'rumors', to: 'legacy_rumors'})
}
for (const owner of [bridge.character, bridge.faction]) {
  owner.properties.objectives.items.properties.id = {type: 'string'}
}
const intermediate = publish(2, {upgrade: {predecessor: source, rules}}, bridge,
  '834f037f51cfdceb72d7f24418c3eaf9e4fa1b1b94ad0ba0136b258f98fb8f11')

// Enforce keys only after the GM has reviewed and populated them on v2.
const final = structuredClone(bridge)
for (const object of ['character', 'place']) {
  final[object].properties.rumors = draft4[object].properties.rumors
}
for (const owner of [final.character, final.faction]) {
  const fields = owner.properties.objectives.items.properties
  fields.id.required = true
  fields.retired = {type: 'boolean'}
  owner.anchors = {objectives: {key: 'id', retired: 'retired'}}
  owner.anchoredEdges = [{edgeType: 'targets', sourceCollection: 'objectives', targetType: 'place'}]
}
final.event.anchoredEdges = ['character', 'faction'].map(targetType =>
  ({edgeType: 'completes', targetType, targetCollection: 'objectives'}))
const target = publish(3, {upgrade: {predecessor: intermediate, rules: []}}, final,
  '4410e908e66b77aaa2d78a07614fb7fcb7692abd0afc031b72519be1484b4033')

function call(world, command, args) {
  const argv = ['--workspace', join(root, world), command, JSON.stringify(args)]
  return JSON.parse(execFileSync(author, argv, {encoding: 'utf8'}))
}
function install(world, identity) {
  const status = call(world, 'init', {source: 'package', directory, target: identity})
  assert.deepEqual(status.package, identity)
  return status.revision
}
install('control', target)
const expected_revision = install('campaign', source)

// Re-enact only the handoff, never the overlapping opening snapshot. IDs are
// newly assigned here; *these* identities must then survive both upgrades.
const ids = new Map()
const components = Object.values(trial.handoff)
for (const {nodes} of components) {
  for (const {id, name, object_type, properties} of nodes) {
    assert(!ids.has(id))
    const {committed} = call('campaign', 'insert', {expected_revision, name, object_type, properties})
    assert(committed)
    ids.set(id, committed)
  }
}
const edges = components.flatMap(component => component.edges)
for (const edge of edges) {
  const key = {from: ids.get(edge.from), edge_type: edge.edge_type, to: ids.get(edge.to)}
  assert(key.from && key.to)
  assert.deepEqual(call('campaign', 'connect', {expected_revision, ...key}).committed, key)
}
assert.equal(new Set(ids.values()).size, 24)
assert.equal(edges.length, 48)
writeFileSync(join(root, 'ids.json'), canonical(Object.fromEntries(ids)))
console.log(root)
