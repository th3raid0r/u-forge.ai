# What Draft 5 can tell a returning GM

**Keep the eight types. Spend the next iteration on preserving the meaning of links as the campaign changes.** The model already separates people from organizations, holdings from custody, places from events, and printed rules from table decisions. Those distinctions did more work than a longer list of setting-specific fields would. An Event can now identify *which* of two otherwise identical preparations it resolved. It still can't guarantee that tomorrow's GM will read yesterday's words.

## Where precision ends

I tried the following in a separate, disposable v5 world over MCP, not in either reader handoff. The distinction matters: a valid graph is not necessarily a coherent history.

| Minimal operation | Actual result | Consequence |
| --- | --- | --- |
| Omit a scene ID or use `bell` twice on the same Place | Both rejected, `invalid_node` | Reordering cannot redirect a link by index. |
| Link `includes_scene` to the Place without a selector | Rejected, `invalid_edge` | A reader always has a specific item to inspect. |
| Add both `includes_scene` and `skips_scene` from the same hearing to that same item | Both committed | Report a conflict, not “last one wins.” Different hearings are fine. |
| Patch the linked scene from “Ring the bell.” to “Set fire to the court.”, retaining `bell` | Committed; the incident links were unchanged | Identity survived, meaning didn't. Old links now appear to describe a different action. |
| Point a foil's `current_recording` to a hearing with no write or foil link; then add a second target | First committed, second rejected, `invalid_edge` | One target is enforced. Correct provenance isn't. |

## Improvements in priority order

1. **Make substantive revisions explicit.** When editing a linked scene, objective or claim, show the affected events and ask whether this is a correction or a new intent. For a new intent retire the old item and give its replacement a fresh ID. For a material Rule revision keep the cited edition and create another Rule with its own source and validity. Don't let a spelling fix require a new record. Test by changing a petition *after* a ruling and asking a reader for its wording at judgment. A stable key is not a historical snapshot.
2. **Check for contradictions at handoff, not on every insertion.** A read-only report could show opposing scene outcomes for one occurrence, a current recording without a matching write, cycles in containment or chronology, and a partially linked Homebrew exception. Show the IDs and conflicting paths. Incomplete records are normal while a GM writes. Opposing evidence for a claim is also legitimate; don't flag it like an impossible scene result. Never “fix” an incomplete exception by making it global.
3. **Separate the event's roles when they matter.** One participant plus one foil per child action worked here, but `participants` doesn't mean operator and `involved_assets` doesn't mean output. A scribe, a notary and two devices reintroduce the first hearing's ambiguity. Try a single action with `witnessed_by` for the notary first. If input/output ambiguity persists, add narrow `reads_from` and `writes_to` links, not a type per profession. Dates on a parent bound context; they don't order siblings.
4. **Ask “as of when, and according to whom?”** A claim's owner is where the note lives, not proof of who said it, who believed it or who may see it. A verdict and a current recording are snapshots. Before adding more verdict values, test a forgery exposed and later rehabilitated: can a GM recover the ruling *before* rehabilitation? Use a dated adjudication Event linked to the claim, distinct from the evidence that motivated it. Likewise distinguish a known erase from a missing inventory check. Today scratch MCP can replace a pointer but cannot simply unlink it. Don't invent a write to represent ignorance.
5. **Budget for the person doing the recording.** Four transfers in two musters took four child nodes and twelve parent/actor/medium links before provenance and current contents. Generate opaque item IDs in the editor and offer one reviewable “record a transfer” action that previews those links together. Keep notes cheap when no future decision depends on the pairing. Test the next round with a GM authoring under time pressure, not just another reader of a carefully prepared fixture.

The [anchor support boundary](../../edge-anchor-design.md#compatibility-and-storage-choice) matters more for adoption than another genre test: the desktop relationship controls omit these links, Assistant writes are node-only, and legacy JSONL refuses a graph containing them. Use scratch MCP and a checkpoint for now. A successful MCP briefing does not certify a desktop handoff.
