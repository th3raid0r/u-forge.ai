//! Model loading via the Lemonade Server `POST /api/v1/load` endpoint.
//!
//! Explicitly loading a model before first use lets callers override server
//! defaults — most importantly `ctx_size`, which controls how many tokens the
//! model can process in one request.  Without an explicit load call the server
//! uses its built-in default (often 2 K or 512 tokens for embedding models),
//! which is too small for full-node embedding documents.
//!
//! # Usage
//!
//! ```no_run
//! # use u_forge_core::lemonade::load::{ModelLoadOptions, load_model};
//! # async fn example() -> anyhow::Result<()> {
//! let opts = ModelLoadOptions {
//!     ctx_size: Some(4096),
//!     ..Default::default()
//! };
//! load_model("http://localhost:13305/api/v1", "ggml-org/embeddinggemma-300M-GGUF", &opts, &[]).await?;
//! # Ok(()) }
//! ```

use std::sync::Arc;

use anyhow::{Context, Result};
use serde::Serialize;

use super::client::{LemonadeConnection, LemonadeHttpClient};
use crate::queue::{InferenceError, InferenceResult};

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Returns `true` when `model_name` uses the FLM (NPU) recipe.
///
/// FLM models do not use `llama-server` internally and will reject
/// `llamacpp_backend` / `llamacpp_args` parameters.
fn is_flm_model(model_name: &str) -> bool {
    model_name.ends_with("-FLM")
}

/// Build the effective `llamacpp_args` string for a llama.cpp model.
///
/// Injects `--ubatch-size` and `--batch-size` when they are not already
/// present in `opts.llamacpp_args`:
///
/// - `--ubatch-size`: uses `opts.ubatch_size` when set, otherwise falls back
///   to `opts.ctx_size` (the legacy behaviour that keeps micro-batch in sync
///   with the context window).
/// - `--batch-size`: injected only when `opts.batch_size` is set.
pub(super) fn build_llamacpp_args(opts: &ModelLoadOptions) -> Option<String> {
    let base = opts.llamacpp_args.as_deref().unwrap_or("");
    let mut injections: Vec<String> = Vec::new();

    // Inspect option names only; preserve the user's spelling and spacing on the wire.
    let has_option = |short: &str, long: &str| {
        base.split_whitespace().any(|token| {
            let name = token.split_once('=').map_or(token, |(name, _)| name);
            name == short || name == long
        })
    };
    if !has_option("-ub", "--ubatch-size")
        && let Some(ubatch) = opts.ubatch_size.or(opts.ctx_size)
    {
        injections.push(format!("--ubatch-size {ubatch}"));
    }

    if !has_option("-b", "--batch-size")
        && let Some(batch) = opts.batch_size
    {
        injections.push(format!("--batch-size {batch}"));
    }

    if injections.is_empty() {
        return opts.llamacpp_args.clone();
    }

    let extra = injections.join(" ");
    Some(if base.is_empty() {
        extra
    } else {
        format!("{base} {extra}")
    })
}

// ── ModelLoadOptions ──────────────────────────────────────────────────────────

