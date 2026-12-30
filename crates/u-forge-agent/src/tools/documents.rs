//! Document sources and their revision-bound passages are not graph identities.
use super::{ToolError, validation};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use u_forge_core::{queue::CancellationToken, search::SearchCaller};
use u_forge_documents::{Library, LibraryError, PassageRequest, Retrieval};

// The desktop can configure a profile on the UI thread even without books.
// Only an explicit document call opens storage. Failed opens can be retried.
pub(crate) struct LibraryHandle {
    data_dir: std::path::PathBuf,
    graph: std::sync::Arc<u_forge_core::KnowledgeGraph>,
    retrieval: tokio::sync::OnceCell<Retrieval>,
}

impl LibraryHandle {
    pub(crate) fn new(
        data_dir: std::path::PathBuf,
        graph: std::sync::Arc<u_forge_core::KnowledgeGraph>,
    ) -> Self {
        Self {
            data_dir,
            graph,
            retrieval: Default::default(),
        }
    }

    async fn open(&self) -> Result<&Retrieval, ToolError> {
        self.retrieval
            .get_or_try_init(|| async {
                let root = self.data_dir.clone();
                let graph = self.graph.clone();
                tokio::task::spawn_blocking(move || {
                    let world = graph.world_id().map_err(|_| {
                        ToolError::Input("Could not identify the active universe.".into())
                    })?;
                    Ok(Retrieval::for_world(
                        Library::open_in(&root).map_err(failure)?,
                        world,
                    ))
                })
                .await
                .map_err(|error| failure(LibraryError::Worker(error)))?
            })
            .await
    }
}

#[derive(Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Mode {
    #[default]
    Fts,
    Semantic,
    Hybrid,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Search {
    query: String,
    #[serde(default)]
    #[schemars(with = "String")]
    document_id: Option<String>,
    #[serde(default)]
    mode: Mode,
    /// Saved count unless overridden.
    limit: Option<usize>,
    /// Hybrid only: Words (0) to Meaning (1).
    alpha: Option<f32>,
    /// Hybrid only.
    rerank: Option<bool>,
}

fn failure(error: LibraryError) -> ToolError {
    ToolError::Input(match error {
        LibraryError::UnknownDocument(_) | LibraryError::EmptyQuery => error.to_string(),
        _ => "Document library operation failed.".into(),
    })
}

pub(crate) enum Caller {
    Direct,
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    Script,
}

pub(crate) async fn dispatch(
    library: &LibraryHandle,
    name: &str,
    args: Value,
    caller: Caller,
    agent: &crate::GraphAgent,
    token: &CancellationToken,
) -> Result<String, ToolError> {
    if name == validation::LIST_DOCUMENTS {
        validation::decode::<validation::ListDocuments>(validation::LIST_DOCUMENTS, args)?;
        let editions = library
            .open()
            .await?
            .editions(token)
            .await
            .map_err(failure)?;
        return serde_json::to_string(&editions).map_err(|e| ToolError::Diagnostic(e.to_string()));
    }
    let search: Search = validation::decode(validation::SEARCH_DOCUMENTS, args)?;
    let document = search
        .document_id
        .map(|id| id.parse())
        .transpose()
        .map_err(|_| ToolError::Input("Use the document_id UUID from list_documents.".into()))?;
    if !matches!(caller, Caller::Direct) && document.is_none() {
        return Err(ToolError::Input(
            "Pass a document_id from documents.list().".into(),
        ));
    }
    if !matches!(search.mode, Mode::Hybrid) && (search.alpha.is_some() || search.rerank.is_some()) {
        return Err(ToolError::Input(
            "alpha and rerank require hybrid mode.".into(),
        ));
    }
    let config = agent.search_config;
    let request = PassageRequest {
        search: match search.mode {
            Mode::Fts => config.words(search.limit),
            Mode::Semantic => config.meaning(search.limit),
            Mode::Hybrid => config.best_match(search.limit, search.alpha, search.rerank),
        },
        standard: agent.document_standard.as_deref(),
        hq: agent.document_hq.as_deref(),
        caller: SearchCaller::Unbound,
    };
    let evidence = library
        .open()
        .await?
        .search_with(&search.query, document, request, token)
        .await
        .map_err(failure)?;
    if !matches!(caller, Caller::Direct) {
        return serde_json::to_string(&evidence).map_err(|e| ToolError::Diagnostic(e.to_string()));
    }
    // Pi pairs the direct result with its query. Keep unchanged results stable
    // for repeat detection; only scripts need fresh query IDs for joins.
    let mut result =
        serde_json::to_value(evidence).map_err(|e| ToolError::Diagnostic(e.to_string()))?;
    if let Some(obj) = result.as_object_mut() {
        obj.remove("query_id");
        obj.remove("query");
        if let Some(hits) = obj.get_mut("hits").and_then(Value::as_array_mut) {
            for hit in hits {
                if let Some(fields) = hit.as_object_mut() {
                    fields.remove("query_id");
                }
            }
        }
    }
    Ok(result.to_string())
}
