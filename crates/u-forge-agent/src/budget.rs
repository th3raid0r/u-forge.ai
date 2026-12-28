//! Per-request token accounting, bounded schema selection and repeat detection.

mod working_set;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, LazyLock, Mutex};

#[cfg(test)]
use rig::agent::{
    AgentHook, CompletionCallAction, CompletionCallEvent, DispatchAction, DispatchEvent,
    HookContext, OutcomeAction, OutcomeEvent, RequestPatch, StepEventKind,
};
use rig::completion::message::{AssistantContent, Message, UserContent};
use rig::tool::ToolOutput;
use tiktoken_rs::CoreBPE;
use u_forge_core::lemonade::{AgentBudgetDiagnostics, chat::HISTORY_OMISSION_NOTICE};
use u_forge_core::{
    EffectiveAgentBudget, EffectiveOntology, ObjectTypeSchema, PropertySchema, PropertyType,
};

use crate::{HistoryMessage, tools::validation};

const UNKNOWN_WINDOW_SCRIPT_TOKENS: usize = 200_000;
const SCRIPT_RESULT_GUIDANCE: &str =
    "Return counts, a few examples and only the relevant fields from the script.";

const TOKENS_PER_MESSAGE: usize = 4;
const REPLY_PRIMING_TOKENS: usize = 3;
const REQUEST_ENVELOPE_TOKENS: usize = 32;
const SCHEMA_HEADER: &str = "## Knowledge Graph Schema\n\n### Available Types\n";

// The upstream singleton unwraps initialization errors. Keep the fallible
// constructor here so a failed vocabulary load still selects the byte budget.
static O200K_BPE: LazyLock<Result<CoreBPE, String>> = LazyLock::new(|| {
    tiktoken_rs::o200k_harmony().map_err(|error| format!("o200k tokenizer unavailable: {error}"))
});

/// A token count plus whether the conservative byte-count fallback was used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenEstimate {
    pub tokens: usize,
    pub used_fallback: bool,
}

impl TokenEstimate {
    fn plus(self, other: Self) -> Self {
        Self {
            tokens: self.tokens.saturating_add(other.tokens),
            used_fallback: self.used_fallback || other.used_fallback,
        }
    }
}

// Track aggregate input size, not tokenizer invocation order or cache internals.
#[cfg(test)]
thread_local! {
    static SERIALIZATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static ESTIMATED_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Estimate text with the single cached tokenizer policy used by the agent.
pub fn estimate_tokens(text: &str) -> TokenEstimate {
    #[cfg(test)]
    ESTIMATED_BYTES.set(ESTIMATED_BYTES.get() + text.len());
    estimate_with(text, O200K_BPE.as_ref().ok())
}

fn estimate_with(text: &str, tokenizer: Option<&CoreBPE>) -> TokenEstimate {
    match tokenizer {
        Some(tokenizer) => TokenEstimate {
            tokens: tokenizer.encode_with_special_tokens(text).len(),
            used_fallback: false,
        },
        None => {
            tracing::warn!("agent token estimation fallback active");
            TokenEstimate {
                // A byte cannot encode more than one ordinary tokenizer token;
                // this is intentionally conservative for multibyte text.
                tokens: text.len(),
                used_fallback: true,
            }
        }
    }
}

pub fn count_tokens(text: &str) -> usize {
    estimate_tokens(text).tokens
}

fn add_estimate(total: &mut usize, fallback: &mut bool, text: &str) {
    let estimate = estimate_tokens(text);
    *total = total.saturating_add(estimate.tokens);
    *fallback |= estimate.used_fallback;
}

/// Inputs used to rank complete schema records.
#[derive(Debug, Clone, Copy, Default)]
pub struct SchemaPriorityContext<'a> {
    pub current_request: &'a str,
    pub retained_history: &'a str,
    pub recent_tool_results: &'a str,
}

/// Result metadata for a bounded schema prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedSchemaSummary {
    pub text: String,
    pub included_object_types: usize,
    pub included_edge_types: usize,
    pub omitted_object_types: usize,
    pub omitted_edge_types: usize,
    pub estimated_tokens: usize,
    pub estimation_fallback: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SchemaRecordKind {
    Object,
    Edge,
}

struct SchemaRecord {
    kind: SchemaRecordKind,
    name: String,
    text: String,
    priority: u8,
}

fn contains_type_name(haystack: &str, needle: &str) -> bool {
    haystack.match_indices(needle).any(|(start, matched)| {
        let end = start + matched.len();
        let left_ok = start == 0
            || !haystack[..start]
                .chars()
                .next_back()
                .is_some_and(|ch| ch.is_alphanumeric() || ch == '_');
        let right_ok = end == haystack.len()
            || !haystack[end..]
                .chars()
                .next()
                .is_some_and(|ch| ch.is_alphanumeric() || ch == '_');
        left_ok && right_ok
    })
}

fn omission_notice(objects: usize, edges: usize) -> String {
    format!(
        "\n[Schema summary omitted {objects} object type(s) and {edges} edge type(s). \
         Search the graph or ask for clarification before using an omitted type.]\n"
    )
}