/// Options for the `POST /api/v1/load` Lemonade Server endpoint.
///
/// All fields are optional; unset fields are omitted from the request body and
/// the server uses its built-in defaults.  The mandatory `model_name` field is
/// passed separately to [`load_model`].
///
/// Prefer building this from [`ModelConfig::load_options_for`](crate::config::ModelConfig::load_options_for)
/// so that per-model settings come from `u-forge.toml`.
///
/// See the [Lemonade Server API docs](https://github.com/lemonade-sdk/lemonade)
/// for the full parameter reference.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ModelLoadOptions {
    /// Context window size in tokens.
    ///
    /// Applies to `llamacpp`, `flm`, and `ryzenai-llm` recipes.  Overrides
    /// the server default, which is often 512 or 2 K for embedding models.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ctx_size: Option<usize>,

    /// Batch size for prompt processing (`--batch-size`).
    ///
    /// Applies only to `llamacpp` recipes.  When `None` the server uses its
    /// built-in default.  Injected into [`llamacpp_args`](Self::llamacpp_args)
    /// automatically by [`build_llamacpp_args`] unless already present.
    #[serde(skip)]
    pub batch_size: Option<usize>,

    /// Micro-batch (physical batch) size (`--ubatch-size`).
    ///
    /// Applies only to `llamacpp` recipes.  When `None` and [`ctx_size`](Self::ctx_size)
    /// is set, `--ubatch-size` is auto-injected to match `ctx_size`.  Set this
    /// explicitly to override that behaviour.
    #[serde(skip)]
    pub ubatch_size: Option<usize>,

    /// LlamaCpp backend to use: `"cuda"`, `"vulkan"`, `"rocm"`, `"metal"`, or `"cpu"`.
    ///
    /// Applies only to `llamacpp` recipes.  When `None` the server picks the
    /// best available backend automatically.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub llamacpp_backend: Option<String>,

    /// Explicit Lemonade recipe selector (e.g. Vulkan0 or CUDA UUID).
    /// This is a load option, not evidence of physical memory placement.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub llamacpp_device: Option<String>,

    /// Per-request arguments forwarded to `llama-server`. Since Lemonade 11.8,
    /// these replace the model and architecture args; the server can still
    /// merge in backend-wide args and overridable runtime defaults.
    ///
    /// Useful for flags not covered by the typed fields above.  Note that
    /// `--batch-size` and `--ubatch-size` are injected automatically from
    /// [`batch_size`](Self::batch_size) / [`ubatch_size`](Self::ubatch_size) /
    /// [`ctx_size`](Self::ctx_size) — set those fields instead.
    ///
    /// The following flags are **not** allowed here (the server rejects them):
    /// `-m`, `--port`, `--ctx-size`, `-ngl`, `--jinja`, `--mmproj`,
    /// `--embeddings`, `--reranking`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub llamacpp_args: Option<String>,
}

impl ModelLoadOptions {
    // Lemonade 2026.50.10: Loom's bundle fixes the context. The configured
    // size still budgets application requests, but isn't a load option.
    pub(super) fn ctx_size_for_recipe(&self, recipe: &str) -> Option<usize> {
        self.ctx_size.filter(|_| recipe != "loom")
    }
}

// ── Request body ──────────────────────────────────────────────────────────────

/// Serialised request body for `POST /api/v1/load`.
#[derive(Serialize)]
pub(super) struct LoadRequest<'a> {
    model_name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    ctx_size: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    llamacpp_backend: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    llamacpp_device: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    llamacpp_args: Option<String>,
}

impl<'a> LoadRequest<'a> {
    pub(super) fn for_recipe(
        model_name: &'a str,
        recipe: &str,
        opts: &'a ModelLoadOptions,
    ) -> Self {
        let llama = recipe == "llamacpp";
        Self {
            model_name,
            ctx_size: opts.ctx_size_for_recipe(recipe),
            llamacpp_device: opts.llamacpp_device.as_deref().filter(|_| llama),
            llamacpp_backend: if llama {
                opts.llamacpp_backend.as_deref()
            } else {
                None
            },
            llamacpp_args: if llama {
                build_llamacpp_args(opts)
            } else {
                None
            },
        }
    }
}

#[derive(Clone, serde::Deserialize)]
struct Alias {
    alias: String,
    target: String,
    recipe: String,
    downloaded: bool,
}

/// /models lists aliases as copies. Check the pin's explicit mapping rather
/// than inferring identity from a shared checkpoint or the load reply itself.
/// Absence can leave a direct dynamic FLM row in force. A broken mapping cannot.
async fn ordinary_alias(client: &LemonadeHttpClient, name: &str) -> InferenceResult<Option<Alias>> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Aliases {
        aliases: Vec<Alias>,
    }
    let invalid = || unavailable("unambiguous Lemonade alias mapping");
    let Some(listing) = client
        .alias_metadata::<Aliases>()
        .await
        .map_err(|_| invalid())?
    else {
        return Ok(None);
    };
    let mut current = name;
    // AliasManager allows up to ten hops. Intermediate aliases need not
    // themselves be registry entries; only the terminal row reports the model.
    for _ in 0..10 {
        let mut rows = listing.aliases.iter().filter(|row| row.alias == current);
        let Some(row) = rows.next() else {
            return Ok(None);
        };
        if rows.next().is_some() || row.target.trim().is_empty() {
            return Err(invalid());
        }
        current = &row.target;
        if !listing.aliases.iter().any(|other| other.alias == current) {
            return Ok(Some(row.clone()));
        }
    }
    Err(invalid())
}

