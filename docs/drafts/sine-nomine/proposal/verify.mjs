// Check the design artifacts only. This is not the core schema loader or a POV engine.
import assert from 'node:assert/strict'
import { readFileSync, readdirSync } from 'node:fs'

const dir = new URL('schemas/', import.meta.url)
const objects = new Map()
for (const file of readdirSync(dir)) {
  const schema = JSON.parse(readFileSync(new URL(file, dir), 'utf8'))
  assert.equal(file, schema.name + '.schema.json')
  objects.set(schema.name, schema)
}
assert.deepEqual([...objects.keys()].sort(),
  ['actor', 'asset', 'event', 'faction', 'homebrew', 'place', 'rule', 'temporal'])

// The package and the illustrated key must describe the same fresh world.
const {release} = JSON.parse(readFileSync(new URL('package/sine-nomine.v1.ontology.json', import.meta.url)))
assert.equal(release.origin, 'initial')
assert.deepEqual(release.definitions, Object.fromEntries(objects))
const {icons, polygons} = release.assets
assert.deepEqual(Object.keys(icons).sort(), [...objects.keys()].sort())
assert.equal(new Set(Object.values(icons)).size, objects.size)
const preview = readFileSync(new URL('icons.svg', import.meta.url), 'utf8')
const swatches = [...preview.matchAll(/<polygon [^>]*points="([^"]+)" fill="#[\da-f]+"\/>\s*<text [^>]*>(\w+)<\/text>/g)]
assert.deepEqual(Object.fromEntries(swatches.map(([, points, label]) => [label.toLowerCase(), points])),
  Object.fromEntries(Object.entries(icons).map(([label, key]) => [label, polygons[key].join(' ')])))

const actor = objects.get('actor')
assert.ok(!actor.properties.control.required)
assert.ok(actor.properties.control.validation.allowed_values.includes('player'))
const homebrew = objects.get('homebrew')
assert.deepEqual(new Set(homebrew.properties.scope.items.validation.allowed_values),
  new Set(['world', ...homebrew.edgeRules.applies_to.endpoints.map(e => e.targetType)]))

const labels = new Map()
const pairs = new Set()
for (const [owner, schema] of objects) {
  assert.equal(schema.properties.name.required, true)
  for (const [field, property] of Object.entries(schema.properties)) {
    assert.ok(['public', 'private'].includes(property.visibility), owner + '.' + field)
    assert.ok(!property.relationship && !field.startsWith('legacy_'))
  }
  for (const [collection, {key, retired}] of Object.entries(schema.anchors ?? {})) {
    const array = schema.properties[collection]
    assert.equal(array.type, 'array')
    assert.equal(array.items.type, 'object')
    const fields = array.items.properties
    assert.equal(fields[key].type, 'string')
    assert.equal(fields[key].required, true)
    assert.equal(fields[retired].type, 'boolean')
  }
  for (const [label, {endpoints, ...rule}] of Object.entries(schema.edgeRules)) {
    if (labels.has(label)) assert.deepEqual(rule, labels.get(label), label)
    labels.set(label, rule)
    assert.ok(['one', 'many'].includes(rule.cardinality ?? 'many'))
    assert.ok(['public', 'private'].includes(rule.visibility))
    assert.ok(endpoints.length)
    for (const field of Object.values(rule.properties)) {
      assert.ok(['string', 'text', 'enum'].includes(field.type))
      if (field.type === 'enum') assert.ok(field.validation.allowed_values.length)
    }
    for (const {sourceCollection: a, targetType: to, targetCollection: b} of endpoints) {
      const target = objects.get(to)
      const pair = [owner, a, label, to, b].join('/')
      assert.ok(target && (!a || schema.anchors?.[a]) && (!b || target.anchors?.[b]), pair)
      assert.ok(!pairs.has(pair), pair)
      pairs.add(pair)
      if (rule.disclosure) {
        assert.equal(rule.visibility, 'private')
        assert.equal(schema.properties[a].visibility, 'private')
        assert.equal(b, undefined)
        const {message, when} = rule.disclosure
        assert.equal(rule.properties[message].required, true)
        assert.ok(!when || rule.properties[when])
      }
    }
  }
}
assert.equal(labels.size, 25)
assert.ok(pairs.has('event//completes/actor/objectives'))
assert.ok(pairs.has('event//scene_result/place/encounters'))
assert.ok(pairs.has('event//evidence/place/rumors'))
assert.ok(!pairs.has('event//within/temporal/'))
assert.ok(!pairs.has('actor//shared_with/actor/'))

// Keep the two examples in the GM walkthrough tied to the actual declaration.
const guide = readFileSync(new URL('README.md', import.meta.url), 'utf8')
const [secrets, edge] = [...guide.matchAll(/```json\n([\s\S]*?)```/g)].map(m => JSON.parse(m[1]))
const {collection, key} = edge.from_anchor
assert.equal(actor.properties.role.visibility, 'public')
assert.ok(pairs.has(['actor', collection, edge.edge_type, 'actor', ''].join('/')))
const {key: id} = actor.anchors[collection]
assert.equal(new Set(secrets.map(item => item[id])).size, 2)
assert.equal(secrets.find(item => item[id] === key).title, 'Tunnel entrance')
const {properties, disclosure} = labels.get(edge.edge_type)
assert.deepEqual(Object.keys(edge.metadata).sort(), Object.values(disclosure).sort())
const pattern = new RegExp(properties[disclosure.message].validation.pattern)
assert.ok(pattern.test(edge.metadata[disclosure.message]) && !pattern.test('   '))
console.log(`${objects.size} types, ${labels.size} labels, ${pairs.size} exact pairs; package, icons and disclosure example OK`)
