# u-forge.ai · Universe Forge

A local desktop workspace for tabletop game masters. Connect people, places,
events and rules on a canvas. Edit either end of a relationship, trace what
an actor could know, or search your notes. Your world lives in SQLite.
**No account or model is required** for editing or keyword search.

![Siv’s viewpoint on the Eel Gate canvas, with the highlighted route to the gate and the objective that links them](assets/images/u-forge-ai.png)

## Run on Linux

Download the x86_64 [AppImage](COMPAT.md) and its `.sha256` file from
[Releases](https://github.com/th3raid0r/u-forge.ai/releases/latest). In a
directory containing just that release, verify before running:

```bash
sha256sum --check u-forge-*-x86_64.AppImage.sha256 &&
  chmod +x u-forge-*-x86_64.AppImage &&
  ./u-forge-*-x86_64.AppImage
```

This is alpha software. The instructions below describe the checkout; a
released build may differ. [Build from source](BUILD.md) for these features.
**[Back up an existing world](docs/graph-checkpoint.md) before opening it
with another build.** Opening can upgrade the database.

## Start a world

1. In **Create your world**, keep both paths and click **Next**, then **Create**.
   This opens [Eel Gate](defaults/example_data/eel-gate/) with 16 items and
   31 relationships. Choose **Start without initial data** for just the
   [Sine Nomine rules](docs/sine-nomine.md), or [supply your own](.rulesdir/schema-system.mdc).
2. To reproduce the screenshot, select **Siv** in World. Open **Relationships**
   in Details, then **Viewpoint → Use selected actor** on the canvas. The
   diamond on the line to Eel Gate ties it to one objective: *Exempt bread boats*.
3. Try **Words** search for *Witness*. Two assets share the name. Follow each
   `current_recording` to a recording event, then `involves` to its operator.
   [Custody and authorship can differ](docs/sine-nomine.md#keep-a-history-another-gm-can-read).

**Viewpoint is a GM aid, not a player-safe screen.** Private notes remain
inspectable, including [the source of a shared clue](docs/sine-nomine.md#tell-one-person).

## Optional Assistant

[Lemonade](https://github.com/lemonade-sdk/lemonade)
models add semantic search, reranking and Assistant chat. Tool-capable chat
can also change facts. Review [model settings and data sharing](docs/manual-routing-policy.md)
before using an external service or enabling remote chat. Even a local server
can forward history and tool results to a remote provider.

Reopen saved replies offline. **Copy** takes selected text, or the original
Markdown if nothing in that reply is selected. Links are inactive; remote
images aren't fetched.

## Move data

- [Desktop JSONL](.rulesdir/json-data-formats.mdc): import and export simple
  records. Import matches names; this is **not a backup**.
- [World handoff](docs/world-handoff.md): give another GM a complete Sine
  Nomine v1 campaign from a package-backed scratch world, including secrets.
- [Ontology releases](docs/ontology-packages.md): share rules without facts.
- [Offline checkpoint](docs/graph-checkpoint.md): recover a committed graph
  or rehearse an upgrade. Chat history needs a separate backup.

## Development

Proposals include a timeline, a map based on `located_in`, session transcription
with speaker attribution and importing sourced rules from PDFs. These aren't
release promises. Track scope and decisions in [GitHub Issues](https://github.com/th3raid0r/u-forge.ai/issues).

[Build, test and release](BUILD.md) · [Architecture](ARCHITECTURE.md) ·
[Configuration and paths](.rulesdir/environment-config.mdc) ·
[Scratch CLI and MCP](docs/scratch-authoring.md) · [UI driver](docs/ui-driver.md) ·
[Agent instructions](AGENTS.md)

MIT License. Your worlds belong to you. [Support u-forge on Ko-fi](https://ko-fi.com/P4U0251C4T).
