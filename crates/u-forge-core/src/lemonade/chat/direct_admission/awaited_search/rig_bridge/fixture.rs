//! Cross-crate integration fixtures. No endpoints are accepted from callers.

use std::sync::atomic::{AtomicU64, Ordering};

use tokio::net::TcpListener;

use super::{super::super::routing::OwnedChatRouting, *};
use crate::{
    ai::embeddings::EmbeddingProvider,
    lemonade::{
        LemonadeChatProvider, LemonadeConnection, LemonadeOwnership, LemonadeRuntime,
        LemonadeRuntimeProfile, LemonadeTimeouts, ModelLoadOptions,
        chat::direct_admission::DirectTrust, runtime::direct_admission::DirectProfile,
        serving_admission::ServingAdmission,
    },
    queue::{InferenceQueue, InferenceQueueBuilder, admission::FabricAdmission},
};

pub struct NativeSearchFixture {
    pub listener: TcpListener,
    route: StagedDirectChat,
    standard: AdmittedEmbedding,
    bulk: InferenceQueue,
    owner: FabricAdmission,
    child: Arc<AtomicU64>,
}

pub struct NativeCpuRoutingFixture(Arc<OwnedChatRouting>);

impl NativeCpuRoutingFixture {
    pub fn prepare(&self) -> InferenceResult<StagedNativeSearch> {
        self.0.prepare_native_search()
    }

    pub fn request_mode(&self, mode: crate::routing_activation::RoutingMode) {
        self.0.request_mode(mode);
    }

    pub fn control(&self) -> crate::routing_activation::RoutingControl {
        self.0.control()
    }

    pub fn start_direct(
        &self,
        request: crate::lemonade::ChatRequest,
    ) -> InferenceResult<ChatRunHandle> {
        self.0.start_run(request, CancellationToken::new())
    }

    pub fn detach(&self) {
        self.0.detach();
    }
}

impl NativeSearchFixture {
    pub async fn new(graph: &KnowledgeGraph) -> anyhow::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let connection = Arc::new(LemonadeConnection::with_credentials(
            &format!("http://{}/v1", listener.local_addr()?),
            LemonadeOwnership::Embedded,
            Some("inference-fixture".into()),
            Some("admin-fixture".into()),
            LemonadeTimeouts::default(),
        )?);
        let profile = LemonadeRuntimeProfile::new(
            "chat",
            false,
            ModelLoadOptions {
                ctx_size: Some(4096),
                ..Default::default()
            },
        )
        .with_backend_profile("llamacpp", Some("cpu".into()), Some("cpu".into()))
        .with_checkpoint("fixture/weights.gguf");
        let owner = FabricAdmission::default();
        let child = Arc::new(AtomicU64::new(1));
        let mut route = StagedDirectChat::with_trust(
            LemonadeChatProvider::from_connection(connection.clone(), "chat", None),
            Arc::new(LemonadeRuntime::from_connection(connection.clone())),
            DirectProfile::new(&profile)?,
            DirectTrust::RigFixture(child.clone()),
        )?;
        route.serving = ServingAdmission::fixture(&connection, owner.clone());
        let standard = AdmittedEmbedding::fixture(connection, route.serving.clone(), "embed");
        let chunk = graph.get_unembedded_chunks()?[0].id;
        graph.upsert_chunk_embedding(&standard.embedding_space().unwrap(), chunk, &[1.0])?;
        let bulk =
            InferenceQueueBuilder::admitted_embedding_lane("standard".into(), 1, standard.clone());
        Ok(Self {
            listener,
            route,
            standard,
            bulk,
            owner,
            child,
        })
    }

    pub fn stage(&self) -> StagedNativeSearch {
        StagedNativeSearch {
            route: self.route.clone(),
            standard: Some(self.standard.clone()),
            owned: None,
        }
    }

    /// Drive the same profile-aware routing gate as the native CPU owner,
    /// using the loopback peer for startup residency and both model turns.
    pub async fn activate_cpu(&self) -> InferenceResult<NativeCpuRoutingFixture> {
        use crate::routing_activation::RoutingMode;
        let routing = OwnedChatRouting::activate_with_commit(
            self.route.clone(),
            RoutingMode::Performance,
            &CancellationToken::new(),
            None,
        )
        .await?;
        Ok(NativeCpuRoutingFixture(routing))
    }

    pub fn submit_bulk(&self) -> tokio::task::JoinHandle<InferenceResult<Vec<Vec<f32>>>> {
        let queue = self.bulk.clone();
        tokio::spawn(async move {
            queue
                .embed_bulk_with_cancellation(["bulk".into()].into_iter(), CancellationToken::new())
                .await
        })
    }

    pub fn bulk_is_pending(&self) -> bool {
        self.owner.pending_count() > 0
    }

    pub fn replace_child(&self) {
        self.child.fetch_add(1, Ordering::AcqRel);
    }

    pub async fn launch_cached() -> anyhow::Result<(StagedNativeSearch, Arc<EmbeddedLemonade>)> {
        crate::lemonade::cpu_chat::launch_rig_fixture().await
    }

    pub async fn retire_cached(launcher: &EmbeddedLemonade) -> anyhow::Result<()> {
        launcher.retire_isolated().await
    }
}