#[derive(serde::Deserialize)]
struct Registration {
    labels: Vec<String>,
    #[serde(default)]
    components: Vec<String>,
    #[serde(flatten)]
    extra: std::collections::HashMap<String, serde_json::Value>,
    id: String,
    source: Option<String>,
    recipe: String,
    checkpoint: String,
    downloaded: bool,
}

/// canonical_id.h and models/entry_identity.cpp in the pinned server.
/// A qualified lookup selects one source even when another owns the bare
/// name. On an unqualified lookup the returned public id must prove a win.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Registered,
    Imported,
    Builtin,
}

impl Source {
    const PRECEDENCE: [Self; 3] = [Self::Registered, Self::Imported, Self::Builtin];

    fn prefix(self) -> &'static str {
        match self {
            Self::Registered => "user.",
            Self::Imported => "extra.",
            Self::Builtin => "builtin.",
        }
    }
}

pub(super) struct ModelNames {
    /// /load acknowledgement and automatic load refusal, not an unload address.
    pub wire: String,
    pub public: String,
    pub release: String,
}

pub(super) struct ResolvedModel {
    shadowed_builtin: bool,
    pub names: ModelNames,
    pub recipe: String,
    pub checkpoint: String,
}

fn unavailable(capability: &'static str) -> InferenceError {
    InferenceError::CapabilityUnavailable { capability }
}

// Catalog checks can deny acquisition before weights exist. Serving still
// requires a fresh, downloaded, unambiguous per-registration lookup.
pub(super) fn direct_local(
    has_components: bool,
    extra: &std::collections::HashMap<String, serde_json::Value>,
    source: Option<&str>,
    has: impl Fn(&str) -> bool,
) -> bool {
    !(has_components
        || [
            "cloud_provider",
            "cloud",
            "router",
            "alias",
            "provider",
            "routing",
            "collection",
            "classifier",
            "fallback",
            "models",
        ]
        .iter()
        .any(|field| extra.contains_key(*field))
        || has("cloud")
        || has("router")
        || has("classifier")
        || has("collection")
        || source.is_some_and(|source| {
            !matches!(
                source,
                "huggingface" | "modelscope" | "extra_models_dir" | "local_upload" | "local_path"
            )
        }))
}

impl Registration {
    fn check(&self, operation: super::Capability) -> InferenceResult<()> {
        use super::Capability::*;
        let has = |name: &str| self.labels.iter().any(|label| label == name);
        let recipe = self.recipe.as_str();
        if !self.downloaded || self.checkpoint.trim().is_empty() {
            return Err(unavailable("downloaded Lemonade model"));
        }
        if !direct_local(
            !self.components.is_empty(),
            &self.extra,
            self.source.as_deref(),
            has,
        ) {
            return Err(unavailable(
                "direct local Lemonade model (no cloud or routing)",
            ));
        }
        let compatible = match operation {
            TextGeneration => matches!(recipe, "llamacpp" | "flm" | "loom" | "gufo") && has("chat"),
            Embedding => matches!(recipe, "llamacpp" | "flm") && has("embeddings"),
            Reranking => recipe == "llamacpp" && has("reranking"),
            Transcription => {
                matches!(recipe, "whispercpp" | "flm")
                    && has("transcription")
                    && !has("chat")
                    && !has("tts")
            }
            TextToSpeech => recipe == "kokoro" && has("tts"),
        };
        if !compatible {
            return Err(unavailable("operation-compatible local Lemonade model"));
        }
        Ok(())
    }
}

