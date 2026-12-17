# Sine Nomine playtest → Draft 5

This is a package upgrade from the [second playtest](stress-test-2/RESULTS.md), **not** an upgrade of the shipped defaults, the icon demo or a loose import. [releases.mjs](releases.mjs) emits the complete pinned `sine-nomine` chain, with empty icon and polygon maps, in a private temporary directory. It opens no world. Keep the five files together.

| Release | SHA-256 | Change |
| --- | --- | --- |
| v3 | `4410e908e66b77aaa2d78a07614fb7fcb7692abd0afc031b72519be1484b4033` | Test 2: objective anchors, structured rumors |
| v4 | `8012e7198b06ee50f70355eb4301c3d09b370582edc8c650d7103978c930a5fa` | Allow optional IDs on Place encounters and both rumor lists |
| v5 | `8134aac9f734b34a485855567f2d3ce95dffef9ba94b8580e7c1d26a559391ca` | Require those IDs; add retirement, six anchored Event pairs and one current-recording pair |

## Fresh install (used for the reader trial)

From the checkout root with Node.js 22+, jq and Git history including `923deaa` and `b66c54d`:

```bash
set -euo pipefail
draft=docs/drafts/sine-nomine
pkg=$(node "$draft/releases.mjs")
server=$(make author-mcp)
make test-ci WORKSPACE_TESTS='cargo test --offline --locked -p u-forge-author --'
world=$(mktemp -d)/world
source_json=$(jq -c --arg directory "$pkg" '{source:"package",directory:$directory,
  target:{ontology:.release.ontology,version:.release.version,sha256}}' "$pkg/sine-nomine.v5.ontology.json")
"$(dirname "$server")/u-forge-author" --workspace "$world" init "$source_json"
```

Open a private stdio connection with `"$server" --workspace "$world"`. Check `status` against the returned revision and v5 identity. Expect eight types, 53 plain directed pairs and ten anchored pairs. Use `relationship` for the latter, not `targets`. Do not use the project default world.

## Populated v3: review the keys between steps

[Package rules](../../ontology-packages.md#downstream-contracts) can't assign different keys to nested items. v3 forbids adding them; v5 rejects missing ones. Both upgrades therefore have empty automatic rule lists. **Don't skip v4** on a populated world.

1. Start from an [offline checkpoint](../../graph-checkpoint.md) and a disposable restored copy. Verify the exact v3 package. Use the private [schema session](../../scratch-authoring.md#schema-sessions) with the generated directory. For **each** upgrade use the active revision and target digest, inspect, validate and preview. Require an explicit approval of that exact, conflict-free preview before applying once in the same session. Otherwise discard. Reopen and verify the identity, facts and directed links, including objective selectors. Neither release should rewrite facts.
2. After installing **v4 only**, review **each** existing item on each actual owner. The following is the entire proposed backfill for the [frozen v3 final snapshot](stress-test-2/readback.json), not an index-based mapping for other worlds.

   | Owner UUID prefix | Collection | Reviewed item → new ID |
   | --- | --- | --- |
   | Eel Gate `b282911b` | encounters | masked fiddler → `duet`; eel seller → `seller` |
   | Kestrel Weir `fc63f4fc` | encounters | bellmaker → `bond`; reed diver → `banner` |
   | Kestrel Weir `fc63f4fc` | rumors | salt water → `salt`; buried silver → `silver` |

   Read the full UUID and current node, copy the complete array in place, add only the reviewed `id` to each object, and [patch](../../scratch-authoring.md#update-saved-facts) `/encounters` or `/rumors` with the amended array. Use a fresh request UUID, v4 revision and that read's exact fact version per call. Verify the entire result and reread before the next edit. Stop on differences, duplicates or stale guards. Leave absent lists absent; preserve original `legacy_rumors` strings, previous verdicts, evidence and dispositions verbatim.
3. Preview **v5** with the updated facts and repeat the approval gate. No change to old keys, counters, custody or recordings follows from these IDs. Create evidence links **only** on separately verified occasion/claim or occasion/scene matches. Never infer a current recording from a historical use, or resolve the first hearing's ambiguous pairings from an author's answer key.

This is the migration path and proposed data review, not a report of a populated upgrade. The new trial exercises only a direct v5 install.
