# Cold handoff · The party needs proof

You have the expected package, a read-only MCP connection and two starting names: a site and a muster. Use **only** that world. Check status against the package before continuing. Start with find; follow all candidate and edge pages. Resolve UUIDs with node. Use describe and relationship to interpret fields, directions and endpoint selectors. Do not consult files or ask the author.

Can we bring a recording of the original charter tonight? Give a short GM briefing with **unambiguous ID prefixes** and the evidence behind your answers. If something is unknown, say why. Don't fill gaps from similar names.

1. Reconstruct the musters in order. For each, which prepared scenes happened, which were explicitly skipped and which are unknown? Distinguish the actual preparations, not just the words common to them.
2. For each claim on each owner, what weighs for or against it, on which occasion? What is the GM's current verdict? Separate these two questions.
3. Who wrote what on each medium at each muster? Give the chain back to the original, dates as far as known, present contents, custody and title. Which medium would you ask for, from whom? Who can use its ability unaided?
4. What's at risk locally and regionally? Where do objectives conflict? Which ones were completed when? Include counters and retirement.
5. Give the original ability, citation and cost. How many outputs at each yard in each era, and why?

Start with one JSON object for the table, then explain in prose. Use arrays in chronological order for the musters. For each muster and each site encounter ID give `"occurred"`, `"skipped"` or `null`. For each owner (use name) and rumor ID give an array of `"for"`, `"against"` or `null` by muster, plus the verdict. Use inventory marks, not UUIDs, for the retrieval decision.

```json
{
  "scenes": [{"<key>": "<result>"}],
  "claims": {"<owner>": {"<key>": {"evidence": [null], "verdict": "<verdict>"}}},
  "retrieve": {"mark": "<mark>", "from": "<name>"},
  "unknownContents": ["<mark>"]
}
```

Include all entries, including unresolved ones. Return your final answer before any discussion.