async fn registration(
    client: &LemonadeHttpClient,
    target: &str,
    operation: super::Capability,
) -> InferenceResult<Option<ResolvedModel>> {
    let invalid = || unavailable("unambiguous local Lemonade registration");
    let explicit = Source::PRECEDENCE
        .into_iter()
        .find(|s| target.starts_with(s.prefix()));
    let bare = explicit.map_or(target, |s| &target[s.prefix().len()..]);
    if bare.trim().is_empty() {
        return Err(invalid());
    }
    for source in Source::PRECEDENCE {
        if explicit.is_some_and(|selected| selected != source) {
            continue;
        }
        let qualified = format!("{}{bare}", source.prefix());
        // Only absence permits trying the next registration. An unavailable
        // or malformed winner is not evidence that a lower source won.
        let Some(row) = client
            .get_model_json::<Registration>(&qualified)
            .await
            .map_err(|_| invalid())?
        else {
            continue;
        };
        row.check(operation)?;
        let shadowed = explicit.is_some() && source != Source::Registered && row.id == qualified;
        // ScanCatalog entries are local GGUFs, not arbitrary models
        // with an extra.*-looking id (see models/scan_catalog.h).
        let imported =
            row.source.as_deref() == Some("extra_models_dir") && row.recipe == "llamacpp";
        if (row.id != bare && !shadowed) || (source == Source::Imported && !imported) {
            return Err(invalid());
        }
        return Ok(Some(ResolvedModel {
            shadowed_builtin: source == Source::Builtin && shadowed,
            names: ModelNames {
                // ModelManager::canonical_for_request uses the cache key only
                // for aliases. Router::unload_model resolves its argument anew.
                wire: if source == Source::Builtin {
                    bare.to_owned()
                } else {
                    qualified.clone()
                },
                release: qualified,
                public: row.id,
            },
            recipe: row.recipe,
            checkpoint: row.checkpoint,
        }));
    }
    Ok(None)
}

/// The pinned /models/{id} echoes an alias, but inference can rewrite it to
/// a different name. Prove the snapshot winner first; only consult aliases
/// on qualified absence. The public spelling must agree with that evidence.
/// This is a fresh observation of a trusted service, not an atomic lease.
pub(super) async fn local_model(
    client: &LemonadeHttpClient,
    requested: &str,
    operation: super::Capability,
    recipe: &str,
    checkpoint: Option<&str>,
) -> InferenceResult<ResolvedModel> {
    let unknown = || unavailable("unambiguous local Lemonade registration");
    if requested.trim().is_empty() || matches!(requested, "." | "..") {
        return Err(unknown());
    }
    let direct = registration(client, requested, operation).await?;
    let explicit = Source::PRECEDENCE
        .iter()
        .any(|s| requested.starts_with(s.prefix()));
    let mut model = if explicit {
        direct.ok_or_else(unknown)?
    } else {
        let row = client
            .get_model_json::<Registration>(requested)
            .await
            .map_err(|_| unknown())?
            .ok_or_else(unknown)?;
        row.check(operation)?;
        if row.id != requested {
            return Err(unknown());
        }
        let resolved = if let Some(model) = direct {
            model
        } else if let Some(alias) = ordinary_alias(client, requested).await? {
            if !alias.downloaded || alias.recipe != row.recipe {
                return Err(unknown());
            }
            let target = registration(client, &alias.target, operation)
                .await?
                .ok_or_else(unknown)?;
            if target.shadowed_builtin {
                return Err(unavailable("alias to a shadowed Lemonade built-in"));
            }
            target
        } else if row.recipe == "flm" {
            // Dynamic FLM entries can exist only under their public id.
            ResolvedModel {
                names: ModelNames {
                    wire: requested.into(),
                    public: requested.into(),
                    release: requested.into(),
                },
                recipe: row.recipe.clone(),
                checkpoint: row.checkpoint.clone(),
                shadowed_builtin: false,
            }
        } else {
            return Err(unknown());
        };
        if row.recipe != resolved.recipe || row.checkpoint != resolved.checkpoint {
            return Err(unknown());
        }
        resolved
    };
    if explicit || model.names.public == requested {
        model.names.wire = requested.to_owned();
    }
    if (!recipe.is_empty() && recipe != model.recipe)
        || checkpoint.is_some_and(|id| id != model.checkpoint)
    {
        return Err(unavailable("unchanged selected Lemonade model"));
    }
    Ok(model)
}

pub(super) enum OrdinaryLoad {
    Acknowledged,
    Refused(String),
}

