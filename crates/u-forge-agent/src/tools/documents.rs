//! Document sources and their revision-bound passages are not graph identities.
use super::{ToolError, validation};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use u_forge_core::queue::CancellationToken;
use u_forge_documents::{Library, LibraryError, PassageEvidence, PassageSearch, Retrieval};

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
    /// Default 3.
    limit: Option<usize>,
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
    standard: Option<&u_forge_core::queue::InferenceQueue>,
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
    let route = match search.mode {
        Mode::Fts => PassageSearch::Words,
        Mode::Semantic => PassageSearch::Semantic(standard),
    };
    let evidence = library
        .open()
        .await?
        .search(
            &search.query,
            document,
            search.limit.unwrap_or(3),
            route,
            token,
        )
        .await
        .map_err(failure)?;
    if matches!(caller, Caller::Direct) {
        Ok(ordinary(&evidence).to_string())
    } else {
        serde_json::to_string(&evidence).map_err(|e| ToolError::Diagnostic(e.to_string()))
    }
}

// Pi pairs the Tool result with its query. Don't introduce a fresh query UUID
// into unchanged results; the program API needs those IDs for joins instead.
fn ordinary(result: &PassageEvidence) -> Value {
    json!({
        "scope": "documents",
        "document_id": result.document_id,
        "requested": result.requested,
        "generation_slot_fallback": result.generation_slot_fallback,
        "outcomes": {
            "fts": result.outcomes.fts,
            "standard_semantic": result.outcomes.standard_semantic,
        },
        "fts": result.fts,
        "standard_semantic": result.standard_semantic,
        "semantic_coverage": result.semantic_coverage,
        "editions": result.editions,
        "hits": result.hits.iter().map(|hit| json!({
            "rank": hit.rank, "fts_score": hit.fts_score, "semantic_distance": hit.semantic_distance,
            "passage": hit.passage,
        })).collect::<Vec<_>>()
    })
}
