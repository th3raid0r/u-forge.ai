# Choose models in Backend Settings

Open **File → Backend Settings**. Compare **Preview** (what the profile would
request) with **Session** (what activated). **Recheck** refreshes inventory
and jobs. A listing doesn't prove the files are present; **Downloaded** doesn't
prove the engine is installed or the model fits.

## Ordinary chat

Use the lightning bolt (**Performance**) or leaf (**Power saver**) on the
right of the menu bar to switch saved profiles. Only the selected button is
colored: red for Performance, green for Power saver. Work in progress finishes
first. If Backend Settings has unsaved edits, save or discard them there
before switching. In Assistant, hover over the matching icon for selection
details or click it to open Backend Settings.

The active profile governs direct chat,
Assistant tools, indexing and retrieval, not speech. Performance prefers GPU,
then NPU, then CPU. Power saver prefers NPU, then CPU; GPU-only work is deferred
unless explicitly authorized. Gufo needs a compatible AMD GPU **and** XDNA.
Vendor/Vulkan chooses the GPU implementation, not a different model. Fit is
an [estimate](logical-catalog.md#capacity), not a promise of free memory.

Power saver's sixth factory favorite is now Qwen4-35B-A3B on FLM, after
the same five smaller models. Saved lineups keep their choices. Compared with
Qwen3.6-35B-A3B, the [FLM manifest](https://github.com/FastFlowLM/FastFlowLM/blob/v1.0.15/src/model_list.json)
reports a larger footprint (25 vs 20.6 GB) and a roughly 45 GB install for
Qwen4. Look for `qwen4-35b-a3b-FLM` on XDNA 2 with FLM 1.0.15 or later,
not the GPU preview. Upstream recommends 64 GB or more of RAM; the app
estimates fit from discovery and context rather than enforcing that cutoff.

- Check up to six favorites in order. For unpinned **Auto**, ready favorites
  lead within their device class. Membership doesn't pin or request a download.
  **Backend** restricts just that model. **Pin this model** sets the default
  even outside the lineup. **Use Auto** doesn't clear imported exact pins;
  release those separately. Restore defaults edits only the viewed chat draft.
- **Save** writes both profiles and applies the one in view after accepted
  work drains. A later save replaces a pending choice. Refresh expired evidence
  and review changes before saving again. **Discard** restores both drafts and
  saved mode. Application Settings saves separately. See the [file contract](../ARCHITECTURE.md#backend-profile-file).
- Click the Assistant model name to save a runnable favorite or Auto. Finish
  active and queued sends and resolve pending Backend edits first. An empty
  lineup opens Settings. Use Settings for remote choices.

Managed startup, Save and later demand can acquire configured models. Backend
**Download** caches the exact registration without selecting or activating it.
If `/system-info` is unavailable, Download can still recheck the registration
and confirm the cached file through `/models`. Setup and activation still need
backend evidence. Install missing engines under **Engines**. External changes require confirmation;
u-forge doesn't change external residency limits. A missing pin stays selected:
refresh, restore its files or explicitly replace it. For FLM chat check XDNA,
the installed FLM engine and the **chat** download on the serving instance.

## Local models only

On by default in each profile. **Even a loopback server can forward content.**
For remote chat, configure an OpenAI-compatible provider on Lemonade, refresh,
turn off **Local models only**, select an explicit Remote chat pin and Save.
Messages, history, system instructions and tool results can leave the machine.
Re-enabling local-only cancels active remote chat and disables the retained
pin. It can't recall sent content. Select Auto or a local model to resume.
Auto and non-chat operations select local models on the configured server.

Local-only isn't network isolation. The [service clients](../crates/u-forge-core/src/lemonade/client.rs)
bypass proxies and refuse redirects. Fresh [managed roots](../crates/u-forge-core/src/lemonade/embedded.rs)
disable telemetry and usage logging. Existing logging choices are preserved.
An external operator controls its own logging and forwarding.

Discovery isn't consent. Under [admission](fabric-admission.md), recheck the
exact local registration, permitted recipe, operation, download and bound
checkpoint before use. Reject cloud, routed, conflicting or unverifiable
local candidates. Check remote registration, checkpoint, provider, chat/tool
capabilities and environment or runtime key before **each** POST. A remote
pin must be a direct registration, not an alias or collection. It needs no
local load. These checks trust the selected service; they aren't atomic with
execution and cannot attest operator logging or a provider's final destination.

## Search and indexing

Choose one shared model for each of Standard, HQ and reranking. Enablement,
exact selections and device limits remain per profile. **Follow power profile**
replaces device limits for that role here; **Enable automatic placement**
reactivates a disabled lane. Rerank results alone doesn't reset devices.
Only Standard supports NPU. A changed [embedding space](embedding-attestation.md)
can trigger a full rebuild. Switching power modes alone doesn't reset vectors.

**Activity** edits two independent controls in the current draft:

| Preset | Unpinned Auto chat | Maximum texts per indexing request |
| --- | --- | --- |
| Default | Recommended | Throughput: 32 |
| Balanced | Prefer ready | Balanced: 16 |
| Live session | Ready only | Responsive: 8 |

Prefer ready tries downloaded runnable models before acquisition. Ready only
stops there, even when none qualify. It doesn't block downloads for explicit
choices or other jobs. Other combinations show Custom. Smaller batches give
chat more chances to enter between requests, not shorter individual searches.

**Search inference** is separate. Default waits up to 250 ms **per grant**;
**Only if available** tries once. Neither limits running inference nor changes
Assistant tools. **Words** works offline. **Best Match** can retry keywords
when semantic-only weighting gives no hits; **Meaning** doesn't.

## File settings

Set `[backend].active` to `performance` or `power_saver`. Edit the corresponding
`[backend.performance]` or `[backend.power_saver]` sections, not duplicate flat
sections. On desktop startup an old flat file's `[chat].routing_preference`
(default `performance`) selects which profile inherits the settings.
Explicit device choices stay explicit. See [portable choices](logical-catalog.md).
Top-level `manual_routing_preference` selects a different, [isolated CPU pilot](native-cpu-embedding.md).

### BGE reranker batches

New profiles use 8192 for both `batch_size` and `ubatch_size` on
`bge-reranker-v2-m3-GGUF`, matching its context. This lets Best Match score
longer query and document pairs. Existing modes without a `load_params` table
also pick up these defaults. An explicit table replaces the defaults; the app
won't add missing entries or change saved values.

If a mode still specifies 2048, close the app and edit its BGE entry under
`[backend.performance.models.load_params]` or `[backend.power_saver.models.load_params]`
in `u-forge.toml`. Set both batch sizes to 8192, keep your other settings and
restart. If you set batch flags in `llamacpp_args`, update those too: they take
precedence over the corresponding fields.