impl LoadRequest<'_> {
    pub(super) fn has_backend_args(&self) -> bool {
        self.llamacpp_args.is_some()
    }

    pub(super) async fn post_ordinary(
        &self,
        client: &LemonadeHttpClient,
        expected: &super::runtime::LoadedProfileKey,
        resolved_reply: Option<&str>,
    ) -> Result<OrdinaryLoad> {
        let reply_name = resolved_reply.unwrap_or(self.model_name);
        let (response, url) = client.post_model_load_response(self).await?;
        let status = response.status();
        if status.is_success() {
            anyhow::ensure!(response.url() == &reqwest::Url::parse(&url)?);
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Acknowledgement {
                status: String,
                model_name: String,
                recipe: Option<String>,
                checkpoint: Option<String>,
            }
            let ack: Acknowledgement = response.json().await?;
            anyhow::ensure!(
                ack.status == "success"
                    && ack.model_name == reply_name
                    && (resolved_reply.is_none()
                        || (ack.recipe.as_deref() == Some(&expected.recipe)
                            && expected.checkpoint.is_some()
                            && ack.checkpoint == expected.checkpoint)),
                "Lemonade did not acknowledge the requested profile change"
            );
            return Ok(OrdinaryLoad::Acknowledged);
        }

        validate_load_refusal(response, &url, reply_name, self.has_backend_args())
            .await
            .map(OrdinaryLoad::Refused)
    }
}

/// Pinned ModelLoader::write_load_error refusals can also precede inference.
/// Pass `backend_args` only for /load requests that actually sent them. Never
/// use a status, truncated diagnostic or generic backend failure as settlement.
pub(super) async fn validate_load_refusal(
    mut response: reqwest::Response,
    url: &str,
    model: &str,
    backend_args: bool,
) -> Result<String> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Envelope<T> {
        error: T,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct AdminDenial {
        code: String,
        r#type: String,
        message: String,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ModelRefusal {
        code: String,
        r#type: String,
        message: String,
        param: String,
        requested_model: String,
    }

    let status = response.status().as_u16();
    anyhow::ensure!(
        (matches!(status, 400 | 404 | 409) || (status == 403 && backend_args))
            && response.url() == &reqwest::Url::parse(url)?
            && response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .is_some_and(|value| value == "application/json"),
        "Unverified Lemonade load failure ({status})"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(chunk.len() <= super::client::MAX_ERROR_BODY_BYTES - bytes.len());
        bytes.extend_from_slice(&chunk);
    }
    if status == 403 {
        // A later authorization error can share the code but not this message.
        let Envelope { error }: Envelope<AdminDenial> = serde_json::from_slice(&bytes)?;
        anyhow::ensure!(
            error.code == "admin_required"
                && error.r#type == "invalid_request_error"
                && error.message
                    == "Admin authorization is required to change backend arguments or collection manifest sources",
            "Unverified Lemonade load refusal"
        );
        return Ok("Lemonade load refused (403 admin_required): backend arguments require admin authorization".into());
    }

    let Envelope { error }: Envelope<ModelRefusal> = serde_json::from_slice(&bytes)?;
    anyhow::ensure!(
        error.param == "model"
            && error.r#type == error.code
            && !error.message.trim().is_empty()
            && matches!(
                (status, error.code.as_str()),
                (404, "model_not_found" | "model_not_supported")
                    | (409, "router_residency_conflict" | "slots_pinned_error")
                    | (400, "model_load_refused")
            )
            && model == error.requested_model,
        "Unverified Lemonade load refusal"
    );
    Ok(format!("Lemonade load refused ({status} {})", error.code))
}

/// Use the same load payload and admin policy as the existing root factory,
/// but require the pinned concrete-model route's correlated success body.
#[allow(dead_code)] // Staged direct admission; not a production entry point.
pub(super) async fn load_chat_acknowledged(
    client: &LemonadeHttpClient,
    model: &str,
    checkpoint: &str,
    options: &ModelLoadOptions,
) -> Result<()> {
    let ack: serde_json::Value = client
        .post_model_load(&LoadRequest::for_recipe(model, "llamacpp", options))
        .await?;
    anyhow::ensure!(
        ack["status"] == "success"
            && ack["model_name"] == model
            && ack["recipe"] == "llamacpp"
            && ack["checkpoint"] == checkpoint
            && ack.get("error").is_none(),
        "Lemonade did not acknowledge the requested concrete chat profile load"
    );
    Ok(())
}

// ── Public API ────────────────────────────────────────────────────────────────

/// Explicitly load `model_name` into Lemonade Server with the given options.
///
/// Blocks until the server confirms the model is loaded (or returns an error).
///
/// Pass the currently-loaded model IDs from the server catalog as
/// `already_loaded` to skip the round-trip when the model is already running.
/// Pass an empty slice to always send the load request.
///
/// # Errors
///
/// Returns an error if the server is unreachable, returns a non-2xx status, or
/// the `model_name` is not registered in the server's model registry.
pub async fn load_model(
    base_url: &str,
    model_name: &str,
    opts: &ModelLoadOptions,
    already_loaded: &[String],
) -> Result<()> {
    let connection = Arc::new(LemonadeConnection::external(base_url)?);
    load_model_with_connection(connection, model_name, opts, already_loaded).await
}

pub(super) fn inferred_recipe(model_name: &str) -> &'static str {
    if is_flm_model(model_name) {
        "flm"
    } else if model_name.ends_with("-Loom") {
        "loom"
    } else if model_name.ends_with("-Gufo") {
        "gufo"
    } else {
        "llamacpp"
    }
}