/// Select whole object/edge records in deterministic priority order.
/// All bindings of one object label form one indivisible record.
pub fn bounded_schema_summary(
    ontology: &EffectiveOntology,
    context: SchemaPriorityContext<'_>,
    token_budget: usize,
) -> BoundedSchemaSummary {
    let total_objects = ontology.object_names().len();
    let total_edges = ontology.edge_names().len();
    if token_budget == 0 {
        return empty_schema_summary(total_objects, total_edges);
    }

    let primary =
        format!("{}\n{}", context.current_request, context.retained_history).to_lowercase();
    let recent = context.recent_tool_results.to_lowercase();
    let priority = |name: &str| {
        let needle = name.to_lowercase();
        if contains_type_name(&primary, &needle) {
            0
        } else if contains_type_name(&recent, &needle) {
            1
        } else {
            2
        }
    };
    let mut records = Vec::new();

    for name in ontology.object_names() {
        let variants = ontology.object_variants(name);
        let ambiguous = variants.len() > 1;
        let mut text = String::new();
        for (index, selected) in variants.enumerate() {
            let qualifier = if !ambiguous {
                String::new()
            } else if index == 0 {
                format!(" (new/unbound or bound to {:?})", selected.schema.name)
            } else {
                format!(" (bound to {:?} only)", selected.schema.name)
            };
            append_object(&mut text, name, &qualifier, selected.definition);
        }
        if ambiguous {
            text.push_str("  For updates, check the search result's Schema binding (absent = unbound); never combine these rules.\n");
        }
        records.push(SchemaRecord {
            kind: SchemaRecordKind::Object,
            name: name.to_owned(),
            text,
            priority: priority(name),
        });
    }

    for name in ontology.edge_names() {
        let selected = ontology.edge(name).expect("indexed edge");
        let edge = selected.definition;
        let text = if let Some(rule) = &edge.rule {
            let pairs = rule.display_pairs();
            let mut text = format!("- edge `{name}`: exact pairs {pairs}");
            if !edge.properties.is_empty() {
                text.push_str("; metadata: ");
                text.push_str(&field_summary(&edge.properties));
            }
            if let Some(disclosure) = &rule.disclosure {
                text.push_str(&format!("; disclosure message={}", disclosure.message));
                if let Some(when) = &disclosure.when {
                    text.push_str(&format!(", when={when}"));
                }
            }
            text.push('\n');
            text
        } else if edge.anchor_only {
            format!("- edge `{name}`: embedded endpoints only; unavailable to upsert_edge\n")
        } else if !selected.pairs.is_empty() {
            let pairs = selected
                .pairs
                .iter()
                .map(|p| {
                    format!(
                        "{}.{} → {} ({}; inverse: {})",
                        p.source,
                        p.field,
                        p.target,
                        if p.single { "one" } else { "many" },
                        p.inverse
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            format!("- edge `{name}`: ID fields via upsert_edge only: {pairs}\n")
        } else {
            let mut sources = edge.allowed_source_types.clone();
            let mut targets = edge.allowed_target_types.clone();
            sources.sort();
            targets.sort();
            let sources = if sources.is_empty() {
                "any".to_string()
            } else {
                sources.join(", ")
            };
            let targets = if targets.is_empty() {
                "any".to_string()
            } else {
                targets.join(", ")
            };
            format!(
                "- edge `{name}`: {}; sources: [{sources}]; targets: [{targets}]; bidirectional: {}\n",
                edge.description, edge.bidirectional
            )
        };
        records.push(SchemaRecord {
            kind: SchemaRecordKind::Edge,
            name: name.to_owned(),
            text,
            priority: priority(name),
        });
    }

    records.sort_by(|left, right| {
        (left.priority, left.name.as_str(), left.kind as u8).cmp(&(
            right.priority,
            right.name.as_str(),
            right.kind as u8,
        ))
    });

    // Measure the complete text first: the common all-fit case takes one estimate,
    // including at the exact boundary where separate token counts can disagree.
    let full = render_schema_summary(records.iter(), total_objects, total_edges);
    if full.estimated_tokens <= token_budget {
        return full;
    }

    // Under pressure, use standalone record costs to propose a priority-ordered
    // selection, skipping records too large to fit. Only a verified joined
    // candidate (including its omission notice) may be returned.
    let mut remaining = token_budget.saturating_sub(count_tokens(SCHEMA_HEADER));
    let selected: Vec<_> = records
        .iter()
        .filter(|record| {
            let cost = count_tokens(&record.text);
            if cost > remaining {
                return false;
            }
            remaining -= cost;
            true
        })
        .collect();
    if selected.len() != records.len() {
        let candidate = render_schema_summary(selected.iter().copied(), total_objects, total_edges);
        if candidate.estimated_tokens <= token_budget {
            return candidate;
        }
    }

    // Reclaim space from the lowest-priority selected records. Use logarithmically
    // many probes rather than estimating every shorter prefix. Token counts need
    // not be monotonic across joins, so keep only a candidate we actually checked.
    let mut best = None;
    let (mut lo, mut hi) = (0, selected.len());
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let candidate =
            render_schema_summary(selected[..mid].iter().copied(), total_objects, total_edges);
        if candidate.estimated_tokens <= token_budget {
            best = Some(candidate);
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    best.unwrap_or_else(|| {
        let text = omission_notice(total_objects, total_edges);
        let estimate = estimate_tokens(&text);
        let mut summary = empty_schema_summary(total_objects, total_edges);
        summary.estimation_fallback = estimate.used_fallback;
        if estimate.tokens <= token_budget {
            summary.text = text;
            summary.estimated_tokens = estimate.tokens;
        }
        summary
    })
}

fn field_summary(fields: &std::collections::HashMap<String, PropertySchema>) -> String {
    let mut fields = fields
        .iter()
        .map(|(key, field)| {
            let required = if field.validation.as_ref().is_some_and(|v| v.required) {
                " (required)"
            } else {
                ""
            };
            format!("{key}: {}{required}", field.property_type.name())
        })
        .collect::<Vec<_>>();
    fields.sort();
    fields.join(", ")
}

fn append_object(text: &mut String, name: &str, qualifier: &str, object: &ObjectTypeSchema) {
    text.push_str(&format!(
        "- object `{name}`{qualifier}: {}\n",
        object.description
    ));
    let mut properties = object.properties.iter().collect::<Vec<_>>();
    properties.sort_by_key(|(name, _)| name.as_str());
    for (index, (key, property)) in properties.into_iter().enumerate() {
        text.push_str(if index == 0 { "  properties: " } else { "; " });
        if let Some(rel) = property
            .relationship
            .as_ref()
            .filter(|r| r.inverse_label.is_some())
        {
            text.push_str(&format!(
                "`{key}` (unresolved text, read only; use edge `{}` for facts)",
                rel.edge_type
            ));
            continue;
        }
        let required = if object.required_properties.contains(key) {
            ", required"
        } else {
            ""
        };
        text.push_str(&format!(
            "`{key}` ({}{required})",
            property.property_type.name()
        ));
        if let PropertyType::Array(item) = &property.property_type
            && let PropertyType::Object(fields) = item.as_ref()
        {
            text.push_str(" — items");
            if let Some(anchor) = object.anchors.get(key) {
                text.push_str(&format!(" keyed by {}", anchor.key));
            }
            text.push_str(&format!(": {{{}}}", field_summary(fields)));
        }
    }
    if !object.properties.is_empty() {
        text.push('\n');
    }
}

fn empty_schema_summary(objects: usize, edges: usize) -> BoundedSchemaSummary {
    BoundedSchemaSummary {
        text: String::new(),
        included_object_types: 0,
        included_edge_types: 0,
        omitted_object_types: objects,
        omitted_edge_types: edges,
        estimated_tokens: 0,
        estimation_fallback: false,
    }
}

fn render_schema_summary<'a>(
    records: impl Iterator<Item = &'a SchemaRecord>,
    total_objects: usize,
    total_edges: usize,
) -> BoundedSchemaSummary {
    let mut summary = empty_schema_summary(total_objects, total_edges);
    summary.text.push_str(SCHEMA_HEADER);
    for record in records {
        summary.text.push_str(&record.text);
        match record.kind {
            SchemaRecordKind::Object => summary.included_object_types += 1,
            SchemaRecordKind::Edge => summary.included_edge_types += 1,
        }
    }
    summary.omitted_object_types -= summary.included_object_types;
    summary.omitted_edge_types -= summary.included_edge_types;
    if summary.omitted_object_types + summary.omitted_edge_types > 0 {
        summary.text.push_str(&omission_notice(
            summary.omitted_object_types,
            summary.omitted_edge_types,
        ));
    }
    let estimate = estimate_tokens(&summary.text);
    summary.estimated_tokens = estimate.tokens;
    summary.estimation_fallback = estimate.used_fallback;
    summary
}

pub(crate) fn compose_preamble(base: &str, guidance: &str, schema: &str) -> String {
    match (base.is_empty(), schema.is_empty()) {
        (true, true) => guidance.to_string(),
        (true, false) => format!("{guidance}\n\n{schema}"),
        (false, true) => format!("{base}\n\n{guidance}"),
        (false, false) => format!("{base}\n\n{guidance}\n\n{schema}"),
    }
}

pub(crate) fn select_history_window(
    history: &[HistoryMessage],
    preamble: &str,
    current_message: &str,
    tool_definition_tokens: usize,
    context_tokens: usize,
) -> Vec<HistoryMessage> {
    let current_message = serialize_message(&Message::user(current_message));
    let fixed = count_tokens(preamble)
        .saturating_add(count_tokens(&current_message))
        .saturating_add(tool_definition_tokens)
        .saturating_add(TOKENS_PER_MESSAGE * 2)
        .saturating_add(REPLY_PRIMING_TOKENS)
        .saturating_add(REQUEST_ENVELOPE_TOKENS);
    let available = context_tokens.saturating_sub(fixed);
    let select = |budget: usize| {
        let mut selected = Vec::new();
        let mut used = 0usize;
        for message in history.iter().rev() {
            let rig_message = match message.role.as_str() {
                "assistant" => Message::assistant(&message.content),
                "system" => Message::system(&message.content),
                _ => Message::user(&message.content),
            };
            let cost =
                count_tokens(&serialize_message(&rig_message)).saturating_add(TOKENS_PER_MESSAGE);
            if used.saturating_add(cost) > budget {
                break;
            }
            used += cost;
            selected.push(message.clone());
        }
        selected.reverse();
        while selected
            .first()
            .is_some_and(|message| message.role == "assistant")
        {
            selected.remove(0);
        }
        selected
    };

    let selected = select(available);
    if selected.len() == history.len() {
        return selected;
    }

    let notice_cost = count_tokens(&serialize_message(&Message::system(
        HISTORY_OMISSION_NOTICE,
    )))
    .saturating_add(TOKENS_PER_MESSAGE);
    if notice_cost > available {
        return Vec::new();
    }
    let mut selected = select(available - notice_cost);
    selected.insert(
        0,
        HistoryMessage {
            role: "system".into(),
            content: HISTORY_OMISSION_NOTICE.into(),
        },
    );
    selected
}

pub(crate) fn estimate_tool_definitions(definitions: &[String]) -> TokenEstimate {
    let mut tokens = 0usize;
    let mut fallback = false;
    for definition in definitions {
        add_estimate(&mut tokens, &mut fallback, definition);
    }
    TokenEstimate {
        tokens,
        used_fallback: fallback,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BudgetTermination {
    Budget(String),
    Repeat(String),
}

#[derive(Clone)]
pub(crate) struct ContextHook {
    inner: Arc<Mutex<BudgetState>>,
    pub(crate) ontology: Arc<EffectiveOntology>,
    preamble: String,
    script_guidance: String,
    current_request: String,
    definitions: TokenEstimate,
    pub(crate) force_code_mode: bool,
    generation_ceiling: usize,
}

#[derive(Debug, Clone)]
struct TrackedCall {
    fingerprint: String,
    result_hash: Option<u64>,
    unchanged_repeats: usize,
}

struct BudgetState {
    limits: EffectiveAgentBudget,
    diagnostics: AgentBudgetDiagnostics,
    termination: Option<BudgetTermination>,
    tracked_call: Option<TrackedCall>,
    results: working_set::NativeResults,
    script_sources: String,
    citing_before_batch: bool,
}

fn fits_context(input: usize, reserve: usize, context: usize) -> bool {
    input <= context.saturating_sub(reserve)
}

fn admit_completion(
    state: &mut BudgetState,
    request_tokens: usize,
    turn: usize,
    reserve: usize,
) -> Result<(), String> {
    if !fits_context(request_tokens, reserve, state.limits.context_tokens) {
        let unit = if reserve == 1 { "token" } else { "tokens" };
        return Err(format!(
            "Agent stopped before model call {turn}: the estimated {request_tokens}-token input plus {reserve} response {unit} exceeds the active model's {}-token context window.",
            state.limits.context_tokens
        ));
    }
    // The next batch can replace or clear sources before the continuation is fitted.
    state.citing_before_batch = !state.script_sources.is_empty();
    state.diagnostics.model_calls += 1;
    state.diagnostics.request_tokens = state
        .diagnostics
        .request_tokens
        .saturating_add(request_tokens);
    Ok(())
}

impl ContextHook {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    pub(crate) fn include_macros(&mut self, macros: &[crate::ScriptMacro]) {
        if macros.is_empty() {
            return;
        }
        // Only advertise metadata in the budgeted preamble. Full bodies and
        // default values are available on demand through help.
        self.script_guidance
            .push_str("\nWorld macros (name, task, input keys):");
        for m in macros {
            let entry =
                serde_json::json!([m.name, m.description, m.params.keys().collect::<Vec<_>>()]);
            self.script_guidance.push_str(&format!("\n{entry}"));
        }
        self.script_guidance.push_str("\nReuse matching macros: return await macro('NAME', {key:value}); return help('macro.NAME') for defaults and source.");
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    pub(crate) fn include_code_mode(&mut self) {
        if self.force_code_mode {
            self.definitions = TokenEstimate {
                tokens: 0,
                used_fallback: false,
            };
            self.script_guidance.push_str(
                "\nCode Mode is required. Call codemode with action execute and a JavaScript body in code, even for a simple question. \
                 All graph operations above are async tools inside the script, not separate calls. \
                 Answer from the returned result.",
            );
        } else {
            self.script_guidance.push_str(
                "\nPrefer codemode with action execute and a JavaScript body in code for named records, precise edits and questions needing multiple lookups.",
            );
        }
        self.script_guidance.push_str("\n\n");
        self.script_guidance.push_str(include_str!("code_mode.md"));
        // Pi supplies the actual definitions (including the extension) at fit.
        #[cfg(test)]
        {
            let definition = validation::CODE_MODE.definition();
            let serialized =
                serde_json::json!({"type":"function","function":definition}).to_string();
            add_estimate(
                &mut self.definitions.tokens,
                &mut self.definitions.used_fallback,
                &serialized,
            );
        }
    }

    pub(crate) fn new(
        params: &crate::AgentParams,
        ontology: Arc<EffectiveOntology>,
        preamble: String,
        current_request: &str,
        definitions: TokenEstimate,
    ) -> Self {
        Self {
            inner: Arc::new(Mutex::new(BudgetState {
                limits: params.budget.clone(),
                diagnostics: AgentBudgetDiagnostics::default(),
                termination: None,
                tracked_call: None,
                results: Default::default(),
                script_sources: String::new(),
                citing_before_batch: false,
            })),
            ontology,
            preamble,
            script_guidance: String::new(),
            current_request: current_request.into(),
            definitions,
            force_code_mode: params.assistant_mode == u_forge_core::AssistantMode::Code,
            generation_ceiling: usize::try_from(params.max_tokens.unwrap_or_default())
                .unwrap_or(usize::MAX),
        }
    }

    /// The catalog limit is provisional. The admitted session reports the
    /// window that Lemonade actually allocated for this run.
    pub(crate) fn set_loaded_context(&self, tokens: usize) {
        // Preserve any narrower application budget (including fixed-window
        // recipes such as Loom that don't accept ctx_size on /load).
        let mut state = self.lock();
        state.limits.context_tokens = tokens.min(state.limits.context_tokens);
    }

    /// Fit the accepted archive and the current Pi transcript together. Only
    /// older complete turns are disposable. Keep the newest result batch intact.
    pub(crate) fn fit_wire(
        &self,
        messages: &mut Vec<serde_json::Value>,
        definitions: TokenEstimate,
        citing: bool,
    ) -> anyhow::Result<(String, usize, usize)> {
        let context = self.lock().limits.context_tokens;
        let mut budget = self.clone();
        budget.definitions = definitions;
        let split = messages
            .iter()
            .rposition(|m| m["role"] != "tool")
            .map(|i| (i + 1).min(messages.len().saturating_sub(1)))
            .unwrap_or(0);
        budget.definitions.tokens += messages.len().saturating_sub(split + 1) * TOKENS_PER_MESSAGE;
        let (archive, active) = messages.split_at(split);
        let fit = budget.fit_serialized::<serde_json::Value>(
            serde_json::to_string(active)?,
            archive,
            context,
            citing,
        );
        let input = fit.estimate.tokens;
        let reserve = self.generation_reserve(context, input);
        let mut state = self.lock();
        state.diagnostics.estimation_fallback |= fit.estimate.used_fallback;
        let turn = state.diagnostics.model_calls + 1;
        if let Err(mut reason) = admit_completion(&mut state, input, turn, reserve) {
            let prior = state.citing_before_batch;
            drop(state);
            let mut probe = active.to_vec();
            let mut changed = false;
            for message in &mut probe {
                if message["role"] == "tool"
                    && let Some(mut reply) = message["content"]
                        .as_str()
                        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
                    && reply.get("error").is_none()
                    && let Some(serde_json::Value::String(value)) = reply.get_mut("value")
                    && !value.is_empty()
                {
                    value.clear();
                    message["content"] = reply.to_string().into();
                    changed = true;
                }
            }
            if changed && {
                let estimate = budget
                    .fit_serialized::<serde_json::Value>(
                        serde_json::to_string(&probe)?,
                        archive,
                        context,
                        prior,
                    )
                    .estimate
                    .tokens;
                fits_context(
                    estimate,
                    self.generation_reserve(context, estimate),
                    context,
                )
            } {
                reason.push_str(" The script result does not fit. ");
                reason.push_str(SCRIPT_RESULT_GUIDANCE);
            } else {
                reason.push_str(" Select a larger context in Backend Settings → Expert, or use a model with a larger window.");
            }
            Self::set_termination(&mut self.lock(), BudgetTermination::Budget(reason.clone()));
            anyhow::bail!(reason)
        }
        if let Some(mut retained) = fit.history {
            retained.extend_from_slice(active);
            *messages = retained;
        }
        Ok((fit.preamble, input, reserve))
    }

    pub(crate) fn has_script_sources(&self) -> bool {
        !self.lock().script_sources.is_empty()
    }

    pub(crate) fn set_script_sources(&self, sources: String) {
        self.lock().script_sources = sources;
    }

    pub(crate) fn take_script_sources(&self) -> String {
        std::mem::take(&mut self.lock().script_sources)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BudgetState> {
        self.inner.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn bind_selection(&mut self, id: u_forge_core::ObjectId) {
        // Only the UUID is fixed overhead. Fetch evidence through the usual
        // bounded tools; never splice the selected record into the prompt.
        self.preamble.push_str(&format!("\nSelection at send: {id}. For this object use this UUID as node_id or endpoint. Preserve explicit targets."));
    }

    pub(crate) fn base_preamble(&self) -> &str {
        &self.preamble
    }

    pub(crate) fn diagnostics(&self) -> AgentBudgetDiagnostics {
        self.lock().diagnostics.clone()
    }

    pub(crate) fn termination(&self) -> Option<BudgetTermination> {
        self.lock().termination.clone()
    }

    fn set_termination(state: &mut BudgetState, termination: BudgetTermination) {
        if state.termination.is_none() {
            state.termination = Some(termination);
        }
    }
}

fn serialize_message(message: &(impl serde::Serialize + std::fmt::Debug)) -> String {
    #[cfg(test)]
    SERIALIZATIONS.set(SERIALIZATIONS.get() + 1);
    serde_json::to_string(message).unwrap_or_else(|_| format!("{message:?}"))
}

// Independent reference for verifying actual patched requests in tests.
#[cfg(test)]
fn request_tokens(
    preamble: &str,
    prompt: &Message,
    history: &[Message],
    tool_definition_tokens: usize,
) -> TokenEstimate {
    let mut tokens = tool_definition_tokens;
    let mut fallback = false;
    add_estimate(&mut tokens, &mut fallback, preamble);
    add_estimate(&mut tokens, &mut fallback, &serialize_message(prompt));
    for message in history {
        add_estimate(&mut tokens, &mut fallback, &serialize_message(message));
        tokens = tokens.saturating_add(TOKENS_PER_MESSAGE);
    }
    tokens = tokens
        .saturating_add(TOKENS_PER_MESSAGE)
        .saturating_add(REPLY_PRIMING_TOKENS)
        .saturating_add(REQUEST_ENVELOPE_TOKENS);
    TokenEstimate {
        tokens,
        used_fallback: fallback,
    }
}

fn canonical_json(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(values) => {
            let mut keys = values.keys().collect::<Vec<_>>();
            keys.sort();
            let mut canonical = serde_json::Map::new();
            for key in keys {
                canonical.insert(key.clone(), canonical_json(&values[key]));
            }
            serde_json::Value::Object(canonical)
        }
        serde_json::Value::Array(values) => {
            serde_json::Value::Array(values.iter().map(canonical_json).collect())
        }
        value => value.clone(),
    }
}

fn fingerprint(tool_name: &str, args: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(args).ok()?;
    if tool_name != "codemode" {
        let spec = validation::find(tool_name)?;
        validation::validate_tool_args(spec.name, &value).ok()?;
    }
    Some(format!("{tool_name}:{}", canonical_json(&value)))
}

// Only a successful return has a value we can replace. Measure the complete
// alternative, including the guidance itself, before letting Rig deliver it.
fn script_fallback(output: &ToolOutput) -> Option<(ToolOutput, String, TokenEstimate)> {
    let envelope = output.as_json()?.as_object()?;
    envelope.get("value")?;
    let mut reply = serde_json::Value::Object(
        envelope
            .iter()
            .filter(|(key, _)| key.as_str() != "value")
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    );
    reply["error"] = format!(
        "Script result exceeds 200,000 estimated tokens (model context unknown). {SCRIPT_RESULT_GUIDANCE}"
    )
    .into();
    reply["retry"] = false.into();
    let output = ToolOutput::json(reply);
    let text = output.render();
    let estimate = estimate_tokens(&text);
    (estimate.tokens <= UNKNOWN_WINDOW_SCRIPT_TOKENS).then_some((output, text, estimate))
}

fn stable_hash(value: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

fn admit_fingerprint(
    tracked_call: &mut Option<TrackedCall>,
    call_fingerprint: String,
    repeated_call_limit: usize,
) -> bool {
    if let Some(tracked) = tracked_call.as_ref()
        && tracked.fingerprint == call_fingerprint
        && tracked.result_hash.is_some()
        && tracked.unchanged_repeats >= repeated_call_limit
    {
        return false;
    }
    if tracked_call
        .as_ref()
        .is_none_or(|tracked| tracked.fingerprint != call_fingerprint)
    {
        *tracked_call = Some(TrackedCall {
            fingerprint: call_fingerprint,
            result_hash: None,
            unchanged_repeats: 0,
        });
    }
    true
}

fn record_fingerprint_result(
    tracked_call: &mut Option<TrackedCall>,
    call_fingerprint: &str,
    result_hash: u64,
    mutation_progress: bool,
    repeated_call_limit: usize,
) -> bool {
    let Some(tracked) = tracked_call
        .as_mut()
        .filter(|tracked| tracked.fingerprint == call_fingerprint)
    else {
        return false;
    };
    if mutation_progress || tracked.result_hash.is_some_and(|hash| hash != result_hash) {
        tracked.unchanged_repeats = 0;
    } else if tracked.result_hash == Some(result_hash) {
        tracked.unchanged_repeats = tracked.unchanged_repeats.saturating_add(1);
    }
    tracked.result_hash = Some(result_hash);
    !mutation_progress
        && tracked.unchanged_repeats > 0
        && tracked.unchanged_repeats >= repeated_call_limit
}

#[cfg(test)]
impl ContextHook {
    fn completion_call(
        &self,
        prompt: &Message,
        history: &[impl std::borrow::Borrow<Message>],
        turn: usize,
    ) -> CompletionCallAction {
        let context_tokens = {
            let state = self.lock();
            if let Some(termination) = &state.termination {
                return CompletionCallAction::stop(match termination {
                    BudgetTermination::Budget(reason) | BudgetTermination::Repeat(reason) => {
                        reason.clone()
                    }
                });
            }
            state.limits.context_tokens
        };
        let fitted = self.fit(prompt, history, context_tokens);
        let mut state = self.lock();
        state.diagnostics.estimation_fallback |= fitted.estimate.used_fallback;
        let reserve = self.generation_reserve(context_tokens, fitted.estimate.tokens);
        if let Err(mut reason) = admit_completion(&mut state, fitted.estimate.tokens, turn, reserve)
        {
            drop(state);
            if self.fits_without_script_values(prompt, history, context_tokens) {
                reason.push_str(" The script result does not fit. ");
                reason.push_str(SCRIPT_RESULT_GUIDANCE);
            } else {
                reason.push_str(" Select a larger context in Backend Settings → Expert, or use a model with a larger window.");
            }
            Self::set_termination(&mut self.lock(), BudgetTermination::Budget(reason.clone()));
            return CompletionCallAction::stop(reason);
        }
        let mut patch = RequestPatch::new().preamble(fitted.preamble);
        // Require a script for the new user message, not an endless chain of
        // tool calls: continuations may answer or request another script.
        if self.force_code_mode && state.diagnostics.model_calls == 1 {
            patch = patch.tool_choice(rig::completion::message::ToolChoice::Required);
        }
        if reserve > 0 {
            patch = patch.max_tokens(reserve as u64);
        }
        if let Some(history) = fitted.history {
            patch = patch.history(history);
        }
        CompletionCallAction::patch(patch)
    }
}

impl ContextHook {
    pub(crate) fn admit_tool(&self, name: &str, args: &str) -> bool {
        if self.termination().is_some() {
            return false;
        }
        let estimate = estimate_tokens(args);
        let mut state = self.lock();
        state.diagnostics.tool_argument_tokens = state
            .diagnostics
            .tool_argument_tokens
            .saturating_add(estimate.tokens);
        state.diagnostics.estimation_fallback |= estimate.used_fallback;

        let Some(call_fingerprint) = fingerprint(name, args) else {
            return true;
        };
        let repeated_call_limit = state.limits.repeated_call_limit;
        if !admit_fingerprint(
            &mut state.tracked_call,
            call_fingerprint,
            repeated_call_limit,
        ) {
            let reason = format!(
                "Agent stopped unchanged `{}` calls after {} allowed repeat(s). \
                 Change the arguments or continue with a different approach.",
                name, state.limits.repeated_call_limit
            );
            Self::set_termination(&mut state, BudgetTermination::Repeat(reason.clone()));
            return false;
        }
        true
    }

    pub(crate) fn observe_assistant(&self, text: &str) {
        let estimate = estimate_tokens(text);
        let mut state = self.lock();
        state.diagnostics.assistant_output_tokens = state
            .diagnostics
            .assistant_output_tokens
            .saturating_add(estimate.tokens);
        state.diagnostics.estimation_fallback |= estimate.used_fallback;
    }

    pub(crate) fn observe_tool(
        &self,
        name: &str,
        args: &str,
        mut raw_text: String,
        success: bool,
    ) -> Option<String> {
        let mut estimate = estimate_tokens(&raw_text);
        let call_fingerprint = fingerprint(name, args);
        let mutation_progress = validation::is_mutation(name) && success;
        let mut state = self.lock();
        let mut rewrite = None;
        if name == "codemode"
            && state.limits.context_tokens == usize::MAX
            && estimate.tokens > UNKNOWN_WINDOW_SCRIPT_TOKENS
        {
            if let Some((_, text, cost)) = serde_json::from_str(&raw_text)
                .ok()
                .and_then(|value| script_fallback(&ToolOutput::json(value)))
            {
                raw_text = text;
                estimate = cost;
                rewrite = Some(raw_text.clone());
            } else {
                let reason = "The script reply with receipts and refusals exceeds 200,000 estimated tokens (model context unknown). Check saved edits in the tool result. Do not repeat committed writes.";
                Self::set_termination(&mut state, BudgetTermination::Budget(reason.into()));
            }
        }
        // As before, fingerprint the complete delivered reply (including a
        // fallback error), not a request-local projection.
        let raw_hash = stable_hash(&raw_text);
        let repeated_call_limit = state.limits.repeated_call_limit;
        let repeated_without_progress = call_fingerprint.as_deref().is_some_and(|fingerprint| {
            record_fingerprint_result(
                &mut state.tracked_call,
                fingerprint,
                raw_hash,
                mutation_progress,
                repeated_call_limit,
            )
        });

        if repeated_without_progress {
            let reason = format!(
                "Agent stopped after `{}` returned the same result for {} allowed repeat(s). \
                 Change the arguments or continue with a different approach.",
                name, state.limits.repeated_call_limit
            );
            Self::set_termination(&mut state, BudgetTermination::Repeat(reason));
        }

        state.diagnostics.tool_output_tokens = state
            .diagnostics
            .tool_output_tokens
            .saturating_add(estimate.tokens);
        state.diagnostics.estimation_fallback |= estimate.used_fallback;
        state.results.observe(name, success, raw_text);
        rewrite
    }
}

#[cfg(test)]
impl AgentHook for ContextHook {
    async fn on_completion_call(
        &self,
        _context: &HookContext,
        event: CompletionCallEvent<'_>,
    ) -> CompletionCallAction {
        self.completion_call(event.prompt, event.history, event.turn)
    }

    async fn on_dispatch(&self, _: &HookContext, event: DispatchEvent<'_>) -> DispatchAction {
        let (Some(name), Some(args)) = (event.tool_name(), event.tool_args()) else {
            return DispatchAction::proceed();
        };
        let estimate = estimate_tokens(args);
        let mut state = self.lock();
        state.diagnostics.tool_argument_tokens = state
            .diagnostics
            .tool_argument_tokens
            .saturating_add(estimate.tokens);
        state.diagnostics.estimation_fallback |= estimate.used_fallback;

        let Some(call_fingerprint) = fingerprint(name, args) else {
            return DispatchAction::proceed();
        };
        let repeated_call_limit = state.limits.repeated_call_limit;
        if !admit_fingerprint(
            &mut state.tracked_call,
            call_fingerprint,
            repeated_call_limit,
        ) {
            let reason = format!(
                "Agent stopped unchanged `{}` calls after {} allowed repeat(s). \
                 Change the arguments or continue with a different approach.",
                name, state.limits.repeated_call_limit
            );
            Self::set_termination(&mut state, BudgetTermination::Repeat(reason.clone()));
            return DispatchAction::stop(reason);
        }
        DispatchAction::proceed()
    }

    async fn on_outcome(&self, _: &HookContext, event: OutcomeEvent<'_>) -> OutcomeAction {
        if let Some(response) = event.completion() {
            let estimate =
                estimate_tokens(&serde_json::to_string(&response.choice).unwrap_or_default());
            let mut state = self.lock();
            state.diagnostics.assistant_output_tokens = state
                .diagnostics
                .assistant_output_tokens
                .saturating_add(estimate.tokens);
            state.diagnostics.estimation_fallback |= estimate.used_fallback;
        }
        let (Some(name), Some(args), Some(result)) =
            (event.tool_name(), event.tool_args(), event.tool_result())
        else {
            return OutcomeAction::proceed();
        };
        let mut raw_text = result.output().render();
        let mut estimate = estimate_tokens(&raw_text);
        let call_fingerprint = fingerprint(name, args);
        let mutation_progress = validation::is_mutation(name) && result.is_success();
        let mut action = OutcomeAction::proceed();
        let mut state = self.lock();
        if name == "run_js"
            && state.limits.context_tokens == usize::MAX
            && estimate.tokens > UNKNOWN_WINDOW_SCRIPT_TOKENS
        {
            if let Some((output, text, cost)) = script_fallback(result.output()) {
                raw_text = text;
                estimate = cost;
                action = OutcomeAction::rewrite_tool_output(&event, output);
            } else {
                // Stopping here would suppress the tool row. Keep the original
                // outcome in chat and stop at the next completion boundary.
                let reason = "The script reply with receipts and refusals exceeds 200,000 estimated tokens \
                    (model context unknown). Check saved edits in the tool result. Do not repeat committed writes.";
                Self::set_termination(&mut state, BudgetTermination::Budget(reason.into()));
            }
        }

        // As before, fingerprint the complete delivered reply (including a
        // fallback error), not a request-local projection.
        let raw_hash = stable_hash(&raw_text);
        let repeated_call_limit = state.limits.repeated_call_limit;
        let repeated_without_progress = call_fingerprint.as_deref().is_some_and(|fingerprint| {
            record_fingerprint_result(
                &mut state.tracked_call,
                fingerprint,
                raw_hash,
                mutation_progress,
                repeated_call_limit,
            )
        });

        if repeated_without_progress {
            let reason = format!(
                "Agent stopped after `{}` returned the same result for {} allowed repeat(s). \
                 Change the arguments or continue with a different approach.",
                name, state.limits.repeated_call_limit
            );
            Self::set_termination(&mut state, BudgetTermination::Repeat(reason));
        }

        state.diagnostics.tool_output_tokens = state
            .diagnostics
            .tool_output_tokens
            .saturating_add(estimate.tokens);
        state.diagnostics.estimation_fallback |= estimate.used_fallback;
        state.results.observe(name, result.is_success(), raw_text);
        action
    }
    fn observes(&self, kind: StepEventKind) -> bool {
        matches!(
            kind,
            StepEventKind::CompletionDispatch | StepEventKind::ToolDispatch
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rig::completion::message::{AssistantMessage, CallId, ToolName};
    use rig::completion::message::{ToolCall as MessageToolCall, ToolFunction};
    use serde_json::{Value, json};
    use u_forge_core::{EdgeTypeSchema, PropertySchema, SchemaDefinition};

    fn schema() -> EffectiveOntology {
        let mut schema = SchemaDefinition::new("test".into(), "1".into(), String::new());
        schema.add_object_type(
            "character".into(),
            ObjectTypeSchema::new("character".into(), "A named person".into())
                .with_property("description".into(), PropertySchema::text("Biography")),
        );
        schema.add_object_type(
            "location".into(),
            ObjectTypeSchema::new("location".into(), "A place".into()),
        );
        schema.add_object_type(
            "魔法".into(),
            ObjectTypeSchema::new("魔法".into(), "多字节描述".into()),
        );
        schema.add_edge_type(
            "located_in".into(),
            EdgeTypeSchema::new("located_in".into(), "Placement".into())
                .with_source_types(vec!["character".into()])
                .with_target_types(vec!["location".into()]),
        );
        schema.try_into().unwrap()
    }

    fn patched_history(patch: &RequestPatch) -> Option<Vec<Message>> {
        patch
            .history
            .as_ref()
            .map(|h| h.iter().map(|m| (**m).clone()).collect())
    }

    fn user(text: impl AsRef<str>) -> Value {
        json!({"role":"user", "content":text.as_ref()})
    }

    fn assistant(text: impl AsRef<str>) -> Value {
        json!({"role":"assistant", "content":text.as_ref()})
    }

    fn fit(
        budget: &ContextHook,
        messages: &mut Vec<Value>,
    ) -> anyhow::Result<(String, usize, usize)> {
        budget.fit_wire(messages, budget.definitions, budget.has_script_sources())
    }

    const FIXTURE_DEFINITIONS: TokenEstimate = TokenEstimate {
        tokens: 10,
        used_fallback: false,
    };

    // Measure the expected transcript without selecting or fitting history.
    // The active prompt or trailing tool batch is tokenized as one JSON slice.
    fn wire_tokens(preamble: &str, history: &[Value], active: &[Value]) -> usize {
        count_tokens(preamble)
            + history
                .iter()
                .map(|m| count_tokens(&m.to_string()))
                .sum::<usize>()
            + count_tokens(&serde_json::to_string(active).unwrap())
            + (history.len() + active.len()) * TOKENS_PER_MESSAGE
            + REPLY_PRIMING_TOKENS
            + REQUEST_ENVELOPE_TOKENS
            + FIXTURE_DEFINITIONS.tokens
    }

    fn controller(schema: Option<EffectiveOntology>, context_tokens: usize) -> ContextHook {
        ContextHook::new(
            &crate::AgentParams {
                budget: EffectiveAgentBudget {
                    context_tokens,
                    ..Default::default()
                },
                ..Default::default()
            },
            Arc::new(schema.unwrap_or_default()),
            compose_preamble("system", "guidance", ""),
            "now",
            FIXTURE_DEFINITIONS,
        )
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[tokio::test]
    async fn stock_first_turn_leaves_room_for_work() -> anyhow::Result<()> {
        use u_forge_core::{
            KnowledgeGraph, SchemaIngestion,
            queue::{CancellationToken, InferenceQueueBuilder},
        };
        let dir = tempfile::TempDir::new()?;
        let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
        let schema = SchemaIngestion::load_import_directory(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../defaults/example_data/asterion/ontology"),
        )?;
        let preview = graph.preview_imported_schemas(schema)?;
        graph.activate_schemas(&preview, &CancellationToken::new())?;
        let agent = crate::GraphAgent::new(
            "http://127.0.0.1:13305/api/v1",
            graph,
            Arc::new(InferenceQueueBuilder::new().build()),
            None,
            u_forge_core::ChatConfig::default().system_prompt,
        )?;
        use u_forge_core::AssistantMode::{Code, Hybrid, Tool};
        let costs = [Tool, Hybrid, Code].map(|assistant_mode| {
            let params = crate::AgentParams {
                assistant_mode,
                max_tokens: Some(65_536),
                ..Default::default()
            };
            let mut hook = agent.prepare_budget("Hello", &params);
            if assistant_mode != Tool {
                hook.include_macros(&crate::ScriptMacro::examples());
                hook.include_code_mode();
            }
            let fit = hook.fit(&Message::user("Hello"), &[] as &[Message], 65_536);
            assert!(!fit.estimate.used_fallback);
            count_tokens(&fit.preamble) + hook.definitions.tokens
        });
        let [tools, hybrid, code] = costs;
        println!("Stock system + definitions: tool={tools}, hybrid={hybrid}, code={code}");
        assert!(costs.iter().all(|&cost| cost <= 4096));
        assert!(tools < hybrid && tools < code);
        Ok(())
    }

    #[tokio::test]
    async fn each_run_keeps_its_own_complete_binding_rules() {
        use crate::{AgentParams, GraphAgent, tools::FtsSearchTool};
        use rig::tool::{Tool, ToolContext};
        use u_forge_core::{
            ChunkType, KnowledgeGraph, ObjectMetadata, queue::InferenceQueueBuilder,
        };

        let temp = tempfile::TempDir::new().unwrap();
        let graph = Arc::new(KnowledgeGraph::new(temp.path()).unwrap());
        // No definitions at agent construction; no model calls in this test.
        let agent = GraphAgent::new(
            "http://127.0.0.1:13305/api/v1",
            graph.clone(),
            Arc::new(InferenceQueueBuilder::new().build()),
            None,
            "test",
        )
        .unwrap();
        let save = |namespace: &str, field: &str| {
            let mut schema = SchemaDefinition::new(namespace.into(), "1".into(), String::new());
            schema.add_object_type(
                "Service".into(),
                ObjectTypeSchema::new("Service".into(), namespace.into())
                    .with_property(field.into(), PropertySchema::number(field))
                    .with_required_property(field.into()),
            );
            schema.add_edge_type(
                "depends_on".into(),
                EdgeTypeSchema::new("depends_on".into(), format!("edge from {namespace}"))
                    .with_source_types(vec!["Service".into()])
                    .with_target_types(vec!["Service".into()]),
            );
            graph.get_schema_manager().save_schema(&schema).unwrap();
        };
        save("imported_schemas", "replicas");
        save("zeta", "timeout");
        let bound = ObjectMetadata::new("Service".into(), "Worker".into())
            .with_schema("zeta".into())
            .with_json_property("timeout".into(), json!(2));
        let id = graph.add_object(bound).unwrap();
        graph
            .add_text_chunk(id, "Worker".into(), ChunkType::Description)
            .unwrap();
        let output = FtsSearchTool::new(graph.clone())
            .call(&mut ToolContext::new(), json!({"query":"Worker"}))
            .await
            .unwrap();
        assert!(output.contains("Schema binding: \"zeta\""), "{output}");

        let run = || agent.prepare_budget("Service", &AgentParams::default());
        let render = |budget: &ContextHook| {
            let prompt = Message::user("Service");
            let CompletionCallAction::Patch(patch) =
                budget.completion_call(&prompt, &[] as &[Message], 1)
            else {
                panic!("expected a fitted request");
            };
            patch.preamble.unwrap()
        };
        let first = run();
        save("imported_schemas", "capacity");
        let before = render(&first);
        assert!(before.contains("new/unbound or bound to \"imported_schemas\""));
        assert!(before.contains("`replicas` (number, required)"));
        assert!(before.contains("bound to \"zeta\" only"));
        assert!(before.contains("`timeout` (number, required)"));
        assert!(before.contains("Schema binding (absent = unbound)"));
        assert!(before.contains("edge from imported_schemas"));
        assert!(!before.contains("edge from zeta"));
        let after = render(&run());
        assert!(after.contains("`capacity` (number, required)"));
        assert!(!after.contains("`replicas`"));
        assert_eq!(before, render(&first));

        let summary = |limit| {
            bounded_schema_summary(&first.ontology, SchemaPriorityContext::default(), limit)
        };
        let full = summary(usize::MAX);
        assert_eq!(summary(full.estimated_tokens), full);
        // Even when one variant alone would fit, show both or neither.
        let tight = summary(full.estimated_tokens / 2);
        assert!(tight.estimated_tokens <= full.estimated_tokens / 2);
        assert_eq!(tight.omitted_object_types, 1);
        assert!(!tight.text.contains("`replicas`") && !tight.text.contains("`timeout`"));
        assert!(tight.text.contains("omitted 1 object type"));
    }

    #[test]
    fn fitting_large_schemas_bounds_repeated_tokenization() {
        let mut schema = SchemaDefinition::new("test".into(), "1".into(), String::new());
        for index in 0..256 {
            let name = format!("record_{index:03}");
            schema.add_object_type(
                name.clone(),
                ObjectTypeSchema::new(name, "Description".into()),
            );
        }
        let schema = EffectiveOntology::try_from(schema).unwrap();
        let full = bounded_schema_summary(&schema, SchemaPriorityContext::default(), usize::MAX);
        ESTIMATED_BYTES.set(0);
        let partial = bounded_schema_summary(
            &schema,
            SchemaPriorityContext::default(),
            full.estimated_tokens - 1,
        );
        // Retokenizing every shrinking prefix would cost about 128 full passes.
        assert!(ESTIMATED_BYTES.take() <= full.text.len() * 12);
        assert!(partial.included_object_types > 0 && partial.omitted_object_types > 0);
        assert_eq!(partial.estimated_tokens, count_tokens(&partial.text));
        assert!(partial.estimated_tokens < full.estimated_tokens);
    }

    #[test]
    fn a_tight_context_can_omit_all_history_but_keeps_the_notice() {
        let mut messages = vec![
            user("old request ".repeat(100)),
            assistant("old answer"),
            user("now"),
        ];
        let preamble = compose_preamble("system", "guidance", "");
        let preamble_with_notice = format!("{preamble}\n\n{HISTORY_OMISSION_NOTICE}");
        let context = wire_tokens(&preamble_with_notice, &[], &messages[2..]);
        let budget = controller(None, context);
        let (system, input, _) = fit(&budget, &mut messages).unwrap();
        assert_eq!(system, preamble_with_notice);
        assert_eq!(messages, [user("now")]);
        assert_eq!(input, context);
        assert_eq!(budget.diagnostics().request_tokens, context);
    }

    #[test]
    fn schema_and_retained_history_fit_the_reported_context() {
        let original = [
            user("older history ".repeat(300)),
            user("previous request"),
            assistant("previous reply"),
            user("now"),
        ];
        for (context, expected_start) in [(4096, 0), (300, 1)] {
            let budget = controller(Some(schema()), context);
            let mut messages = original.to_vec();
            let (preamble, input, _) = fit(&budget, &mut messages).unwrap();
            assert_eq!(messages, original[expected_start..]);
            assert!(preamble.contains(SCHEMA_HEADER));
            assert_eq!(
                preamble.matches(HISTORY_OMISSION_NOTICE).count(),
                expected_start
            );
            assert_eq!(
                input,
                wire_tokens(&preamble, &original[expected_start..3], &original[3..])
            );
            assert!(input <= context);
            assert_eq!(budget.diagnostics().request_tokens, input);
        }
    }

    #[test]
    fn bounded_schema_is_deterministic_prioritized_and_honest() {
        let schema = schema();
        let full = bounded_schema_summary(&schema, SchemaPriorityContext::default(), usize::MAX);
        assert_eq!(full.omitted_object_types, 0);
        assert_eq!(full.omitted_edge_types, 0);

        let budget = count_tokens(SCHEMA_HEADER) + 45;
        let first = bounded_schema_summary(
            &schema,
            SchemaPriorityContext {
                current_request: "Tell me about location",
                retained_history: "",
                recent_tool_results: "character",
            },
            budget,
        );
        let second = bounded_schema_summary(
            &schema,
            SchemaPriorityContext {
                current_request: "Tell me about location",
                retained_history: "",
                recent_tool_results: "character",
            },
            budget,
        );
        assert_eq!(first, second);
        assert_eq!(first.estimated_tokens, count_tokens(&first.text));
        assert!(first.estimated_tokens <= budget);
        assert!(first.text.contains("- object `location`: A place\n"));
        assert!(first.text.ends_with(&omission_notice(
            first.omitted_object_types,
            first.omitted_edge_types
        )));
        assert_eq!(
            first.included_object_types + first.omitted_object_types,
            schema.object_names().len()
        );
        assert_eq!(
            first.included_edge_types + first.omitted_edge_types,
            schema.edge_names().len()
        );
        assert!(
            !first.text.contains("`魔法`") || first.text.contains("- object `魔法`: 多字节描述\n")
        );
    }

    #[test]
    fn schema_priority_orders_request_history_then_tool_results() {
        let summary = bounded_schema_summary(
            &schema(),
            SchemaPriorityContext {
                current_request: "location",
                retained_history: "",
                recent_tool_results: "character",
            },
            usize::MAX,
        );
        let location = summary.text.find("`location`").unwrap();
        let character = summary.text.find("`character`").unwrap();
        let remaining = summary.text.find("`located_in`").unwrap();
        assert!(location < character);
        assert!(character < remaining);
    }

    #[test]
    fn schema_at_exact_budget_keeps_complete_records() {
        let schema = schema();
        let full = bounded_schema_summary(&schema, SchemaPriorityContext::default(), usize::MAX);
        let exact = bounded_schema_summary(
            &schema,
            SchemaPriorityContext::default(),
            full.estimated_tokens,
        );
        assert_eq!(exact.text, full.text);
        let below = bounded_schema_summary(
            &schema,
            SchemaPriorityContext::default(),
            full.estimated_tokens - 1,
        );
        assert!(below.estimated_tokens < full.estimated_tokens);
        assert!(below.omitted_object_types + below.omitted_edge_types > 0);
    }

    #[test]
    fn canonical_fingerprint_ignores_object_key_order() {
        let left = fingerprint("search_fts", r#"{"query":"x","limit":2}"#).unwrap();
        let right = fingerprint("search_fts", r#"{"limit":2,"query":"x"}"#).unwrap();
        assert_eq!(left, right);
        let changed = fingerprint("search_fts", r#"{"query":"y","limit":2}"#).unwrap();
        assert_ne!(left, changed);
    }

    #[test]
    fn viewpoint_checks_ids_before_tracking_and_allows_next_page() {
        let name = validation::VIEWPOINT_NAME;
        assert!(!validation::is_mutation(name));
        assert!(fingerprint(name, r#"{"viewpoint_id":"Ivo"}"#).is_none());
        let id = u_forge_core::ObjectId::new_v4();
        let page = |offset| {
            let args = serde_json::json!({"viewpoint_id":id, "offset":offset});
            fingerprint(name, &args.to_string()).unwrap()
        };
        let mut tracked = None;
        let first = page(0);
        assert!(admit_fingerprint(&mut tracked, first.clone(), 0));
        record_fingerprint_result(&mut tracked, &first, stable_hash("page"), false, 0);
        assert!(!admit_fingerprint(&mut tracked, page(0), 0));
        assert!(admit_fingerprint(&mut tracked, page(16), 0));
    }

    #[test]
    fn repeat_state_allows_correction_and_detects_unchanged_reads() {
        let first = fingerprint("search_fts", r#"{"query":"x","limit":2}"#).unwrap();
        let corrected = fingerprint("search_fts", r#"{"query":"y","limit":2}"#).unwrap();
        let mut tracked = None;
        assert!(admit_fingerprint(&mut tracked, first.clone(), 1));
        assert!(!record_fingerprint_result(
            &mut tracked,
            &first,
            stable_hash("validation error"),
            false,
            1,
        ));

        // A changed argument fingerprint is progress and replaces the repeat chain.
        assert!(admit_fingerprint(&mut tracked, corrected.clone(), 1));
        assert!(!record_fingerprint_result(
            &mut tracked,
            &corrected,
            stable_hash("result A"),
            false,
            1,
        ));
        assert!(admit_fingerprint(&mut tracked, corrected.clone(), 1));
        assert!(record_fingerprint_result(
            &mut tracked,
            &corrected,
            stable_hash("result A"),
            false,
            1,
        ));
        assert!(!admit_fingerprint(&mut tracked, corrected, 1));
    }

    #[test]
    fn changing_results_and_mutations_are_progress() {
        let call = fingerprint("search_fts", r#"{"query":"x"}"#).unwrap();
        let mut tracked = None;
        assert!(admit_fingerprint(&mut tracked, call.clone(), 1));
        assert!(!record_fingerprint_result(
            &mut tracked,
            &call,
            stable_hash("first"),
            false,
            1,
        ));
        assert!(!record_fingerprint_result(
            &mut tracked,
            &call,
            stable_hash("changed"),
            false,
            1,
        ));
        assert!(!record_fingerprint_result(
            &mut tracked,
            &call,
            stable_hash("changed"),
            true,
            1,
        ));
    }

    #[test]
    fn zero_repeat_allowance_stops_before_second_execution() {
        let call = fingerprint("search_fts", r#"{"query":"x"}"#).unwrap();
        let mut tracked = None;
        assert!(admit_fingerprint(&mut tracked, call.clone(), 0));
        assert!(!record_fingerprint_result(
            &mut tracked,
            &call,
            stable_hash("same"),
            false,
            0,
        ));
        assert!(!admit_fingerprint(&mut tracked, call, 0));
    }

    #[test]
    fn valid_model_calls_are_not_stopped_by_a_cumulative_cap() {
        let mut state = BudgetState {
            limits: EffectiveAgentBudget {
                context_tokens: 200,
                repeated_call_limit: 1,
            },
            diagnostics: AgentBudgetDiagnostics::default(),
            termination: None,
            tracked_call: None,
            results: Default::default(),
            script_sources: String::new(),
            citing_before_batch: false,
        };
        assert!(admit_completion(&mut state, 80, 1, 100).is_ok());
        assert!(admit_completion(&mut state, 100, 2, 100).is_ok());
        assert_eq!(state.diagnostics.model_calls, 2);
        assert_eq!(state.diagnostics.request_tokens, 180);
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn seventh_tool_is_charged_before_dispatch() {
        let prompt = Message::user("now");
        let history: &[Message] = &[];
        let definitions = validation::serialized_tool_definitions().unwrap();
        let six = estimate_tool_definitions(&definitions);
        let context = request_tokens(
            controller(None, 4096).base_preamble(),
            &prompt,
            history,
            six.tokens,
        )
        .tokens;
        let mut ordinary = controller(None, context);
        ordinary.definitions = six;
        assert!(matches!(
            ordinary.completion_call(&prompt, history, 1),
            CompletionCallAction::Patch(_)
        ));

        let mut scripted = controller(None, context);
        scripted.definitions = six;
        scripted.include_code_mode();
        assert!(matches!(
            scripted.completion_call(&prompt, history, 1),
            CompletionCallAction::Stop(_)
        ));
        assert_eq!(scripted.diagnostics().model_calls, 0);
    }

    #[test]
    fn per_turn_history_fitting_keeps_a_valid_suffix() {
        let history = vec![
            Message::user("old user ".repeat(60)),
            Message::assistant("old assistant ".repeat(60)),
            Message::user("recent user"),
            Message::assistant("recent assistant"),
        ];
        let prompt = Message::user("now");
        let budget = controller(None, 4096);
        let full_cost = request_tokens(budget.base_preamble(), &prompt, &history, 10);
        let exact = budget.fit(&prompt, &history, 4096);
        assert!(exact.history.is_none());
        assert_eq!(exact.estimate, full_cost);
        let below = budget.fit(&prompt, &history, full_cost.tokens - 1);
        assert_eq!(below.history.as_deref(), Some(&history[2..]));
        assert_eq!(below.preamble.matches(HISTORY_OMISSION_NOTICE).count(), 1);
        assert_eq!(
            below.estimate,
            request_tokens(&below.preamble, &prompt, &history[2..], 10)
        );
        assert!(below.estimate.tokens < full_cost.tokens);
    }

    #[test]
    fn tool_result_prompt_keeps_its_matching_assistant_call() {
        let matching_call =
            Message::Assistant(AssistantMessage::new(vec![AssistantContent::ToolCall(
                MessageToolCall::new(
                    CallId::from_wire("search-call-1"),
                    ToolFunction::new(
                        ToolName::new("search_semantic").unwrap(),
                        json!({"query": "Z-Rho"}),
                    ),
                ),
            )]));
        let prompt = Message::tool_result(
            CallId::from_wire("search-call-1"),
            ToolName::new("search_semantic").unwrap(),
            format!("Semantic search results:\n\n{}", "Z-Rho lore ".repeat(180)),
        );
        let history = vec![
            Message::user("old user context ".repeat(160)),
            Message::assistant("old assistant context ".repeat(160)),
            Message::user("Find everything about Z-Rho"),
            matching_call.clone(),
        ];
        let preamble = compose_preamble("system", "guidance", "");
        let required_preamble = format!("{preamble}\n\n{HISTORY_OMISSION_NOTICE}");
        let context = request_tokens(&required_preamble, &prompt, &history[2..], 10).tokens;
        let budget = controller(None, context);
        let CompletionCallAction::Patch(patch) = budget.completion_call(&prompt, &history, 1)
        else {
            panic!("expected a fitted tool transaction");
        };
        assert_eq!(patch.preamble.as_deref(), Some(required_preamble.as_str()));
        assert_eq!(patched_history(&patch).as_deref(), Some(&history[2..]));
        assert_eq!(budget.diagnostics().request_tokens, context);

        let budget = controller(None, context - 1);
        let CompletionCallAction::Stop(reason) = budget.completion_call(&prompt, &history, 1)
        else {
            panic!("expected context overflow rather than an orphaned tool result");
        };
        assert!(reason.contains(&format!("estimated {context}-token input")));
        assert_eq!(
            budget.termination(),
            Some(BudgetTermination::Budget(reason))
        );
        assert_eq!(budget.diagnostics().model_calls, 0);
    }

    #[test]
    fn pressure_includes_the_reserve_and_starts_at_exactly_ninety_percent() {
        let prompt = Message::user("now");
        let history = [
            Message::user("archive ".repeat(120)),
            Message::assistant("old answer"),
            Message::user("recent"),
            Message::assistant("keep me"),
        ];
        let full = controller(Some(schema()), 1000).fit(&prompt, &history, usize::MAX);
        assert!(full.preamble.contains("魔法"));
        assert!(full.estimate.tokens < 899);
        for occupancy in [899, 900, 901] {
            let mut budget = controller(Some(schema()), 1000);
            budget.generation_ceiling = occupancy - full.estimate.tokens;
            for _ in 0..3 {
                let CompletionCallAction::Patch(patch) =
                    budget.completion_call(&prompt, &history, 1)
                else {
                    panic!("valid even on repeated model calls");
                };
                let preamble = patch.preamble.as_deref().unwrap();
                if occupancy < 900 {
                    assert!(patch.history.is_none());
                    assert_eq!(preamble, full.preamble);
                } else {
                    assert_eq!(patched_history(&patch).as_deref(), Some(&history[2..]));
                    assert!(preamble.contains(HISTORY_OMISSION_NOTICE));
                    let cost = request_tokens(preamble, &prompt, &history[2..], 10);
                    assert!(cost.tokens + budget.generation_ceiling < 900);
                }
            }
            assert_eq!(budget.diagnostics().model_calls, 3);
        }
    }

    #[test]
    fn generation_ceiling_tracks_measured_input_without_capping_explicit_or_automatic_limits() {
        let prompt = Message::user("now");
        let history = [Message::user("earlier"), Message::assistant("answer")];
        for (context, ceiling) in [(32_768, 32_768), (32_768, 8192), (usize::MAX, 262_144)] {
            let mut budget = controller(Some(schema()), context);
            budget.generation_ceiling = ceiling;
            for messages in [&history[..], &[]] {
                let CompletionCallAction::Patch(patch) =
                    budget.completion_call(&prompt, messages, 1)
                else {
                    panic!("ordinary request stopped");
                };
                assert!(patch.history.is_none());
                let text = patch.preamble.unwrap();
                assert!(text.contains("魔法"));
                let input = request_tokens(&text, &prompt, messages, 10).tokens;
                let expected = if ceiling == context {
                    context - context / 10 - 1 - input
                } else {
                    ceiling
                };
                assert_eq!(patch.max_tokens, Some(expected as u64));
            }
        }
    }

    #[test]
    fn harmony_budget_recognizes_special_tokens() {
        assert_eq!(
            estimate_tokens("<|endoftext|>"),
            TokenEstimate {
                tokens: 1,
                used_fallback: false,
            }
        );
    }

    #[test]
    fn byte_fallback_propagates_without_disclosing_content() {
        let text = "秘密🪐";
        let mut budget = controller(None, 4096);
        budget.definitions = estimate_with(text, None);
        assert_eq!(
            budget.definitions,
            TokenEstimate {
                tokens: text.len(),
                used_fallback: true
            }
        );
        let prompt = Message::user(text);
        assert!(matches!(
            budget.completion_call(&prompt, &[] as &[Message], 1),
            CompletionCallAction::Patch(_)
        ));
        assert!(budget.diagnostics().estimation_fallback);
        assert!(!format!("{:?}", budget.diagnostics()).contains(text));
    }

    #[test]
    fn oversized_schema_alone_reports_omissions_even_without_space_for_one_record() {
        let prompt = Message::user("now");
        let mut budget = controller(Some(schema()), 4096);
        let minimum = compose_preamble("system", "guidance", &omission_notice(3, 1));
        let floor = request_tokens(&minimum, &prompt, &[], 10).tokens;
        budget.generation_ceiling = 4096 - floor;
        let CompletionCallAction::Patch(patch) =
            budget.completion_call(&prompt, &[] as &[Message], 1)
        else {
            panic!("notice fits exactly")
        };
        assert_eq!(patch.preamble.as_deref(), Some(minimum.as_str()));
        budget.generation_ceiling += 1;
        let CompletionCallAction::Patch(patch) =
            budget.completion_call(&prompt, &[] as &[Message], 1)
        else {
            panic!("reduce the ceiling by one token to fit the notice")
        };
        assert_eq!(patch.max_tokens, Some((4096 - floor) as u64));
        assert_eq!(patch.preamble.as_deref(), Some(minimum.as_str()));

        let mut budget = controller(Some(schema()), floor);
        budget.generation_ceiling = 1;
        assert!(matches!(
            budget.completion_call(&prompt, &[] as &[Message], 1),
            CompletionCallAction::Stop(_)
        ));
        assert!(matches!(
            budget.termination(),
            Some(BudgetTermination::Budget(_))
        ));
    }

    #[test]
    fn a_notice_must_not_force_overflow_when_retaining_history_is_cheaper() {
        let history = [
            Message::user("ok"),
            Message::user("Decision: retain the tower"),
        ];
        let prompt = Message::user("now");
        let minimum = compose_preamble("system", "guidance", &omission_notice(3, 1));
        let context = request_tokens(&minimum, &prompt, &history, 10).tokens;
        let budget = controller(Some(schema()), context);
        let CompletionCallAction::Patch(patch) = budget.completion_call(&prompt, &history, 1)
        else {
            panic!("the original history and explicit schema omission fit");
        };
        assert!(patch.history.is_none());
        assert_eq!(patch.preamble.as_deref(), Some(minimum.as_str()));
    }

    #[test]
    fn fitting_256_messages_tokenizes_history_once() {
        let history = (0..128)
            .flat_map(|i| {
                [
                    Message::user(format!("request {i} {}", "detail ".repeat(30))),
                    Message::assistant(format!("answer {i}")),
                ]
            })
            .collect::<Vec<_>>();
        let bytes = history
            .iter()
            .map(|m| serialize_message(m).len())
            .sum::<usize>();
        let prompt = Message::user("now");
        for context in [32_768, 100] {
            let budget = controller(Some(schema()), context);
            SERIALIZATIONS.set(0);
            let fit = budget.fit(&prompt, &history, context);
            assert_eq!(SERIALIZATIONS.take(), history.len() + 1);
            assert_eq!(fit.history.is_some(), context == 100);
            let kept = fit.history.as_deref().unwrap_or(&history);
            assert_eq!(
                fit.estimate,
                request_tokens(&fit.preamble, &prompt, kept, 10)
            );
        }
        let budget = controller(None, 512);
        ESTIMATED_BYTES.set(0);
        let fit = budget.fit(&prompt, &history, 512);
        assert!(ESTIMATED_BYTES.take() < bytes + 1024);
        let kept = fit.history.unwrap();
        assert!(!kept.is_empty() && kept.len() < history.len());
        assert_eq!(kept, history[history.len() - kept.len()..]);
        assert_eq!(
            fit.estimate,
            request_tokens(&fit.preamble, &prompt, &kept, 10)
        );
        assert!(fit.estimate.tokens < 461);
    }

    fn calls(specs: &[(&str, &str)]) -> Message {
        Message::Assistant(AssistantMessage::new(
            specs
                .iter()
                .map(|(id, name)| {
                    AssistantContent::ToolCall(MessageToolCall::new(
                        CallId::from_wire(*id),
                        ToolFunction::new(ToolName::new(*name).unwrap(), json!({})),
                    ))
                })
                .collect(),
        ))
    }

    fn script_result(id: &str, envelope: serde_json::Value) -> UserContent {
        UserContent::tool_result(
            CallId::from_wire(id),
            ToolName::new("run_js").unwrap(),
            vec![rig::completion::message::ToolResultContent::json(envelope)],
        )
    }

    #[test]
    fn script_continuation_keeps_guidance_and_citations_after_archiving() {
        let history = [
            Message::user("old history ".repeat(500)),
            Message::assistant("old answer"),
            Message::user("Inspect the tower"),
            calls(&[("js", "run_js")]),
        ];
        let prompt = Message::User {
            content: vec![script_result(
                "js",
                json!({"value": "tower lore ".repeat(150), "committed": [], "refused": []}),
            )],
        };
        let mut budget = controller(Some(schema()), 1000);
        budget.script_guidance = "\nUse run_js".into();
        budget.set_script_sources("tower".into());
        budget.generation_ceiling = 128;
        let CompletionCallAction::Patch(patch) = budget.completion_call(&prompt, &history, 2)
        else {
            panic!("the current script transaction fits after archiving")
        };
        let text = patch.preamble.as_deref().unwrap();
        assert!(text.contains(HISTORY_OMISSION_NOTICE));
        assert!(text.contains("Use run_js"));
        assert!(text.contains("Source IDs captured"));
        assert_eq!(patched_history(&patch).as_deref(), Some(&history[2..]));
        let input = request_tokens(text, &prompt, &history[2..], 10).tokens;
        assert_eq!(budget.diagnostics().request_tokens, input);
        assert_eq!(patch.max_tokens, Some(128));
        assert!(input + 128 <= 1000);
    }

    #[test]
    fn only_blame_script_values_if_the_rest_of_the_transaction_fits() {
        let history = [
            Message::user("Inspect and update"),
            Message::Assistant(AssistantMessage::new(
                [
                    ("js", "/* RAW_SENTINEL */ ".repeat(100)),
                    ("bad", "for(;;){}".into()),
                ]
                .map(|(id, code)| {
                    AssistantContent::ToolCall(MessageToolCall::new(
                        CallId::from_wire(id),
                        ToolFunction::new(ToolName::new("run_js").unwrap(), json!({"code":code})),
                    ))
                })
                .to_vec(),
            )),
        ];
        let batch = |value: &str| Message::User {
            content: vec![
                script_result(
                    "js",
                    json!({"value":value, "committed":[{"node_id":"821"}], "refused":[2]}),
                ),
                script_result(
                    "bad",
                    json!({"error":"deadline exceeded", "retry":false, "committed":[], "refused":[]}),
                ),
            ],
        };
        let minimum = request_tokens("system\n\nguidance", &batch(""), &history, 10).tokens;
        let prompt = batch(&"evidence ".repeat(100));
        // Leave exactly one response token, then not even that. The latter
        // would overflow on generated code, receipts and the failure alone.
        for context in [minimum + 1, minimum] {
            let mut budget = controller(None, context);
            budget.generation_ceiling = 64;
            let CompletionCallAction::Stop(reason) = budget.completion_call(&prompt, &history, 2)
            else {
                panic!("expected a context stop")
            };
            assert_eq!(reason.contains(SCRIPT_RESULT_GUIDANCE), context > minimum);
            assert!(!reason.contains("RAW_SENTINEL"));
            assert_eq!(budget.diagnostics().model_calls, 0);
            assert_eq!(budget.diagnostics().request_tokens, 0);
        }
    }

    #[test]
    fn script_overflow_probe_uses_citations_from_before_the_batch() {
        let result = |id, value: &str| Message::User {
            content: vec![script_result(
                id,
                json!({"value":value, "committed":[], "refused":[]}),
            )],
        };
        let previous = r#"{"sourceIds":{"Keep":"91039b25-5752-42a8-a928-74299abb6930"}}"#;
        for (prior, current) in [(false, "Tower"), (true, "Tower"), (true, "")] {
            let mut history = vec![Message::user("Count the matches")];
            if prior {
                history.push(calls(&[("previous", "run_js")]));
                history.push(result("previous", previous));
            }
            history.push(calls(&[("js", "run_js")]));
            // A count fits, but there isn't room for the citation notice too.
            let cost = |value| {
                request_tokens("system\n\nguidance", &result("js", value), &history, 10).tokens
            };
            let context = cost("") + 16;
            assert!(cost("100") < context);
            let mut budget = controller(None, context);
            budget.generation_ceiling = 64;
            if prior {
                budget.set_script_sources("Keep".into());
                assert!(matches!(
                    budget.completion_call(&history[2], &history[..2], 2),
                    CompletionCallAction::Patch(_)
                ));
            }
            let ids = if current.is_empty() {
                json!({})
            } else {
                json!({"Tower":"c465dc88-dbdb-4dff-b37f-1f512622ee9d"})
            };
            let value = json!({"facts":"evidence ".repeat(100), "sourceIds":ids});
            budget.set_script_sources(current.into());
            let prompt = result("js", &value.to_string());
            let CompletionCallAction::Stop(reason) =
                budget.completion_call(&prompt, &history, if prior { 3 } else { 2 })
            else {
                panic!("expected a context stop")
            };
            assert_eq!(reason.contains(SCRIPT_RESULT_GUIDANCE), !prior, "{reason}");
            assert_eq!(budget.take_script_sources(), current);
        }
    }

    #[test]
    fn current_multi_call_and_prior_outcomes_survive_pressure_and_retry() {
        let history = [
            Message::user("irrelevant ".repeat(200)),
            Message::assistant("done"),
            Message::user("Decision: keep the tower"),
            Message::assistant("Understood"),
            Message::user("Save the tower and verify"),
            calls(&[("write", "upsert_node"), ("failure", "search_fts")]),
            Message::tool_result(
                CallId::from_wire("write"),
                ToolName::new("upsert_node").unwrap(),
                "committed node 821",
            ),
            Message::tool_result(
                CallId::from_wire("failure"),
                ToolName::new("search_fts").unwrap(),
                "validation failed",
            ),
            calls(&[("one", "search_fts"), ("two", "search_semantic")]),
            Message::tool_result(
                CallId::from_wire("one"),
                ToolName::new("search_fts").unwrap(),
                "first result",
            ),
        ];
        let prompt = Message::tool_result(
            CallId::from_wire("two"),
            ToolName::new("search_semantic").unwrap(),
            "current result",
        );
        let preamble = format!("system\n\nguidance\n\n{HISTORY_OMISSION_NOTICE}");
        let floor = request_tokens(&preamble, &prompt, &history[2..], 10).tokens;
        let budget = controller(None, floor);
        for _ in 0..2 {
            let CompletionCallAction::Patch(patch) = budget.completion_call(&prompt, &history, 1)
            else {
                panic!("protected set fits")
            };
            assert_eq!(patched_history(&patch).as_deref(), Some(&history[2..]));
        }
        let budget = controller(None, floor - 1);
        assert!(matches!(
            budget.completion_call(&prompt, &history, 1),
            CompletionCallAction::Stop(_)
        ));
    }

    #[test]
    fn native_projection_keeps_ids_and_raw_repeat_evidence_and_never_rewrites_current_result() {
        let raw = format!(
            "FTS search results for \"x\" (1 nodes):\n\n[1] Tower (Place) [id: 821]\n  Schema binding: \"map\"\n  Chunk: 567\n  Matched content: {}",
            "detail ".repeat(600)
        );
        let history = [
            Message::user("find x"),
            calls(&[("read", "search_fts")]),
            Message::tool_result(
                CallId::from_wire("read"),
                ToolName::new("search_fts").unwrap(),
                &raw,
            ),
            calls(&[("retry", "search_fts")]),
        ];
        let prompt = Message::tool_result(
            CallId::from_wire("retry"),
            ToolName::new("search_fts").unwrap(),
            "current result",
        );
        let budget = controller(None, 400);
        budget
            .lock()
            .results
            .observe("search_fts", false, raw.clone());
        assert!(budget.fit(&prompt, &history, 400).estimate.tokens > 400);
        budget
            .lock()
            .results
            .observe("search_fts", true, raw.clone());
        assert!(budget.fit(&prompt, &history, 4096).history.is_none());
        let fit = budget.fit(&prompt, &history, 400);
        let kept = fit.history.unwrap();
        assert_eq!(kept.len(), history.len());
        assert_eq!(kept[1], history[1]);
        assert_eq!(kept[3], history[3]);
        assert_eq!(
            request_tokens(&fit.preamble, &prompt, &kept, 10),
            fit.estimate
        );
        assert!(fit.estimate.tokens <= 400);
        let visible = serialize_message(&kept[2]);
        for field in ["read", "Tower", "821", "map", "567", "omitted"] {
            assert!(visible.contains(field), "{visible}");
        }
        assert!(!visible.contains("detail detail"));
        assert_eq!(
            history[2],
            Message::tool_result(
                CallId::from_wire("read"),
                ToolName::new("search_fts").unwrap(),
                &raw
            )
        );
        assert!(budget.fit(&history[2], &history[..2], 400).estimate.tokens > 400);
    }

    #[test]
    fn native_fallback_preserves_each_receipt_in_a_mixed_batch() {
        let raw = format!(
            "FTS search results for \"x\" (1 nodes):\n[1] Tower (Place) [id: 821]\n  Matched content: {}",
            "lore ".repeat(600)
        );
        let results = Message::User {
            content: [
                ("read", raw.as_str()),
                ("write", "committed 821"),
                ("bad", "invalid query"),
            ]
            .map(|(id, text)| {
                UserContent::tool_result(
                    CallId::from_wire(id),
                    ToolName::new(if id == "write" {
                        "upsert_node"
                    } else {
                        "search_fts"
                    })
                    .unwrap(),
                    vec![rig::completion::message::ToolResultContent::text(text)],
                )
            })
            .to_vec(),
        };
        let history = [
            Message::user("Find and update"),
            calls(&[
                ("read", "search_fts"),
                ("write", "upsert_node"),
                ("bad", "search_fts"),
            ]),
            results,
            calls(&[("retry", "search_fts")]),
        ];
        let prompt = Message::tool_result(
            CallId::from_wire("retry"),
            ToolName::new("search_fts").unwrap(),
            "verified",
        );
        let budget = controller(None, 500);
        budget.lock().results.observe("search_fts", true, raw);
        let fit = budget.fit(&prompt, &history, 500);
        assert!(fit.estimate.tokens <= 500);
        let kept = fit.history.unwrap();
        assert_eq!(kept[1], history[1]);
        assert_eq!(kept[3], history[3]);
        let Message::User { content } = &kept[2] else {
            panic!("missing results")
        };
        assert_eq!(content.len(), 3);
        let visible = serialize_message(&kept[2]);
        for field in [
            "omitted",
            "committed 821",
            "invalid query",
            "read",
            "write",
            "bad",
        ] {
            assert!(visible.contains(field));
        }
    }

    #[test]
    fn selected_history_keeps_the_final_request_inside_context() {
        let history = (0..20)
            .map(|index| HistoryMessage {
                role: if index % 2 == 0 { "user" } else { "assistant" }.into(),
                content: format!("history {index} {}", "detail ".repeat(30)),
            })
            .collect::<Vec<_>>();
        let context = 300;
        let preamble = "system prompt and schema";
        let current = "current request";
        let tool_tokens = 40;
        let selected = select_history_window(&history, preamble, current, tool_tokens, context);
        let estimated = count_tokens(preamble)
            + count_tokens(&serialize_message(&Message::user(current)))
            + tool_tokens
            + selected
                .iter()
                .map(|message| {
                    let rig_message = match message.role.as_str() {
                        "assistant" => Message::assistant(&message.content),
                        "system" => Message::system(&message.content),
                        _ => Message::user(&message.content),
                    };
                    count_tokens(&serialize_message(&rig_message)) + TOKENS_PER_MESSAGE
                })
                .sum::<usize>()
            + TOKENS_PER_MESSAGE * 2
            + REPLY_PRIMING_TOKENS
            + REQUEST_ENVELOPE_TOKENS;
        assert!(estimated <= context);
        assert!(selected.len() < history.len());
        assert_eq!(
            selected.first().map(|message| message.role.as_str()),
            Some("system")
        );
        assert!(selected[0].content.contains("longer conversation"));
    }
}
