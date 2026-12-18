// Fresh proposal facts, not a conversion of the earlier draft's readback.
import assert from 'node:assert/strict'

export function id(n) {
  return '00000000-0000-4000-8000-' + String(n).padStart(12, '0')
}

const created_at = '2026-01-01T12:00:00.123456789Z'
const updated_at = '2026-01-02T12:00:00Z'
const objective = key => ({collection: 'objectives', key})

export function hearing(enriched = true) {
  const nodes = [], edges = []
  function node(n, object_type, name, properties = {}) {
    nodes.push({id: id(n), object_type, name, properties, created_at, updated_at,
      schema_name: n === 17 ? null : 'imported_schemas'})
  }
  function edge(a, edge_type, b, metadata = {}, to_anchor = null, from_anchor = null) {
    edges.push({from: id(a), from_anchor, edge_type, to: id(b), to_anchor,
      weight: from_anchor ? 0.75 : 1, metadata, created_at})
  }

  node(1, 'actor', 'Siv', {objectives: [
    {id: 'toll', aim: 'Exempt bread boats', progress: 2, threshold: 2},
    {id: 'proof', aim: 'Secure a ruling', retired: true},
  ]})
  node(2, 'actor', 'Orra')
  node(3, 'faction', 'Brass Oars')
  node(4, 'place', 'Eel Gate', {coordinates: {x: 2, y: -1},
    rumors: [{id: 'promise', claim: 'Nobody promised free passage.'},
      {id: 'bed', claim: 'The clerk sleeps on water.'}],
    encounters: [{id: 'mask', scene: 'Masked fiddler'}, {id: 'eel', scene: 'Eel seller'}]})
  node(5, 'place', 'Flax Gate')
  node(6, 'temporal', 'Reed Years')
  node(7, 'temporal', 'Iron Years')
  node(8, 'event', 'First Chime')
  node(9, 'event', 'Old pledge', {outcome: 'Bread boats shall pass free.'})
  node(10, 'event', 'The second seal', {outcome: 'Toll exemption granted. Both shells returned to the basket.'})
  node(11, 'rule', 'Undertone', {kind: 'spell', cost: '1 breath', effect: 'Hear three promises.',
    source: {publication: 'Songs for the Ferryman', edition: '2', page: '19'}})
  node(12, 'homebrew', 'One voice in the iron', {operation: 'restrict',
    effect: 'Hear only the latest promise.', scope: ['place', 'temporal']})
  node(17, 'asset', 'Witness', {mark: 'cobalt 17'})
  node(18, 'asset', 'Witness', {mark: 'ochre 18'})
  edge(8, 'marks_boundary', 6, {boundary: 'ends'})
  edge(8, 'marks_boundary', 7, {boundary: 'begins'})
  edge(9, 'during', 6, {date: 'Rush 81 / green knot'})
  edge(10, 'during', 7, {date: 'Bell 26'})
  edge(10, 'located_at', 4)
  edge(10, 'adjudicates', 4, {verdict: 'refuted'}, {collection: 'rumors', key: 'promise'})
  edge(10, 'scene_result', 4, {result: 'skipped'}, {collection: 'encounters', key: 'mask'})
  edge(1, 'targets', 4, {}, null, objective('toll'))
  for (const key of ['toll', 'proof']) edge(10, 'completes', 1, {}, objective(key))
  edge(12, 'modifies_rule', 11, {clause: 'effect'})
  edge(12, 'applies_to', 4)
  edge(12, 'applies_to', 7)
  for (const n of [1, 2, 17, 18]) edge(10, 'involves', n)
  for (const n of [17, 18]) edge(n, 'owned_by', 3)
  edge(17, 'carried_by', 2)
  edge(18, 'carried_by', 1)

  if (enriched) {
    for (const [write, actor, shell, source] of [[13, 1, 18, 9], [14, 2, 17, 10]]) {
      node(write, 'event', 'Recording')
      edge(write, 'within', 10)
      edge(write, 'involves', actor, {role: 'operator'})
      edge(write, 'writes_to', shell)
      edge(write, 'derived_from', source)
      edge(shell, 'current_recording', write)
    }
  }
  // Reorder after completion and reissue after recording. Neither retargets history.
  nodes[0].properties.objectives.reverse()
  for (const e of edges) if (e.edge_type === 'carried_by') e.to = e.from === id(17) ? id(1) : id(2)
  return {nodes, edges}
}

// Expected answers are external to the handoff. Never infer history from custody.
export function checkHearing({nodes, edges}, enriched) {
  const get = n => nodes.find(node => node.id === id(n))
  const out = (n, label) => edges.filter(e => e.from === id(n) && e.edge_type === label)
  const targets = (n, label) => out(n, label).map(e => e.to).sort()
  const one = (n, label, m) => assert.deepEqual(targets(n, label), [id(m)], label)
  assert.deepEqual([17, 18].map(n => [get(n).name, get(n).properties.mark]),
    [['Witness', 'cobalt 17'], ['Witness', 'ochre 18']])
  one(17, 'carried_by', 1)
  one(18, 'carried_by', 2)
  assert.deepEqual(targets(10, 'involves'), [1, 2, 17, 18].map(id))
  if (!enriched) {
    assert.ok(!edges.some(e => ['writes_to', 'derived_from', 'current_recording'].includes(e.edge_type)))
  } else {
    for (const [shell, actor, source] of [[18, 1, 9], [17, 2, 10]]) {
      const [pointer] = out(shell, 'current_recording')
      const write = [13, 14].find(n => id(n) === pointer.to)
      one(write, 'within', 10)
      one(write, 'writes_to', shell)
      one(write, 'involves', actor)
      assert.equal(out(write, 'involves')[0].metadata.role, 'operator')
      one(write, 'derived_from', source)
    }
  }
  assert.deepEqual(get(1).properties.objectives.map(o => [o.id, o.progress]), [['proof', undefined], ['toll', 2]])
  assert.deepEqual(out(10, 'completes').map(e => [e.to, e.to_anchor.key]).sort(),
    [[id(1), 'proof'], [id(1), 'toll']])
  assert.deepEqual(out(1, 'targets')[0].from_anchor, objective('toll'))
  for (const [collection, label, field, answer] of [
    ['rumors', 'adjudicates', 'verdict', ['refuted', undefined]],
    ['encounters', 'scene_result', 'result', ['skipped', undefined]],
  ]) {
    assert.deepEqual(get(4).properties[collection].map(item =>
      out(10, label).find(e => e.to === id(4) && e.to_anchor.key === item.id)?.metadata[field]), answer)
  }
  assert.deepEqual(out(8, 'marks_boundary').map(e => [e.to, e.metadata.boundary]).sort(),
    [[id(6), 'ends'], [id(7), 'begins']])
  one(9, 'during', 6)
  one(10, 'during', 7)
  one(12, 'modifies_rule', 11)
  assert.deepEqual(get(12).properties.scope, ['place', 'temporal'])
  const scope = targets(12, 'applies_to')
  for (const place of [4, 5]) for (const era of [6, 7]) {
    const applies = scope.includes(id(place)) && scope.includes(id(era))
    const rule = get(11).properties
    assert.equal(applies ? get(12).properties.effect : rule.effect,
      place === 4 && era === 7 ? 'Hear only the latest promise.' : 'Hear three promises.')
    assert.equal(rule.cost, '1 breath')
  }
}
