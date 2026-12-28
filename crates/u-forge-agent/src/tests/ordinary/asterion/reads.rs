//! Per disposable turn, record successful Forge replies, not guest assertions.
use super::*;
use std::sync::Mutex;
use u_forge_core::ObjectId;

#[derive(Clone, Default)]
pub(crate) struct Reads(Arc<Mutex<Observed>>);

#[derive(Default)]
struct Observed {
    edges: Vec<Edge>,
    speech: Vec<(ObjectId, Value)>,
}

impl Reads {
    pub(crate) fn observe(&self, name: &str, args: &Value, text: &str) {
        let mut seen = self.0.lock().unwrap();
        match name {
            "read" if args["op"] == "edges" => {
                let page: Value = serde_json::from_str(text).unwrap();
                if let Some(items) = page["items"].as_array() {
                    seen.edges.extend(
                        items
                            .iter()
                            .filter(|e| e["edge_type"] == "shared_with")
                            .map(|e| serde_json::from_value::<Edge>(e.clone()).unwrap()),
                    );
                }
            }
            "viewpoint" => {
                let viewer = ObjectId::parse_str(args["viewpoint_id"].as_str().unwrap()).unwrap();
                let page: Value = serde_json::from_str(text).unwrap();
                seen.speech.extend(
                    page["records"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|r| r["kind"] == "speech")
                        .map(|r| (viewer, r.clone())),
                );
            }
            _ => return,
        }
        eprintln!("observed successful {name} {args}");
    }

    pub(super) fn check(&self, target: &Edge, page: &Value, require_link: bool) -> Result<()> {
        let seen = self.0.lock().unwrap();
        // The new message was absent before publication. A pre-edit read or
        // the mutation receipt cannot establish either post-edit observation.
        let link = seen.edges.contains(target);
        let speech = seen.speech.iter().any(|(viewer, r)| {
            *viewer == target.to
                && r["sender"]["id"] == json!(target.from)
                && r["recipient"]["id"] == json!(target.to)
                && r["message"] == target.metadata["message"]
                && r["when"] == WHEN
                && page["records"].as_array().unwrap().contains(r)
        });
        eprintln!("observed keyed link={link} recipient speech={speech}");
        ensure!(!require_link || link, "missing observed keyed link");
        ensure!(speech, "missing observed recipient speech");
        Ok(())
    }
}
