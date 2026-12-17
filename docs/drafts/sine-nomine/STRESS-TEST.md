# Stress-test brief · Sine Nomine draft 3

**Historical brief.** For the next session, use [stress test 2](stress-test-2/README.md). The tool limitations below describe [round one](STRESS-TEST-RESULTS.md).

## The promise

A GM should be able to put down a campaign for six months, come back, and ask: **Who wants what here, what changed while the party was away, and which rules apply tonight?** Another GM or an assistant should be able to answer from the saved world, without the author's memory or the original chat. Where the evidence runs out, the answer should be “unknown.”

We want the same eight types to work for a star sector, a fantasy frontier, a corporate city and a post-collapse settlement. The inspiration is the sandbox play of the *Without Number* family, not a transcription of its books. Moving toward Traveller, D&D or Pathfinder should mostly mean changing content and rules, not redesigning the world graph.

## Your assignment

Try to break that promise. Start with the [draft 3 schemas](https://github.com/th3raid0r/u-forge.ai/tree/923deaa476115cc6b4ef3b3610f50caf1203a56d/docs/drafts/sine-nomine/schemas) at `923deaa`, not the shipped legacy set. Use the [world-authoring skill](../../../.agents/skills/world-authoring/SKILL.md) with a fresh, disposable scratch world. Verify the package and empty graph before writing. Never reset an existing campaign. The [draft 3 README](https://github.com/th3raid0r/u-forge.ai/blob/923deaa476115cc6b4ef3b3610f50caf1203a56d/docs/drafts/sine-nomine/README.md) explains the design; invent your own scenario rather than replaying its example. Test the draft unchanged before proposing fixes.

**Run a session, then hand it off.** Record a small opening situation, play out one consequential change, then answer the following from fresh graph reads alone. If possible, give the questions to a reader who has not seen the scenario notes.

- Who owns an asset, who carries it, and who can use its ability without it? Give a character and their faction conflicting objectives.
- What threatens this map cell at local and regional scales? Include a false rumor and an encounter that never happens. Can the reader separate both from history?
- Can the reader establish that a record predates a calendar change without inventing an elapsed duration? Distinguish the age of an object from the age of its information.
- Change a rule in one place during one era. Compare the same place in another era and another place in the same era. Can the reader explain the exception and still recover the unmodified source rule?
- Retell the hardest case in a different genre. What had to change beyond the content?

## What to bring back

For each failure, give the smallest example, the question, the expected answer, what the stored data supports, and the exact field, edge or missing operation responsible. Flag answers that depended on name matching, duplicated prose or facts remembered from the chat. Report one thing that worked especially well, too.

Separate **model gaps** from **tool limitations** and **future features**. For example, the scratch server cannot replace links; that alone doesn't mean ownership is unrepresentable. Automated rule execution, PDF ingestion, roll tables and calendar conversion are out of scope. The test is whether a human or assistant can reason correctly from what survives, and how much work it took the GM to put it there.
