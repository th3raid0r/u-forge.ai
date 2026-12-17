# Stress test 2 · Can another GM take over mid-campaign?

**Author brief. Give the reader only [READER.md](READER.md).** Continue the [first MCP playtest](../STRESS-TEST-RESULTS.md). Can the next GM distinguish what happened, what is true now and what was never recorded after an ontology upgrade, two more sessions and a restart?

[Completed populated upgrade and blind handoff results](RESULTS.md) · [MCP readback](readback.json)

## One campaign, two upgrade steps

The source is **only** the first stress test's `sine-nomine` v1 (`923deaa`). The target uses the Draft 4 changes from `b66c54d` plus objective anchors. Neither the pre-MCP schema nor the separate icon package participates. All three releases have empty icon and polygon maps.

| Package | Purpose | SHA-256 prefix |
| --- | --- | --- |
| v1 | First test: string rumors, objectives without IDs | `de5fa3eee5c3` |
| v2 | Preserve old claims and allow reviewed objective keys | `834f037f51cf` |
| v3 | Second test: structured rumors and anchored objectives | `4410e908e66b` |

The bridge is necessary. v1 rejects an undeclared objective ID, while v3 requires one. [Package rules](../../../ontology-packages.md#downstream-contracts) rename or default top-level fields; they cannot choose a different ID for every array item. Neither a repeated aim nor an array position is stable identity.

## Prepare two private worlds

From the repository root with Node.js and both historical Git commits available:

```bash
set -euo pipefail
server=$(make author-mcp)
make test-ci WORKSPACE_TESTS='cargo test --offline --locked -p u-forge-author --'
run=$(node docs/drafts/sine-nomine/stress-test-2/prepare.mjs "$server")
printf 'Server: %s\nRun directory: %s\n' "$server" "$run"
```

[prepare.mjs](prepare.mjs) builds the pinned chain under `$run/package` and uses the adjacent author CLI built by the test suite. `$run/campaign` reenacts **only** the two handoff components in the [readback](../stress-test-readback.json), not the overlapping opening snapshot. It creates 24 nodes and 48 edges with fresh IDs mapped in `$run/ids.json`. Both *Witness* assets must survive. `$run/control` is an empty, direct v3 install for comparison. The script takes no existing workspace path and applies no upgrade to a populated world.

Use isolated stdio MCP connections to the printed server. Never reuse a default connection, point at `data/db`, or use the original campaign as a test fixture. For the migration only, use `--workspace "$run/campaign" --author-schema "$run/package"` with permission to author schemas. For play and handoff, reconnect with `--workspace` alone. Use the [authoring skill](../../../../.agents/skills/world-authoring/SKILL.md); don't bypass the server for edits.

## Migration rehearsal

1. **Baseline.** Verify `status` against the v1 identity in the readback. Save fresh `node` and paged `edges` responses for the replayed IDs. The original hearing has two possible recording assignments. The GM key in the old report is not a stored fact. No migration may invent a pairing, rumor verdict, counter update or completion edge.
2. **Preview v2.** Follow the [schema session protocol](../../../scratch-authoring.md#schema-sessions). `start_draft` takes `expected_revision` from this world's `status`, `version: 2` and `exported_sha256` from `$run/package/sine-nomine.v2.ontology.json`. Inspect, validate and preview. Expect zero conflicts. Character and Place rename `rumors` to `legacy_rumors`; only Eel Gate has a populated list in this fixture. Verify exact strings and order, with absent properties still absent. No objective IDs yet.
3. **Approval gate for each step.** Present the exact preview including IDs, base, target, changes and conflicts. Only on explicit approval of that preview call `apply_draft` once on the same connection. Otherwise discard and report a preview-only run. Verify the new identity, changed revision, unchanged node IDs and directed edges, and only the expected property changes. Never reuse a preview after any write or restart.
4. **Prove v3 blocks.** With v2 active, preview v3 using its own digest and the new revision. Expect missing `objectives[0].id` on both Siv and Brass Oars. Discard; verify unchanged v2 state. Do not delete the offending objectives or alter their aims to get a clean preview.
5. **Backfill the two keys.** Resolve the actual owners by the fixture ID map. Review Siv's bread-boat exemption and Brass Oars' winter toll separately. For each, copy the current `properties.objectives`, add only `id: "exemption"` or `id: "winter-crews"` respectively, then `update_properties` with `change: {kind: "patch", path: "/objectives", value: <complete amended array>}`. Adding a missing leaf with a patch is not supported. Guard each call with a fresh request UUID, active revision and exact node fact version. Verify every old field, including Siv's departure counter, and all sibling facts. Stop on unexpected input or a stale guard.
6. **Preview v3 again.** Expect zero conflicts. Keep `legacy_rumors` as source evidence. The new typed `rumors` field is optional; any later transcription needs a claim and must not infer a verdict. Repeat the approval gate. Reopen and compare the active package, eight object definitions and allowed pairs with the fresh control. Compare identities within the campaign, not world revision tokens across worlds.

If blocked pending review, the control can exercise the new mechanics separately. A clean preview or a fresh install is **not** a successful populated upgrade.

**Rehearsal at `6b90ce8`:** the 24-node, 48-edge replay previewed one rename and no conflicts. A separate fresh v2 workspace populated with the previewed facts reproduced both missing-ID conflicts; after guarded key patches the v3 preview was clean. Discard preserved the input snapshots. The direct v3 control passed parallel completion, retarget, stale edit, retirement, carrier swap and receipt replay checks across restart. All three icon maps were empty. Neither populated upgrade was applied and the blind session is still to run.

## Run the session

Before writing, privately record a concrete decision, its intended answer, a plausible wrong answer and two deliberately unknown facts. Use a **new** incident rather than repairing the old hearing from the GM key. Make it reachable from the handoff names. Check `relationship.anchored_pairs` for `completes` (Event → Character or Faction objective) and `targets` (either actor's objective → Place). The `targets` tool lists plain pairs only. Follow all pages.

### Departure

- Give a character three objectives and their faction a conflicting one. Repeat a key across owners and an aim within the character. Use `from_anchor` on `targets` to distinguish places. Record partial progress and a departure Event.
- Use two same-name Assets with distinct inventory marks, one faction owner and different carriers. Both grant one ability; only one person has independent `can_use` evidence. Record threats at two geographic scales. Preserve an older source, a calendar change and a newer medium without inventing a conversion.
- Keep the base Rule intact. Make one Homebrew exception local to one place **and** one era. Provide a second place for comparison. Prepare two scenes and two claims.

### Return

- Record one parent Event and two child actions, each pairing one participant with one asset. Link the older source via `derived_from`, not just `follows`. Keep pairings out of parent prose. Exchange carriers using guarded `replace_relationship` so current custody suggests the wrong historical answer. Verify ownership and child links survive.
- Link the parent to two objectives on the **same actor** with `completes`. Correct one misfiled target by changing only the selector, keeping the owner UUID fixed. Verify the sibling link from both ends and confirm progress did not change automatically.
- Reorder the objectives and edit an aim. Locate each completed key again before patching the current index. Retire one completed objective, retaining its history. Check the third objective and the faction's same-key item did not change.
- Record one skipped scene for a specific occasion and let it occur later. Leave the other unresolved. Refute one rumor with evidence; leave the other unverified. Do not create a negative Event.

### Break it before handing it off

Try a stale patch after reordering, a duplicate target correction and a **new** link to a retired item. Require rejection and unchanged readback each time. Retain one successful edit's exact request, then make a later change to that fact. Restart on the same directory and replay the original request with its original UUID. Require `replayed: true` and no rollback. Verify revision and complete directed keys, including selectors. Refresh search; a text hit is not a join.

## Blind handoff

Give a fresh reader only [READER.md](READER.md), access to the reopened campaign, its package identity and **two starting names**: the local place and the new parent event. No transcript, setup scripts, reports, ID map or hints. Do not use legacy JSONL export; it cannot represent anchors.

Freeze answers before revealing the key. Grade each **supported**, **wrong**, **missing evidence** or **unsupported guess**. Recognizing a deliberate unknown counts as supported. Require the right historical asset, both completion keys, present custody, preserved history and all four rule-scope cases. Flag prose-only joins. Repeat the hardest pairing in another genre without schema changes.

Report the tested commit, preview vs applied steps, package, opening/final counts, rejected edits, replay result and minimum counterexamples. Separate model, tool and reader failures. Label any run without a cold reader a rehearsal. Keep the first report and readback unchanged.
