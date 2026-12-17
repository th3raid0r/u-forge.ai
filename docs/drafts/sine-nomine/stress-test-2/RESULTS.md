# Stress test 2 · Can another GM take over mid-campaign?

**Yes for the new incidents.** Both cold readers recovered the older evidence after the carriers switched. The first also recovered both completion keys, including the retired one, and all four rule cases. The [first hearing](../STRESS-TEST-RESULTS.md) remains unsolvable: migrating the graph did not supply a missing pairing.

Two independent model sessions received only [the reader brief](READER.md), read-only access to the reopened campaign, the expected package and their own two starting names. The retrieval decisions, tempting wrong answers and deliberate unknowns were recorded privately before play. Answers were frozen before grading. These are two model handoffs, not a study of human GMs.

## Kestrel Weir · Dry Bell Inquest

The reader's decision: **“retrieve Frostprint F-09 from Tam”**. That is the older survey, not the recent assay. Taking the plate Neri carries today would give the party the recent assay.

| Briefing question | Grade | What the reader recovered |
| --- | --- | --- |
| 1. Stakes and opposition | Supported | Chaining Kestrel's pump threatens the fever ward; salt intrusion in Rime Fen threatens winter rice. Neri seeks public access against their own guild's members-only plan. The ruling does not prove the physical threat ended. |
| 2. Departure, completion and history | Supported | Pane 8 departure → Pane 10 ruling → Pane 11 return. The inquest (`5f9e5de0`) `completes` Neri's `open` (Kestrel, 2/2 signatures, now retired) and `sluice` (Lime, 3/3 votes). Neither Neri's `pilot` nor Snow Charter's `open` has a recorded completion; each stays 0/1. |
| 3. Evidence, custody and skill | Supported | Neri used **F-09** (`23b484aa`), now with Tam. Tam used **F-90** (`c6d2911c`), now with Neri. Both are held by Snow Charter and grant Salt Sight. Only Tam has independent `can_use` evidence; Neri's unaided ability is unknown. |
| 4. Source versus medium | Supported | Slate transfer `b68de86b` points via `derived_from` to the Lamp 73 dawn survey. Relighting changed calendars before the plates were cast on Pane 6 and used on Pane 10. No conversion or order between the two child actions is recorded. |
| 5. Scenes and claims | Supported | The bellmaker was skipped at the inquest and appeared on return. The Pane 10 assay refuted the salt claim. The diver's appearance and the buried silver remain unknown, as intended. |
| 6. Scope, cost and source | Supported | All four cases below, including the twin testing cups rationale and unchanged cost. |

**Salt Sight** — *The Brine Manual*, ed. 3, p. 41, “Tasting ice.” One wax seal and two breaths per invocation. The base Rule stayed intact. *Paired basins* modifies it only at the intersection of `applies_in` and `applies_during`.

| Samples per invocation | Wick Age | Glass Age |
| --- | ---: | ---: |
| Kestrel Weir | 1 | 2 |
| Lime Sluice | 1 | 1 |

## Morrow Ring · Vacuum escrow

**Pairing repeat: supported.** The second reader chose Buffer **R6** (`97fc1a01`) from **Jo**. Lex used it in Aft uplink to copy the Shift 202 oxygen audit. Jo used **R9** (`0b883d57`) for live readings in Port uplink; Lex now carries it. Air Trust holds both. The reader distinguished the pre-takeover audit from the later wafers and did not turn the Cycle 3 start of escrow into an exact date for either uplink. Same package, no new type or field.

**Reader failures:** none on the tested decisions. The second case repeated only the pairing and chronology (questions 3–4). Its missing regional stakes, objectives, scenes and rules were correctly reported as unknown, not scored as another full campaign pass. Neither reader guessed from current custody. Both distinguished faction holdings from unrecorded personal ownership.

## What was actually applied

Tested clean Git `c83083457fd0fe0e45f5828028441a7155b58299`. `make author-mcp` built the server; the [brief's focused test command](README.md#prepare-two-private-worlds) passed 23 tests across seven suites. No live inference or desktop tests. The two handoff components, not the overlapping opening, were replayed into a private world. Every edit after fixture setup went through isolated stdio MCP.

| Campaign checkpoint | Nodes | Directed edges |
| --- | ---: | ---: |
| Replayed v1, applied v2 and applied v3 | 24 | 48 |
| Departure | 40 | 85 |
| Return | 44 | 104 |
| Orbital case, restart and replay | 57 | 127 |

- **v1 → v2 applied** after approval. One of 18 affected nodes needed a repair: Eel Gate's two strings moved in order to `legacy_rumors`. Absent lists stayed absent. Neither *Witness* was lost. No verdict, recording assignment or completion was added.
- **First v3 preview discarded.** Exactly two conflicts: missing `objectives[0].id` on Siv and Brass Oars. A fresh read matched v2 after discard. Two separately guarded array patches added only `exemption` and `winter-crews`. Siv still had 1/2 seals at departure.
- **Second v3 preview applied** after approval: 14 affected nodes, no repairs or conflicts. Each application changed the campaign revision, not node IDs or edges. Reopened without schema privileges, `sine-nomine` v3 (`4410e908e66b77aaa2d78a07614fb7fcb7692abd0afc031b72519be1484b4033`) matched the direct install on all eight definitions, 52 plain directed type pairs and four anchored pairs. All releases had empty icon and polygon maps.

[Readback](readback.json) includes package identities, selective departure facts, the misfiled links, error and replay evidence, then **all** final nodes and directed keys with selectors. Earlier excerpts are not additional facts. This is a projection of MCP responses, not a legacy JSONL export.

## What could break the handoff?

**Model limits.** One event with two participants and two recording devices still permits two assignments. The migrated hearing remains ambiguous. Two child actions with one participant and one device each remove the ambiguity; `derived_from` distinguishes copying a source from merely following it. Neither the parent text nor current custody supplies that join. One prepared scene with no disposition still cannot distinguish a skip from an unobserved occurrence. Even when recorded, `dispositions[].during` and `rumors[].evidence` refer to occasions in **prose**, not by Event ID. Two same-named occasions could defeat that join.

**Tool behavior.** Two equal aims on Neri defeat text matching; two owners with `open` defeat a bare key. The inquest initially completed `open` and `pilot`. Replacing just `pilot` with `sluice` on the same owner preserved the sibling at both ends. Counters stayed at 1/2 and 1/3 until explicitly patched. After reordering to `pilot, open, sluice`, each patch located its key again. Editing the aim and retiring `open` preserved its target and completion.

| Attempt | Result |
| --- | --- |
| Redirect `sluice` onto the existing `open` completion | `duplicate_edge` |
| Patch index 0 with the pre-reorder version (now the pilot) | `stale_fact` |
| Complete retired `open` from a different Event | `invalid_edge`, retired anchor |

All three rejections left the full readback unchanged. After process restart, resending the exact reorder request with UUID `6efba3cb-0066-41e3-9609-fa395152c5ab` returned `replayed: true`. It did not revert the later aim, counters or retirement. The revision, facts and every directed key matched before and after replay, checked from both endpoints. Search refresh published 58 chunks; “Frostprint” had ten text hits but only two exact-name candidates. No unexpected tool failure was observed.
