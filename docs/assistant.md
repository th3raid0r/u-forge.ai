# What did Bren learn on Asterion Station?

Rhea Olos keeps more than one secret. The `shared_with` link to Bren Kada
selects just one, and the words she spoke are not the full secret.

Start with [Demo World](../README.md#start-a-world). To check the disclosure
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

- **Tool** lets the model call individual graph tools without scripts.
  It has the smallest startup prompt on the example world.
- **Hybrid** (default) also lets it write short JavaScript programs when
  the [Linux x86_64 helper](../BUILD.md#isolated-code-mode-helper-linux-x86_64) is ready.
- **Code** requires a successful script for every answer. If the model
  skips the call or the helper can’t run, you’ll get an error instead.

For this walkthrough, select **Code** and save. Changes apply to your next
message or retry, not a turn that’s already queued or running.

> Which secret did Rhea Olos reference in her warning to Bren Kada, and
> what did she actually say? Check the world records and cite the relevant
> IDs. Don’t change anything.

1. Click **Rhea Olos** or **Bren Kada** below the answer to open **Details**.
   Hover over a name for its full ID. The links still work in saved
   conversations offline if the records still exist.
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
limit, check **World changes**. Open the numbered names in **Details** and
use **Show details** to inspect individual changes. A refused link can
appear alongside saved items. If a change is unconfirmed, check the world
before repeating it.

**Retry** reuses the original turn. Earlier reports stay with the request;
a replay isn’t another change. To finish just the missing part, send a new
message naming the saved records and the remaining edit.

## Run the same lookup with a different name

Open **Assistant → Macros → characterBrief**. This built-in script looks
up an exact name and returns the record’s properties. Read it before you
run it: other scripts can change the world.

- Leave `{"name":"Rhea Olos"}` in **params**, choose **Run**, then expand
  **run_js**. Both objectives are there. The lookup returns Rhea’s record,
  not the relationships that explain who she spoke to.
- Reopen **characterBrief** and try `{"name":"Bren Kada"}`. The same script
  returns the strike leader’s record without a new model call.
- Try **worldReport** with `{}`. A fresh Asterion Station has **15 nodes
  and 36 relationships**.

**Run** uses your inputs for one turn against the current world, without
asking the model to answer again. **Save** stores the script and defaults
for this world without running it.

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
API; it doesn’t read your world. See the [script reference](../ARCHITECTURE.md#script-graph-api)
for the full join, pagination and how to return `sourceIds`.

## Reuse a ranking in another world

For a **GM** overview, save [rankActors](examples/rank-actors.js) as the
JavaScript body in each world. Copy one of these JSON objects into **params**,
**Save**, reopen the macro and choose **Run**:

- [Situations](examples/situations.json): an actor’s `situations` list holds
  `issue` text and a `status` of `live` or `retired`. Stances use `stance_toward`.
- [Threads](examples/threads.json): the same ideas are `threads`, `subject`,
  `state`, `open` or `closed`, and `feels`.

These are example worlds, **not** the unmodified demo: Asterion declares
`situations` on places, not actors. Supply one name per concept. The script
checks the actor’s declared array, item fields, lifecycle enum (if any) and
a plain actor-to-actor edge rule. It can’t infer meaning from a label or
verify an unseen free-text value. A missing or ambiguous mapping or an
unrecognized item state returns a request for clarification, not a ranking.

No search or starting ID is needed. The script scans the GM inventory,
including isolates, then ranks actors by **distinct other neighbors +
2 × incident stance links + 3 × recorded live items**. Parallel links and
reciprocals count separately as links; a self-link counts once and never as
a neighbor. An absent property and an empty list both contribute no recorded
items, but the report distinguishes them. Ties sort by name then UUID.
Change the formula or the five-row cutoff in your copy. If a read fails
or the inventory changes, discard partial counts and rerun. This is not
evidence of what any character knows.
