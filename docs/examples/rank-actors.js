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

// One inventory page of owners. Yield only finished neighborhoods.
async function* countLinks(owners, stance, filters = {}) {
  let pending = owners.map(owner => ({
    owner, id: owner.id, offset: 0, neighbors: new Set(), incidentEdges: 0, stanceLinks: 0
  }));
  while (pending.length) {
    const rows = await graph.relatedMany(pending, filters);
    const next = [];
    for (const [i, state] of pending.entries()) {
      const {id, value, error} = rows[i];
      if (id !== state.id || !value) throw new Error(error ?? "missing links");
      for (const edge of value.items) {
        state.incidentEdges++;
        if (edge.other !== id) state.neighbors.add(edge.other);
        if (edge.edge_type === stance) state.stanceLinks++;
      }
      // Even an empty filtered page can have a continuation.
      if (value.next_offset !== null) {
        state.offset = value.next_offset;
        next.push(state);
      } else {
        const {owner, neighbors, incidentEdges, stanceLinks} = state;
        yield {owner, distinctNeighbors: neighbors.size, incidentEdges, stanceLinks};
      }
    }
    pending = next;
  }
}

// Don't use a partial neighborhood or a changed inventory to pick winners.
const scope = "GM: all nodes; score actors";
const counts = {enumerated: 0, read: 0, eligible: 0, scored: 0, absent: 0, empty: 0};
const scores = [];
const checked = new Set();
let stage = "schema";
try {
  const edge = await graph.read({op: "edge_schema", name: stance});
  if (!edge?.rule?.endpoints.actor?.some(pair =>
    pair.targetType === "actor" && !pair.sourceCollection && !pair.targetCollection))
    return mapping("stance", "expected a plain actor to actor edge rule");

  let cursor, revision;
  do {
    stage = "inventory";
    const page = await graph.inventory(cursor);
    revision ??= page.revision;
    if (page.revision !== revision) throw new Error("changed");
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
        if (problem) return {...problem, id};
        checked.add(schema_name);
        stage = "node";
      }

      // Absent means no recorded items, not proof that none exist.
      const items = Object.hasOwn(properties, collection) ? properties[collection] : undefined;
      if (items !== undefined && !Array.isArray(items))
        return {...mapping("collection", "expected an array"), id};
      const recorded = items === undefined ? "absent" : items.length ? "present" : "empty";
      if (recorded !== "present") counts[recorded]++;
      let liveSituations = 0;
      for (const item of items ?? []) {
        if (typeof item?.[topic] !== "string" || !item[topic].trim())
          return {...mapping("topic", "missing item text"), id};
        if (item[lifecycle] === live) liveSituations++;
        else if (item[lifecycle] !== retired)
          return {...mapping("lifecycle", "missing or unknown state; check live and retired"), id};
      }
      actors.push({id, name, recorded, liveSituations});
    }

    stage = "links";
    for await (const links of countLinks(actors, stance, filters)) {
      const {owner, distinctNeighbors, incidentEdges, stanceLinks} = links;
      const score = distinctNeighbors + 2 * stanceLinks + 3 * owner.liveSituations;
      scores.push({...owner, distinctNeighbors, incidentEdges, stanceLinks, score});
      counts.scored++;
    }
    cursor = page.next_cursor;
  } while (cursor !== null);
  if (!counts.eligible) {
    stage = "schema";
    const problem = await checkActor();
    if (problem) return problem;
  }
  stage = "inventory";
  if ((await graph.inventory()).revision !== revision) throw new Error("changed");
} catch (error) {
  return {scope, filters, counts, complete: false, stage, reason: String(error),
    restart: "Discard partial totals and restart"};
}

const compare = (a, b) => a < b ? -1 : a > b ? 1 : 0;
scores.sort((a, b) => b.score - a.score || compare(a.name, b.name) || compare(a.id, b.id));
return {scope, filters, counts, complete: true, top: scores.slice(0, 5)};