pub async fn load_model_with_connection(
    connection: Arc<LemonadeConnection>,
    model_name: &str,
    opts: &ModelLoadOptions,
    already_loaded: &[String],
) -> Result<()> {
    load_model_for_recipe_with_connection(
        connection,
        model_name,
        inferred_recipe(model_name),
        opts,
        already_loaded,
    )
    .await
}

pub async fn load_model_for_recipe_with_connection(
    connection: Arc<LemonadeConnection>,
    model_name: &str,
    recipe: &str,
    opts: &ModelLoadOptions,
    already_loaded: &[String],
) -> Result<()> {
    let start = std::time::Instant::now();
    if already_loaded.iter().any(|id| id == model_name) {
        tracing::debug!(
            model = model_name,
            duration_us = start.elapsed().as_micros() as u64,
            "Model already loaded — skipping load call"
        );
        return Ok(());
    }

    let client = LemonadeHttpClient::from_connection(connection);

    let body = LoadRequest::for_recipe(model_name, recipe, opts);

    // The /load endpoint returns a JSON object; we don't need its contents —
    // error_for_status() inside post_json() is the signal we care about.
    let _: serde_json::Value = client
        .post_model_load(&body)
        .await
        .with_context(|| format!("Failed to load model '{model_name}' via Lemonade Server"))?;

    tracing::info!(
        model = model_name,
        ctx_size = ?body.ctx_size,
        recipe,
        effective_llamacpp_args = ?body.llamacpp_args,
        duration_us = start.elapsed().as_micros() as u64,
        "Model loaded via Lemonade Server"
    );

    Ok(())
}

/// Force Lemonade to reload a model even when its catalog reports it loaded.
/// Runtime-profile changes use this because reasoning mode changes require a
/// full model reload.
pub async fn reload_model(base_url: &str, model_name: &str, opts: &ModelLoadOptions) -> Result<()> {
    load_model(base_url, model_name, opts, &[]).await
}

pub async fn reload_model_with_connection(
    connection: Arc<LemonadeConnection>,
    model_name: &str,
    opts: &ModelLoadOptions,
) -> Result<()> {
    load_model_with_connection(connection, model_name, opts, &[]).await
}

