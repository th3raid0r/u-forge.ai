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

**Yes—ask Fen for foil 3E.** It carries a documented faithful copy of the original charter, via an intermediate recording. The Kiln Union holds title; permission to borrow it is not established.

Package verified: `sine-nomine` v5, SHA-256 `8134aac9f734b34a485855567f2d3ce95dffef9ba94b8580e7c1d26a559391ca`.

### 1. The two musters

Both Shade musters took place at Plume Yard (`78f30c`) on Turn 5 of Wheel Reckoning. The explicit `follows` relationship establishes their order despite identical names and dates.

| Preparation | First `2a9364` | Second `1969d2` |
|---|---|---|
| k1 — East signal: courier fires a flare | Skipped | Occurred |
| k2 — West signal: courier fires a flare | Occurred | Skipped |
| k3 — The tallyman arrives | Unknown | Unknown |

The flare scenes have identical action text but distinct triggers and preparation IDs. `includes_scene` and `skips_scene` establish the results; neither muster records a result for the tallyman.

### 2. Evidence versus GM verdict

| Owner and claim | First muster | Second muster | GM verdict |
|---|---|---|---|
| Plume Yard k1 — East shaft is venting | Supports | Contradicts | Mixed |
| Plume Yard k2 — West shaft is venting | Contradicts | Supports | Unverified |
| Plume Yard k3 — Well hides an ingot | — | — | Unverified |
| Rua (`ec5dda`) k1 — Rua forged a stamp | Contradicts | — | Refuted |
| Rua k2 — Rua owns a spare stamp | — | Supports | Unverified |

Evidence comes from the musters’ claim-specific relationships. Verdicts come separately from each owner's `credibility` field; an omitted verdict means unverified. A dash means no recorded evidence on that occasion.

### 3. The charter and its recordings

**Origin:** Sealing (`96ba1e`), Drift 38 of Drift Reckoning (`306034`), impressed the original charter in clay. The original operator is unnamed.

Installation (`e3825e`) subsequently replaced the wind flags with the wheel clock, ending Drift Reckoning and beginning Wheel Reckoning (`9f4803`). Its precise date is unknown. A Drift lasted until the prevailing wind changed, so no fixed conversion to Turns is justified.

All three Cinderfoils are single-recording media created in Wheel Reckoning.

| Mark / ID | Before musters | First muster | Second muster | Present recording | Carrier |
|---|---|---|---|---|---|
| **7C** `e60f98` | Turn 2: unnamed operator faithfully copied the original (`c5d3bd`) | No write recorded | No write recorded | **Unknown** | Rua |
| **E3** `5e61c8` | — | Rua faithfully copied the original (`59ca78`) | Fen wrote current tariffs (`928203`) | Tariffs | Rua |
| **3E** `4e3e56` | — | Fen wrote the shift roster (`b4717b`) | Rua faithfully copied the earlier E3 recording (`4f3964`) | **Charter** | Fen (`03b437`) |

All three belong to the Kiln Union (`f8b4a5`).

The proven retrieval chain is:

**Original clay `96ba1e` → E3 write `59ca78` → 3E write `4f3964`.**

The `derived_from` links establish provenance, while `current_recording` establishes present contents. E3's overwrite does not invalidate the copy on 3E. Conversely, 7C's historical copy does not establish what it holds now: its current-recording link is absent.

The paired writes within each muster have no recorded internal order; `part_of_event` establishes membership, not sequence.

**Unaided use:** Fen alone has an explicit `can_use` relationship to Ink Lift. All three foils grant it. Rua has an Ink Lift skill value of 3 and belongs to the Union, which teaches the ability, but neither fact establishes independent use.

### 4. Stakes and competing objectives

- **Local — Plume Yard:** A cracked hoist threatens the clinic's supplies.
- **Regional — Silt Fold (`4ce654`):** Spreading ash fall threatens the grain harvest. Both Plume and Marrow Yard (`3fb5b2`) lie within the Fold.

| Owner / objective | Target | Votes | Completion | Retirement |
|---|---|---:|---|---|
| Rua k1 — Permanent public access | Plume Yard | 2/2 | Second muster `1969d2`, Turn 5 | Retired |
| Rua k2 — Permanent public access | Marrow Yard | 2/2 | Not recorded | Not marked retired |
| Kiln Union k1 — Members-only entry | Plume Yard | 1/2 | Not recorded | Not marked retired |

The direct conflict is at **Plume Yard**, between Rua's public-access objective and the Union's members-only objective, despite Rua's membership. Her identically worded Marrow objective is distinct. Reaching a counter threshold, documented completion and retirement are independent facts.

### 5. Ink Lift and local variations

**Ink Lift (`e67003`)** — *Ash Tables*, edition 2, “Prints,” p. 16. Press a seal; print **two impressions per use**, costing **one wick per use**.

| Yard | Drift Reckoning | Wheel Reckoning |
|---|---:|---:|
| Plume Yard | 2 | 1 |
| Marrow Yard | 3 | 2 |

- **Shallow cut (`ce18e4`):** Plume during Wheel only. Restricts output to one because ash clogged a die.
- **Deep cut (`e7e311`):** Marrow during Drift only. Extends output to three because the old triple press remained in service.

Each modification is scoped by both place and era. Elsewhere the original two-impression rule applies. Neither modification changes the one-wick cost.
