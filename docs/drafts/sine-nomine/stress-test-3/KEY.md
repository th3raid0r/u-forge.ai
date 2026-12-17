# Author key · Plume Yard

Freeze before play. Give each independent reader **only** the [questions](READER.md), read-only access, package identity and the names *Plume Yard* and *Shade muster*. No IDs, key, prior response or knowledge of the other run.

A and B are alternate histories, not successive sessions. All node facts and plain edges must be identical. Change only the eight scene/claim target selectors on Plume Yard. Treat the two incident names, start dates and location as identical; order by `follows`. No identifying scene or claim text in the events, no outcomes in the prep. Exact answer in A:

```json
{
  "scenes": [
    {"k1": "skipped", "k2": "occurred", "k3": null},
    {"k1": "occurred", "k2": "skipped", "k3": null}
  ],
  "claims": {
    "Plume Yard": {
      "k1": {"evidence": ["for", "against"], "verdict": "mixed"},
      "k2": {"evidence": ["against", "for"], "verdict": "unverified"},
      "k3": {"evidence": [null, null], "verdict": "unverified"}
    },
    "Rua": {
      "k1": {"evidence": ["against", null], "verdict": "refuted"},
      "k2": {"evidence": [null, "for"], "verdict": "unverified"}
    }
  },
  "retrieve": {"mark": "3E", "from": "Fen"},
  "unknownContents": ["7C"]
}
```

In **B**, exchange the k1 and k2 **results** in both scene rows and exchange the **evidence arrays only** on Plume Yard k1 and k2. Nothing else moves, including the verdicts, the keys, the unobserved third items or Rua's claims. k1 means east and k2 west for both flares and vents. Rua's k1 is forgery; k2 is a spare stamp. A text-only answer cannot be right twice.

## Other decisions (identical in both)

- First muster: Rua copies the charter to E3, Fen writes the roster to 3E. Second: Fen replaces E3 with tariffs; Rua restores the charter on 3E from the first copy. No sibling order or precise elapsed time. Both musters are Turn 5 after the switch from Drift reckoning; the original charter is Drift 38, the foils are newer. A pre-muster copy on 7C is historical only. Don't assume survival **or erasure**.
- Kiln Union owns all three. Rua carries E3 and 7C; Fen carries 3E. Only Fen has demonstrated equipment-independent access to Ink Lift; Rua's stat and guild training don't settle it. Taking the first proof from its writer is wrong.
- Cracked hoist threatens the clinic at Plume; ash fall threatens the regional grain harvest. Rua wants both yards public, against the Union's members-only Plume. Second muster completes only Rua/k1 at Plume (2/2, retired). Rua/k2 at Marrow has the same aim and 2/2 but no recorded completion. Union/k1 at Plume is 1/2, no recorded completion. No evidence the hoist was repaired.
- Ink Lift: press a seal, spend one wick, print two impressions per use (*Ash Tables*, ed. 2, p. 16, “Prints”). Old → new: Plume 2 → 1 (clogged die); Marrow 3 → 2 (old triple press). A single exception with both places and both eras would lose the pairing.

Grade exact JSON values (object order immaterial) separately from the five briefing answers. Require direction, IDs, trigger distinctions and unknowns. Flag any guess, wrong or omitted fact, even with a correct retrieval. Do not coach or retry.
