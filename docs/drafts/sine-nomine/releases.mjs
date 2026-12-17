// Build only immutable ontology files, never open a world. Run from the repo root.
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { mkdtempSync, readFileSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const read = path => JSON.parse(readFileSync(new URL(path, import.meta.url), 'utf8'))
const trial = read('./stress-test-readback.json')
const draft4Commit = 'b66c54d111836e8190f33f5f21bdbbc43a1cba82'
const ontology = 'sine-nomine'
export const canonical = value => JSON.stringify(value, (_, item) =>
  item && typeof item === 'object' && !Array.isArray(item)
    ? Object.fromEntries(Object.keys(item).sort().map(key => [key, item[key]])) : item, 2) + '\n'

// Pin the entire history, including the original MCP release, before installing it.
function publish(directory, version, origin, definitions, expected) {
  const release = {format: 1, ontology, version, origin, definitions, assets: {icons: {}, polygons: {}}}
  const sha256 = createHash('sha256').update(canonical(release)).digest('hex')
  assert.equal(sha256, expected, `Unexpected v${version} digest`)
  writeFileSync(join(directory, `${ontology}.v${version}.ontology.json`), canonical({release, sha256}), {flag: 'wx'})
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

export function throughV3(directory) {
  const definitions = schemasAt(trial.schema_commit)
  const source = publish(directory, 1, 'initial', definitions, trial.created.package.sha256)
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
  const intermediate = publish(directory, 2, {upgrade: {predecessor: source, rules}}, bridge,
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
  const target = publish(directory, 3, {upgrade: {predecessor: intermediate, rules: []}}, final,
    '4410e908e66b77aaa2d78a07614fb7fcb7692abd0afc031b72519be1484b4033')
  return {source, target, trial, definitions: final}
}

// v3 won't accept even one new key. Allow the GM to assign stable IDs
// before requiring them. Don't turn disposition or evidence text into links.
function build() {
  const directory = mkdtempSync(join(tmpdir(), 'sine-nomine-releases-'))
  const {target, definitions: bridge} = throughV3(directory)
  for (const [owner, field] of [['place', 'encounters'], ['place', 'rumors'], ['character', 'rumors']]) {
    bridge[owner].properties[field].items.properties.id = {type: 'string'}
  }
  const v4 = publish(directory, 4, {upgrade: {predecessor: target, rules: []}}, bridge,
    '8012e7198b06ee50f70355eb4301c3d09b370582edc8c650d7103978c930a5fa')
  const definitions = {}
  for (const name of Object.keys(bridge)) {
    definitions[name] = read(`./schemas/${name}.schema.json`)
    assert.equal(definitions[name].name, name)
  }
  publish(directory, 5, {upgrade: {predecessor: v4, rules: []}}, definitions,
    '8134aac9f734b34a485855567f2d3ce95dffef9ba94b8580e7c1d26a559391ca')
  console.log(directory)
}

if (process.argv[1] === fileURLToPath(import.meta.url)) build()
