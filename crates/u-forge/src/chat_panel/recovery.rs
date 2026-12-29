//! Present only host write evidence. Neither tool rows nor an Assistant answer
//! can establish whether a write won the race with Stop.
#[cfg(test)]
mod tests;

use super::*;
use crate::chat_message::Recovery;
use futures::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use std::collections::HashSet;
use u_forge_agent::{WriteAttempt, WriteOperation as Op, WriteReportHandle, WriteStatus};
use u_forge_core::{EdgeKey, ObjectId};

#[derive(Clone)]
pub(super) struct Report {
    pub row: Recovery,
    pub attention: bool,
}

// The observer and shutdown path share one resolution, polled only after join.
pub(super) type ReportFuture = Shared<BoxFuture<'static, Report>>;

pub(super) fn resolve(
    handle: WriteReportHandle,
    runtime: Arc<tokio::runtime::Runtime>,
    graph: Option<Arc<KnowledgeGraph>>,
) -> ReportFuture {
    async move {
        // Check inside the lazy future, after the producer has joined. A read-only
        // turn can release a pending profile immediately, without a worker hop.
        if !handle.has_attempts() {
            return summarize(Vec::new(), None);
        }
        runtime
            .spawn_blocking(move || summarize(handle.resolve(), graph.as_deref()))
            .await
            .unwrap_or_else(|_| Report {
                attention: true,
                row: Recovery {
                    earlier: false,
                    receipts: vec![],
                    summary:
                        "Could not confirm changes. Check the universe before repeating any writes."
                            .into(),
                    details: String::new(),
                    ids: vec![],
                },
            })
    }
    .boxed()
    .shared()
}

fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

fn action(op: Op) -> &'static str {
    match op {
        Op::UpsertNode => "Item save",
        Op::UpsertEdge => "Link save",
        Op::Edit => "Edit",
        Op::Patch => "Property edit",
        Op::Replace => "Property replacement",
        Op::Visibility => "Visibility change",
        Op::Link => "Link addition",
        Op::UpdateLink => "Link update",
        Op::Move => "Link move",
        Op::Unlink => "Link removal",
    }
}

fn label(raw: &str) -> String {
    let end = raw.floor_char_boundary(80);
    let mut text = raw[..end].replace(char::is_control, " ");
    if end < raw.len() {
        text.push('…');
    }
    text
}

// Number the original IDs across the report, but verify labels per operation.
#[derive(Default)]
struct Targets {
    committed: HashMap<ObjectId, (String, String)>,
    numbers: HashMap<ObjectId, usize>,
    ids: Vec<ObjectId>,
}

impl Targets {
    fn item(&mut self, id: ObjectId) -> String {
        let number = self.numbers.entry(id).or_insert_with(|| {
            self.ids.push(id);
            self.ids.len()
        });
        let name = self
            .committed
            .get(&id)
            .map(|(_, name)| label(name))
            .unwrap_or_else(|| format!("Item {}…", &id.to_string()[..8]));
        format!("#{number} {name}")
    }

    fn link(&mut self, key: &EdgeKey) -> String {
        let mut from = self.item(key.from);
        let mut to = self.item(key.to);
        for (name, anchor) in [(&mut from, &key.from_anchor), (&mut to, &key.to_anchor)] {
            if let Some(anchor) = anchor {
                name.push_str(&format!(
                    " [{}:{}]",
                    label(&anchor.collection),
                    label(&anchor.key)
                ));
            }
        }
        format!("{from} —{}→ {to}", label(key.edge_type.as_str()))
    }
}

impl Recovery {
    /// Rebuild the earlier row from saved writes, never from the attempt's status.
    pub(super) fn saved_changes(&self, reported: &mut HashSet<uuid::Uuid>) -> Option<Self> {
        let mut receipts = Vec::new();
        let mut details = Vec::new();
        if self.receipts.is_empty() {
            if self.ids.is_empty() {
                return None;
            }
            // Legacy reports predate receipts. Keep their original labels up to
            // the first host problem, without matching text inside item names.
            details.extend(self.details.lines().take_while(|line| {
                !line.split_once(": ").is_some_and(|(action, value)| {
                    action.ends_with(" refused") || value == "not confirmed."
                })
            }));
        } else {
            // summarize writes one line per receipt, then any extra problems.
            // Keep the first evidence even if it arrived on a replay after Stop.
            let mut lines = self.details.lines();
            for receipt in &self.receipts {
                let line = lines.next();
                if receipt.operation.is_none_or(|op| reported.insert(op)) {
                    receipts.push(receipt.clone());
                    details.extend(line);
                }
            }
            if receipts.is_empty() {
                return None;
            }
        }
        Some(Self {
            earlier: true,
            summary: if receipts.is_empty() {
                "Saved changes.".into()
            } else {
                format!("{}.", count(receipts.len(), "saved write"))
            },
            receipts,
            details: details.join("\n"),
            // The numbered references in the saved lines use this exact order.
            ids: self.ids.clone(),
        })
    }
}

