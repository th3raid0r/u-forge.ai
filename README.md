# u-forge.ai (Universe Forge)

> **Turn scattered campaign lore into a world you can see, search, and talk
> to.**
>
> u-forge.ai is a local-first desktop workspace for game masters: map every
> connection, find the detail you need, and create with an AI assistant that
> understands the structure of your setting.

![License](https://img.shields.io/badge/license-MIT-blue.svg)
![Status](https://img.shields.io/badge/status-Alpha-yellow.svg)
![Distribution](https://img.shields.io/badge/distribution-AppImage-6f5bd3.svg)

![u-forge.ai showing World Canvas, Details, and Assistant](assets/images/u-forge-ai.png)

## One world, not a pile of documents

Campaign lore grows sideways. Characters serve factions, artifacts change
hands, quests cross continents, and events from centuries ago still shape the
next session. Before long, the answer you need is somewhere in your notes—but
the connections between those notes are harder to see.

u-forge turns that sprawl into a living knowledge graph. It gives you one
focused workspace to build your setting, explore how everything fits together,
and bring the right lore back when the table needs it.

- **See how the world fits together.** World Canvas turns people, places, factions,
  quests, events, and anything else you define into an explorable relationship
  map.
- **Shape it around your campaign.** Schemas define the kinds of things in your
  setting, the details they carry, and the relationships they allow. The editor
  adapts to your campaign instead of forcing every world into the same sheet.
- **Find lore the way you remember it.** Exact-word, semantic, and hybrid search
  surface the right pieces even when you cannot remember where you wrote them.
- **Work with an assistant that knows your world.** Compatible local models can
  search your setting, answer in context, and create or update items and
  relationships while respecting your schemas.
- **Know what made it into your world.** Imports are validated against your
  schemas. Malformed records and ambiguous relationships are reported instead
  of silently changing the shape of your data.

## Local-first. AI-optional. Yours.

Your worlds live in local SQLite databases. u-forge requires no account,
subscription, or hosted service, and graph exploration, editing, import/export,
and full-text search keep working without an AI server.

Optional AI runs through
[Lemonade Server](https://github.com/lemonade-sdk/lemonade). On Linux x86_64,
u-forge can provision and manage a private Lemonade runtime; it can also use a
separately managed server. A non-local server receives the content you send it.
Even a server on your machine can forward chat to a cloud provider or another
Lemonade if you turn off **Local models only** in Backend Settings, select a
Remote chat model and save. This can include history, system instructions and
tool results containing world data. The option defaults to On per profile;
Auto and non-chat inference still select local models. See
[remote chat and its limits](docs/ordinary-generation-admission.md#local-models-only).

World, Search, Details, Assistant, and the permanent World Canvas stay together
in one native workspace. Explore the included Eel Gate setting to see it in
action, or begin with your own schemas and JSONL data.

## The road to 1.0

u-forge is growing into more than a note vault with an assistant attached. The
vision for 1.0 is a connected campaign workspace where the world graph, its
history and geography, what happened at the table, and the rules behind it all
reinforce one another.

These are aspirational release targets, not commitments or a work tracker.
[GitHub Issues](https://github.com/th3raid0r/u-forge.ai/issues) tracks the actual
work and decisions.

| Release | What it adds to the world |
|---------|---------------------------|
| **v0.1.2** | A focused refinement cycle makes the core worldbuilding experience smoother and more dependable. |
| **v0.2** | Schema-embedded SVG icons give every kind of world item a visual identity across the World panel and graph, with per-item overrides when something should stand apart. |
| **v0.3** | Smarter embedding and chunking make semantic recall more accurate and efficient as worlds grow. |
| **v0.4** | A dedicated timeline turns epochs, eras, and events into an explorable history of narrative arcs and systemic consequences. |
| **v0.5** | A world map uses `located_in` relationships to place connected entities automatically, letting existing world data reveal its geography. |
| **v0.6** | Session diarization and transcription preserve what happened at the table so the Assistant can recall it and help turn play into lasting world data. |
| **v0.7–v0.8** | Rules from PDF bring table-heavy TTRPG books into a dedicated rules graph, with sourced rules linked directly to the world they govern. |
| **v0.9** | A focused refinement release brings the complete experience together. |
| **v1.0** | A complete local-first campaign workspace connects preparation, world knowledge, and play. Your worlds await. |
| **v1.x** | Scheming intensifies… |

Release contents and ordering may evolve as each feature meets real worlds and
real tables.

## Try v0.1.1

u-forge is currently alpha software. The packaged release targets Linux x86_64
and is distributed as an AppImage with a companion SHA-256 checksum.

**[Download the latest release](https://github.com/th3raid0r/u-forge.ai/releases/latest)**,
grab both files, then verify and run the AppImage:

```bash
sha256sum --check u-forge-0.1.1-x86_64.AppImage.sha256
chmod +x u-forge-0.1.1-x86_64.AppImage
./u-forge-0.1.1-x86_64.AppImage
```

The AppImage bundles u-forge, its default schemas and example data, and its
private Lemonade runtime. See [COMPAT.md](COMPAT.md) for the current platform
and hardware guidance. Developers and source-build users should start with
[BUILD.md](BUILD.md).

On first launch, u-forge creates its per-user files at the standard XDG paths:

- configuration: `${XDG_CONFIG_HOME:-$HOME/.config}/u-forge/u-forge.toml`
- worlds and editable defaults: `${XDG_DATA_HOME:-$HOME/.local/share}/u-forge`
- Lemonade models and runtime state: `${XDG_CACHE_HOME:-$HOME/.cache}/u-forge/lemonade`

The shipped defaults are copied only once, so edits and deletions in your user
copy remain yours across later launches.

### Start a world

A new profile opens with [Sine Nomine v1](defaults/example_data/eel-gate/ontology/)
and [Eel Gate](defaults/example_data/eel-gate/) selected. Keep both paths to
explore the 16 items and 31 relationships, or clear the initial data field to
start with the same rules and no facts. You can also choose your own schema
directory and optional JSONL file. Setup does not wait for AI models.

Use **File → Import Schema…** and **File → Import Data…** for later imports.
Select an item in World or on the canvas, edit it in Details, and save the
change when it is ready.

**File → Export Data…** writes JSONL for data exchange, not a backup. Edges
refer to node UUIDs in the file, but import still matches nodes by type and
name. Two items with the same type and name can become one. Schemas, edge
weights and edge metadata are not included. For recovery, use the
[graph checkpoint procedure](BUILD.md#offline-graph-checkpoint-and-recovery-drill).

To try a complete Sine Nomine campaign, [open Eel Gate with the authoring MCP](docs/world-handoff.md).
Its two *Witness* shells keep their separate identities and histories.

### Read and copy Assistant replies

Assistant replies show Markdown headings, lists, tables and code as the
model writes. You can reopen the same formatted replies offline. Scroll
sideways over a wide table to see the remaining columns.
Links are inactive, images use a local placeholder and HTML stays literal.

Select text and use **Copy** to copy what you see. With nothing selected in
that reply, its **Copy** button or right-click menu copies the original
Markdown, including code indentation. Selecting text during generation
won’t select later words. Click in the reply to clear the selection.

### Choose a chat model

1. Open **File → Backend Settings…** and choose **Performance** or **Power
   saver**. Performance starts with six models, largest first. Power saver
   starts with six FLM models, smallest first. Checked models appear first,
   then models with downloaded files. Use **Up**, **Down** and **Remove**
   to edit the order, or **Restore defaults** to reset just this profile’s
   lineup, logical pin and backend choices. Save to apply.
2. Use a model’s **Backend** menu to choose an eligible implementation or
   **Auto** for this profile. **Save** keeps both profiles’ edits. Auto checks
   device capacity and readiness; the list isn't a batch download.
3. Click the model name in the Assistant and choose a ready favorite or
   **Auto**. This saves the chat default without downloading anything. With
   an empty lineup, the button opens Backend Settings instead.
4. If a choice is disabled, read the reason beside it. Wait for active turns,
   queued sends and profile changes to finish. Save or discard pending Backend
   Settings edits. Use **Manage models…** to check downloads, engines, device
   restrictions or a remote selection.

Checking or removing a favorite never changes the default. In Backend Settings,
**Pin this model** in the Backend menu pins a model even outside the lineup.
**Use Auto** clears this profile’s default, not legacy exact pins. Use **Release
exact pin** beside an imported constraint to remove it. Advanced shows route
details and engine switches without changing the model list.

Choose one model each for standard embeddings, HQ embeddings and reranking.
Shared choices follow you across power profiles and GPU runtimes. Enablement
is separate. New profiles use automatic placement for standard embeddings and
reranking. Existing CPU or GPU settings stay explicit, even if they were once
the default. Switching profiles or choosing a model does not lift those limits.

To let the current power profile choose devices, select **Follow power profile**
under Standard embeddings or Reranking, then **Save**. This replaces the device
limits for that role in this profile only. Exact model pins still apply. If all
devices are disabled, **Enable automatic placement** turns the lane on. The
**Rerank results** switch otherwise keeps the existing device policy. For
individual Standard engine switches, open **Advanced: execution details and
engines**.

- **Performance** prefers compatible GPU, then NPU, then CPU. Auto may
  recommend a smaller model to fit GPU memory. A pinned model stays pinned.
- **Power saver** prioritizes battery life. If no suitable NPU qualifies,
  Auto uses CPU even with an available GPU. An explicit GPU override can
  increase power consumption. Gufo requires both a compatible GPU and XDNA.
- **GPU preference (if used)** lets you choose **Vendor** or **Vulkan**
  without changing the model. Compare **Preview** with **Session** before
  saving. A preview does not guarantee that the model will load.

**Save** writes both profiles and applies the one in view after current work
finishes. **Discard** restores both and the saved mode. Editing and **Refresh**
do not install anything. Use **Download** beside the exact registration to cache
its files without selecting, saving or activating it. **Downloaded** does not
mean runnable. Managed startup, Save and subsequent use can
acquire configured models; external management requires explicit confirmation.

In **Backend Settings**, choose **Activity** separately for Performance and
Power saver. The buttons change just two settings in the current draft:

| Activity | Auto chat | Background indexing (texts per request) |
| --- | --- | --- |
| Default | Recommended | Throughput (32) |
| Balanced | Prefer ready | Balanced (16) |
| Live session | Ready only | Responsive (8) |

You can still change either setting independently. Any other combination
shows **Custom**. Choose **Default** to reset just these settings, or discard
unsaved edits. Activity does not switch power profiles or change model pins,
hardware settings or permission to use remote chat.

- **Auto chat** defaults to **Recommended**. **Prefer ready** tries a
  downloaded model with a compatible, installed engine in this mode before
  acquiring another one. If none qualifies, normal acquisition still applies.
  **Ready only** uses only downloaded, runnable local models for unpinned
  Auto chat. If none qualify, download a compatible model and install its
  engine explicitly, or change Auto chat. This is not a global offline mode:
  explicit choices and other jobs such as indexing may still need downloads.
  Auto preview predicts a route, not whether a model is loaded or serving.
- For unpinned **Auto**, the first runnable favorite on each device precedes
  its usual model order. Device priority still wins: a CPU favorite cannot
  displace a preferred GPU route. Unavailable entries stay saved and never
  request an install or pull. Recommended may still acquire its usual target.
- **Background indexing** defaults to **Throughput** (up to 32 texts per
  request). **Balanced** uses up to 16 and **Responsive** up to 8. Smaller
  batches give chat more chances to take over between requests. This applies
  to standard and HQ indexing, not searches. It does not guarantee a shorter wait.

**Recheck** refreshes service inventory and jobs. Install missing engines
inline under **Engines**. External changes require confirmation.
Use **Show expert settings** for the managed model limit and per-device
sampling controls. The separate **Settings** tab manages appearance,
paths, search results and Assistant behavior. Each tab saves its own edits.

**Save** switches ordinary profiles after the current Assistant turn and
indexing batch finish. A later Save replaces a pending choice. Check
Backend Settings for selected targets and reasons a capability was deferred.
The selected model still needs to load. Graph editing and keyword search
work offline. See [routing and migration](docs/manual-routing-policy.md#ordinary-chat).

Switching a GGUF between CPU and GPU requires unloading and reloading it.
See [recipes and device selection](docs/lemonade-topology.md#recipes-and-device-selection)
for how Lemonade handles multiple instances.

## Support u-forge

If u-forge helps you build better worlds, you can support its continued
development on Ko-fi.

<a href='https://ko-fi.com/P4U0251C4T' target='_blank'><img height='36' style='border:0px;height:36px;' src='https://storage.ko-fi.com/cdn/kofi6.png?v=6' border='0' alt='Buy Me a Coffee at ko-fi.com' /></a>

## Project documentation

- [Compatibility and hardware](COMPAT.md)
- [Build, test, and release](BUILD.md)
- [Architecture](ARCHITECTURE.md)
- [Report bugs or propose changes on GitHub](https://github.com/th3raid0r/u-forge.ai/issues)

## License

MIT License. Your worlds belong to you.
