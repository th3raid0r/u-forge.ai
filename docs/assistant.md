# What did Bren learn on Asterion Station?

Rhea Olos keeps more than one secret. The `shared_with` link to Bren Kada
selects just one, and the words she spoke are not the full secret.

Start with [Demo Universe](../README.md#start-a-universe). To check the disclosure
by hand, open **Rhea Olos → Relationships** and follow **Shared with** to Bren.
You can do that without a model. To have the Assistant follow the same trail, choose
a tool-capable chat model in **File → Backend Settings**. Review
[what gets sent](manual-routing-policy.md) before connecting a service.

For local tool-capable models, **Auto** keeps larger context windows and
requests at least 65,536 tokens when Lemonade reports a smaller window.
If that doesn’t fit, open **Backend Settings → Show expert settings**
and select a smaller **Context** for the model. Save to apply it to that
backend profile. On Loom, the window is fixed, so the setting only limits
the Assistant’s budget. Smaller windows leave less room for tool results and long
conversations. Select **Auto** to clear the override. **Generation maximum**
controls the reply length, not the context window.

## Ask for evidence

Open **File → Settings…** with `Ctrl+,`. Under **Assistant**, choose a mode:

- **Tool** lets the model call individual graph and document tools without scripts.
  It has the smallest startup prompt on the example universe.
- **Hybrid** (default) also lets it write short JavaScript programs when
  the [native Pi plugin](../BUILD.md#native-pi-code-mode-linux-x86_64) is ready.
- **Code** requires a successful script for every answer. If the model
  skips the call or the plugin can’t run, you’ll get an error instead.

For this walkthrough, select **Code** and save. Changes apply to your next
message or retry, not a turn that’s already queued or running.

> Which secret did Rhea Olos reference in her warning to Bren Kada, and
> what did she actually say? Check the universe records and cite the relevant
> IDs. Don’t change anything.

1. Click a linked name such as **Rhea Olos** or **Bren Kada** in the answer
   to open **Details**. Script sources not linked in the text appear below it.
   Hover over a link for the full ID. Saved links work offline if the records
   still exist.
2. Expand **run_js**. Look for the `shared_with` link **from** Rhea’s
   `secrets` entry with key `pocketed-bug` **to** Bren. The stored message is
   “Someone is listening.” In **Viewpoint**, Bren can see that warning, not
   Rhea’s private source note. Choose **Collapse tool details** below the
   result to return to the answer.
3. Check the claim against the records. The links show which records the
   script cited, not whether its conclusion is right. Copy the whole
   answer to include the full list of IDs.
   For edits, check the app’s report of committed changes and refused calls,
   even if the script failed.

## Resume an interrupted edit

**Stop** ends the turn without undoing saved work. After Stop or the tool
limit, check **Universe changes**. Open the numbered names in **Details** and
use **Show details** to inspect individual changes. A refused link can
appear alongside saved items. If a change is unconfirmed, check the universe
before repeating it.

**Retry** reuses the original prompt and replaces the response and all later
turns. Reports of saved changes from that prompt stay with it; a replay isn’t
another change. To finish just the missing part, send a new message naming
the saved records and the remaining edit.

**Delete response** removes the answer, thinking, tool calls and status reports
for that prompt. It keeps the prompt and other turns. Neither action undoes
saved changes to the universe.

## Run the same lookup with a different name

Open **Assistant → Macros → characterBrief**. This built-in script looks
up an exact name and returns the record’s properties. Read it before you
run it: other scripts can change the universe.

- Leave `{"name":"Rhea Olos"}` in **params**, choose **Run**, then expand
  **run_js**. Both objectives are there. The lookup returns Rhea’s record,
  not the relationships that explain who she spoke to.
- Reopen **characterBrief** and try `{"name":"Bren Kada"}`. The same script
  returns the strike leader’s record without a new model call.
- Try **worldReport** with `{}`. A fresh Asterion Station has **15 nodes
  and 36 relationships**.

**Run** uses your inputs for one turn against the current universe, without
asking the model to answer again. **Save** stores the script and defaults
for this universe without running it.

## Save your own session reminder

Click **Save macro** on a successful **run_js** row. Give it a unique name
like `goalList` and a description like “List an actor’s goals, including
retired ones.” Replace the JavaScript with this read-only example and set
**params** to `{"name":"Rhea Olos"}`:

```js
const actor = await graph.resolve(params.name);
if (!actor.id) return actor;
const goals = await graph.items(actor, "objectives");
return goals?.map(({anchor, value}) => ({
  key: anchor.key, aim: value.aim, retired: value.retired === true
}));
```

**Save**, reopen **goalList** and choose **Run**. Rhea’s objectives `fix-recycler`
and `decide-truth` are both active. Try a different actor’s name for their goals.

Want to follow the links too? Ask the Assistant to run
`return help('graph.related');` in Code Mode. The example shows how to
match a disclosure to its secret by owner, collection and key. Help describes the
API; it doesn’t read your universe. See the [script reference](../ARCHITECTURE.md#script-graph-api)
for the full join, pagination and how to return `sourceIds`.

## Ask about a PDF

[Import a document](../crates/u-forge-documents/README.md#check-a-source-on-the-desktop)
in **File → Document Library**. Check the book’s group for this universe.
The Assistant and saved programs only search checked groups. For an exact
lookup, try the Salt and Iron samples
and ask in **Tool** mode:

> Compare roll 73 in Salt and Iron. Search the PDFs for “Roll d100 73”.
> Quote each row with its book, revision and page. Don't edit the universe.

Expect “Open the floodgate” in Salt and “Seal the vault” in Iron, both on
page 2. In the **Document Search** sidebar, search for the roll and open a
matching passage. Choose **Show p. 2** in the reader to check the cited PDF
page. A PDF reference isn't a link to a universe record. In **Code** or
**Hybrid**, ask for `return help('example.pdf');` and run the example to
compare books one at a time. Check `incomplete` before drawing conclusions.

Other formats use the same tools. Try “In Patrols, what happens on an Estuary
roll of 2 at dusk?” Check the Dusk column in [Patrols](../benchmarks/documents/Patrols.xlsx):
E7 says to release the decoy. D7 gives the dawn action instead. For a book without
fixed pages, ask for the heading or text range rather than a page number.

For a question **by meaning**, use **Index for Meaning** on Salt first.
Ask the Assistant to search Salt by meaning for “release water?” and
cite the passage. To try the same search separately, run a
[saved macro](#save-your-own-session-reminder). Get the exact `source.document_id` and `revision` using
`return await documents.list();` and put both in **params**. For example:

```js
const r = await documents.semantic({
  document_id: params.document_id, query: "release water?", limit: 3
});
const edition = r.editions.find(e => e.current);
if (edition?.source.revision !== params.revision) return "Check the edition";
return {title: edition.title, outcomes: r.outcomes, indexed: r.semantic_coverage,
        passages: r.hits.map(hit => hit.passage)};
```

Expand **run_js**. Check for `"applied"` under `standard_semantic` and
`high_quality_semantic`. If neither can run, Meaning tries Words, which also
works offline. For exact rolls try `documents.fts` with `"Roll d100 73"`.

For **Best Match**, replace `documents.semantic` with `documents.hybrid`.
This combines word and meaning matches and can rerank them. Check
`outcomes.reranking` to see whether it did. Run **Index for Meaning** again
after enabling HQ to add coverage without reimporting the book. Omit `limit`
to use the saved count. Only hybrid searches accept `alpha` and `rerank`
overrides; an explicit `alpha: 1` excludes Words even if embeddings fail.

Macro results aren't automatically sent with the next question. Type the
book, revision, page and exact quote into a new message. You can't select
just one passage in **run_js**. **Copy** copies the whole tool call,
including arguments and the raw result. If you use it, paste into a text
editor first and extract only the passage you want to send.

Then ask, for example: “Using this Salt passage, how would opening the
floodgate affect the harbor district? Suggest two consequences without
changing the universe.” Check the answer against the source page.

## Reuse a ranking in another universe

For a **GM** overview, save [rankActors](examples/rank-actors.js) as the
JavaScript body in each universe. Copy one of these JSON objects into **params**,
**Save**, reopen the macro and choose **Run**:

- [Situations](examples/situations.json): an actor’s `situations` list holds
  `issue` text and a `status` of `live` or `retired`. Stances use `stance_toward`.
- [Threads](examples/threads.json): the same ideas are `threads`, `subject`,
  `state`, `open` or `closed`, and `feels`.

These are example universes, **not** the unmodified demo: Asterion declares
`situations` on places, not actors. Supply one name per concept. The script
checks the actor’s declared array, item fields, lifecycle enum (if any) and
a plain actor-to-actor edge rule. It can’t infer meaning from a label or
verify an unseen free-text value. A missing or ambiguous mapping or an
unrecognized item state returns a request for clarification, not a ranking.

No search or starting ID is needed. The script scans the GM inventory,
including isolates, then ranks actors by **distinct external neighbors +
2 × incident stance links + 3 × recorded live items**. An absent property and
an empty list both contribute no recorded items, but the report distinguishes
them. Ties sort by name then UUID. Change the formula or the five-row cutoff
in your copy. These are GM counts, not evidence of what any character knows.

### Count neighbors and links together

Take Lantern A in the [test universe](../crates/u-forge-core/tests/support/discovery.rs).
A shared two different secrets with B. B has a stance toward A, and A has
stances toward itself and C. Each directed link counts once at each end,
even with parallel anchors or a reciprocal. A self-link counts just once,
not once per end. Only B and C are external neighbors: `countLinks` keeps
a set of `edge.other` UUIDs per owner across pages, excluding the owner.
So A has **2 neighbors, 5 incident edges, 3 stances** and one live situation.
The example scores A as `2 + 2 × 3 + 3 × 1 = 11`.

To count only outgoing disclosures, add this entry to the Situations params:
`"filters": {"direction":"out", "edge_type":"shared_with"}`. A now has one neighbor,
two incidents and zero matching stances. The live situation still counts.
Omit either filter for a wider scope: `direction` is `in`, `out` or `self`
relative to the owner; `edge_type` is the exact label in this universe. Omit
both for all links. Compare results with the same scope and filters.

To reuse just `countLinks`, copy that function from [rankActors](examples/rank-actors.js).
Pass up to 32 inventory records, the stance label and optional filters:

```js
const page = await graph.inventory();
const {finished, errors} = await countLinks(page.items, "stance_toward", {direction: "in"});
const sample = finished.map(row => ({
  id: row.owner.id, neighbors: row.distinctNeighbors, links: row.incidentEdges
}));
return {sample, errors, moreOwners: page.next_cursor !== null};
```

This sample covers one inventory page. The helper follows each owner’s
[relatedManyPages](../ARCHITECTURE.md#script-graph-api) continuation even after
an empty filtered page. It returns only finished counts, with failures by
input index. The full ranking visits every inventory page and checks the
revision again. If Admiral’s last three links can’t be read, the first 32
don’t count as a score of 96. Instead of `top`, the report lists the
`incomplete` neighborhood and a small unranked `sample` of finished scores.
A failed inventory check invalidates the totals. Rerun before naming winners.
