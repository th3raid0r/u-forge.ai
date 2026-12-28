// Saved macro body. GM reads, not a character's viewpoint.
function mapping(concept, reason) {
  return {complete: false, concept, reason, request: "Map " + concept + " in params"};
}
for (const concept of ["collection", "topic", "lifecycle", "live", "retired", "stance"]) {
  const value = params[concept];
  if (Array.isArray(value) && value.length > 1) return mapping(concept, "ambiguous");
  if (typeof value !== "string" || !value.trim()) return mapping(concept, "expected one name");
}
const {collection, topic, lifecycle, live, retired, stance} = params;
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

const invalid = await checkActor();
if (invalid) return invalid;
const edge = await graph.read({op: "edge_schema", name: stance});
if (!edge?.rule?.endpoints.actor?.some(pair =>
  pair.targetType === "actor" && !pair.sourceCollection && !pair.targetCollection))
  return mapping("stance", "expected a plain actor to actor edge rule");
return {preflight: true};
