// Saved macro body. GM reads, not a character's viewpoint.
function mapping(concept, reason) {
  return {complete: false, concept, reason, request: "Map " + concept + " in params"};
}
for (const concept of ["collection", "topic", "lifecycle", "live", "retired", "stance"]) {
  const value = params[concept];
  if (Array.isArray(value) && value.length > 1) return mapping(concept, "ambiguous");
  if (typeof value !== "string" || !value.trim()) return mapping(concept, "expected one name");
}
const {collection, topic, lifecycle, live, retired, stance, filters = {}} = params;
if (live === retired) return mapping("retired", "same value as live");
if (topic === lifecycle) return mapping("lifecycle", "same field as topic");

async function checkActor(schema) {
  const actor = await graph.read({op: "object_schema", name: "actor", schema});
  const fields = actor?.properties[collection]?.property_type?.Array?.Object;
  if (!fields) return mapping("collection", "expected an actor array of objects");
  if (!["String", "Text"].includes(fields[topic]?.property_type))
    return mapping("topic", "expected text");
  const kind = fields[lifecycle]?.property_type;
  if (kind?.Enum) {
    if (!kind.Enum.includes(live)) return mapping("live", "not in lifecycle enum");
    if (!kind.Enum.includes(retired)) return mapping("retired", "not in lifecycle enum");
  } else if (kind !== "String") {
    return mapping("lifecycle", "expected a string or enum");
  }
}

// One batch of owners. Keep the neighbor set across pages, not across owners.
async function countLinks(owners, stance, filters = {}) {
  const states = owners.map(() => ({neighbors: new Set(), incidentEdges: 0, stanceLinks: 0}));
  const finished = [];
  const status = await graph.relatedManyPages(owners, (page, index, id) => {
    const state = states[index];
    for (const edge of page.items) {
      state.incidentEdges++;
      if (edge.other !== id) state.neighbors.add(edge.other);
      if (edge.edge_type === stance) state.stanceLinks++;
    }
    if (page.next_offset === null) {
      const {neighbors, incidentEdges, stanceLinks} = state;
      finished.push({owner: owners[index], distinctNeighbors: neighbors.size, incidentEdges, stanceLinks});
    }
  }, filters);
  return {finished, errors: status.errors};
}

// Don't use a partial neighborhood or a changed inventory to pick winners.
const scope = "GM: all nodes; score actors";
const counts = {enumerated: 0, read: 0, eligible: 0, scored: 0, absent: 0, empty: 0};
const scores = [], incomplete = [];
const checked = new Set();
let stage = "schema";
try {
  const edge = await graph.read({op: "edge_schema", name: stance});
  if (!edge?.rule?.endpoints.actor?.some(pair =>
    pair.targetType === "actor" && !pair.sourceCollection && !pair.targetCollection))
    return mapping("stance", "expected a plain actor to actor edge rule");

  stage = "inventory";
  let clarification;
  function stop(problem, id) {
    clarification = {...problem, id};
    return false;
  }
  const exhaustive = await graph.inventoryPages(async page => {
    counts.enumerated += page.items.length;
    stage = "node";
    const actors = [];
    const rows = await graph.nodes(page.items, [collection]);
    for (const [i, row] of page.items.entries()) {
      const {id, value: node, error} = rows[i];
      if (id !== row.id || !node) throw new Error(error ?? "missing node");
      counts.read++;
      if (node.object_type !== "actor") continue;
      counts.eligible++;
      const {name, schema_name, properties} = node;
      // null selects the unbound definition; explicit namespaces are exact.
      if (!checked.has(schema_name)) {
        stage = "schema";
        const problem = await checkActor(schema_name);
        if (problem) return stop(problem, id);
        checked.add(schema_name);
        stage = "node";
      }

      // Absent means no recorded items, not proof that none exist.
      const items = Object.hasOwn(properties, collection) ? properties[collection] : undefined;
      if (items !== undefined && !Array.isArray(items))
        return stop(mapping("collection", "expected an array"), id);
      const recorded = items === undefined ? "absent" : items.length ? "present" : "empty";
      if (recorded !== "present") counts[recorded]++;
      let liveSituations = 0;
      for (const item of items ?? []) {
        if (typeof item?.[topic] !== "string" || !item[topic].trim())
          return stop(mapping("topic", "missing item text"), id);
        if (item[lifecycle] === live) liveSituations++;
        else if (item[lifecycle] !== retired)
          return stop(mapping("lifecycle", "missing or unknown state; check live and retired"), id);
      }
      actors.push({id, name, recorded, liveSituations});
    }

    stage = "links";
    const {finished, errors} = await countLinks(actors, stance, filters);
    for (const {index, id, offset, error} of errors)
      incomplete.push({id, name: actors[index].name, offset, error});
    for (const links of finished) {
      const {owner, distinctNeighbors, incidentEdges, stanceLinks} = links;
      const score = distinctNeighbors + 2 * stanceLinks + 3 * owner.liveSituations;
      scores.push({...owner, distinctNeighbors, incidentEdges, stanceLinks, score});
      counts.scored++;
    }
    stage = "inventory";
  });
  if (!exhaustive) return clarification;
  if (incomplete.length) {
    // These are examples in scan order, not the best scores.
    return {scope, filters, counts, complete: false, stage: "links", incomplete,
      sample: scores.slice(0, 3), restart: "Rerun before ranking"};
  }
  if (!counts.eligible) {
    stage = "schema";
    const problem = await checkActor();
    if (problem) return problem;
  }
} catch (error) {
  return {scope, filters, counts, complete: false, stage, reason: String(error),
    restart: "Discard partial totals and restart"};
}

const compare = (a, b) => a < b ? -1 : a > b ? 1 : 0;
scores.sort((a, b) => b.score - a.score || compare(a.name, b.name) || compare(a.id, b.id));
return {scope, filters, counts, complete: true, top: scores.slice(0, 5)};
