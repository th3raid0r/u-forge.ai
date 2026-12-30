// Generic, local help. Discovery never consults the world.
((tools, graph, macros) => {
    const ref = "ref = UUID string, node, search hit, candidate or unique resolve result with id.";
    const page = "Follow next_offset until null (32 rows/page, separate reads).";
    const receipt = "One object per call → {operation_id,node_id,edges,replayed}. Refusals throw.";
    const search = "GM plain text results or no-match text, not JSON. query: string, limit: optional count. For structured hits use graph.search.";
    const batch = "Up to 32 refs in input order, duplicates kept. Each row: {id,value} (null value if missing) or {id,error} (null id if malformed UUID). Check every row. " + ref;
    const docs = {
        inventory: {
            task: "GM read: discover the universe, list all nodes without a query, including isolates",
            args: "cursor?",
            returns: "{items:[{id,name,object_type}],next_cursor,revision}. UUID order, 32 per page. Start without a cursor, pass next_cursor unchanged until null. Restart on error or revision change. Not viewpoint evidence. See help('example.coverage') for a full scan.",
            example: `const page = await graph.inventory();
return {sample: page.items.slice(0, 3), more: page.items.length > 3 || page.next_cursor !== null};`
        },
        inventoryPages: {
            task: "GM read: visit every inventory page, including isolates",
            args: "visit",
            returns: "Await visit(page) for each graph.inventory page. Return false from visit to stop (result false). True only after exhaustion and a final revision check. Restart on error, including repeated cursor or changed revision.",
            example: `let actors = 0;
try {
  const exhaustive = await graph.inventoryPages(page => {
    for (const row of page.items) if (row.object_type === 'actor') actors++;
  });
  return {actors, exhaustive};
} catch (error) {
  return {actors, exhaustive:false, restart:String(error)};
}`
        },
        resolve: {
            task: "GM lookup: resolve a full name before a join, search after a missing exact match or clarify ambiguity",
            args: "name, offset = 0",
            returns: `{outcome:'missing'|'ambiguous'|'unique', candidates:{items:[{id,object_type}],next_offset}}. Outcome spans all pages. Only unique with a candidate here has .id. ${page} A miss is not absence. Search hits are suggestions, not exact matches. Pass a confirmed hit to graph.node(hit). Exceptions are failed execution, not empty results.`,
            example: `const name = 'Mara';
const exact = await graph.resolve(name);
if (exact.id) return exact;
if (exact.outcome === 'ambiguous') return {exact, ask:'Which candidate?'};
const {hits,outcomes,coverage} = await graph.search({mode:'fts',query:name,limit:3});
const result = {exact, fts:outcomes.fts.status, coverage};
if (result.fts !== 'applied') return result;
if (!hits.length) return {...result, search:coverage.fts.count === 0 ? 'no matches' : 'evidence unavailable'};
const candidates = hits.map(({id,name,object_type}) => ({id,name,object_type}));
return {...result, candidates, ask:'Confirm the full name if unclear.'};`
        },
        node: {
            task: "GM read: fetch a node's properties by ID; count distinct matches with examples",
            args: "ref",
            returns: `{id,name,object_type,schema_name,properties,version,...} or null if missing. ${ref}`,
            example: `const event = await graph.resolve('The Night Shift Strike');
if (!event.id) return event;
const seen = new Set(), sourceIds = {};
let count = 0, offset = 0;
do {
  const page = await graph.related(event, offset);
  if (!page) return {incomplete: 'Event missing'};
  for (const edge of page.items) {
    if (edge.edge_type !== 'involves' || edge.from !== event.id || seen.has(edge.to)) continue;
    seen.add(edge.to);
    const node = await graph.node(edge.to);
    if (!node) return {incomplete: 'Participant missing'};
    if (node.object_type !== 'actor') continue;
    count++;
    if (count <= 2) sourceIds[count + '. ' + node.name] = node.id;
  }
  offset = page.next_offset;
} while (offset !== null);
return {count, sourceIds};`
        },
        nodes: {
            task: "GM batch read: selected node properties for multiple IDs",
            args: "refs, properties = []",
            returns: `${batch} value: {name,object_type,schema_name,properties}. Select literal property keys; absent keys stay absent. For full facts, versions or graph.items use graph.node(row.id).`,
            example: `const sample = (await graph.inventory()).items.slice(0, 3);
const rows = await graph.nodes(sample, ['role']);
return rows.map(({id,value,error}) => value ? {id, name:value.name, role:value.properties.role} : {id, error:error ?? 'missing'});`
        },
        items: {
            task: "GM read: keyed collection (node array), not a relationship type (use graph.related for edges)",
            args: "ref, collection",
            returns: `[{id,anchor:{collection,key},value}] including retired items. id is owner UUID. Empty for absent declared collection, null for missing owner, throws for unknown keyed collection. ${ref}`,
            example: `const h = await graph.resolve('Rhea Olos');
return h.id ? await graph.items(h, 'objectives') : h;`
        },
        related: {
            task: "GM read: follow relationship edges, join anchored links",
            args: "ref, offset = 0",
            returns: `{items:[{from,to,edge_type,from_anchor?,to_anchor?,weight,metadata,version,direction:'in'|'out'|'self',other}],next_offset} or null if missing. Anchors are {collection,key}. graph.node(edge.other) fetches the opposite UUID. ${ref} ${page}`,
            example: `const actor = await graph.resolve('Rhea Olos'), recipient = await graph.resolve('Bren Kada');
if (!actor.id || !recipient.id) return {actor, recipient};
const items = await graph.items(actor, 'secrets');
if (!items) return null;
const matches = [];
let offset = 0;
do {
  const page = await graph.related(actor, offset);
  if (!page) return null;
  for (const e of page.items) {
    if (e.direction !== 'out' || e.edge_type !== 'shared_with' || e.to !== recipient.id || !e.from_anchor) continue;
    const item = items.find(i => i.id === e.from && i.anchor.collection === e.from_anchor.collection && i.anchor.key === e.from_anchor.key);
    if (item) matches.push({actor:e.from, key:item.anchor.key, title:item.value.title,
      fact:item.value.fact, target:e.to, message:e.metadata.message});
  }
  offset = page.next_offset;
} while (offset !== null);
return matches;`
        },
        relatedPages: {
            task: "GM read: count matching relationships across pages for one owner",
            args: "ref, visit",
            returns: `Await visit(page) for each graph.related page. Return false from visit to stop immediately (result false); true result only on exhaustion. Missing owner, invalid offset or failed read throws. ${ref}`,
            example: `const actor = await graph.resolve('Rhea Olos');
if (!actor.id) return actor;
let outgoing = 0;
try {
  const complete = await graph.relatedPages(actor, page => {
    for (const edge of page.items) if (edge.direction === 'out') outgoing++;
  });
  return {outgoing, complete};
} catch (error) {
  return {outgoing, complete:false, reason:String(error)};
}`
        },
        relatedManyPages: {
            task: "GM batch read: visit relationship pages for each input, retain complete counts",
            args: "refs, visit, {edge_type?, direction?} = {}",
            returns: "Up to 32 refs from offset zero. Await visit(page,index,id) for each successful page, including empty filtered pages. Original input index; null next_offset finishes that input. Return false to stop all. Result {complete,stopped,errors:[{index,id,offset,error}]}; missing owners and failed reads are errors. Visitor errors throw.",
            example: `const sample = (await graph.inventory()).items.slice(0, 3);
const counts = sample.map(() => 0), finished = [];
const status = await graph.relatedManyPages(sample, (page, index, id) => {
  counts[index] += page.items.length;
  if (page.next_offset === null) finished.push({id, outgoing:counts[index]});
}, {direction:'out'});
return {scope:'sample', finished, status};`
        },
        relatedMany: {
            task: "GM batch read: relationship edges for multiple IDs with per-owner pages",
            args: "refs, {edge_type?, direction?} = {}",
            returns: `${batch} value: graph.related page. Continue each owner with {id,offset:value.next_offset}. Filters match exact edge_type and direction ('in','out','self') AFTER paging; even empty items may have more. ${page}`,
            example: `const sample = (await graph.inventory()).items.slice(0, 3);
const rows = await graph.relatedMany(sample, {direction:'out'});
return rows.map(({id,value,error}) => value
  ? {id, outgoingOnPage:value.items.length, next_offset:value.next_offset}
  : {id, error:error ?? 'missing'});`
        },
        read: {
            task: "GM read: active universe schema definitions or raw graph records",
            args: "args",
            returns: `{op:'stats'} → {nodes,relationships}. {op:'inventory',cursor?} → graph.inventory page (next_cursor, not an offset). {op:'object_schema',name,schema?} (type and optional schema_name) or {op:'edge_schema',name} → definition or null. {op:'exact',name,offset?} → resolve result without top-level id. {op:'node',id} → node or null. {op:'edges',id,offset?} → related page without direction/other or null. {op:'nodes',ids,properties?} → graph.nodes rows. {op:'edges_many',inputs:[{id,offset?}]} → graph.relatedMany rows without direction/other or filters. Up to 32 per batch. id: UUID. ${page}`,
            example: `return await graph.read({op:'edge_schema', name:'targets'});`
        },
        viewpoint: {
            task: "Projected evidence: personal knowledge, speech and relationships",
            args: "{viewpoint_id, subject_id?, offset?, limit?}",
            returns: "One object with UUIDs, offset starts at 0, positive limit. Omit subject_id for all available evidence, including public background beyond direct connections. Background does not prove involvement. {records:[{kind,cue,...}],next_offset}; identity, property, relationship or speech (message, when). Empty if no visible evidence. Follow next_offset until null. Do not supplement with GM facts.",
            example: `const sender = await graph.resolve('Rhea Olos'), viewer = await graph.resolve('Bren Kada');
if (!sender.id || !viewer.id) return {sender, viewer};
return await graph.viewpoint({viewpoint_id:viewer.id, subject_id:sender.id});`
        },
        upsert_node: {
            task: "Edit: create or update a node",
            args: "{name, object_type, properties?, node_id?}",
            returns: `Use active type and a property object. Supply node_id UUID to update; omitted keys are kept. ${receipt}`,
            example: `const h = await graph.resolve('North Gate');
return h.outcome === 'missing' ? await graph.upsert_node({name:'North Gate',object_type:'place'}) : h;`
        },
        upsert_edge: {
            task: "Edit: create or update a plain relationship link; repair a missing link after committed creates",
            args: "{source, target, edge_type, weight?, metadata?}",
            returns: `Endpoints: UUIDs or unique exact names. Use a declared directed relationship, weight 0–1 (default 1). Metadata is a complete string map of declared fields; omit it to keep existing metadata. For anchors use graph.edit. ${receipt}`,
            example: `const a = await graph.resolve('Mara'), f = await graph.resolve('Guild');
if (!a.id || !f.id) return {a,f};
async function membership() {
  let link;
  await graph.relatedPages(a, page => {
    link = page.items.find(e => e.direction === 'out' && e.to === f.id &&
      e.edge_type === 'member_of' && !e.from_anchor && !e.to_anchor);
    if (link) return false;
  });
  return link;
}
const existing = await membership();
if (existing) return {existing};
await graph.upsert_edge({source:a.id,target:f.id,edge_type:'member_of',weight:0.75,metadata:{role:'Archivist'}});
return {saved:await membership() ?? null};`
        },
        edit: {
            task: "Edit: patch or replace properties, set or reset property visibility (public/private), link, update, unlink or move an anchored relationship",
            args: "args",
            returns: `${receipt} Copy version from the node or edge. {op:'patch',id,version,path,value} replaces an existing JSON Pointer relative to properties. {op:'replace',id,version,properties} replaces all properties. {op:'visibility',id,version,property:'objectives',value:'private'} sets one declared top-level property on this node to 'public' or 'private'; use 'default' to remove its override even after Clear Schema. Read visibility_overrides on graph.node (omitted when empty). {op:'link',edge,weight?,metadata?} creates only. {op:'update',edge,version,weight?,metadata?} changes an existing link, not by ID. From a graph.related row e use edge={edge_type:e.edge_type,from:{id:e.from,anchor:e.from_anchor??null},to:{id:e.to,anchor:e.to_anchor??null}}, version:e.version and metadata:{...e.metadata,...changes}. {op:'unlink',edge,version} removes it. {op:'move',edge,version,to,metadata?} changes target. edge={from,to,edge_type}; each endpoint {id:UUID,anchor:null or {collection,key}}. Weight 0–1. Metadata is a complete string map; omitted preserves it, required to move disclosures.`,
            example: `const h = await graph.resolve('Mara');
if (!h.id) return h;
const n = await graph.node(h);
const i = n?.properties.objectives?.findIndex(o => o.id === 'repair');
if (i >= 0) return await graph.edit({op:'patch',id:n.id,version:n.version,path:'/objectives/'+i+'/progress',value:1});`
        },
        search: {
            task: "GM structured search: FTS keywords, semantic concepts or hybrid; ranked hits and matched chunks",
            args: "{mode:'fts'|'semantic'|'hybrid', query, limit?, alpha? (hybrid only), rerank? (hybrid only)}",
            returns: "{scope:'graph',query_id,query,requested,generation_slot_fallback,outcomes,coverage,hits}. GM only, not viewpoint evidence. " +
                "Each hit has id, name, object_type, schema_name, handle, query_id, rank (1-based), rrf_score, rerank_score and matched_chunks (id, content with paths, zero-based lane ranks, scores/distances when available). Pass it to graph.node(hit). " +
                "Check outcomes.{fts,standard_semantic,high_quality_semantic,reranking}.status: applied, intentionally_skipped, unavailable or failed. Semantic uses vectors only. Hybrid can retain keyword results when vectors are unavailable. " +
                "An empty applied lane has coverage[lane].count=0; null means no usable response. Check lane and nodes windows: end is exhausted, truncated or at_limit (possibly more). Check coverage.missing_nodes. Invalid calls throw. See help('example.search') to merge by ID.",
            example: `return await graph.search({mode:'fts',query:'Rhea Olos'});`
        },
        search_fts: {task: "GM text search: keyword or phrase", args: "{query, limit?}", returns: search},
        search_semantic: {task: "GM text search: similar concepts", args: "{query, limit?}", returns: search},
        search_hybrid: {
            task: "GM text search: combine keywords and meaning",
            args: "{query, limit?, alpha?, rerank?}",
            returns: search + " alpha: 0–1, rerank: boolean."
        }
    };

    // Enumerate the actual bindings, not the documentation keys or arbitrary
    // proxy properties. Raw counterparts take the same args but return text.
    const entries = new Map();
    for (const [prefix, surface] of Object.entries({graph, tools})) {
        for (const key of Object.keys(surface)) {
            const name = `${prefix}.${key}`;
            const doc = docs[key];
            if (!doc) {
                entries.set(name, {task: "No details available"});
                continue;
            }
            const raw = prefix === "tools" && Object.hasOwn(graph, key);
            entries.set(name, {
                task: raw ? `JSON text: see graph.${key}` : doc.task,
                signature: `${name}(${doc.args})`,
                returns: (raw ? "JSON text encoding: " : "") + doc.returns,
                example: doc.example?.replace(`graph.${key}(`, `${name}(`) ?? `return await ${name}({query:'Rhea Olos', limit:3});`
            });
        }
    }
    if (tools.list_documents) {
        const pdf = {
            task: "Document library: list editions, search one book by Words, Meaning or Best Match, cite passages",
            signature: "await documents.list(); await documents.fts({document_id,query,limit?}); await documents.semantic({document_id,query,limit?}); await documents.hybrid({document_id,query,limit?,alpha?,rerank?})",
            returns: "List → [{source:{document_id,revision},title,format,current,coverage}]. Search current editions only. " +
                "Each read → {scope:'documents',query_id,requested,outcomes,fts,standard_semantic,high_quality_semantic,selected,editions,semantic_coverage,hits}. " +
                "Only applied stages have a window {count,limit,end}. Check outcomes and indexed counts. Semantic uses Standard and eligible HQ, falling back to Words on failure or unavailability. Hybrid uses saved settings; explicit alpha:1 excludes Words. " +
                "Cite title, revision and passage (source,item_ref,headings,text,table, PDF regions.page_no or location: markdown_bytes, record, or sheet with one-based row and first_column); never graph IDs. See help('example.pdf').",
            example: "return await documents.list();"
        };
        entries.set("pdf", pdf);
        entries.set("tools.list_documents", {task:"JSON text: see help('pdf')"});
        entries.set("tools.search_documents", {task:"JSON text: see help('pdf'); mode:'fts'|'semantic'|'hybrid'"});
        entries.set("example.pdf", {
            task: "Document roll lookup: retain completed hits and report incomplete books",
            example: `const hits = [], incomplete = [];
let remaining = 126; // Fresh script: 128 starts less bootstrap and list.
for (const {source, title} of (await documents.list()).filter(e => e.current)) {
  const book = {source, title};
  if (remaining-- <= 0) { incomplete.push({...book, error:'not searched'}); continue; }
  try {
    const r = await documents.fts({document_id:source.document_id, query:'Roll d100 73'});
    const edition = r.editions.find(e => e.current);
    if (edition?.source.revision !== source.revision) throw Error('edition changed');
    for (const {passage:p} of r.hits) {
      hits.push({...book, item:p.item_ref, location:p.location, pages:p.regions.map(x=>x.page_no), headings:p.headings, text:p.text, table:p.table});
    }
    const c = edition.coverage;
    if (r.fts?.end !== 'exhausted' || r.selected.end !== 'exhausted' ||
        !c?.passage_count || c.issues.length || (!c.unpaged && (!c.pages_done || c.pages_done !== c.pages_selected)))
      incomplete.push(book);
  } catch (error) { incomplete.push({...book, error:String(error)}); }
}
return {hits, incomplete, scope:'listed current editions'};`
        });
    }
    entries.set("example.search", {
        task: "GM structured search: merge overlapping FTS, semantic and hybrid hits by ID with ranks and query provenance",
        example: `const queries = [], byId = new Map();
for (const [mode,query] of [['fts','Rhea'],['semantic','Rhea'],['hybrid','Olos']]) {
  const {hits, ...request} = await graph.search({mode,query,limit:3});
  queries.push(request); // Keep outcomes and coverage even when there are no hits.
  for (const hit of hits) {
    const {id,name,object_type,query_id,rank} = hit;
    if (!byId.has(id)) {
      const node = await graph.node(hit);
      byId.set(id, {id,name,object_type,missing:!node,
        description:node?.properties.description, matches:[]});
    }
    byId.get(id).matches.push({query_id,rank});
  }
}
return {queries,records:[...byId.values()]};`
    });
    entries.set("example.coverage", {
        task: "GM inventory: scan all nodes, report coverage and incomplete actor scores",
        example: `// GM scan. Example score: incident link count per actor.
const omitted = {missing:0, readFailed:0, notActor:0, linksIncomplete:0};
const report = {scope:'GM: all nodes; score actors', enumerated:0, read:0,
  eligible:0, scored:0, incidentTotal:0, omitted, exhaustive:false, complete:false};
try {
  report.exhaustive = await graph.inventoryPages(async page => {
    for (const row of page.items) {
      report.enumerated++;
      let node;
      try { node = await graph.node(row); }
      catch { omitted.readFailed++; continue; }
      if (!node) { omitted.missing++; continue; }
      report.read++;
      if (node.object_type !== 'actor') { omitted.notActor++; continue; }
      report.eligible++;
      let count = 0;
      try {
        await graph.relatedPages(node, links => { count += links.items.length; });
      } catch { omitted.linksIncomplete++; continue; }
      report.scored++;
      report.incidentTotal += count;
    }
  });
  report.complete = report.exhaustive && report.read === report.enumerated && report.scored === report.eligible;
} catch {
  report.restart = 'Inventory interrupted or changed; discard partial totals and restart';
}
return report;`
    });
    entries.set("example.join", {
        task: "Join keyed objectives to target edges and include retired items",
        example: `const actor = await graph.resolve('Mara'), place = await graph.resolve('Harbor');
if (!actor.id || !place.id) return {actor, place};
const sourceIds = {Mara:actor.id, Harbor:place.id};
const rows = await graph.items(actor, 'objectives');
if (!rows) return null;
const fact = r => ({key:r.anchor.key, aim:r.value.aim, progress:r.value.progress, threshold:r.value.threshold});
const targets = [];
let offset = 0;
do {
  const page = await graph.related(actor, offset);
  if (!page) return null;
  for (const e of page.items) {
    if (e.edge_type !== 'targets' || e.to !== place.id) continue;
    const row = rows.find(r => r.id === e.from && r.anchor.collection === e.from_anchor?.collection && r.anchor.key === e.from_anchor.key);
    if (row) targets.push(fact(row));
  }
  offset = page.next_offset;
} while (offset !== null);
const retired = rows.filter(r => r.value.retired).map(fact);
return {sourceIds, targets, retired};`
    });
    if (graph.upsert_node && graph.upsert_edge) entries.set("example.batch", {
        task: "Create numbered records, link and verify them",
        example: `const place = await graph.upsert_node({name:'Harbor',object_type:'place'});
const target = place.node_id;
if ((await graph.node(target))?.name !== 'Harbor') return {check:target};
let verified = 0;
for (let i = 1; i <= 3; i++) {
  const name = 'Guard ' + String(i).padStart(2,'0');
  const person = await graph.upsert_node({name,object_type:'actor'});
  const source = person.node_id;
  await graph.upsert_edge({source,target,edge_type:'located_at'});
  const page = await graph.related(source, 0);
  if ((await graph.node(source))?.name !== name ||
      !page?.items.some(e => e.edge_type === 'located_at' && e.to === target)) return {verified,check:name};
  verified++;
}
return {verified};`
    });
    if (graph.upsert_node && graph.edit) entries.set("example.disclosure", {
        task: "Add a secret and share only quoted speech",
        example: `const a = await graph.resolve('Mara'), b = await graph.resolve('Siv');
if (!a.id || !b.id) return {a,b};
const n = await graph.node(a), key = 'tunnel';
const secrets = n.properties.secrets ?? [];
if (secrets.some(s => s.id === key)) return 'Inspect existing key';
await graph.upsert_node({node_id:n.id,name:n.name,object_type:n.object_type,
  properties:{secrets:[...secrets,{id:key,fact:'The miller listens through the tunnel.'}]}});
await graph.edit({op:'link',edge:{from:{id:a.id,anchor:{collection:'secrets',key}},
  to:{id:b.id,anchor:null},edge_type:'shared_with'},metadata:{message:'The tunnel is not private.'}});
return await graph.viewpoint({viewpoint_id:b.id,subject_id:a.id});`
    });
    for (const {name, description, params, code} of macros) {
        const args = Object.keys(params).length ? ", " + JSON.stringify(params) : "";
        const signature = `macro(${JSON.stringify(name)}${args})`;
        entries.set("macro." + name, {
            task: description, signature, params, code,
            example: `return await ${signature};`
        });
    }
    // Snapshot the host catalog before the guest runs. Report only catalog
    // positions, not the query, returned object or combinations of matches.
    const catalog = [...entries].map(([name, doc]) => ({
        name, doc, key: name.toLowerCase(), summary: `${name} ${doc.task}`.toLowerCase()
    }));
    return (query = "") => {
        const q = query.trim().toLowerCase();
        // trim recognizes the same JS whitespace as the old RegExp tokenizer.
        const words = [];
        let word = "";
        for (const ch of q) {
            if (ch.trim()) word += ch;
            else if (word) {
                words.push(word);
                word = "";
            }
        }
        if (word) words.push(word);
        for (let i = 0; i < catalog.length; i++) {
            if (catalog[i].key === q) {
                discover("detail-" + i);
                return catalog[i].doc;
            }
        }
        const matches = {};
        for (let i = 0; i < catalog.length; i++) {
            const {name, doc, summary} = catalog[i];
            if (words.every(word => summary.includes(word))) {
                discover(words.length ? "match-" + i : "index");
                matches[name] = doc.task;
            }
        }
        if (Object.keys(matches).length) return matches;
        return {hint: "No match. Try a keyword or pass one full name to help().", alternatives: [...entries.keys()]};
    };
})
