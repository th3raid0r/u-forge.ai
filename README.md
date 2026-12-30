# Universe Forge

**“Someone is listening. Who has the bug now?”**

Asterion Station is running out of air. Rhea Olos warned the strike leader
that someone was listening, but the device's owner and current carrier are
two different records. **u-forge.ai** is a local desktop app for building
tabletop worlds. Follow the links on your canvas or ask the optional AI
Assistant to trace the evidence.

[Run on Linux](#run-on-linux) · [Explore Asterion](#start-a-universe) · [Ask the Assistant](#talk-to-your-universe)

## Run on Linux

> [!CAUTION]
> **Start a new universe for the v0.2.0 release candidate.** Migration of existing
> universes and custom schemas is unsupported. [Back up your universe](docs/graph-checkpoint.md)
> and leave the original untouched. Back up `u-forge.toml` before opening an
> existing profile: startup can upgrade the database and older settings before
> the window opens. Test old data only on a disposable copy in a separate profile.

Get the **v0.2.0-rc.1** [Linux x86_64 AppImage](COMPAT.md) and its `.sha256`
file from [GitHub Releases](https://github.com/th3raid0r/u-forge.ai/releases/tag/v0.2.0-rc.1)
or [build from source](BUILD.md). In the download directory, run the block
below each time to keep RC settings and universes separate from your usual
profile. Double-clicking the AppImage won’t select this RC profile.

```bash
app=u-forge-0.2.0-rc.1-x86_64.AppImage
profile="$HOME/.local/share/u-forge-rc.1"
sha256sum --check "$app.sha256" && chmod +x "$app" &&
  XDG_CONFIG_HOME="$profile/config" XDG_DATA_HOME="$profile/data" "./$app"
```

[What’s new in RC 1](docs/releases/v0.2.0-rc.1.md)

The [v0.2.0 release candidate](https://github.com/th3raid0r/u-forge.ai/issues/294)
is for testing before stable. [Report a bug](https://github.com/th3raid0r/u-forge.ai/issues/new)
with your Linux distribution, what you tried and what happened.

## Start a universe

These labels are for builds from `main`. The v0.2.0 release candidate uses
“World” instead of “Universe”.

Choose **Empty Universe** for the [default schema](docs/u-forge-default.md) without
sample data, or **Import Schema/Universe** for your own schema and optional
data file. **Create a location** saves a randomly named place and opens it
in Details. If your schema requires more fields, complete the draft and save.

In builds from `main`, you can edit **Universe name** on the ready screen.
Relaunch and select the name and folder under **Saved universes** to resume
that campaign with its own layout and Assistant history. The three choices
above the list always start a separate universe. To cancel an import and
return to the list, press Escape before confirming.

For an existing universe, choose **File → Import Schema** to
[preview and apply the latest default rules](docs/u-forge-default.md#update-an-existing-desktop-universe)
without importing sample data. For a [package upgrade](docs/ontology-packages.md#upgrade-an-existing-desktop-universe),
choose the target release file to review any repairs before applying them.

The app prepares local AI in the background. You can queue more chat models
or turn on **HQ embedding** for a second indexing pass. You can also start
editing and searching by keyword without waiting for downloads.

Choose **Demo Universe → Start exploring** to open [Asterion Station](defaults/example_data/asterion/).
The miners are on strike, the station is running out of air, and someone is listening.

1. Open **Search**, choose **Words** and search for *listening device*.
   Open **Union Office Listening Device** in **Details** and inspect
   **Relationships**. Follow `owned_by` to **Meridian Extraction Holdings**
   and `carried_by` to **Nix Copperwake**. Rhea's earlier possession is
   described in the record; it is not the current custody link.
2. Select **Rhea Olos** on the canvas. Open **Viewpoint**, choose **Bren Kada**
   and click **Why?** to see exactly what Rhea told him: “Someone is listening.”
   The disclosure doesn't tell him who owns the device or where it came from.

On the canvas, **Size by links** counts incoming and outgoing relationships,
including separate links to list items. A loop counts once. Turn it off for
uniform icons without moving anything. Each arrow points to its destination;
a small circle at the start marks a list-item link. Inspect or edit the
relationship in **Details → Relationships**.

**Viewpoint is a GM aid, not a player-safe screen.** Private notes remain
inspectable, including [the source of a shared clue](docs/u-forge-default.md#tell-one-person).

## Talk to your universe

*Who owns the Union Office Listening Device, and who carries it now?
Follow both links and cite the records.* In **Code Mode**, the Assistant can
look up the device and follow each relationship. Expand **run_js** to inspect
its work, then click a cited name to open the record in **Details**.

[Try the walkthrough](docs/assistant.md) to require Code Mode, check the
sources and save a script as a **universe macro**. Run it again with a different
name without asking the model to write it again.

You define [what exists, which details matter and what can link to what](.rulesdir/schema-system.mdc).
In a ghost story, give an oath an expiry date and let it haunt a house.
Those definitions shape the editor and guide the Assistant’s tools. Ask
which houses are still haunted, or have it add a new oath and link it to
the house where it was sworn.

Your universe lives in SQLite on your machine. Editing, exploring and **Words**
search need no account, model or server.

### Set up models

Open **File → Backend Settings** to choose [Lemonade](https://github.com/lemonade-sdk/lemonade)
models for semantic search, reranking and chat. A tool-capable Assistant can
also change facts. Review [model settings and data sharing](docs/manual-routing-policy.md)
before using an external service or enabling remote chat. Even a local server
can forward history and tool results to a remote provider.

The Assistant keeps going while it finds new evidence or makes changes. Use
**Stop** to interrupt it. If it stalls, check the last tool result and any
saved changes before continuing. Stop doesn't undo writes.

In **File → Settings… → Assistant**, **Tool turns** defaults to **Automatic**
(no model call limit). Turn on **Limited** for a ceiling including the final
answer. Older saved limits still apply, even 24: older versions stored the
same number for the default and a deliberate choice. Switch to Automatic
and save to remove it. Changes apply to the next message or retry.

Reopen saved replies offline. **Copy** takes selected text, or the original
Markdown if nothing in that reply is selected. Universe record buttons still
open Details. Links in Markdown are inactive; remote images aren’t fetched.

## Move data

- [Desktop JSONL](.rulesdir/json-data-formats.mdc): import and export simple
  records. Import matches names; this is **not a backup**.
- [Universe handoff](docs/world-handoff.md): give another GM a complete campaign
  including its editable schema and secrets.
- [Ontology releases](docs/ontology-packages.md): share rules without facts.
- [Offline checkpoint](docs/graph-checkpoint.md): recover a committed graph
  or rehearse an upgrade. Back up chat and portraits separately.

## Development

Use **File → Document Library** to import books and choose groups for each
universe. Use **Document Search** in the left sidebar to [look up passages in
rulebooks, notes and spreadsheets](crates/u-forge-documents/README.md#check-a-source-on-the-desktop).
Books stay outside campaign exports.

The ambition is to ask *“When did we make that promise?”* and follow the
answer to the night your players said it, the place on the map and the rule
you used to settle it. A timeline, a map from `located_in` links, session
transcripts with named speakers and sourced rules from PDFs are proposals,
not release promises. [Follow development](https://github.com/th3raid0r/u-forge.ai/issues).

[Build, test and release](BUILD.md) · [Architecture](ARCHITECTURE.md) ·
[Configuration and paths](.rulesdir/environment-config.mdc) ·
[Scratch CLI and MCP](docs/scratch-authoring.md) · [UI driver](docs/ui-driver.md) ·
[Agent instructions](AGENTS.md)

MIT License. Your universes belong to you. [Support u-forge on Ko-fi](https://ko-fi.com/P4U0251C4T).
