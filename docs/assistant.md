# Which of Siv’s goals belongs to Eel Gate?

Siv has two objectives. **The second seal** completes both, but only one
has a `targets` link to the gate. Asking about a place is different from
listing everything a character wants.

Start with the [Eel Gate example](../README.md#start-a-world). To check
this by hand, open **Siv → Relationships** and follow `targets`. You can do
that without a model. To have the Assistant follow the same trail, choose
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

> What is Siv trying to achieve at Eel Gate, how far along is it, and which
> objective has been retired? Check the world records and cite the relevant
> IDs. Don’t change anything.

![The Assistant shows Siv’s bread-boat objective at 2/2, distinguishes the retired goal and links the source records.](../assets/images/siv-sources.png)

1. Click **Siv** below the answer to open **Details**. Hover over a name
   for its full ID. The links still work in saved conversations offline if
   the records still exist.
2. Expand **run_js**. Look for the `targets` link **from** Siv’s
   `objectives` entry with key `toll` **to** Eel Gate. Its aim is *Exempt
   bread boats*, with progress **2/2**. The retired entry is `proof`,
   *Secure a ruling*. The two keys belong to Siv, not to separate actors.
   Choose **Collapse tool details** below the result to return to the answer.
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

- Leave `{"name":"Siv"}` in **params**, choose **Run**, then expand
  **run_js**. Both objectives are there. This lookup alone doesn’t tell you
  which one targets the gate.
- Reopen **characterBrief** and try `{"name":"Witness"}`. There are **two**
  matches. Instead of choosing a shell for you, the script returns
  `ambiguous` and the candidate IDs. Click each **Witness** link and find
  `mark` under **Details → Properties**, using **Next** if needed. One shell
  is **ochre 18**, the other **cobalt 17**.
- Try **worldReport** with `{}`. In a fresh Eel Gate you should see **16
  nodes and 31 relationships**.

![The expanded characterBrief result for Witness shows two different asset IDs and two links with the same name.](../assets/images/witness-macro.png)

**Run** uses your inputs for one turn against the current world, without
asking the model to answer again. **Save** stores the script and defaults
for this world without running it.

## Save your own session reminder

Click **Save macro** on a successful **run_js** row. Give it a unique name
like `goalList` and a description like “List an actor’s goals, including
retired ones.” Replace the JavaScript with this read-only example and set
**params** to `{"name":"Siv"}`:

```js
const actor = await graph.resolve(params.name);
if (!actor.id) return actor;
const goals = await graph.items(actor, "objectives");
return goals?.map(({anchor, value}) => ({
  key: anchor.key, aim: value.aim, retired: value.retired === true
}));
```

**Save**, reopen **goalList** and choose **Run**. Look for `proof` with
`retired: true` and `toll` with `retired: false`. Use an actor’s name:
`objectives` is a collection defined on actors in this world.

Want to follow the links too? Ask the Assistant to run
`return help('graph.related');` in Code Mode. The example shows how to
match an objective by its owner, collection and key. Help describes the
API; it doesn’t read your world. See the [script reference](../ARCHITECTURE.md#script-graph-api)
for the full join, pagination and how to return `sourceIds`.
