---
name: world-authoring
description: Install, configure or verify world_author in Pi for this checkout, build the u-forge MCP server, create a scratch world, look up facts, add people and places, or preview rule changes.
---

# Create or author a scratch world

For “install the MCP server”, “configure MCP” or “make world_author available
only in this project”, [run the setup yourself](references/setup.md). Build
the server, register it in Pi's project-local `.pi/mcp.json` and verify it.
Don't hand the user shell commands or ask for paths or confirmation. Use Pi
regardless of the frontend. Setup alone creates no world.

For a verification-only request or “reloaded”, [check the connection](references/setup.md#check-the-connection)
without reinstalling.

For a fresh world, [design a new ontology and initialize an empty world](references/setup.md#create-a-scratch-world).
Start from the user’s setting and the questions the world should answer.
Use MCP `validate_world` and `create_world` on the unused project path. Verify
the active rules and zero facts before adding any requested records. Use an
existing ruleset only when the user selects one.

For an existing world, start with MCP `status`. Check the package and revision
against the request, then use MCP for discovery, reads, writes, verification and exports.
Check `types` and `describe` for the world’s rules and use fictional data.

## Hand off a complete Sine Nomine world

Confirm the user intends a full GM copy including private facts. With the
host's `--export-world` grant, call `export_world` with no arguments. Give the
sender the manifest `sha256` separately. For a fresh `--import-world` grant,
call `import_world` with the trusted manifest `sha256`, **not** the package
hash. Check counts and the new revision with the response and `status`.
If the tools aren't enabled, report the required [launch mode](../../../docs/world-handoff.md);
never use `create_world`, desktop JSONL or `export_release` as a substitute.

## “Where does Iva live?”

Use `find` with `{"name":"Iva"}`. For ambiguous names, match candidates
against the user’s context and ask only if the identity remains unclear.
If Iva is missing, report that result.

Check Iva’s `edges` for an outgoing `lives_in` link. Follow `next_offset`
until null (under `candidates` for `find`). Resolve linked places with
`node`. If there’s no such link, say that Iva’s home is unrecorded.

## “Iva lives in Ford. Save that.”

1. Resolve both names as above. Check that `lives_in` goes from a person to a
   place with `relationship` and `targets`. If the link already exists, report
   it. If Iva has a different recorded home and the request doesn’t clearly
   authorize changing it, ask before replacing the link.
2. Use `insert` for missing records and `connect` for a new link. For an
   authorized move or change of carrier, use `replace_relationship` with the
   exact old edge’s `from` and `edge_type`, its `to` as `old_to` and its
   `fact_version` as `expected_fact_version`. Set `new_to` to the resolved
   replacement ID. This preserves
   ownership, Events and unrelated links. Pass the `revision` from `status`
   as `expected_revision` on each write.
3. Check for `committed`, then read `edges` again. A failed link doesn't undo
   earlier inserts. For a lost `insert` or unguarded `connect` reply, inspect what was
   saved before retrying. For a guarded write, use the receipt
   recovery below.

## “Siv has two proofs now. Update the objective.”

Read `node` for the resolved actor. Check the objective, index, current
progress and threshold. Use `update_properties` with the node ID,
`expected_revision` from `status` and `expected_fact_version` from `node`.
Use `change: {kind: "patch", path: "/objectives/0/progress", value: 2}` for
an existing first objective. This replaces only that value. `replace` takes
`properties` as the complete desired object and deletes omitted fields; use
it only after retaining all intended fields. Validate through the tool and
read `node` again after `committed`. Keep historical facts like departure
and hearing as Events, not additional versions of the actor.

## “Which objective did the hearing complete?”

Check `relationship` for an exact `anchored_pairs` entry. `targets` lists
plain pairs only. If the ontology lacks the rule, report the gap; never
substitute a plain edge or a progress patch. Read the owner's `node` and
use the value of `key_field` in the declared collection, not an index or
display name. Check `retired_field` before creating links.

For each authorized completion, `connect` the Event to the actor with
`to_anchor: {collection:"objectives", key:"seal"}` using the real key.
For an objective → place link use `from_anchor` instead. Verify the exact
selectors with `edges` from both owners. Progress is independent.

To correct one target, copy the old edge's `from_anchor` if present and
`to_anchor` as `old_to_anchor` into `replace_relationship`. Supply
`new_to` and the desired `new_to_anchor` even for the same owner. Omission
means plain, not unchanged. Keep the source fixed. Use `unlink` with the exact directed key and guards for explicit removal. [Examples](../../../docs/scratch-authoring.md#link-an-event-to-one-objective).

## “What did Mara tell Ivo?”

Resolve IDs, then use `viewpoint` with `viewpoint_id` Ivo and `subject_id`
Mara. Follow `next_offset`. Separate attributed speech from public context;
neither establishes belief. Don't substitute the GM's full notes or search
for this read. Use `node` and `edges` for complete GM inspection.

To record speech, check `describe` for field visibility and incoming/outgoing
rules. Check `relationship` for exact endpoint combinations, disclosure
fields and required metadata. Use `connect` with the source item key,
recipient ID, fresh request UUID and the words actually spoken as `metadata`.
Never fill the message from the source note. For `update_relationship` or
`unlink`, copy direction, both selectors and fact version from the exact row.
Supply the full desired metadata for an update, none for unlink. Never move
speech implicitly: confirm recipient and wording before `replace_relationship`
and supply reviewed metadata. [Examples](../../../docs/scratch-authoring.md#narrative-facts-and-viewpoint).

## Recover a guarded edit

For a guarded write, generate one fresh UUID as `request_id` and retain
its original arguments. If only the reply is lost, resend those arguments
with the same UUID to the same world, even after reopening. `replayed: true`
confirms the earlier commit without rewriting it. Read back current facts;
a receipt is not a snapshot. On `stale_revision` or `stale_fact`, rediscover
and reconsider the edit before generating a new UUID. Do not automatically
refresh a guard and retry. See [examples and receipts](../../../docs/scratch-authoring.md#update-saved-facts).

## “Can we track who’s on duty?”

Check the current fields first. For a new field, use the requested policy
for existing people. If it’s unspecified, ask whether Iva starts off duty
or her status stays unknown.

With permission, call `start_draft` for the next version, then `edit_draft`.
To mark any top-level property, use change kind `visibility` with `object`,
`field` and `visibility` (public/private). For one source `edgeRules` entry,
use `edge_rule` with `object`, `edge_type` and its complete `declaration`.
Use the latest draft ID for `inspect_draft`, `validate_draft` and `preview_draft`.
Show the exact preview. Explain whose records would change and flag conflicts.

**Wait for explicit approval of that preview.** If declined, use `discard_draft`.
If approved, call `apply_draft` once in the same session with those draft and
preview IDs. Recheck the rules, facts and links after applying.
If the outcome is unclear, inspect the world and report what changed.
Each new apply attempt requires a fresh preview and explicit approval.

To reuse the rules elsewhere, `export_release` saves rules only, not facts.
On a separate connection to a matching world, pass the exported release’s
hash as `exported_sha256` to `start_draft`. Verify the target and get approval
for that world’s own preview.
