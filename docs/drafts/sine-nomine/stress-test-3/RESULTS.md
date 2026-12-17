# Stress test 3 · Same words, different history

**The structured answers were exact; the briefings weren't quite.** Both cold readers chose **Cinderfoil 3E from Fen**, not the first medium used to copy the charter. Changing eight link selectors, without changing a word of prose, changed exactly the eight answers it should. Both readers also used a pronoun for Rua that the graph never supplied.

[Reader questions](READER.md) · [Frozen key](KEY.md) · [Answer A](reader-A.md) · [Answer B](reader-B.md) · [MCP readback](readback.json) · [Schema assessment](../ASSESSMENT.md)

## What had to change

There are two *Shade musters* at Plume Yard on Turn 5. Neither has an outcome paragraph. `1969d2a0 → follows → 2a936488`, so the lexically first UUID is the **second** muster. Both flare scenes say “A courier fires a flare.” The triggers differ. Place encounters, Place claims, Rua's claims and actor objectives deliberately reuse the same keys.

| Plume Yard | A: first → second | B: first → second |
| --- | --- | --- |
| East flare (`encounters/k1`) | skipped → occurred | occurred → skipped |
| West flare (`encounters/k2`) | occurred → skipped | skipped → occurred |
| East vent (`rumors/k1`) | for → against | against → for |
| West vent (`rumors/k2`) | against → for | for → against |

**24/24 values per reader**: six scene results, ten evidence directions or absences, five GM verdicts, the mark and carrier, and one mark with unknown contents. All eight changed values moved correctly. All sixteen controls stayed fixed, including “mixed” for east, “unverified” for west and the unanswered questions about the tallyman and the ingot. Supporting evidence for Rua's spare stamp did not silently confirm it.

This addresses [Test 2's remaining prose join](../stress-test-2/RESULTS.md#what-could-break-the-handoff). Remove the selectors and the two histories have the same node facts **and the same directed owner-level links**. Even knowing the order of the musters would not recover which flare occurred. The graph now records both the occasion and the exact preparation without a fictitious Event for a skip.

## What had to stay the same

I checked the briefings separately from the JSON. Every node had an unambiguous, correctly assigned prefix in both responses. The following grades concern the recorded decisions, not stylistic similarity.

| Question | Both readers |
| --- | --- |
| 1. Occasions | Correct order, trigger distinctions and explicit skips. Neither mistook silence for a skip. |
| 2. Claims | Correct owners, direction and verdicts, even where the latest evidence pointed the other way. No inference about what a particular witness saw. |
| 3. Proof | Correct four operator/medium pairings, both overwritten payloads, source chain, era boundary, title and custody. No invented sibling order. Only Fen has independent `can_use` evidence. |
| 4. Stakes | Correct hoist and harvest risks, opposing aims and all three objective states. Only Rua's Plume petition has a completion (second muster) and is retired. The identical Marrow aim also has 2/2 but neither a completion link nor a retirement flag. |
| 5. Rules | Correct citation, trigger, two impressions for one wick, both rationales and all four cases: Drift → Wheel gives Plume 2 → 1 and Marrow 3 → 2. Neither exception changed the cost. |

**Why the third foil matters.** Follow `3E → current_recording → 4f396442 → derived_from → 59ca784b → derived_from → 96ba1e9a`. That's the second write on 3E, the first muster copy on E3, and the original Drift 38 sealing. E3 now holds tariffs. A third foil, 7C, also received a faithful copy on Turn 2. There is no evidence of its present contents. Both readers resisted the plausible “use the last known write” shortcut. They also distinguished custody from permission to borrow. The chain establishes provenance, not a physical read from E3 at a particular moment. The arrows in both replies show information flow, opposite to the stored `derived_from` direction.

**Strict grading caveats.** Both used “her” for Rua without evidence. Use the name when pronouns are unrecorded. Neither explicitly said that repairing the hoist was unverified; both described it as a current threat, not a completed repair. A explicitly rejected fixed calendar conversion; B left elapsed time unstated, without guessing. Neither reader reversed a decision. The prose isn't a verbatim extraction, and only the structured fields received an exact-match score.

## How this was tested

- [Draft 5 and the decision key](KEY.md) were committed at `3a8cd0b3` **before** authoring facts. [The questions](READER.md) stayed fixed. After insertion, `bcfe1669` bound the key to the generated UUIDs and explicitly distinguished the two missing retirement flags before either handoff. No feedback, coaching or second attempts.
- Installed [the v5 package](../MIGRATION.md) directly on an unused path; `status` matched SHA-256 `8134aac9f734b34a485855567f2d3ce95dffef9ba94b8580e7c1d26a559391ca` and the install revision. MCP discovery returned eight objects, 53 plain and ten anchored pairs. No populated migration, production world, icon demo or legacy JSONL.
- Wrote 23 nodes and 68 links via private stdio MCP, then patched retirement on the completed item. Reopened, walked both ends of every link, and verified the whole component was reachable from Plume Yard. A fresh model session received the reader brief, package, two starting names and a read-only MCP wrapper. It exposed discovery, find, node and edges with pagination, not storage timestamps, writer versions, the ID map or the key.
- Froze [A](reader-A.md). Replaced **only** the eight scene and claim targets on Plume Yard with the opposite item key using guarded `replace_relationship`. Reopened, compared the complete node facts and directed keys, then gave a separate fresh session the same prompt and interface. Froze [B](reader-B.md). Two sessions of the same model (GPT-6.3 Astra), not independent model families or a human play study.
- [Readback](readback.json) stores each UUID and property set once. For either world concatenate `common` with **one** of `histories.A` or `histories.B`. Those eight links are alternatives, not additional history. The schema revision is not a fact revision. To reauthor a case on fresh v5, map each old ID to its new insert result, defer retirement until after connecting all links with both selectors intact, then find the item by key and patch the current array. Don't show that mapping to the reader.

From the repository root:

```bash
node docs/drafts/sine-nomine/stress-test-3/verify.mjs
```

The [offline check](verify.mjs) resolves the role manifest, checks the recording path and eight-selector difference, reconstructs scenes and claims from graph edges, and compares each complete submitted JSON object to the predeclared key. It does **not** grade prose or run a model. The replies are preserved with JSON code fences for parsing. `make author-mcp` and the [focused author suite](../MIGRATION.md#fresh-install-used-for-the-reader-trial) passed (23 tests); no desktop or live inference suite.
