---
name: world-authoring
description: Set up the world authoring MCP server, look up facts, add people and places, or preview rule changes in a test world.
---

# Work in the connected world

Run `u-forge-author-mcp` directly from Cargo’s target directory. If needed,
[build and configure it](references/setup.md). Don’t ask where to install it.

**Use MCP for every world operation, even reads.** Never use the authoring
CLI or access world files directly. If a tool is missing, say what’s blocked.

For world work, use an approved test world and made-up data. Call `status`
first. Check `types` and `describe` for the world’s rules.
The names below are examples, not defaults.

## “Where does Iva live?”

Look up Iva with `find` (`{"name":"Iva"}`). If there are two Ivas, ask which
one. Check her `edges` for a `lives_in` link **from** her ID. Check every page
using `next_offset`. Look up the destination with `node`. Answer “Iva lives
in Ford” only if the link confirms it. Don’t write anything.

## “Iva lives in Ford. Save that.”

1. Look up both names. Check that `lives_in` goes from a person to a place
   with `relationship` and `targets`. If Iva already has a different home,
   stop: the server can’t replace that link.
2. Use `insert` only for missing records. Use `connect` only if the link is
   missing, with Iva’s ID as `from` and Ford’s as `to`. Pass the `revision`
   from `status` as `expected_revision` on each write.
3. Check for `committed`, then read the link back. If a call fails or the
   reply is lost, check what was saved before trying again. A failed link
   doesn’t undo earlier inserts. If the rules changed, read them again.

## “Can we track who’s on duty?”

If that field is missing, ask how to treat existing people. For example,
should Iva start off duty, or is her status unknown?

With permission, call `start_draft` for the next version, then `edit_draft`.
Use the latest draft ID for `inspect_draft`, `validate_draft` and `preview_draft`.
Show the exact preview. Explain whose records would change and flag conflicts.

**Wait for explicit approval of that preview.** If declined, use `discard_draft`.
If approved, call `apply_draft` once in the same session with those draft and
preview IDs. Never retry automatically. Changes require a fresh preview and
approval. Recheck the rules, facts and links after applying.

To reuse the rules elsewhere, `export_release` saves rules only, not facts.
On a separate connection to a matching world, pass the exported release’s
hash as `exported_sha256` to `start_draft`. Verify the target and get approval
for that world’s own preview.
