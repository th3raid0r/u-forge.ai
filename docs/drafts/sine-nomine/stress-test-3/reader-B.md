```json
{
  "scenes": [
    {"k1": "occurred", "k2": "skipped", "k3": null},
    {"k1": "skipped", "k2": "occurred", "k3": null}
  ],
  "claims": {
    "Plume Yard": {
      "k1": {"evidence": ["against", "for"], "verdict": "mixed"},
      "k2": {"evidence": ["for", "against"], "verdict": "unverified"},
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

**Yes — ask Fen for Cinderfoil 3E.** It currently holds a faithful copy traceable to the original charter. The Kiln Union holds title; Fen carries it. Permission to borrow it is not established.

Package verified: `sine-nomine` v5, matching the supplied SHA-256.

### 1. The two Shade musters

Both happened at Plume Yard (`78f30c94`) on Turn 5 of Wheel Reckoning (`9f4803b0`). The explicit `follows` relationship establishes their order despite identical dates.

| Preparation | First `2a936488` | Second `1969d2a0` |
|---|---|---|
| k1 — Courier fires a flare, **East signal** | Occurred | Skipped |
| k2 — Courier fires a flare, **West signal** | Skipped | Occurred |
| k3 — The tallyman arrives | Unknown | Unknown |

The scene relationships select individual preparation IDs. No result is recorded for the tallyman.

### 2. Evidence versus GM verdict

| Owner / claim | First muster | Second muster | GM verdict |
|---|---|---|---|
| Plume Yard k1 — East shaft is venting | Against | For | Mixed |
| Plume Yard k2 — West shaft is venting | For | Against | Unverified |
| Plume Yard k3 — Well hides an ingot | — | — | Unverified |
| Rua (`ec5dda61`) k1 — Rua forged a stamp | Against | — | Refuted |
| Rua k2 — Rua owns a spare stamp | — | For | Unverified |

The evidence comes from explicit `supports_claim` and `contradicts_claim` relationships. Verdicts come separately from the claims’ credibility fields; omission means unverified. A dash means no recorded evidence on that occasion.

### 3. Charter provenance and custody

- **Drift 38:** Sealing (`96ba1e9a`) impressed the original charter in clay during Drift Reckoning (`30603473`). The operator is unknown.
- **Era boundary:** Installation (`e3825e47`) replaced wind flags with the wheel clock, ending Drift Reckoning and beginning Wheel Reckoning. Its exact date is unknown.
- **Turn 2:** Transfer (`c5d3bd5f`) made a faithful copy directly from the Sealing onto **7C**. Operator unknown.
- **Turn 5, first muster:** Rua copied the Sealing directly onto **E3** (`59ca784b`); Fen (`03b437cd`) wrote the shift roster onto **3E** (`b4717b3e`).
- **Turn 5, second muster:** Rua faithfully copied the earlier E3 charter recording onto **3E** (`4f396442`); Fen wrote current tariffs onto **E3** (`9282034c`).

There is no recorded write to 7C at either muster. The order of individual writes within each muster is unspecified.

| Mark | Asset ID | Current contents | Carrier |
|---|---|---|---|
| **3E** | `4e3e5696` | Faithful charter copy | Fen |
| E3 | `5e61c878` | Current tariffs | Rua |
| 7C | `e60f98f9` | Unknown | Rua |

All three are single-recording foils created during Wheel Reckoning and held by the **Kiln Union** (`f8b4a503`). The exact creation dates are unknown.

The proof chain is **3E recording `4f396442` ← E3 recording `59ca784b` ← original Sealing `96ba1e9a`**. E3’s subsequent overwrite does not change that provenance. Conversely, 7C’s historical write does not establish its present contents: it lacks a `current_recording` relationship.

**Fen alone has explicit unaided use** of Ink Lift. All three foils grant it, and the Union teaches it. Rua’s Ink Lift skill of 3 and Union membership do not independently establish an unaided grant.

### 4. Stakes and objectives

- **Local:** Plume Yard’s cracked hoist threatens the clinic’s supplies.
- **Regional:** Spreading ash fall threatens the grain harvest across Silt Fold (`4ce654ff`), which contains both Plume Yard and Marrow Yard (`3fb5b2a5`).

| Objective | Target | Votes | Completion | Retirement |
|---|---|---:|---|---|
| Rua k1 — Permanent public access | Plume | 2/2 | Second muster `1969d2a0` | Retired |
| Rua k2 — Permanent public access | Marrow | 2/2 | Not recorded | Not marked retired |
| Kiln Union k1 — Members-only entry | Plume | 1/2 | Not recorded | Not marked retired |

Rua’s Plume objective directly conflicts with her own Union’s restriction. Her identically worded Marrow objective is separate. Reaching a threshold does not establish completion or retirement; those are independent records.

### 5. Ink Lift

**Ink Lift** (`e67003da`), *Ash Tables*, edition 2, “Prints,” p. 16. Press a seal to print **two impressions per use**, costing **one wick per use**.

| Yard | Drift Reckoning | Wheel Reckoning |
|---|---:|---:|
| Plume | 2 | 1 |
| Marrow | 3 | 2 |

- **Shallow cut** (`ce18e406`) restricts Plume during Wheel Reckoning to one impression because ash clogged one die.
- **Deep cut** (`e7e311eb`) extends Marrow during Drift Reckoning to three impressions because the old triple press is still in service.

The other combinations retain the original rule. Neither modification changes the wick cost.
