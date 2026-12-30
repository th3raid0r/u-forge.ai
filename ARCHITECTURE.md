# Architecture

A universe is a SQLite graph with its own definitions. **Editing, layout and
keyword search must work without a model, server or environment override.**
The [starter](docs/u-forge-default.md) supplies game vocabulary. Core understands
keys, visibility and cardinality; it doesn't decide whether a rumor is true.

## Ownership

- [u-forge-core](crates/u-forge-core/src/lib.rs) owns the synchronous
  `KnowledgeGraph` facade, schema compiler, storage and ingestion. Search
  combines graph reads with optional inference. Providers and queues live
  outside the graph. Lemonade manages models and engines; u-forge selects
  eligible routes, admits work and checks what may enter an index.
- [u-forge](crates/u-forge/src/) owns the GPUI desktop, runtime lifetime and
  settings. It composes core with [u-forge-graph-view](crates/u-forge-graph-view/src/)
  for snapshots, layout and spatial queries, and [u-forge-agent](crates/u-forge-agent/src/)
  for embedded Pi conversations. Neither library depends on the desktop.
- [u-forge-author](docs/scratch-authoring.md) adapts core to a development
  CLI and stdio MCP. It doesn't run inside the app or grant the Assistant
  file access. Workspace Rust APIs aren't a published SDK.

## Opening and upgrading a universe

The [desktop picker](crates/u-forge/src/app_view/desktop.rs) lists
[profile bookmarks](crates/u-forge/src/startup/worlds.rs) without opening
graphs. A new setup uses its own directory. Reopening uses
`KnowledgeGraph::open_existing`: no directory creation, SQLite CREATE or
empty baseline initialization. Construct the graph, dock state, avatars
and Assistant history for the same directory. Settings remain profile-wide.

`KnowledgeGraph::new` takes a **directory** containing `knowledge.db`.
[Checkpoint before opening older data](docs/graph-checkpoint.md). The opener
can upgrade the file. An empty database starts at the frozen baseline.
An existing `user_version=0` must match the complete v0.1.1 (`31acc767`)
or development (`35eac3e`) catalog. The latter has a pending-index journal;
retain its tickets, otherwise create the journal empty.

[Ordered migrations](crates/u-forge-core/src/graph/storage/migrations.rs)
commit together. Step 1 isn't a supported on-disk version. Versions 2–4
resume after chunk identity, mutation receipts or endpoint selectors,
respectively. Version 5 adds empty local visibility maps. Version 6 assigns
[ordinary citation handles](crates/u-forge-core/src/graph/citations.rs) in UUID
order from the existing type and name, without editing facts. Preserve chunk
rowids and copy old edges as plain links; never infer selectors from metadata.
Check both vector tables against **stored** widths. Unknown layouts, partial
catalogs, inconsistent widths or unreadable definitions stop opening. Opening
doesn't rebuild indexes, resize lanes or replay pending edits.

### Ordinary citation handles

A handle belongs to the persisted `world_id`, not the directory. New nodes
reserve a spelling such as `place:echo-north` in the node transaction. Use
lowercase alphanumeric words from the initial type and name, joined with
hyphens; use `node` and `unnamed` for empty parts. Try `-2`, `-3`, … on
collision. Renames and retyping do not change it. Deleting a node, including
via Clear Data or Clear All, nulls the reference but keeps its spelling
reserved, even if an import later supplies the same UUID. Checkpoints preserve
this history. Handoffs create facts in the destination universe, not a copy of
the source's citation namespace.

Pass the originating universe UUID to `KnowledgeGraph::citation_handle` and
`resolve_citation_handle`. Resolution is exact and returns a UUID, not a
permission to read it. A missing or retired handle or a different universe
returns no match. Don't substitute the active universe for unknown provenance.

[Chat history](crates/u-forge/src/chat_history.rs) stores the graph's UUID on
new sessions, never a path. Older sessions keep a null origin. A saved User
or Macro mutation run identifies only that turn, up to the next prompt.
An unbound legacy turn, conflicting origins or a foreign universe leave the
reference readable without a link. Starting a new chat uses the open universe.

Ordinary [search](crates/u-forge-agent/src/tools/search.rs) puts a marker such
as `[cite: place:echo-north-2]` beside the UUID and matched evidence. Viewpoint
supplies `handle` on projected identities only. Cite the exact handle inline
as `[Echo North](cite:place:echo-north-2)`. For UUID-only evidence use
`[Echo North](id:UUID)` with the actual record UUID. UUIDs remain the arguments
for tools. Script reads and `sourceIds` use their own existing format.

[Assistant citations](crates/u-forge/src/chat_panel/citations.rs) preserve the
universe and exact handle alongside each cited UUID, including collapsed tool
results. Kit parses the Markdown destinations before pinning, even for answers
not yet on screen. The dock links only bound targets and keeps named links
below the answer for older `[cite: …]` and `[id: …]` markers and script sources
not already linked inline. Unavailable links keep their label; reopening never
retries a captured miss. Copy keeps the original text.
For attributable legacy UUIDs, pin the first matching universe's mapping on load;
old transcripts have no incarnation information from before that lookup.
Never rebind an unavailable ID on a later save. Resolve again at activation
and require the same UUID in the visible graph snapshot before opening Details.

