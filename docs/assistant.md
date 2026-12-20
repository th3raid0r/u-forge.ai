# What did Bren learn on Asterion Station?

Rhea Olos keeps more than one secret. The `shared_with` link to Bren Kada
selects just one, and the words she spoke are not the full secret.

Start with [Demo World](../README.md#start-a-world). To check the disclosure
by hand, open **Rhea Olos → Relationships** and follow **Shared with** to Bren.
You can do that without a model. To have the Assistant follow the same trail, choose
a tool-capable chat model in **File → Backend Settings**. Review
[what gets sent](manual-routing-policy.md) before connecting a service.

## Ask for evidence

On Linux x86_64, **Code Mode** lets the Assistant write a short JavaScript
program to look up records and compare links. By default the model can
also use individual tools. To require a script for every message and retry,
open **File → Settings…** with `Ctrl+,`. Under **Assistant**, set **Force
Code Mode** to **Required** and save. Switching to **Required** or back to
**Optional** takes effect on the next turn, including a retry. If the model skips the script or
the [helper](../BUILD.md#isolated-code-mode-helper-linux-x86_64) can’t run,
you’ll get an error instead of a fallback answer.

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
