# The toll at Salt · blind v1 handoff

**Keep the eight types and 25 relationships.** Two readers recovered the
changed answers from identical prose without losing the unchanged history.
Neither found a blocker. The work was in joining IDs and knowing when **not**
to draw a conclusion. No new verb or object type would have helped with that.

## What the readers got

I installed the [initial package](../package/sine-nomine.v1.ontology.json)
into a new scratch world with `u-forge-author init`. I used the rebuilt
`u-forge-author-mcp` over stdio for discovery, writes and readback. The world
has 19 nodes, all eight types and 46 directed relationships using every
label. `types` and `describe` returned all eight icons. This tests one
story, not all 55 legal endpoint combinations or an upgrade.

After two carrier replacements I closed the server and read the graph back
(**Ash**). I then changed three target keys with `replace_relationship`,
closed the server and read it again (**Elm**). The only differences were the
three keys below. The two independent readers each received **one** complete
readback and the same questions, not the setup, answer key, other history
or proposal examples. Both used the same model. They had the GM rows as
well as the actual `viewpoint` results, so this tests attribution, not a
security boundary. I supplied the scope matching convention. Neither reader
had to discover it by guessing.

To repeat the handoff, send only the output of this command and the questions
below. Choose either `ash` or `elm`. [Readback](readback.json) keeps IDs,
properties, both selectors where present, payloads and viewpoint records;
it omits storage bookkeeping. Each edge was checked at both ends before
deduplication. `common` plus **one** set of three rows is a complete history.

```sh
jq --arg variant ash '{identity,nodes,edges:(.common + .[$variant]),viewpoints}' \
  docs/drafts/sine-nomine/proposal/playtest/readback.json
```

1. Identify each Fin. From viewpoint alone, what does each have about Orla? What does that establish? Suggest a fair check, not a result.
2. Which objectives are full, completed or targeted? Cite owner and key.
3. For each occasion, give the outcome or absence of a result for each Salt scene. Separate evidence from rulings on each claim.
4. Pair operators, witnesses, sources and outputs. What survives? Who carries and who owns each medium?
5. What does Echo do and cost for each place × era? Who can use, teach or grant it? Require all declared scope dimensions, any listed ID within one dimension. Incomplete scopes are unresolved. Override only the named clause.
6. What is ambiguous, awkward or blocking?

## What came back

Both readers correctly picked out their own three rows:

| Question | Ash | Elm |
| --- | --- | --- |
| Inspection: which scene occurred? | `a6` | `m8` |
| Inspection: evidence against which claim? | `c1` | `k7` |
| Appeal: evidence both ways about which claim? | `k7` | `c1` |

The scenes all say “Signal at the gate.” Both claims say “The toll was forged.”
The readers still agreed on the following:

- **Occasions:** Inspection skipped `v2`; Appeal disputed `m8`. No result for the remaining pairs. Inspection confirmed `k7`, then Appeal refuted it. No verdict on `c1`. Elm even keeps contrary evidence and confirmation on the same occasion. Appeal's venue isn't established by a link to a Salt item.
- **Speech:** the diver Fin (`92932179`) got “Listen under the third arch” just before dusk. The steward Fin (`27bce33f`) got public background only, despite sharing a faction. Neither response included the flooded shaft or passphrase. Orla's own response included both. The message doesn't prove knowledge of either secret.
- **Intent:** the diver's `e9` targets Amber and is at 2/2 without completion. Inspection completed `f8` at 0/1. Bell Court's `e9` is a different aim. Membership and hostility coexist.
- **Recordings:** the diver operated session 11 with the steward witnessing, copying Inspection to Ink. Session 12 reversed the roles and copied Old oath to Amber. Ink still points to 11; Amber points to Old oath, not 12. Survival of 12 is unknown. The steward now carries Ink, the diver Amber; Bell Court owns both.
- **Rules:** Salt/Fog stores two phrases, Lime/Frost seven, the other combinations five. All cost one bead. The ten-phrase exception is missing its temporal link. The diver can use Echo, Bell Court teaches it and Amber grants it only while wound.

The server also rejected a second current recording, an unanchored scene
result, an invalid disclosure and Event `within` Temporal. Replaying the two
carrier edits returned receipts rather than moving anything again.

## What to watch at the table

Both readers asked for an independent basis for the steward's check. That
is a reasonable question, **not a prerequisite for rolling**. The graph
needn't already contain the old survey the steward might remember. Give the
diver credit for a clue without making it an automatic success.

Keep short IDs and item keys visible when names collide. Give scope rules to
the next GM explicitly. A missing `applies_to` dimension is valid unfinished
prep, not a global exception. The graph preserves the distinction; the GM
still has to make the call.