## Editing facts

Use [GraphEdit](crates/u-forge-core/src/graph/edit.rs), not raw storage, for
interactive writes. `begin_patch` captures the node, incident edges and
ontology before editing. Full values are revisions; timestamps can collide.
A create requires an absent ID. A patch protects the original node and each
submitted edge key, including expected absence. Omitted edges aren't deletes.

An edge key is **source UUID + optional selector, label, target UUID + optional
selector**. [Selectors](.rulesdir/schema-system.mdc#anchors) distinguish two
objectives on the same actor. Weight, metadata and reverse display text don't
participate. Edit from either end without reversing storage. A payload update
keeps the key. Replacing a key requires an explicit remove and put together;
a triple-only delete addresses just the plain link.

Acquire the ontology before SQLite. Under the writer reservation, recheck the
persisted definitions and baseline, validate retained selectors against current
rows (including concurrent additions), and enforce cardinality on the **final**
set. Unrelated edits can coexist. An untouched invalid historical edge can
survive an unrelated field edit, but retyping must account for every retained
edge. Show the original evidence; never silently discard it.

Commit under the cancellation permit, then publish `GraphChange`. Cancellation
cannot undo a commit. Start the next draft from the returned receipt, not a
later read. Details keeps one draft per editing tab, including incoming edits;
only a successful save cleans or closes it. A stale draft needs reconciliation,
not an automatic retry. Preserve dependent rows with update-on-conflict:
SQLite `REPLACE` on a node would cascade through its links and chunks.

## Changing the rules

An `EffectiveOntology` is an immutable view of **all** persisted definitions.
Explicit object bindings never fall back. Unbound types and edge labels take
the first defining namespace: `imported_schemas`, `default`, then lexical order.
Never union fields from competing bindings. Capture one view per draft, import
or Assistant run; enforce the [selected contract](.rulesdir/schema-system.mdc)
again at write time. A release ID alone can't detect other namespace changes.

**Import Schema** with a folder or snapshot previews replacement of `imported_schemas` and removal of
the `default` placeholder together. Review collisions, changed bindings and
incompatible facts. Correct conflicts explicitly and preview again. **Clear
Schema** removes rules, not lore; **Clear Data** keeps rules. **Preview previous**
is session-only and tests the prior definitions against today's facts. It
doesn't undo intervening edits.

[Activation](crates/u-forge-core/src/graph/activation.rs) retains values, not
an open transaction. Approval rechecks the view, persisted definitions and
all node and edge values in an immediate transaction. Apply the delta, verify
readback, commit, then publish the view and notify observers. Reopen independent
handles; their caches and subscriptions aren't shared. Two operations use this
same boundary for more than definitions:

- Universe creation can seed the [demo or an explicitly chosen handoff](docs/world-handoff.md)
  after rechecking a fresh universe. Rules, icons and facts commit together.
- A [declared migration](docs/ontology-packages.md#declared-migrations) can
  repair facts under explicit approval. Select the target release file in
  **Import Schema** to review that chain. Snapshot import cannot repair facts.

[Desktop JSONL](.rulesdir/json-data-formats.mdc) is a separate, name-matching,
partially recoverable exchange. It isn't a transaction over the whole file.

## From commit to search

A saved fact can be missing from search. Connection-local [writer triggers](crates/u-forge-core/src/graph/projection/writers.sql)
commit random tickets in `pending_import_index` with the edit. Link changes
dirty both surviving endpoints; renames also dirty neighbors whose documents
quote the name. External SQL writers bypass this contract.

`refresh_search` replays tickets without inference. Desktop startup runs it
before building the snapshot. Details tries small edits inline and schedules
larger work. Retry projection, **not the edit**, after failure. The
[projector](crates/u-forge-core/src/graph/projection.rs) snapshots text, chunks,
ownership and ticket, splits outside the lock, then rechecks before publishing
and consuming the matching ticket atomically. A superseding edit can need
another pass. Paging bounds documents per transaction, not bytes per document.

Only `projection_slot` proves ownership. Preserve independent notes and
unmarked historical chunks even when their text looks generated. This can
retain stale terms. Preserve unchanged slots and integer rowids: FTS5 and both
vector tables reference them. Triggers maintain FTS and invalidate vectors on
content change or deletion. Don't write FTS directly or replace chunk rows.

Generated text cites properties by JSON Pointer and links by directed ID path
with selectors. Underscore keys aren't indexed; **fictional privacy isn't a
search filter**. The projection revision binds rendering, splitting, ordinary
`o200k_harmony` token counts and the 1,024-token cap (128 reserved for long
continuation citations). On first refresh, queue pre-versioned owned output.
The paths-v2 bindings for tiktoken-rs 0.12.0 and 0.12.1 are compatible:
the Harmony vocabulary and ordinary merge rules are unchanged. Existing
0.12.0 indexes keep their binding and need no rebuild; new bindings use
0.12.1. Older builds reject the new binding for publication and enrichment.
Unknown revisions block projection and enrichment. Change pins, golden cases
and replay policy together; don't resplit identical text on dependency drift.

The Search panel, Pi tools, `graph.search` and saved macros resolve
[one request](crates/u-forge-core/src/search/request.rs) from the active
search settings. A send snapshots them before queueing; a standalone macro
takes them at Run. An explicit result count doesn't resize either candidate
pool. Words uses the same node ranking as Best Match, without vectors or
reranking. Meaning and an explicit `alpha: 1` use vectors only. With the
saved Best Match slider at 100% Meaning, an empty vector result can still
fall back to Words.

[Hybrid search](crates/u-forge-core/src/search/pipeline.rs) sanitizes only the
FTS query. It fuses chunk **ranks**, not incomparable native scores. FTS,
standard cosine and high-quality (HQ) cosine contribute weights `1−alpha`,
`alpha` and `alpha × hq_semantic_boost`. Sum by node, hydrate distinct winners
and retain matched chunks separately. Successful reranking replaces that order.
A missing or failed stage leaves other results and a diagnostic. `alpha=1`
excludes keyword fallback; `alpha=0` excludes vector retrieval. Parent
cancellation ends the whole operation.

Equal width doesn't prove [embedding compatibility](docs/embedding-attestation.md).
HQ augments an eligible standard lane; it can't substitute for an incompatible
one. A transient standard query failure needn't discard HQ evidence. Each HQ
hit needs a corresponding standard row.

## Assistant writes and retries

The [ordinary tool set](crates/u-forge-agent/src/tools/validation.rs) offers
keyword, semantic and hybrid search, [viewpoint](.rulesdir/schema-system.mdc#viewpoint),
node upsert and plain-edge upsert. Search is GM context. Viewpoint serializes
only projected facts; never send canvas rows as a viewpoint answer. Tool
argument validation precedes typed dispatch and doesn't replace graph checks.

Before admission, bind a writable turn to the universe, turn UUID, selected ID
and value digest, complete ontology digest and permission. Persist the binding
with the user row before sending. Retry reuses it across restart; an unbound
historical row cannot authorize fresh writes. An explicit UUID never falls
back to a name. A new message starts a new turn.

Pi owns the Assistant loop, sequential tool dispatch, call/result pairing
and continuation. [Forge’s stream adapter](crates/u-forge-agent/src/pi/transport.rs)
maps Pi messages to Chat Completions and streams the replies. Core owns
the actual destination, credentials, admission and wire settlement on every turn.
Usage events count individual completions; a missing report isn't zero usage.

Validated mutations share a zero-based slot
sequence independent of reads and provider IDs. Universe, turn and slot identify
the delivery. Check receipts before live resolution and again under the writer
reservation. Commit intent digest and outcome with the edit. Reusing a slot
for different arguments conflicts. Advance the selected baseline from the
receipt on commit or replay, never from live state. Receipts outlive deleted
subjects. Assistant receipts include handle digests for the subject and link
endpoints from the committing transaction. Use them to verify names and links
even on first delivery: Stop or a delayed observer can see a reused UUID.
A receipt without a matching digest or earlier chat pin proves no target.
Replays don't repeat notifications or indexing. Scratch edits use
[separate request IDs](docs/scratch-authoring.md#lost-replies); a `GraphEdit`
operation ID alone isn't durable deduplication.

[Fit each agent call](crates/u-forge-agent/src/budget/working_set.rs), not the
cumulative conversation. Count the preamble, all schema records, definitions,
history, prompt, framing and generation against the serving model's loaded
window. The ordinary local Assistant uses the matching Lemonade health row's
`recipe_options.ctx_size` in preference to the catalog ceiling. Auto keeps a
larger allocation or requests 65,536 tokens if the reported window is smaller.
An explicit per-registration context in Backend Settings overrides this floor.
Automatic sizing does not change saved settings or direct-chat loads.

A generation ceiling at least as large as the window means “as much as fits”: plan for a response the size of the 10% headroom, then give it any spare
space below pressure. Otherwise plan for the configured generation. After
compaction, cap generation at the remaining space and send exactly that reserve
on this model call, including tool continuations. With no known window, leave
sizing to Lemonade. Below 90%
send the full working set. At or above 90%, try to get back below it; only the
hard window can stop dispatch. Legacy schema and cumulative caps are read for
compatibility but not enforced or written as agent settings.

Compact oldest eligible turns first with a notice. Keep tool calls, IDs, errors,
writes and the current result intact. A completed native search can substitute
a marked list of hits, bindings and chunk IDs for older evidence in the request
only. Unknown formats stay whole. Rank complete schema records by the request
and retained history, then tool results; keep all bindings of a label together
and report omitted counts. Context overflow, an explicit model call limit
and lack of progress are separate typed stops.

### Assistant stopping

Absent `[chat].max_tool_turns` means **Automatic**, not 24. The numeric Rust
interface uses an out-of-range marker for absence; never send, enforce or
serialize that marker. Preserve all saved numbers, including 5 and 24: both
the old template and an unrelated application save could write a default
without recording its origin. **File → Settings… → Assistant → Tool turns**
can remove it or set a limit (including the answer). The active send keeps
its captured limits.

[Progress](crates/u-forge-agent/src/budget/progress.rs) belongs to one Pi send
or retry. Deliver the entire batch before deciding whether to call the model
again. Each new host fact, page of new records, schema discovery, recovered
receipt or actual graph change restores the allowance. Neither fresh receipt
IDs on unchanged edits, a script's own claims, nor reordering the same hits
or changing the query or error text counts. A first miss in each category
allows correction; revisiting a stall spends one repeat per model batch.
Already-seen ordinary evidence spends a repeat immediately. Changing categories
doesn't refund spent repeats. Stop at `[chat.agent].repeated_call_limit`
(default 1); zero additionally blocks consecutive identical valid calls before
dispatch. A stop preserves earlier results and any saves. Follow the reported
tool guidance and check those saves before asking for the remaining work.

## Assistant scripts

In **Application Settings → Assistant**, choose **Assistant mode** and save.
Queued and running turns keep the mode and settings accepted at Send.

- **Chat** looks up the current message in this universe before requesting
  one Pi answer. It uses the Search panel's saved Best Match settings, not
  conversation history as a query. It works with or without model tool support
  on ordinary Lemonade routes, including CPU. It does not use the direct-only
  CPU pilot, search documents, run scripts or edit the graph. Standalone
  **Run** still runs the saved macro.

- **Tool** offers the six ordinary graph tools and, when bound, two document
  tools without loading the script plugin.
- **Hybrid** (default) adds `codemode` when the native Pi plugin is ready.
- **Code** offers only `codemode`, including on continuations. Each message
  requires a successful script before the Assistant answers. A missing
  plugin, direct-chat-only route or skipped call gives an error instead
  of falling back. Tool and Hybrid still allow direct chat without tools.

The shared `[chat]` setting is `assistant_mode = "chat"`, `"tool"`, `"hybrid"` or
`"code"`. Older `force_code_mode = false` and `true` settings load as
Hybrid and Code respectively. Saving application settings writes the new key.

Ask “Why is the Grey Gull still tied up?” Expand **Context used** to see
the ranked excerpts, their sources and what contributed (Words, Meaning or
both). The stage summary distinguishes unavailable, skipped and failed
stages and reports limits. A completed search can return no matches. A
failed lookup with no usable retrieval stage offers Retry without sending
an answer request.

Chat retrieves before taking the generation lease and fits the question,
instructions, conversation, source identities and reply into the direct-sized
window. It omits older history before lower-ranked excerpts. Supplied context
is stored with the prompt for inspection, not replayed as conversation.
Retry repeats a Chat lookup on current records in the original universe, even
after changing modes or reopening the app. Other turns use the saved mode
at Retry. Stop cancels lookup and streaming under the same run.

In Asterion Station, try “Which secret did Rhea Olos reference in her
warning to Bren Kada, and what did she actually say? Check the universe records
and cite the relevant IDs. Don't change anything.” Expand **run_js** to
inspect the program, returned facts and host receipts. Check that the script
uses the anchored disclosure rather than treating every secret as shared.

When scripts are available, the [Code Mode guidance](crates/u-forge-agent/src/code_mode.md)
and saved macro descriptions follow the schema in the budgeted prompt.
Longer worked programs are available from `help('example.join')`,
`help('example.batch')` and `help('example.disclosure')` rather than
repeated on every model call.
The Assistant can reuse a matching macro or write a program. Keep paging,
filtering and intermediate records in JavaScript. Answer from sufficient
evidence; another call can discover an operation, correct an error or fill
a gap. The same [progress checks](#assistant-stopping) apply.

The Assistant can combine reads and edits in one `codemode` execution.
Ask, for example, “Find the Guardian, create Port with
description Harbor, and link the Guardian to Port with protects. Cite IDs.”
This assumes those types and the relationship are declared. The tool
accepts an async function body. Every fresh program has the same `graph`
functions. Await them for **ordinary JS values**. The raw `tools` calls
still return text for compatibility. In particular, `tools.search_fts`,
`tools.search_semantic` and `tools.search_hybrid` return plain search text,
not JSON. For structured GM results use `graph.search` instead. Run the
body in `help('example.search')` to combine three searches by UUID while
keeping each hit's rank and the query that returned it.

### Discover script operations

Inside a script, start with `return help();`. It lists graph helpers and
declared host tools by task, without reading the universe. Search with
`return help('relationship');`, then inspect a full name with
`return help('graph.related');`. Run the returned `example` as the next
script body. In Asterion it follows the anchored `shared_with` edge and
returns the owner ID, secret key, title and recipient ID. An unknown query
returns alternative names. Examples use sample data, not facts about the
open universe; edit examples perform real writes.

To explore a GM universe without names, run the sample in `help('graph.inventory')`.
For an exhaustive scan, run the body in `help('example.coverage')` or save
it as a macro. It counts incident links for actors as an example, not a
default ranking. It reports distinct IDs enumerated, nodes actually read,
eligible actors, actors scored across **all** their link pages and omissions
by reason. `exhaustive` describes inventory only; `complete` also requires
all reads and scores. An interrupted or changed scan requires a restart.
Search hits and walks, even from a well-connected node, are samples.

For a count with examples, inspect `help('graph.node')`. In Asterion the
example follows every outgoing `involves` link from The Night Shift Strike.
It counts three distinct actors (not the faction) and cites two. It keeps
reading after finding the examples, without sending the other records back
to the model. A missing participant makes the count incomplete.

For the active universe's rules, inspect `help('graph.read')` and request the
relevant definition separately, e.g.
`return await graph.read({op:'edge_schema', name:'targets'});`.

### Document evidence in the Assistant

The desktop binds the same [global profile library](crates/u-forge-documents/README.md)
to connected agents and offline macro runs. Group membership belongs to
the document UUID across editions. Subscription overrides in the library
are keyed by the graph's persistent `world_id` and group ID. Only the
default group starts enabled. Management stays global; discovery, Words,
Meaning, Best Match and fallback read the active subscriptions before limiting hits.
Open storage lazily on a blocking worker, never at graph startup.

Neither the catalog nor the passages are part of the system prompt.
Tool and plugin-unavailable Hybrid offer `list_documents`
and `search_documents({query,document_id?,mode?,limit?,alpha?,rerank?})`. Omit
the UUID for all subscribed books. Default mode is `fts`. The saved search
limit (3 by default) applies to the Document Search sidebar, tools and programs.
An explicit limit doesn't resize the candidate pools. Only `hybrid` accepts
`alpha` and `rerank`. Omitted values use the same settings as graph Best Match.

**Index for Meaning** reuses compatible Standard vectors and adds missing HQ
coverage from stored passages. HQ vectors live on the Standard rows; replacing
Standard clears them. Each pass checks the publication, bindings, generations
and inputs before its own commit. Neither import nor search starts a backfill.
Meaning uses compatible Standard and HQ lanes and falls back to Words if
neither can run. Best Match applies the same weighting and fallback as graph
search, fusing by passage rather than aggregating nodes. The ordinary queue
reranks the shortlist. Pi binds both queues to its settled tool pause.

Code and plugin-ready Hybrid use `help('pdf')` instead of paying for two
additional direct definitions. `await documents.list()` includes pending
replacements. For each current edition pass `source.document_id`, query and
optional limit to `documents.fts`, `documents.semantic` or `documents.hybrid`. These return
[passage evidence](crates/u-forge-documents/src/search.rs), not graph hits.
Cite the title, exact revision and item with its quote. Keep PDF page regions;
for other formats use the heading, Markdown byte range, CSV record or worksheet
coordinates. Keep table labels and cells together.
Don't feed a document UUID to graph operations or `sourceIds`.

Standalone **Run** uses the same library profile before answer admission.
Check the actual stage and per-edition counts; unavailable or
failed embeddings can still produce Words results. A zero-count applied
window is different from no window. Check conversion and truncation too.
`help('example.pdf')` returns a roll lookup that retains completed hits and
identifies omissions. It budgets for a fresh program; subtract prior starts
if composing. Reaching Pi's hard limit or Stop can discard the whole return
value. A list and subsequent searches are independent snapshots.
See [how to use a passage in a question](docs/assistant.md#ask-about-a-pdf).

### Save and run universe macros

On a successful **run_js** row, click **Save macro**. Give the script a
unique name and describe what it does (including writes). Replace literals
in the JavaScript with e.g. `params.name`, and enter `{"name":"Rhea Olos"}` in
**params**. **Save** stores the body and JSON defaults in the universe's
`chat_history.db`, keyed by universe ID, independently of conversation history.
Open **Macros** to inspect or edit a script. Neither opening nor saving runs it.

Select **characterBrief** and change the inputs, or **worldReport** for a
no-argument example. **Run** merges inputs over saved defaults for one new
turn, not a model request or a retry. Expand **run_js** to check results,
refusals and committed edits. Review the body first: scripts can write.

In Code Mode, `return help('macro');` lists the library. Inspect
`return help('macro.characterBrief');` for defaults, source and a runnable
example. Every call uses the current graph. Compose the returned value
directly in the same native script, sharing the caller's permissions and limits:

```js
const actor = await macro("characterBrief", {name: "Rhea Olos"});
if (!actor?.id) return actor;
return {actor, links: await graph.related(actor), report: await macro("worldReport")};
```

**Older macros.** Pi’s native JavaScript environment does not support regular
expressions. Saved source is not rewritten. For example, a macro that returns
`params.id.replace(/-/g, '')` fails to run. Open **Macros** and replace that
expression with `params.id.replaceAll('-', '')` to remove the same literal
hyphens. Test the revised body with the same inputs. Patterns that match
more than a fixed string need a different implementation.

### Script graph API

- `await graph.search({mode:'fts', query:'Rhea', limit:3})` returns graph
  evidence, not display text. Modes are `fts`, `semantic` and `hybrid`; only
  hybrid accepts `alpha` and `rerank`. Pass any `hits` entry to `graph.node(hit)`.
  Join on `hit.id`, not name. Keep `hit.query_id` and its one-based `rank`
  with the query's `requested` options. Check `matched_chunks` for original
  paths, zero-based lane ranks, scores and distances.
  Assistant scripts use the configured retrieval queues between settled
  model requests. As in standalone macros, semantic-only searches don't
  substitute keywords. Hybrid can retain keyword matches when vectors
  are unavailable. Check each stage's `outcomes` entry. An applied lane
  with an exhausted zero-count window is empty. Skipped, unavailable and failed lanes have no window.
  Check `coverage` for truncated chunk or node windows, vector windows
  `at_limit` (there may be more) and `missing_nodes`. A rejected call or
  interruption is not an empty result.
- `graph.inventory()` returns `{items:[{id,name,object_type}], next_cursor,
  revision}` in UUID order, up to 32 GM identities including isolates.
  Pass each non-null cursor unchanged to `graph.inventory(cursor)`. Only
  null means exhaustion. Restart on error or a changed revision. The cursor
  is local to the open graph; even index writes can invalidate it. After
  processing the last page, compare a fresh first page's revision with the
  original before combining totals. No transaction spans calls.
- `await graph.inventoryPages(visit)` and `await graph.relatedPages(ref, visit)`
  await `visit(page)` before fetching another page. Return `false` from the
  visitor to stop immediately (result `false`, even on the last page).
  Only exhaustion returns `true`. A missing owner, invalid or repeated
  continuation, failed read or visitor error rejects the call. Inventory
  checks the revision again after the last visit, so do downstream work
  **inside** the visitor. Restart on inventory failure. Relationship reads
  alone do not check for concurrent changes. For a runnable incremental
  count see `help('graph.relatedPages')` or `help('example.coverage')`.
- `graph.resolve(name, offset = 0)` matches an exact name across types.
  Returns `{outcome, candidates: {items: [{id, object_type}], next_offset}}`.
  Outcome is `"missing"`, `"ambiguous"` or `"unique"` across **all** pages.
  Only a unique result with a candidate on this page also has `.id`.
  A **ref** is a UUID string, a unique hit with that ID, a chosen candidate or a node.
- `graph.node(ref)` returns the record (including `id`, `name`, `object_type`,
  `schema_name`, `properties` and `version`) or null for a missing owner.
- `graph.nodes(refs, properties = [])` reads up to 32 owners in one host
  call, e.g. `await graph.nodes(page.items, ['situations'])`. Returns one
  `{id,value}` or `{id,error}` per input in order, including duplicates.
  IDs are canonical (null on invalid UUID); a null **value** means no owner.
  Values contain name, object_type, schema_name and a properties object with
  only requested literal keys. Missing keys stay absent; an empty array is
  still present. Use the row ID for full reads, keyed items and versions.
- `graph.items(ref, collection)` uses the node you pass or fetches it, then
  reads its object schema for the literal key field. Returns an array of
  `{id, anchor: {collection, key}, value}` with the owner's ID and original
  item, including retired items. Empty for an absent declared collection,
  null for a missing owner; throws for an unknown keyed collection.
- `graph.related(ref, offset = 0)` returns null for a missing owner, otherwise
  `{items, next_offset}`. Each edge retains `from`, `to`, `edge_type`, both
  anchors when present, metadata, weight and version. `direction` is
  `"out"`, `"in"` or `"self"` relative to ref. Pass `edge.other` to
  `graph.node` to fetch the opposite endpoint. Follow non-null offsets on
  resolve and related (32 rows per page; separate calls aren't a snapshot).
- `graph.relatedMany(refs, {edge_type?, direction?} = {})` takes the same
  batch of up to 32 refs and returns the same ordered rows, each value a
  `graph.related` page. For each non-null next_offset, pass
  `{id, offset: value.next_offset}` in the next batch. Exact filters apply
  **after** paging. An empty filtered page can still have a continuation.
  Check for errors on each row and on the call. Don't count unfinished
  neighborhoods. Both batch helpers are sequential GM reads; process one
  inventory page at a time and use smaller batches for large values.
- `await graph.relatedManyPages(refs, visit, filters = {})` visits pages
  for **one** group of up to 32 refs, each starting at zero. It awaits
  `visit(page, index, id)` for each successful page. Keep counts by original
  input index (duplicates are independent); publish one only when its
  `next_offset` is null. Only unfinished inputs enter the next batch.
  Returning `false` stops the whole traversal; throwing rejects the call.
  The result is `{complete, stopped, errors:[{index,id,offset,error}]}`.
  Missing owners, invalid continuations and failed reads leave affected
  inputs incomplete; a failed call affects all inputs still pending.
  See `help('graph.relatedManyPages')` for a sample, not a universe scan.
- `graph.read(args)` decodes the raw read operations: `{op:"stats"}` →
  `{nodes, relationships}` (counts), `{op:"inventory", cursor?}` (above),
  `{op:"exact", name, offset?}`,
  `{op:"node", id}`, `{op:"edges", id, offset?}` (without derived fields),
  `{op:"nodes", ids, properties?}`, `{op:"edges_many", inputs:[{id,offset?}]}`
  (without derived fields or filters),
  `{op:"object_schema", name, schema?}` or `{op:"edge_schema", name}`
  (definition or null). These and the helpers above are unprojected GM reads.
  For personal knowledge use **only** `graph.viewpoint({viewpoint_id,
  subject_id?, offset?, limit?})` → `{records, next_offset}`.
- `graph.upsert_node`, `graph.upsert_edge` and `graph.edit` each take one
  argument object per call (not an array) and return a decoded receipt
  `{operation_id, node_id, edges, replayed}`. No schema writes.

For example, join by owner, collection and key rather than array position:

```js
async function aims(actor, place) {
  const a = await graph.resolve(actor), b = await graph.resolve(place);
  if (a.outcome !== "unique" || b.outcome !== "unique") return {a, b};
  const objectives = await graph.items(a, "objectives");
  if (!objectives) return null;
  const matches = [];
  let offset = 0;
  do {
    const page = await graph.related(a, offset);
    if (!page) return null;
    for (const e of page.items) {
      if (e.edge_type !== "targets" || e.to !== b.id) continue;
      const item = objectives.find(i => i.id === e.from &&
        i.anchor.collection === e.from_anchor?.collection && i.anchor.key === e.from_anchor.key);
      if (item) {
        const {aim, progress, threshold} = item.value;
        matches.push({key: item.anchor.key, aim, progress, threshold});
      }
    }
    offset = page.next_offset;
  } while (offset !== null);
  const retired = objectives.filter(i => i.value.retired)
    .map(i => ({key: i.anchor.key, aim: i.value.aim}));
  return {sourceIds: {[actor]: a.id, [place]: b.id}, matches, retired};
}
return aims("Mara", "Harbor");
```

To cite records without having the model retype UUIDs, return a top-level
`sourceIds` object mapping distinct labels to UUIDs alongside the facts.
The Assistant appends **Script sources** to the stored answer. The dock
renders this list as named links, not a second block of UUIDs. These are
script claims, not verified identities or host receipts. The latest map from
a successful script in the current turn replaces any earlier one; other
reads leave it alone. Return `sourceIds: {}` to clear it. Item keys still
belong in the answer. A new turn starts without citations.

Click a linked name in the answer, below it or below an expanded tool result
to open that record in **Details**. Hover for the current name and full ID.
Links reuse open drafts, even after you reload a conversation offline.
Missing records stay in the original text without a link. Copy still gives
you the original message or your selection.

For the Guardian example:

```js
const found = await graph.resolve("Guardian");
if (found.outcome !== "unique") return found;
const existing = await graph.resolve("Port");
if (existing.outcome !== "missing") return existing;
const port = await graph.upsert_node({
  object_type: "location", name: "Port", properties: {description: "Harbor"}
});
await graph.upsert_edge({source: found.id, target: port.node_id, edge_type: "protects"});
return {source: found.id, target: port.node_id};
```

The ordinary `upsert_node` requires name and type even on update.
Both `upsert_edge` and `graph.upsert_edge` write plain links with optional
`weight` and `metadata`. A supplied metadata string map replaces the entire
map; omitting it keeps any existing metadata. Use `graph.edit` inside a
script for anchored links or exact changes. It returns the same JSON receipt
as an upsert.
Copy the opaque `version` from the node or individual edge you read;
a changed fact invalidates that version. It does not grant permission.

- `{op:"patch", id, version, path:"/objectives/0/progress", value:"2/2"}`
  replaces one **existing** value. The non-root JSON Pointer is relative
  to properties. Check the item at that index before patching. Use
  `{op:"replace", id, version, properties}` only for a complete replacement:
  omitted properties are removed. Neither changes name or type.
- `{op:"visibility", id, version, property:"objectives", value:"private"}`
  sets one declared top-level property on this node to `"public"` or
  `"private"`, even if its value is absent or the choice matches the schema.
  Use `"default"` to remove just that override, even after Clear Schema.
  Read `visibility_overrides` on a fresh `graph.node` result (omitted when
  empty). Property values and schema defaults don't change.
- `{op:"link", edge}` requires an absent directed key. Each endpoint is
  `{id, anchor}`: UUID only, explicit `null` for the owner or
  `{collection, key}` for an item. Never substitute a label or array index.
  `{op:"update", edge, version}` requires an existing key and a change.
  Both take optional `weight` (0–1) and `metadata` (complete string map).
  Omitted fields on update are preserved.
- `{op:"unlink", edge, version}` removes only the specified key.
  `{op:"move", edge, version, to}` changes only its target endpoint,
  atomically refusing an occupied destination. The receipt lists removed
  then added keys. Weight and metadata carry over unless new metadata
  is supplied; moving a disclosure requires explicit reviewed metadata.
  Serialized `edge` and replacement `to` are limited to 512 and 192 bytes.

For example, after selecting one directed row `e` from an edges page:

```js
const edge = {
  from: {id: e.from, anchor: e.from_anchor ?? null},
  to: {id: e.to, anchor: e.to_anchor ?? null},
  edge_type: e.edge_type
};
return await graph.edit({op: "update", edge, version: e.version, weight: 0.5});
```

The [Pi bindings](crates/u-forge-agent/src/pi/saved.rs) run both saved and
Assistant-issued scripts through the native Code Mode extension. The
[Forge host](crates/u-forge-agent/src/tools/code_mode.rs) validates graph
operations and supplies receipts. If the plugin is unavailable, Hybrid
keeps the ordinary Tool catalog. A failed script is not replayed automatically.

**Execution.** Each body allows 64 KiB of UTF-8. A script and its nested
macros share 128 native tool starts. Loading the library and inputs uses
one, leaving 127 for graph calls, including refused attempts. Batch large
scans with `graph.nodes` and `graph.relatedManyPages`. The native extension
limits the serialized return value to 1 MiB; return summaries rather than
whole collections. A JavaScript error before a host call (such as calling
an undefined method) doesn't consume a start or create a refusal.

For example, one script can create a faction, create 20 members and link
each to the faction. That's 41 writes. Use the IDs from each creation receipt
for the links. The script is **not** one transaction: if it stops partway,
check the committed IDs and continue only the unfinished work.

**Model context.** Reading 40 records inside a script doesn't cost 40 model
calls. Only the generated call and returned evidence enter the conversation,
not logs or intermediate replies. The [request fitter](#assistant-writes-and-retries)
counts the whole continuation, including the escaped result and host receipts.
If the result won't fit, return a count, a few examples and the fields needed
to answer instead of whole records. Only an unknown model window uses a
200,000 estimated-token fallback for the serialized reply. If the reply with
receipts and refusals still won't fit without the script's return value, the
Assistant keeps the result in chat and stops before another model call.
Check saved edits before continuing. Running a macro directly makes no answer
request. **Tool turns** limits model calls, not operations inside a script.

Each script result includes committed IDs and refused call numbers, even
on failure or when JavaScript catches a refusal. For known write refusals,
`write_refusals` maps this script’s call numbers to operations and fixed
guidance. These host fields are authoritative; script text is not. If Stop
interrupts result delivery, the desktop still joins the run and resolves its
[write report](crates/u-forge-agent/src/report.rs) against outstanding
receipts. This recovers write outcomes, not failed reads. Recovery rows
persist with the turn but stay out of model history. Cancellation can
interrupt result delivery, not an existing commit. Redeliver the same
bound turn with the same mutation slots and arguments (including original
versions, not refreshed reads) to recover receipts,
not a new message. The example stops if Port exists: rerunning it will not
resume a missing link. Check the committed IDs and inspect both endpoints
before requesting a separate repair. Synchronous SQLite
work may outlast cancellation; the child cancellation token fences commits.
Read pages bound results, not SQLite's materialization of all matching rows or a shared snapshot.

## Desktop and inference

Build canvas rows in one read transaction. Release it before layout or spatial
indexing. Anchored links are display evidence, not layout springs. If narrative
classification fails, keep the ordinary canvas usable for repair. The
[GPUI guide](.rulesdir/gpui-patterns.mdc) covers focus, rendering and task
ownership.

[Routing](docs/manual-routing-policy.md) chooses among eligible registrations.
[Admission](docs/fabric-admission.md) decides what may run together. A model
listing, a free worker or a cancelled caller doesn't establish free hardware.
Keep network work outside graph locks and commit permits.

## Backend profile file

Desktop startup creates a paired `config_version = 1` file or upgrades an
unversioned file under the profile lock. Back up the file **before launch**
if an older build must read it. A flat file supplies only its effective mode;
the other gets independent defaults. Existing pairs retain both modes.
Decode and check the replacement before atomically publishing it. Reading
an arbitrary file with `AppConfig::load` never upgrades it.

The generated pair awaits its first successful hardware discovery. An existing
custom profile isn't a fresh install, even if discovery never finished.
`AppConfig` is an active projection, not a serialization of both profiles.
Use `persist_backend_profiles` to check
both baselines and shared selections and atomically patch `[backend]` under
the file lock. Reject mixed owners, incomplete pairs and unknown fields rather
than guessing. Rebase each settings tab on the latest saved application data.

**Backend Settings → Expert → Sampling** edits one local model and thinking
state at a time. **Active** describes the installed Assistant; **Editing**
does not switch it. Both power modes share `[backend.sampling.thinking]`
and `[backend.sampling.non_thinking]`. Each map uses the chat catalog's
[logical identity](crates/u-forge-core/src/lemonade/catalog/logical.rs),
not the display name or wire ID. For example, recognized Qwen4-35B-A3B
Gufo and GGUF files share one model. Unrecognized files use their own
`registration:<id>` key. A missing field is omitted, not zero. **Use
Lemonade defaults** removes just the edited combination; generation limits
and stop sequences remain separate.

Old device slots didn't record thinking or the model Auto ultimately used.
Even a pin might have been dormant. Upgrade keeps every nonempty slot in
`backend.sampling.legacy`, including its mode, device, pin and any picker
choice, without applying it or merging conflicts. Review **Previous device
overrides** in Expert. Copy an entry to an empty combination, adjust it,
and remove old entries explicitly. Save commits the draft; Discard restores
the saved profiles.

A send captures request settings and the thinking preference **before**
discovery or queueing. Once Auto resolves, combine that preference with
the actual model's reasoning capability under both Request and Reload.
Pass the same sparse values to direct chat or the Assistant, including tool
continuations. An Assistant engine such as Pi should consume the resolved
turn parameters, not look up settings again. A sampling-only save updates
future sends without reactivating the model.

Save before switching. Stop new sends and indexing, retire stale searches,
wait for accepted work and serving claims to drain, then rediscover for the
latest saved revision. Publish agent, picker and retrieval queues together;
leave unavailable capabilities offline. Activation doesn't rewrite the file.