pub(super) fn summarize(writes: Vec<WriteAttempt>, graph: Option<&KnowledgeGraph>) -> Report {
    let mut targets = Targets::default();
    let world = graph.and_then(|graph| graph.world_id().ok());
    let mut receipts = Vec::new();
    let mut items = HashSet::new();
    let mut links = HashSet::new();
    let (mut moved, mut removed, mut replayed, mut recovered) = (0, 0, 0, 0);
    let mut problems = Vec::new();
    let mut details = Vec::new();
    let mut uncertain = false;
    let attempted = writes.len();
    for write in writes {
        let op = write.operation;
        let source = write
            .script_call
            .map(|call| format!("Script call {call} · "))
            .unwrap_or_default();
        let (operation_id, node, edges, replay) = match write.status {
            WriteStatus::Refused(reason) => {
                problems.push(format!("{source}{} refused: {reason}", action(op)));
                continue;
            }
            WriteStatus::Unconfirmed => {
                uncertain = true;
                problems.push(format!("{source}{}: not confirmed.", action(op)));
                continue;
            }
            WriteStatus::Saved {
                node,
                edges,
                replayed,
                operation_id,
            } => (operation_id, node, edges, replayed),
        };
        let operation = operation_id.parse().ok();
        receipts.push(crate::chat_message::ReceiptEvidence {
            operation,
            replayed: replay,
            ids: if edges.is_empty() {
                vec![node]
            } else {
                edges.iter().flat_map(|key| [key.from, key.to]).collect()
            },
        });
        let prefix = match replay {
            Some(true) => {
                replayed += 1;
                "Already saved · "
            }
            None => {
                recovered += 1;
                "Saved · "
            }
            Some(false) => {
                match op {
                    Op::Move => moved += 1,
                    Op::Unlink => removed += 1,
                    _ if edges.is_empty() => {
                        items.insert(node);
                    }
                    _ => links.extend(edges.iter().cloned()),
                }
                ""
            }
        };
        targets.committed = graph
            .zip(world)
            .zip(operation)
            .and_then(|((graph, world), op)| graph.mutation_citations(world, op).ok())
            .unwrap_or_default();
        let what = if edges.is_empty() {
            targets.item(node)
        } else {
            edges
                .iter()
                .map(|key| targets.link(key))
                .collect::<Vec<_>>()
                .join(" → now ")
        };
        details.push(format!("{prefix}{}: {what}", action(op)));
    }
    let mut lines = Vec::new();
    if !items.is_empty() || !links.is_empty() || moved + removed > 0 {
        let mut saved = Vec::new();
        if moved + removed == 0 || !items.is_empty() {
            saved.push(count(items.len(), "item"));
        }
        if moved + removed == 0 || !links.is_empty() {
            saved.push(count(links.len(), "link"));
        }
        if moved > 0 {
            saved.push(count(moved, "link move"));
        }
        if removed > 0 {
            saved.push(count(removed, "link removal"));
        }
        lines.push(format!("Saved this attempt: {}.", saved.join(" · ")));
    } else if attempted == 0 {
        lines.push("No writes attempted. Nothing was saved this attempt.".into());
    } else if replayed + recovered == 0 && !uncertain {
        lines.push("This attempt: No changes saved.".into());
    }
    if replayed > 0 {
        lines.push(format!(
            "Replayed {} — not new changes.",
            count(replayed, "saved write")
        ));
    }
    if recovered > 0 {
        lines.push(format!(
            "Confirmed {} — possibly replayed.",
            count(recovered, "saved write")
        ));
    }
    let attention = !problems.is_empty() || recovered > 0;
    if let Some(first) = problems.first() {
        lines.push(first.clone());
    }
    if problems.len() > 1 {
        lines.push(format!("{} more to review below.", problems.len() - 1));
        details.extend(problems.into_iter().skip(1));
    }
    if uncertain {
        lines.push(
            "Some writes are unconfirmed. Check the universe before repeating anything.".into(),
        );
    } else if !targets.ids.is_empty() {
        lines.push(
            "The request may be unfinished. Check the saved work and ask only for what’s missing."
                .into(),
        );
    }
    Report {
        attention,
        row: Recovery {
            earlier: false,
            receipts,
            summary: lines.join("\n"),
            details: details.join("\n"),
            ids: targets.ids,
        },
    }
}
