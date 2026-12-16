---
name: world-authoring
description: Create a scratch world, build, install or configure the authoring MCP server, look up facts, add people and places, or preview rule changes in a test world.
---

# Create or author a scratch world

For build, install or connection requests, follow the [setup guide](references/setup.md).

For a fresh world, [design a new ontology and initialize an empty world](references/setup.md#create-a-scratch-world).
Start from the user’s setting and the questions the world should answer.
Use an existing ruleset when the user selects one. Creation currently uses
the CLI pending [MCP support](https://github.com/th3raid0r/u-forge.ai/issues/339).
Connect MCP to the new workspace for subsequent operations.

For an existing world, start with MCP `status`. Confirm the intended scratch
world, then use MCP for discovery, reads, writes, verification and exports.
Check `types` and `describe` for the world’s rules and use fictional data.

## “Where does Iva live?”

Use `find` with `{"name":"Iva"}`. For ambiguous names, match candidates
against the user’s context and ask only if the identity remains unclear.
If Iva is missing, report that result.

Check Iva’s `edges` for an outgoing `lives_in` link. Follow `next_offset`
until null (under `candidates` for `find`). Resolve linked places with
`node`. If there’s no such link, say that Iva’s home is unrecorded.

## “Iva lives in Ford. Save that.”

1. Resolve both names as above. Check that `lives_in` goes from a person to a place
   with `relationship` and `targets`. If Iva already has a different home,
   stop and report the conflict. The server can add links but can’t
   replace them.
2. Use `insert` for missing records. For a missing link, use `connect`
   with Iva’s ID as `from` and Ford’s as `to`. Pass the `revision`
   from `status` as `expected_revision` on each write.
3. Check for `committed`, then read the link back. If a call fails or the
   reply is lost, check what was saved before trying again. A failed link
   doesn’t undo earlier inserts. If the rules changed, read them again.

## “Can we track who’s on duty?”

Check the current fields first. For a new field, use the requested policy
for existing people. If it’s unspecified, ask whether Iva starts off duty
or her status stays unknown.

With permission, call `start_draft` for the next version, then `edit_draft`.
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
