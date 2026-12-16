//! Lazy capability activation. A keyword query never touches Lemonade and
//! requesting one model never activates either of the others.
use super::{Issue, Lane, Workspace, index_error};
use std::sync::Arc;
use tokio::sync::OnceCell;
use u_forge_core::{
    AppConfig,
    lemonade::{
        Capability, LemonadeConnection, LemonadeServerCatalog, ProviderFactory,
        selector::retrieval::{RetrievalPlan, Skip},
    },
    queue::{InferenceError, InferenceQueue, InferenceQueueBuilder},
};

pub(super) struct Providers {
    config: AppConfig,
    connection: Option<Arc<LemonadeConnection>>,
    standard: OnceCell<InferenceQueue>,
    hq: OnceCell<InferenceQueue>,
    rerank: OnceCell<InferenceQueue>,
}

impl Providers {
    pub fn new(mut config: AppConfig, enabled: bool) -> Self {
        // chat.rerank controls automatic reranking in desktop hybrid searches.
        // Here only an explicit call can activate the reranker. Still enforce
        // core's configured device, model, routing and availability checks.
        config.chat.rerank = true;
        let connection = enabled
            .then(|| std::env::var("LEMONADE_URL").ok())
            .flatten()
            .and_then(|url| LemonadeConnection::external(&url).ok())
            .filter(|c| c.require_loopback().is_ok())
            .map(Arc::new);
        Self {
            config,
            connection,
            standard: OnceCell::new(),
            hq: OnceCell::new(),
            rerank: OnceCell::new(),
        }
    }

    pub async fn indexing_queue(
        &self,
        world: &Workspace,
        lane: Lane,
    ) -> Result<&InferenceQueue, Issue> {
        let cell = match lane {
            Lane::Standard => &self.standard,
            Lane::Hq => &self.hq,
        };
        cell.get_or_try_init(|| self.activate(world, Some(lane)))
            .await
    }

    pub async fn embedding(&self, world: &Workspace, lane: Lane) -> Result<&InferenceQueue, Issue> {
        // A cached provider is not evidence that the current world is indexed
        // in its space. Queries must never repair or mix indexes.
        let queue = self.indexing_queue(world, lane).await?;
        let space = queue.embedding_space().ok_or_else(incompatible)?;
        world
            .graph
            .check_embedding_space(lane.target(), space)
            .map_err(index_error)?;
        Ok(queue)
    }

    pub async fn reranker(&self, world: &Workspace) -> Result<&InferenceQueue, Issue> {
        self.rerank
            .get_or_try_init(|| self.activate(world, None))
            .await
    }

    async fn activate(
        &self,
        world: &Workspace,
        lane: Option<Lane>,
    ) -> Result<InferenceQueue, Issue> {
        let connection = self.connection.clone().ok_or_else(unavailable)?;
        let catalog = LemonadeServerCatalog::discover_with_connection(connection.clone())
            .await
            .map_err(|_| unavailable())?;
        let plan = RetrievalPlan::for_indexing(&catalog, &self.config, &world.graph)
            .ok_or_else(unavailable)?;
        let (model, capability) = match lane {
            Some(Lane::Standard) => (&plan.standard, Capability::Embedding),
            Some(Lane::Hq) => {
                if catalog.capacity_for("embedding") < 2 {
                    return Err(unavailable());
                }
                (&plan.hq, Capability::Embedding)
            }
            None => (&plan.rerank, Capability::Reranking),
        };
        let model = model.as_ref().map_err(|reason| skipped(*reason))?;
        let provider =
            ProviderFactory::build_with_connection(model, capability, connection, 1, &[])
                .await
                .map_err(|_| failed())?;
        let queue = InferenceQueueBuilder::new()
            .with_config(self.config.clone())
            .with_provider(provider)
            .build();
        if let Some(lane) = lane {
            plan.confirm_repair_target(lane.target(), queue.embedding_space())
                .map_err(skipped)?;
        }
        Ok(queue)
    }
}

fn skipped(reason: Skip) -> Issue {
    match reason {
        Skip::Incompatible | Skip::NoAttestation => incompatible(),
        _ => Issue::new("model_unavailable", reason.label()),
    }
}

fn unavailable() -> Issue {
    Issue::new(
        "model_unavailable",
        "Requires --inference, loopback LEMONADE_URL and an eligible downloaded model",
    )
}

pub(super) fn incompatible() -> Issue {
    Issue::new(
        "incompatible_space",
        "Check the lane and verified model; run backfill_embeddings to refresh a stale index",
    )
}

// Do not expose server bodies, credentials or candidate text in diagnostics.
pub(super) fn failed() -> Issue {
    Issue::new(
        "operation_failed",
        "Inference or vector operation failed; check search_status before retrying",
    )
}

pub(super) fn inference_error(error: InferenceError) -> Issue {
    match error {
        InferenceError::CapabilityUnavailable { .. } => unavailable(),
        InferenceError::FabricBusy => Issue::new(
            "inference_busy",
            "Local inference is busy; submit fewer simultaneous requests",
        ),
        InferenceError::Cancelled | InferenceError::Superseded => {
            Issue::new("cancelled", "Operation cancelled")
        }
        _ => failed(),
    }
}
