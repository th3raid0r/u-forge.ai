// Pi codemode example. See docs/scratch-authoring.md for the call helper.
// Run once on a fresh --create-workspace connection, never a real campaign.
export async function shelter(call, {fts = true, lanes = [], rerank = false} = {}) {
  const place = {name: 'add_place', properties: {service: {type: 'string', required: true}}}
  const {package: target} = await call('validate_world', {ontology: 'refuges', definitions: {place}})
  const created = await call('create_world', {sha256: target.sha256})
  const {revision: expected_revision, package: active} = await call('status')
  if (created.node_count || created.edge_count || active.sha256 !== target.sha256 ||
      expected_revision !== created.revision) throw Error('Expected a new empty world')
  const add = async (name, service) => (await call('insert', {
    expected_revision, object_type: 'place', name, properties: {service}
  })).committed
  const safe = await add('Lantern', 'A safe house shelters fugitives from the watch.')
  const distractor = await add('Anchor', 'A safe lodging house for visiting sailors.')

  await call('refresh_search')
  // Standard *coverage* is required even if we never search the standard lane.
  if (lanes.length) await call('backfill_embeddings', {lane: 'standard'})
  if (lanes.includes('hq')) await call('backfill_embeddings', {lane: 'hq'})
  const index = await call('search_status')
  if (index.projection_pending || !index.chunks || lanes.some(lane => index[lane] !== index.chunks))
    throw Error('Index not current: ' + JSON.stringify(index))

  const limit = 5
  // Core admits one ad-hoc embedding at a time. Obtain reusable handles
  // sequentially, then run the independent index lookups together.
  const handles = []
  for (const lane of lanes) {
    const query = 'a place to hide from the authorities'
    const {embedding_id} = await call('embed_query', {lane, query})
    handles.push({lane, embedding_id})
  }
  const requests = []
  if (fts) {
    for (const query of ['"safe house"', 'safe*'])
      requests.push([query, call('search_fts', {query, limit})])
  }
  for (const {lane, embedding_id} of handles)
    requests.push([lane, call('search_semantic', {lane, embedding_id, limit})])
  // Preserve native ranks and scores for inspection. Deduplicate only the shortlist.
  const lists = await Promise.all(requests.map(async ([source, request]) =>
    ({source, hits: (await request).hits})))
  const chunks = new Map()
  for (const {hits} of lists) for (const hit of hits) chunks.set(hit.chunk_id, hit)
  const objects = await Promise.all([...new Set([...chunks.values()].map(h => h.object_id))]
    .map(async id => ({node: await call('node', {id}), edges: await call('edges', {id})})))
  const candidates = [...chunks.values()].slice(0, 2).map(h => ({id: h.chunk_id, text: h.text}))
  const after = rerank && candidates.length ? (await call('rerank', {
    query: 'Which places offer shelter to fugitives?', candidates
  })).results : null
  return {safe, distractor, index, lists, objects, before: candidates.map(c => c.id), after,
    foundEvidence: [...chunks.values()].some(h => h.object_id === safe && h.text.includes('fugitives'))}
}
