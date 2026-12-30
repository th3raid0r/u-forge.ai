//! A turn's inspectable Best Match evidence, independent of the answer text.
use super::{SearchResponse, SearchStageStatus, WindowEnd};
use crate::types::{ChunkId, ObjectId};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatContext {
    pub world: Uuid,
    pub coverage: String,
    pub excerpts: Vec<ChatExcerpt>,
    pub omitted: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatExcerpt {
    pub id: ObjectId,
    pub name: String,
    pub object_type: String,
    pub handle: String,
    pub chunk: ChunkId,
    pub signal: String,
    pub text: String,
}

impl SearchResponse {
    /// Preserve final node order and within-node chunk rank. Never substitute
    /// the hydrated neighborhood or infer a hit from a stage having run.
    pub fn into_chat_context(self, world: Uuid) -> anyhow::Result<ChatContext> {
        use SearchStageStatus::*;
        let stages = self.outcomes;
        let coverage = self.coverage;
        let mut notes = Vec::new();
        let mut searched = false;
        let mut candidates_capped = false;
        for (name, stage, window) in [
            ("Words", stages.fts, coverage.fts),
            (
                "Meaning",
                stages.standard_semantic,
                coverage.standard_semantic,
            ),
            (
                "HQ",
                stages.high_quality_semantic,
                coverage.high_quality_semantic,
            ),
            ("Reranking", stages.reranking, None),
        ] {
            let status = match stage.status {
                Applied => match window {
                    Some(w) => {
                        searched = true;
                        candidates_capped |= w.end != WindowEnd::Exhausted;
                        let cap = match w.end {
                            WindowEnd::Exhausted => "",
                            WindowEnd::AtLimit => " (at limit)",
                            WindowEnd::Truncated => " (truncated)",
                        };
                        notes.push(format!("{name}: {}{cap}", w.count));
                        continue;
                    }
                    None => "applied",
                },
                Unavailable => "unavailable",
                Failed => "failed",
                IntentionallySkipped => "skipped",
            };
            notes.push(format!("{name} {status}"));
        }
        anyhow::ensure!(
            searched,
            "Best Match could not search this universe. {}",
            notes.join("; ")
        );
        if coverage.nodes.end != WindowEnd::Exhausted {
            notes.push("Record limit reached".into());
        }
        if coverage.missing_nodes > 0 {
            notes.push(format!(
                "{} records no longer available",
                coverage.missing_nodes
            ));
        }
        if self.results.is_empty() {
            notes.insert(
                0,
                if candidates_capped
                    || coverage.missing_nodes > 0
                    || coverage.nodes.end != WindowEnd::Exhausted
                {
                    "No records returned"
                } else {
                    "No matches in the completed search"
                }
                .into(),
            );
        }
        let mut excerpts = Vec::new();
        for hit in self.results {
            for chunk in hit.matched_chunks {
                let signal = match (
                    chunk.fts_rank.is_some(),
                    chunk.semantic_rank.is_some() || chunk.hq_semantic_rank.is_some(),
                ) {
                    (true, true) => "Words + Meaning",
                    (true, false) => "Words",
                    (false, true) => "Meaning",
                    (false, false) => "Unranked",
                };
                excerpts.push(ChatExcerpt {
                    id: hit.node.id,
                    name: hit.node.name.clone(),
                    object_type: hit.node.object_type.clone(),
                    handle: hit.handle.clone(),
                    chunk: chunk.id,
                    signal: signal.into(),
                    text: chunk.content,
                });
            }
        }
        Ok(ChatContext {
            world,
            coverage: notes.join("; "),
            excerpts,
            omitted: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{SearchCoverage, SearchStageOutcome, SearchStageOutcomes, SearchWindow};

    #[test]
    fn chat_mode_distinguishes_empty_partial_and_failed_search() -> anyhow::Result<()> {
        let world = Uuid::new_v4();
        let empty = SearchWindow {
            count: 0,
            limit: 7,
            end: WindowEnd::Exhausted,
        };
        let mut response = SearchResponse {
            query: "Where did the ferrymen go?".into(),
            results: vec![],
            outcomes: SearchStageOutcomes {
                fts: SearchStageOutcome::applied(),
                standard_semantic: SearchStageOutcome::unavailable("offline"),
                high_quality_semantic: SearchStageOutcome::skipped("disabled"),
                reranking: SearchStageOutcome::skipped("empty"),
            },
            coverage: SearchCoverage {
                fts: Some(empty),
                standard_semantic: None,
                high_quality_semantic: None,
                nodes: empty,
                missing_nodes: 0,
            },
        };
        let context = response.clone().into_chat_context(world)?;
        assert!(context.coverage.contains("No matches"));
        assert!(context.coverage.contains("Meaning unavailable"));
        assert!(context.coverage.contains("HQ skipped"));
        response.coverage.missing_nodes = 1;
        assert!(
            !response
                .clone()
                .into_chat_context(world)?
                .coverage
                .contains("No matches")
        );
        response.coverage.fts = None;
        response.outcomes.fts = SearchStageOutcome::failed("read failed");
        assert!(
            response
                .into_chat_context(world)
                .unwrap_err()
                .to_string()
                .contains("Words failed")
        );
        Ok(())
    }
}
