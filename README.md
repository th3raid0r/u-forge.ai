# Universe Forge

**“Bread boats go free. Can we prove it?”**

Six months ago you wrote a rumor about a tollgate. Now the party has a boat
full of bread. **u-forge.ai** is a local desktop app for building tabletop
worlds. Follow the links on your canvas or ask the optional AI Assistant
to trace the evidence for you.

[Run on Linux](#run-on-linux) · [Eel Gate](#start-a-world) · [Ask the Assistant](#talk-to-your-world)

<a href="assets/images/u-forge-ai.png">
  <picture>
    <source media="(max-width: 600px)" srcset="assets/images/eel-gate.png">
    <img src="assets/images/u-forge-ai.png" alt="Siv’s goal is to exempt bread boats at Eel Gate. The Assistant traces the old pledge to Orra’s shell, not the Witness Siv carries.">
  </picture>
</a>

The rumor at Eel Gate says *Nobody promised free passage.* Siv recorded
the promise on a shell called a Witness. So the party asks Siv to hand
it over. **Right person, wrong shell.** Orra carries the promise. Siv
carries the ruling.

Campaigns grow sideways like that. You never wrote an answer to the party’s
question. You wrote enough of a world to work one out.

## Run on Linux

> [!CAUTION]
> **Start a new world for the v0.2.0 beta.** Migration of existing worlds and
> custom schemas is unsupported. [Back up your world](docs/graph-checkpoint.md)
> and leave the original untouched. Startup can upgrade the database before
> the window opens. Test old data only on a disposable copy in a separate profile.

Get the **v0.2.0-beta.1** [Linux x86_64 AppImage](COMPAT.md) and its `.sha256`
file from [GitHub Releases](https://github.com/th3raid0r/u-forge.ai/releases)
or [build from source](BUILD.md). In the download directory, run the block
below each time to keep beta settings and worlds separate from your usual
profile. Double-clicking the AppImage won’t select this beta profile.

```bash
app=u-forge-0.2.0-beta.1-x86_64.AppImage
beta="$HOME/.local/share/u-forge-beta.1"
sha256sum --check "$app.sha256" && chmod +x "$app" &&
  XDG_CONFIG_HOME="$beta/config" XDG_DATA_HOME="$beta/data" "./$app"
```

**Feature freeze:** the [v0.2.0 beta](https://github.com/th3raid0r/u-forge.ai/issues/294)
is for bug fixes and small corrections. [Tell us what broke](https://github.com/th3raid0r/u-forge.ai/issues/new)
with your Linux distribution, what you tried and what happened.

## Start a world

Choose **Empty World** for the [default schema](docs/u-forge-default.md) without
sample data, or **Import Schema/World** for your own schema and optional
data file. **Create a location** saves a randomly named place and opens it
in Details. If your schema requires more fields, complete the draft and save.

The app prepares local AI in the background. You can queue more chat models
or turn on **HQ embedding** for a second indexing pass. You can also start
editing and searching by keyword without waiting for downloads.

Choose **Demo World → Start exploring** to open [Asterion Station](defaults/example_data/asterion/).
The miners are on strike, the station is running out of air, and someone is listening.

For the Eel Gate walkthrough below:

1. In a fresh world, use [Import World Handoff](docs/world-handoff.md#export-and-import-in-the-desktop)
   and select `manifest.json` from the complete [Eel Gate directory](docs/world-handoff.md#try-asterion-station-or-eel-gate).
2. Open **Search**, choose **Words** and search for *bread*. Open **Old pledge**:
   “Bread boats shall pass free.” Select the other hit, **Siv**. Open **Relationships** in
   Details and choose **Viewpoint → Use selected actor** on the canvas.
   Zoom in. The diamond on the line to Eel Gate ties one particular objective
   to the gate: *Exempt bread boats*.
3. Back in **World**, open **The second seal**. It completes that objective.
   In **Relationships**, click **Edit** beside `adjudicates` to see the verdict
   on that exact rumor: *refuted*. Click **Cancel** to leave it unchanged.
   Does the tollkeeper back down or demand the original promise? Your call.

**Viewpoint is a GM aid, not a player-safe screen.** Private notes remain
inspectable, including [the source of a shared clue](docs/u-forge-default.md#tell-one-person).

## Talk to your world

*Who carries the Witness that recorded the old pledge about bread boats?
Check both shells.* [See the Assistant’s answer](assets/images/witness.png).

Check the answer yourself. Search **Words** for *Witness*. Follow each
`current_recording` to its event, then `derived_from` to the source and
`involves` to the operator. Orra carries **ochre 18**, the pledge Siv recorded.
Siv carries **cobalt 17**, Orra’s recording of the ruling.
[See how to keep that history](docs/u-forge-default.md#keep-a-history-another-gm-can-read).

### Follow an answer back to the graph

*Which of Siv’s objectives targets Eel Gate? How far along is it? Cite the
records.* In **Code Mode**, the Assistant can write a short script to match
an objective to the right link. Expand **run_js** to inspect its work, then
click **Siv** below the answer to open the record in **Details**.

<a href="assets/images/siv-sources.png"><img src="assets/images/siv-sources.png" width="520" alt="The Assistant cites Siv and Eel Gate for the bread-boat objective at 2/2."></a>

[Try the walkthrough](docs/assistant.md) to require Code Mode, check the
sources and save a script as a **world macro**. Run it again with a different
name without asking the model to write it again.

You define [what exists, which details matter and what can link to what](.rulesdir/schema-system.mdc).
In a ghost story, give an oath an expiry date and let it haunt a house.
Those definitions shape the editor and guide the Assistant’s tools. Ask
which houses are still haunted, or have it add a new oath and link it to
the house where it was sworn.

Your world lives in SQLite on your machine. Editing, exploring and **Words**
search need no account, model or server.

### Set up models

Open **File → Backend Settings** to choose [Lemonade](https://github.com/lemonade-sdk/lemonade)
models for semantic search, reranking and chat. A tool-capable Assistant can
also change facts. Review [model settings and data sharing](docs/manual-routing-policy.md)
before using an external service or enabling remote chat. Even a local server
can forward history and tool results to a remote provider.

The default is 24 model calls per message, including the final answer.
Existing limits are preserved. To change yours, open **File → Settings… →
Assistant**, adjust **Tool turns**, save and restart.

Reopen saved replies offline. **Copy** takes selected text, or the original
Markdown if nothing in that reply is selected. World record buttons still
open Details. Links in Markdown are inactive; remote images aren’t fetched.

## Move data

- [Desktop JSONL](.rulesdir/json-data-formats.mdc): import and export simple
  records. Import matches names; this is **not a backup**.
- [World handoff](docs/world-handoff.md): give another GM a complete Sine
  Nomine v1 campaign from a package-backed scratch world, including secrets.
- [Ontology releases](docs/ontology-packages.md): share rules without facts.
- [Offline checkpoint](docs/graph-checkpoint.md): recover a committed graph
  or rehearse an upgrade. Back up chat and portraits separately.

## Development

The ambition is to ask *“When did we make that promise?”* and follow the
answer to the night your players said it, the place on the map and the rule
you used to settle it. A timeline, a map from `located_in` links, session
transcripts with named speakers and sourced rules from PDFs are proposals,
not release promises. [Follow development](https://github.com/th3raid0r/u-forge.ai/issues).

[Build, test and release](BUILD.md) · [Architecture](ARCHITECTURE.md) ·
[Configuration and paths](.rulesdir/environment-config.mdc) ·
[Scratch CLI and MCP](docs/scratch-authoring.md) · [UI driver](docs/ui-driver.md) ·
[Agent instructions](AGENTS.md)

MIT License. Your worlds belong to you. [Support u-forge on Ko-fi](https://ko-fi.com/P4U0251C4T).