pub async fn reload_model_for_recipe_with_connection(
    connection: Arc<LemonadeConnection>,
    model_name: &str,
    recipe: &str,
    opts: &ModelLoadOptions,
) -> Result<()> {
    load_model_for_recipe_with_connection(connection, model_name, recipe, opts, &[]).await
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ── Helper unit tests ─────────────────────────────────────────────────────

    #[test]
    fn test_is_flm_model() {
        assert!(is_flm_model("embed-gemma-300m-FLM"));
        assert!(is_flm_model("qwen3.5-4B-FLM"));
        assert!(!is_flm_model("ggml-org/embeddinggemma-300M-GGUF"));
        assert!(!is_flm_model("bge-reranker-v2-m3-GGUF"));
    }

    #[test]
    fn test_build_llamacpp_args_injects_ubatch_when_ctx_set() {
        let opts = ModelLoadOptions {
            ctx_size: Some(4096),
            ..Default::default()
        };
        let args = build_llamacpp_args(&opts).unwrap();
        assert_eq!(args, "--ubatch-size 4096");
    }

    #[test]
    fn test_build_llamacpp_args_appends_to_existing() {
        let opts = ModelLoadOptions {
            ctx_size: Some(2048),
            llamacpp_args: Some("--batch-size 512".to_string()),
            ..Default::default()
        };
        let args = build_llamacpp_args(&opts).unwrap();
        assert_eq!(args, "--batch-size 512 --ubatch-size 2048");
    }

    #[test]
    fn test_build_llamacpp_args_no_duplicate_ubatch() {
        let opts = ModelLoadOptions {
            ctx_size: Some(4096),
            llamacpp_args: Some("--ubatch-size 512".to_string()),
            ..Default::default()
        };
        let args = build_llamacpp_args(&opts).unwrap();
        // Already present — must not be added again
        assert_eq!(args, "--ubatch-size 512");
        assert_eq!(args.matches("--ubatch-size").count(), 1);
    }

    #[test]
    fn test_build_llamacpp_args_no_ctx_returns_existing_args() {
        let opts = ModelLoadOptions {
            ctx_size: None,
            llamacpp_args: Some("--batch-size 512".to_string()),
            ..Default::default()
        };
        assert_eq!(
            build_llamacpp_args(&opts).as_deref(),
            Some("--batch-size 512")
        );
    }

    #[test]
    fn test_build_llamacpp_args_all_none_returns_none() {
        let opts = ModelLoadOptions::default();
        assert!(build_llamacpp_args(&opts).is_none());
    }

    #[test]
    fn test_build_llamacpp_args_explicit_ubatch_overrides_ctx() {
        let opts = ModelLoadOptions {
            ctx_size: Some(4096),
            ubatch_size: Some(256),
            ..Default::default()
        };
        let args = build_llamacpp_args(&opts).unwrap();
        // explicit ubatch_size wins over ctx_size auto-injection
        assert_eq!(args, "--ubatch-size 256");
        assert_eq!(args.matches("--ubatch-size").count(), 1);
    }

    #[test]
    fn test_build_llamacpp_args_injects_batch_size() {
        let opts = ModelLoadOptions {
            ctx_size: Some(8192),
            batch_size: Some(512),
            ..Default::default()
        };
        let args = build_llamacpp_args(&opts).unwrap();
        assert!(
            args.contains("--ubatch-size 8192"),
            "ubatch not found: {args}"
        );
        assert!(args.contains("--batch-size 512"), "batch not found: {args}");
    }

    #[test]
    fn test_build_llamacpp_args_respects_exact_batch_tokens_independently() {
        for (raw, suffix) in [
            ("--threads 4  -ub 8\t-b 64", ""),
            ("-ub=8 -b=64", ""),
            ("--ubatch-size=8 --batch-size=64", ""),
            ("-ub 8", " --batch-size 512"),
            ("-b 64", " --ubatch-size 256"),
            (
                "--ubatch-size-limit 8 --label=--batch-size",
                " --ubatch-size 256 --batch-size 512",
            ),
        ] {
            let opts = ModelLoadOptions {
                ctx_size: Some(2048),
                batch_size: Some(512),
                ubatch_size: Some(256),
                llamacpp_args: Some(raw.into()),
                ..Default::default()
            };
            assert_eq!(
                build_llamacpp_args(&opts).unwrap(),
                format!("{raw}{suffix}")
            );
        }
    }

    #[test]
    fn test_build_llamacpp_args_no_duplicate_batch() {
        let opts = ModelLoadOptions {
            batch_size: Some(512),
            llamacpp_args: Some("--batch-size 256".to_string()),
            ..Default::default()
        };
        let args = build_llamacpp_args(&opts).unwrap();
        // Already present in base args — must not be added again
        assert_eq!(args, "--batch-size 256");
        assert_eq!(args.matches("--batch-size").count(), 1);
    }

    #[test]
    fn amd_chat_recipes_send_only_supported_load_options() {
        let opts = ModelLoadOptions {
            ctx_size: Some(4096),
            llamacpp_backend: Some("rocm".into()),
            llamacpp_args: Some("--parallel 2".into()),
            batch_size: Some(128),
            ..Default::default()
        };
        let request = |recipe| {
            serde_json::to_value(LoadRequest::for_recipe("selected-id", recipe, &opts)).unwrap()
        };
        assert_eq!(
            request("loom"),
            serde_json::json!({"model_name":"selected-id"})
        );
        assert_eq!(
            request("gufo"),
            serde_json::json!({"model_name":"selected-id","ctx_size":4096})
        );
    }

    #[test]
    fn test_model_load_options_default_is_all_none() {
        let opts = ModelLoadOptions::default();
        assert!(opts.ctx_size.is_none());
        assert!(opts.batch_size.is_none());
        assert!(opts.ubatch_size.is_none());
        assert!(opts.llamacpp_backend.is_none());
        assert!(opts.llamacpp_args.is_none());
    }

    #[test]
    fn test_model_load_options_serializes_without_nulls() {
        let opts = ModelLoadOptions {
            ctx_size: Some(4096),
            ..Default::default()
        };
        let body = LoadRequest::for_recipe("test-model", "llamacpp", &opts);
        let json = serde_json::to_value(&body).unwrap();
        assert_eq!(json["model_name"], "test-model");
        assert_eq!(json["ctx_size"], 4096);
        assert!(
            json.get("llamacpp_backend").is_none(),
            "unset fields must be omitted"
        );
        assert_eq!(json["llamacpp_args"], "--ubatch-size 4096");
        let defaults = ModelLoadOptions::default();
        let empty = LoadRequest::for_recipe("test-model", "llamacpp", &defaults);
        assert_eq!(
            serde_json::to_value(empty).unwrap(),
            serde_json::json!({"model_name":"test-model"})
        );
    }

    #[test]
    fn test_model_load_options_full_serialization() {
        let opts = ModelLoadOptions {
            ctx_size: Some(8192),
            llamacpp_backend: Some("rocm".to_string()),
            llamacpp_args: Some("--batch-size 512 --ubatch-size 256".to_string()),
            ..Default::default()
        };
        let body = LoadRequest::for_recipe("ggml-org/embeddinggemma-300M-GGUF", "llamacpp", &opts);
        let json = serde_json::to_value(&body).unwrap();
        assert_eq!(json["ctx_size"], 8192);
        assert_eq!(json["llamacpp_backend"], "rocm");
        assert_eq!(json["llamacpp_args"], "--batch-size 512 --ubatch-size 256");
    }

    #[tokio::test]
    async fn test_load_model_fails_on_unreachable_server() {
        let opts = ModelLoadOptions {
            ctx_size: Some(4096),
            ..Default::default()
        };
        // Reserve the port without listening so no other service can receive the load.
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let url = format!("http://{}/api/v1", socket.local_addr().unwrap());
        let error = load_model(&url, "embed-gemma-300m-FLM", &opts, &[])
            .await
            .unwrap_err();
        assert!(
            error
                .downcast_ref::<reqwest::Error>()
                .is_some_and(reqwest::Error::is_connect),
            "expected a connection failure, got {error:#}"
        );
    }

    /// Integration test: explicitly load `ggml-org/embeddinggemma-300M-GGUF` with
    /// `DEFAULT_EMBEDDING_CONTEXT_TOKENS` and verify the server accepts the request.
    ///
    /// Skips automatically when no Lemonade Server is reachable.
    #[tokio::test]
    async fn test_load_embeddinggemma_default_ctx() {
        let url = crate::test_helpers::require_integration_url!();
        let model_name = "ggml-org/embeddinggemma-300M-GGUF";
        let catalog = crate::lemonade::LemonadeServerCatalog::discover(&url)
            .await
            .unwrap();
        if !catalog
            .models
            .iter()
            .any(|model| model.id == model_name && model.downloaded)
        {
            eprintln!("SKIP: {model_name} is not present in the XDG model cache");
            return;
        }

        let opts = ModelLoadOptions {
            ctx_size: Some(crate::DEFAULT_EMBEDDING_CONTEXT_TOKENS),
            ..Default::default()
        };

        let result = load_model(&url, model_name, &opts, &[]).await;
        assert!(
            result.is_ok(),
            "load_model failed: {:?}",
            result.unwrap_err()
        );
    }
}
