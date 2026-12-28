//! PDF sources and their revision-bound passages are not graph identities.
use super::{ToolError, validation};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use u_forge_core::queue::CancellationToken;
use u_forge_documents::{LibraryError, PassageEvidence, PassageSearch, Retrieval};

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
        _ => "PDF library operation failed.".into(),
    })
}

pub(crate) enum Caller<'a> {
    Direct,
    Script,
    Saved(&'a u_forge_core::queue::InferenceQueue),
}

pub(crate) async fn dispatch(
    library: &Retrieval,
    name: &str,
    args: Value,
    caller: Caller<'_>,
    token: &CancellationToken,
) -> Result<String, ToolError> {
    if name == validation::LIST_DOCUMENTS {
        validation::decode::<validation::ListDocuments>(validation::LIST_DOCUMENTS, args)?;
        let editions = library.editions(token).await.map_err(failure)?;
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
        Mode::Semantic => match caller {
            Caller::Saved(queue) => PassageSearch::Semantic(Some(queue)),
            _ => PassageSearch::SemanticDuringGeneration,
        },
    };
    let evidence = library
        .search(
            &search.query,
            document,
            search.limit.unwrap_or(3),
            route,
            token,
        )
        .await
        .map_err(failure)?;
    match caller {
        Caller::Direct => Ok(ordinary(&evidence).to_string()),
        _ => serde_json::to_string(&evidence).map_err(|e| ToolError::Diagnostic(e.to_string())),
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
        "editions": result.editions,
        "hits": result.hits.iter().map(|hit| json!({
            "rank": hit.rank, "fts_score": hit.fts_score, "passage": hit.passage,
        })).collect::<Vec<_>>()
    })
}
