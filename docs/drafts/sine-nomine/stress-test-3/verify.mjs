// Audit published evidence offline. No database, models or migration needed.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'

const read = file => readFileSync(new URL(file, import.meta.url), 'utf8')
const table = file => JSON.parse(read(file).split('```json\n')[1].split('```')[0])
const {nodes, common, histories} = JSON.parse(read('readback.json'))
const ids = new Set(nodes.map(n => n.id))
assert.equal(nodes.length, 23)
assert.equal(ids.size, nodes.length)
assert.equal(common.length, 60)
const key = table('KEY.md')

// Resolve the pre-reader ID manifest, not a name lookup for “Transfer”.
const roles = {}
for (const [, role, prefix] of read('KEY.md').matchAll(/^(\w+) +([a-f0-9]{8})$/gm)) {
  const matches = nodes.filter(n => n.id.startsWith(prefix))
  assert.equal(matches.length, 1, role)
  roles[role] = matches[0]
}
assert.deepEqual(new Set(Object.values(roles).map(n => n.id)), ids)
function targets(role, label, ...expected) {
  const hits = common.filter(e => e.from === roles[role].id && e.edge_type === label)
  assert.deepEqual(hits.map(e => e.to), expected.map(name => roles[name].id))
}
targets(key.retrieve.mark, 'carried_by', 'fen')
assert.equal(roles.fen.name, key.retrieve.from)
targets(key.retrieve.mark, 'current_recording', 'restore')
targets('restore', 'derived_from', 'copy')
targets('copy', 'derived_from', 'seal')
targets('E3', 'current_recording', 'sale')
targets('restore', 'involved_assets', '3E')
targets('copy', 'involved_assets', 'E3')
targets('sale', 'involved_assets', 'E3')
targets('archive', 'involved_assets', '7C')
targets('archive', 'derived_from', 'seal')
targets('two', 'follows', 'one')
assert.deepEqual(key.unknownContents, ['7C'])
targets('7C', 'current_recording')
for (const mark of ['3E', 'E3', '7C']) assert.equal(roles[mark].properties.summary, 'Inventory mark ' + mark)

const alternate = structuredClone(key)
for (const row of alternate.scenes) {
  const {k1, k2} = row
  Object.assign(row, {k1: k2, k2: k1})
}
const yard = alternate.claims['Plume Yard']
const east = yard.k1.evidence
yard.k1.evidence = yard.k2.evidence
yard.k2.evidence = east

// Same source, label, owner and collection. No changes to the GM verdicts.
assert.equal(histories.A.length, 8)
assert.deepEqual(histories.B, histories.A.map(edge => ({
  ...edge,
  to_anchor: {...edge.to_anchor, key: edge.to_anchor.key === 'k1' ? 'k2' : 'k1'}
})))

for (const [run, expected] of [['A', key], ['B', alternate]]) {
  const edges = common.concat(histories[run])
  for (const {from, to} of edges) assert(ids.has(from) && ids.has(to))
  const site = roles.yard
  const times = [roles.one.id, roles.two.id]
  function observation(from, owner, collection, key, labels) {
    const hits = edges.filter(e => e.from === from && e.to === owner.id &&
      e.to_anchor?.collection === collection && e.to_anchor.key === key)
    if (!hits.length) return null
    assert.equal(hits.length, 1)
    return labels[hits[0].edge_type]
  }

  const scenes = times.map(from => Object.fromEntries(site.properties.encounters.map(({id}) =>
    [id, observation(from, site, 'encounters', id, {includes_scene: 'occurred', skips_scene: 'skipped'})])))
  const claims = {}
  for (const owner of nodes) {
    if (!owner.properties.rumors) continue
    claims[owner.name] = {}
    for (const {id, credibility} of owner.properties.rumors) {
      claims[owner.name][id] = {
        evidence: times.map(from => observation(from, owner, 'rumors', id,
          {supports_claim: 'for', contradicts_claim: 'against'})),
        verdict: credibility ?? 'unverified'
      }
    }
  }
  assert.deepEqual(scenes, expected.scenes)
  assert.deepEqual(claims, expected.claims)
  assert.deepEqual(table(`reader-${run}.md`), expected)
  console.log(`${run}: graph scenes and claims agree with key; reader JSON matches exactly`)
}
