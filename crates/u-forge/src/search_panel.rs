use gpui::component::tooltip::Tooltip;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::ui::components::dock_list_row;
use gpui::{
    App, Context, Entity, FocusHandle, Focusable, ListAlignment, ListState, MouseButton, Window,
    div, list, prelude::*, px, relative,
};
use tracing::Instrument;
use u_forge_core::{
    AppConfig, EmbeddingTarget, HybridSearchConfig, KnowledgeGraph, ObjectId, SearchStageOutcomes,
    SearchStageStatus,
    queue::{CancellationToken, InferenceQueue, InferenceQueueBuilder},
    search::search_user_hybrid_response_with_cancellation,
};

use crate::editable::{TextFieldView, TextSubmit};
use crate::selection_model::SelectionModel;
#[cfg(test)]
mod query_tests;
use crate::ui::theme::UiTheme;
use gpui::component::label::Label;
use gpui::component::{
    ActiveTheme, IconName,
    button::{Button, ButtonVariants},
    list::ListItem,
    tab::{Tab, TabBar},
};

// ── Search mode ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum SearchMode {
    Fts5,
    Semantic,
    Hybrid,
}

// ── Result entry ──────────────────────────────────────────────────────────────

#[derive(Clone)]
struct SearchResult {
    node_id: ObjectId,
    name: String,
    object_type: String,
    cue: Option<String>,
    focus: FocusHandle,
    evidence: Option<SearchEvidence>,
}

// Keep ordinary rows compact. For namesakes, prefer a distinguishing bit of
// lore; when the descriptions are missing or alike, retain handle suffixes.
fn result_cues(hits: &[u_forge_core::NodeSearchResult]) -> HashMap<ObjectId, String> {
    let mut groups = HashMap::<_, Vec<_>>::new();
    for hit in hits {
        groups.entry(&hit.node.name).or_default().push(hit);
    }
    let mut cues = HashMap::new();
    for group in groups.values().filter(|group| group.len() > 1) {
        let mut seen = HashSet::new();
        let mut distinct = true;
        for hit in group {
            let description = hit.node.properties["description"]
                .as_str()
                .and_then(|text| text.trim().lines().next())
                .unwrap_or_default();
            let mut chars = description.chars();
            let mut cue: String = chars.by_ref().take(12).collect();
            distinct &= !cue.is_empty() && seen.insert(cue.clone());
            if chars.next().is_some() {
                cue.push('…');
            }
            cues.insert(hit.node.id, cue);
        }
        if !distinct {
            for hit in group {
                cues.insert(hit.node.id, hit.handle.clone());
            }
        }
    }
    cues
}

#[derive(Clone)]
struct SearchEvidence {
    tooltip: String,
    citation: Arc<str>,
}

impl SearchEvidence {
    fn new(node: ObjectId, chunk: u_forge_core::ChunkId, content: &str, query: &str) -> Self {
        // Multiline lore can itself look like a path. Preserve the cited text
        // verbatim rather than guessing which line introduced a field.
        let preview = if content.chars().count() <= 240 && content.lines().count() <= 5 {
            content.to_owned()
        } else {
            evidence_excerpt(content, query)
        };
        let ids = format!("Node: {node}\nChunk: {chunk}");
        Self {
            tooltip: format!("{preview}\n{ids}\nRight-click to copy full evidence"),
            citation: format!("{ids}\n{content}").into(),
        }
    }
}

// Prefer a matching field over the document header. A semantic-only match
// can still identify its source even when no literal query term is present.
fn evidence_excerpt(content: &str, query: &str) -> String {
    let query = query.to_lowercase();
    let terms: Vec<_> = query.split_whitespace().collect();
    let line = content
        .lines()
        .max_by_key(|line| {
            let lower = line.to_lowercase();
            terms.iter().filter(|term| lower.contains(**term)).count()
        })
        .unwrap_or_default();
    if line.chars().count() <= 240 {
        return line.to_owned();
    }
    let lower = line.to_lowercase();
    let offset = terms
        .iter()
        .filter_map(|term| lower.find(term))
        .min()
        .unwrap_or(0);
    // Lowercase can expand a character. Map the match back to the original
    // character index rather than slicing UTF-8 at a folded byte offset.
    let mut folded_bytes = 0;
    let hit = line
        .chars()
        .take_while(|ch| {
            folded_bytes += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
            folded_bytes <= offset
        })
        .count();
    // Keep the opening context alongside a window around a distant hit.
    const PREFIX: usize = 96;
    const BEFORE_HIT: usize = 24;
    let (mut excerpt, start) = if hit > PREFIX + BEFORE_HIT {
        let prefix: String = line.chars().take(PREFIX).collect();
        (format!("{prefix}…"), hit - BEFORE_HIT)
    } else {
        (String::new(), 0)
    };
    let mut chars = line.chars().skip(start);
    excerpt.extend(chars.by_ref().take(239 - excerpt.chars().count()));
    if chars.next().is_some() {
        excerpt.push('…');
    }
    excerpt
}

struct CompletedSearch {
    cues: HashMap<ObjectId, String>,
    matches: Vec<(ObjectId, Option<SearchEvidence>)>,
    outcomes: SearchStageOutcomes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SearchPanelStatus {
    Searching,
    Degraded(String),
    Failed(String),
}

fn degradation_hint(outcomes: &SearchStageOutcomes) -> Option<String> {
    let degraded = |status| {
        matches!(
            status,
            SearchStageStatus::Unavailable | SearchStageStatus::Failed
        )
    };
    let mut stages = Vec::new();
    if degraded(outcomes.fts.status) {
        stages.push("words");
    }
    let standard = outcomes.standard_semantic.status;
    let hq = outcomes.high_quality_semantic.status;
    let semantic_failed = standard == SearchStageStatus::Failed || hq == SearchStageStatus::Failed;
    let no_semantic_lane_applied =
        standard != SearchStageStatus::Applied && hq != SearchStageStatus::Applied;
    if semantic_failed || (no_semantic_lane_applied && (degraded(standard) || degraded(hq))) {
        stages.push("meaning");
    }
    if degraded(outcomes.reranking.status) {
        stages.push("ordering");
    }
    if stages.is_empty() {
        None
    } else {
        Some(format!("Search limited · {}", stages.join(", ")))
    }
}

fn stage_status_label(status: SearchStageStatus) -> &'static str {
    match status {
        SearchStageStatus::Applied => "used",
        SearchStageStatus::IntentionallySkipped => "not needed",
        SearchStageStatus::Unavailable => "unavailable",
        SearchStageStatus::Failed => "could not complete",
    }
}

fn stage_detail(label: &str, status: SearchStageStatus, diagnostic: Option<&str>) -> String {
    let mut detail = format!("{label}: {}", stage_status_label(status));
    if let Some(diagnostic) = diagnostic {
        detail.push_str(" — ");
        detail.push_str(diagnostic);
    }
    detail
}

fn degradation_detail(outcomes: &SearchStageOutcomes) -> String {
    let semantic_status = if outcomes.standard_semantic.status == SearchStageStatus::Applied
        || outcomes.high_quality_semantic.status == SearchStageStatus::Applied
    {
        SearchStageStatus::Applied
    } else if outcomes.standard_semantic.status == SearchStageStatus::Failed
        || outcomes.high_quality_semantic.status == SearchStageStatus::Failed
    {
        SearchStageStatus::Failed
    } else if outcomes.standard_semantic.status == SearchStageStatus::Unavailable
        || outcomes.high_quality_semantic.status == SearchStageStatus::Unavailable
    {
        SearchStageStatus::Unavailable
    } else {
        SearchStageStatus::IntentionallySkipped
    };
    let semantic_diagnostic = [&outcomes.standard_semantic, &outcomes.high_quality_semantic]
        .into_iter()
        .find(|outcome| outcome.status == semantic_status)
        .and_then(|outcome| outcome.diagnostic.as_deref());

    [
        stage_detail(
            "Words",
            outcomes.fts.status,
            outcomes.fts.diagnostic.as_deref(),
        ),
        stage_detail("Meaning", semantic_status, semantic_diagnostic),
        stage_detail(
            "Result ordering",
            outcomes.reranking.status,
            outcomes.reranking.diagnostic.as_deref(),
        ),
    ]
    .join("\n")
}

// ── Search panel ─────────────────────────────────────────────────────────────

pub(crate) struct SearchPanel {
    focus: FocusHandle,
    selection: Entity<SelectionModel>,
    graph: Arc<KnowledgeGraph>,
    query_field: Entity<TextFieldView>,
    mode: SearchMode,
    results: Vec<SearchResult>,
    results_list: ListState,
    searching: bool,
    empty: bool,
    error: Option<String>,
    stage_outcomes: Option<SearchStageOutcomes>,
    degradation_hint: Option<String>,
    /// Monotonically identifies the latest requested search so a slower prior
    /// request cannot overwrite newer results.
    search_generation: u64,
    pub(crate) managed_demand: bool,
    pending_query: Option<(String, SearchMode)>,
    /// Retaining the task lets a new search cancel its predecessor promptly.
    search_task: Option<gpui::Task<()>>,
    search_cancellation: Option<CancellationToken>,
    search_limit: usize,
    inference_queue: Option<InferenceQueue>,
    hq_queue: Option<InferenceQueue>,
    compatible_semantic_lane: Option<EmbeddingTarget>,
    native_cpu_standard: bool,
    app_config: Arc<AppConfig>,
    tokio_rt: Arc<tokio::runtime::Runtime>,
    _submit_sub: gpui::Subscription,
}

#[derive(Clone)]
pub(crate) struct SearchDemand;
impl gpui::EventEmitter<SearchDemand> for SearchPanel {}

impl SearchPanel {
    pub(crate) fn new(
        selection: Entity<SelectionModel>,
        graph: Arc<KnowledgeGraph>,
        app_config: Arc<AppConfig>,
        tokio_rt: Arc<tokio::runtime::Runtime>,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_limit = app_config.chat.search_limit;
        let query_field = cx.new(|cx| TextFieldView::new(false, "Search nodes...", cx));

        // Trigger search when Enter is pressed in the query field.
        let submit_sub = cx.subscribe(&query_field, |this, _field, _event: &TextSubmit, cx| {
            this.do_search(cx);
        });

        Self {
            focus: cx.focus_handle(),
            selection,
            graph,
            query_field,
            mode: SearchMode::Hybrid,
            results: Vec::new(),
            results_list: ListState::new(0, ListAlignment::Top, px(22.0)),
            searching: false,
            empty: false,
            error: None,
            stage_outcomes: None,
            degradation_hint: None,
            search_generation: 0,
            managed_demand: false,
            pending_query: None,
            search_task: None,
            search_cancellation: None,
            search_limit,
            inference_queue: None,
            hq_queue: None,
            compatible_semantic_lane: None,
            native_cpu_standard: false,
            app_config,
            tokio_rt,
            _submit_sub: submit_sub,
        }
    }

    pub(crate) fn use_cpu_standard_queue(&mut self, queue: InferenceQueue) {
        self.set_queues(Some(queue), None);
        self.native_cpu_standard = true;
    }

    fn retire_search(&mut self) {
        self.searching = false;
        self.search_generation = self.search_generation.wrapping_add(1);
        if let Some(previous) = self.search_cancellation.take() {
            previous.supersede();
        }
        if let Some(previous) = self.search_task.take() {
            // Keep observing the cancelled operation until its backend closes;
            // the generation guard below rejects any stale UI update.
            previous.detach();
        }
    }

    /// Update the InferenceQueue references after Lemonade initializes.
    pub(crate) fn set_queues(&mut self, queue: Option<InferenceQueue>, hq: Option<InferenceQueue>) {
        // An in-flight search holds its own clones of the previous queues.
        // A keyword search started in the gap has no retiring handles.
        if self.inference_queue.is_some() || self.hq_queue.is_some() {
            self.retire_search();
        }
        self.native_cpu_standard = false;
        self.inference_queue = queue;
        self.hq_queue = hq;
        self.refresh_semantic_lane();
    }

    pub(crate) fn refresh_semantic_lane(&mut self) {
        self.compatible_semantic_lane = self.resolve_compatible_semantic_lane();
    }

    pub(crate) fn set_app_config(&mut self, app_config: Arc<AppConfig>) {
        self.search_limit = app_config.chat.search_limit;
        self.app_config = app_config;
    }

    pub(crate) fn status(&self) -> Option<SearchPanelStatus> {
        if self.searching {
            Some(SearchPanelStatus::Searching)
        } else if let Some(error) = &self.error {
            Some(SearchPanelStatus::Failed(error.clone()))
        } else {
            self.degradation_hint
                .clone()
                .map(SearchPanelStatus::Degraded)
        }
    }

    fn resolve_compatible_semantic_lane(&self) -> Option<EmbeddingTarget> {
        let lanes = [
            (EmbeddingTarget::HighQuality, self.hq_queue.as_ref()),
            (EmbeddingTarget::Standard, self.inference_queue.as_ref()),
        ];
        lanes.into_iter().find_map(|(target, queue)| {
            let queue = queue?;
            if !queue.has_embedding() {
                return None;
            }
            let space = queue.embedding_space()?;
            match self.graph.check_embedding_space(target, space) {
                Ok(()) => Some(target),
                Err(error) => {
                    tracing::warn!(?target, %error, "Search embedding lane is incompatible");
                    None
                }
            }
        })
    }

    #[cfg(test)]
    pub(crate) fn query_editor(&self) -> Entity<TextFieldView> {
        self.query_field.clone()
    }

    #[cfg(test)]
    pub(crate) fn submit_test_query(&mut self, query: &str, cx: &mut Context<Self>) {
        self.submit_test_query_in_mode(query, SearchMode::Hybrid, cx);
    }

    #[cfg(test)]
    pub(crate) fn submit_test_query_in_mode(
        &mut self,
        query: &str,
        mode: SearchMode,
        cx: &mut Context<Self>,
    ) {
        self.mode = mode;
        self.query_field
            .update(cx, |field, cx| field.set_content(query, cx));
        self.do_search(cx);
    }

    #[cfg(test)]
    pub(crate) fn has_test_result(&self, id: ObjectId) -> bool {
        self.results.iter().any(|result| result.node_id == id)
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn test_standard_semantics_applied(&self) -> bool {
        self.stage_outcomes.as_ref().is_some_and(|outcomes| {
            outcomes.standard_semantic.status == SearchStageStatus::Applied
                && outcomes.high_quality_semantic.status != SearchStageStatus::Applied
                && outcomes.reranking.status != SearchStageStatus::Applied
        })
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn test_hq_semantics_applied(&self) -> bool {
        self.stage_outcomes.as_ref().is_some_and(|outcomes| {
            outcomes.standard_semantic.status == SearchStageStatus::Applied
                && outcomes.high_quality_semantic.status == SearchStageStatus::Applied
        })
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn test_used_words_without_standard_semantics(&self) -> bool {
        self.stage_outcomes.as_ref().is_some_and(|outcomes| {
            outcomes.fts.status == SearchStageStatus::Applied
                && outcomes.standard_semantic.status == SearchStageStatus::Unavailable
        })
    }

    /// Execute a search using the current query and mode.
    pub(crate) fn do_search(&mut self, cx: &mut Context<Self>) {
        let query = self.query_field.read(cx).value(cx).to_string();
        self.cancel_pending_demand();
        if query.trim().is_empty() {
            return;
        }
        if self.managed_demand && self.mode != SearchMode::Fts5 {
            self.retire_search();
            self.pending_query = Some((query, self.mode));
            self.searching = true;
            cx.emit(SearchDemand);
            cx.notify();
            return;
        }
        self.dispatch_search(query, cx);
    }

    pub(crate) fn cancel_pending_demand(&mut self) {
        if self.pending_query.take().is_some() {
            self.searching = false;
        }
    }

    pub(crate) fn resume_pending_search(&mut self, cx: &mut Context<Self>) {
        if let Some((query, mode)) = self.pending_query.take() {
            self.searching = false;
            if mode == self.mode && self.query_field.read(cx).value(cx).as_ref() == query {
                self.dispatch_search(query, cx);
            }
            cx.notify();
        }
    }

    fn dispatch_search(&mut self, query: String, cx: &mut Context<Self>) {
        // Validate queue availability for modes that need it.
        let native_cpu = self.app_config.manual_routing_preference.is_some();
        let keyword_only = native_cpu && !self.native_cpu_standard;
        if self.mode == SearchMode::Semantic
            && (keyword_only || self.compatible_semantic_lane.is_none())
        {
            self.error =
                Some("Meaning search is not ready. Try Words or Best Match instead.".to_string());
            cx.notify();
            return;
        }

        self.empty = false;
        self.error = None;
        self.stage_outcomes = None;
        self.degradation_hint = None;
        self.results.clear();
        self.results_list.reset(0);
        self.retire_search();
        self.searching = true;
        let generation = self.search_generation;
        let cancellation = CancellationToken::new();
        self.search_cancellation = Some(cancellation.clone());
        cx.notify();

        let graph = self.graph.clone();
        let mode = if keyword_only {
            SearchMode::Fts5
        } else {
            self.mode
        };
        let query_len = query.len();
        let limit = self.search_limit;
        let queue = self.inference_queue.clone();
        let hq_queue = self.hq_queue.clone();
        let semantic_available = self.compatible_semantic_lane.is_some();
        let app_config = self.app_config.clone();
        let tokio_rt = self.tokio_rt.clone();
        let mode_str = match mode {
            SearchMode::Fts5 => "fts5",
            SearchMode::Semantic => "semantic",
            SearchMode::Hybrid => "hybrid",
        };

        let task = cx.spawn(async move |this, cx| {
            let result: Result<CompletedSearch, anyhow::Error> = cx
                .background_executor()
                .spawn(
                    async move {
                        tokio_rt.block_on(async move {
                            let fallback_queue;
                            let queue = match queue.as_ref() {
                                Some(queue) => queue,
                                None => {
                                    fallback_queue = InferenceQueueBuilder::new().build();
                                    &fallback_queue
                                }
                            };
                            let (alpha, rerank) = match mode {
                                SearchMode::Fts5 => (0.0, false),
                                SearchMode::Semantic => (1.0, false),
                                SearchMode::Hybrid => {
                                    (app_config.chat.alpha, !native_cpu && app_config.chat.rerank)
                                }
                            };
                            debug_assert!(mode != SearchMode::Semantic || semantic_available);
                            let config = HybridSearchConfig {
                                alpha,
                                fts_limit: app_config.chat.fts_limit,
                                semantic_limit: app_config.chat.semantic_limit,
                                rerank,
                                limit,
                                hq_semantic_boost: app_config.chat.hq_semantic_boost,
                            };
                            let mut response = search_user_hybrid_response_with_cancellation(
                                &graph,
                                queue,
                                hq_queue.as_ref(),
                                &query,
                                &config,
                                cancellation.clone(),
                            )
                            .await?;
                            // Best Match must still find Words with a semantic-only
                            // slider when a route is deferred, incompatible,
                            // busy, or empty. Keep successful HQ-only hits too.
                            if mode == SearchMode::Hybrid && alpha >= 1.0
                                && response.results.is_empty()
                            {
                                let semantic = &mut response.outcomes.standard_semantic;
                                if semantic.status == SearchStageStatus::Applied {
                                    semantic.status = SearchStageStatus::Unavailable;
                                    semantic.diagnostic = Some("No usable standard semantic results; showing keyword matches.".into());
                                }
                                let lexical = search_user_hybrid_response_with_cancellation(
                                    &graph,
                                    queue,
                                    None,
                                    &query,
                                    &HybridSearchConfig {
                                        alpha: 0.0,
                                        rerank: false,
                                        ..config
                                    },
                                    cancellation,
                                )
                                .await?;
                                response.results = lexical.results;
                                response.outcomes.fts = lexical.outcomes.fts;
                            }
                            Ok(CompletedSearch {
                                cues: result_cues(&response.results),
                                matches: response
                                    .results
                                    .into_iter()
                                    .map(|result| {
                                        let id = result.node.id;
                                        let evidence = result.matched_chunks.first().map(|chunk| {
                                            SearchEvidence::new(id, chunk.id, &chunk.content, &query)
                                        });
                                        (id, evidence)
                                    })
                                    .collect(),
                                outcomes: response.outcomes,
                            })
                        })
                    }
                    .instrument(tracing::info_span!(
                        "search_kickoff",
                        mode = mode_str,
                        query_len
                    )),
                )
                .await;

            this.update(cx, |panel, cx| {
                if panel.search_generation != generation {
                    return;
                }
                panel.searching = false;
                panel.search_cancellation = None;
                match result {
                    Ok(mut completed) => {
                        panel.degradation_hint = degradation_hint(&completed.outcomes);
                        if panel.degradation_hint.is_some() {
                            tracing::warn!(
                                outcomes = ?completed.outcomes,
                                "Search completed with degraded stages"
                            );
                        }
                        panel.stage_outcomes = Some(completed.outcomes);
                        // Resolve node names from the graph.
                        panel.results = completed
                            .matches
                            .into_iter()
                            .filter_map(|(id, evidence)| {
                                panel.graph.get_object(id).ok().flatten().map(|meta| {
                                    SearchResult {
                                        node_id: id,
                                        cue: completed.cues.remove(&id),
                                        focus: cx.focus_handle().tab_stop(true),
                                        evidence,
                                        name: meta.name,
                                        object_type: meta.object_type,
                                    }
                                })
                            })
                            .collect();
                        panel.results_list.splice_focusable(
                            0..0,
                            panel.results.iter().map(|result| Some(result.focus.clone())),
                        );
                        panel.empty = panel.results.is_empty();
                    }
                    Err(e) => {
                        panel.error = Some(format!("Search error: {e}"));
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self.search_task = Some(task);
    }
}

impl Drop for SearchPanel {
    fn drop(&mut self) {
        if let Some(cancellation) = self.search_cancellation.take() {
            cancellation.cancel();
        }
        if let Some(task) = self.search_task.take() {
            task.detach();
        }
    }
}

impl Focusable for SearchPanel {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

// ── Rendering ─────────────────────────────────────────────────────────────────

impl Render for SearchPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *UiTheme::get(cx);
        let panel_focused = self.focus.contains_focused(window, cx);
        let semantic_available = self.compatible_semantic_lane.is_some();
        let colors = cx.theme();

        let mut panel = div()
            .id("search-panel")
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .h_full()
            .min_h_0()
            .key_context("SearchPanel")
            .track_focus(&self.focus)
            .bg(colors.background)
            .text_color(colors.foreground)
            .border_r_1()
            .border_color(colors.border)
            .when(panel_focused, |panel| {
                panel.border_1().border_color(colors.ring)
            });

        // ── Header ────────────────────────────────────────────────────────────
        panel = panel.child(
            div()
                .id("search-header")
                .flex()
                .items_center()
                .h(theme.metrics.panel_header_height)
                .px_3()
                .flex_none()
                .border_b_1()
                .border_color(colors.border)
                .text_base()
                .child(Label::new("Search")),
        );

        // ── Mode selector ─────────────────────────────────────────────────────
        let modes = [
            (SearchMode::Fts5, "Words"),
            (SearchMode::Semantic, "Meaning"),
            (SearchMode::Hybrid, "Best Match"),
        ];
        let selected = modes
            .iter()
            .position(|(mode, _)| *mode == self.mode)
            .unwrap();
        panel = panel.child(
            div().flex_none().min_h(theme.metrics.control_height).child(
                TabBar::new("search-mode-row")
                    .selected_index(selected)
                    .children(modes.map(|(mode, label)| {
                        Tab::new()
                            .label(label)
                            .aria_label(label)
                            .disabled(mode == SearchMode::Semantic && !semantic_available)
                    }))
                    .on_click(cx.listener(move |panel, index: &usize, _, cx| {
                        panel.mode = modes[*index].0;
                        cx.notify();
                    })),
            ),
        );

        // ── Query input + Search button ───────────────────────────────────────
        // Field container grows to fill remaining space; search button is fixed width.
        let mut field_container = div().flex().overflow_hidden();
        field_container.style().flex_grow = Some(1.0);
        field_container.style().flex_shrink = Some(1.0);
        field_container.style().flex_basis = Some(relative(0.).into());

        let input_row = div()
            .id("search-input-row")
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(4.0))
            .px_2()
            .py(px(4.0))
            .border_b_1()
            .border_color(colors.border)
            .child(field_container.child(self.query_field.clone()))
            .child(
                Button::new("search-btn")
                    .primary()
                    .label("Search")
                    .icon(IconName::Search)
                    .accessibility_label("Search the world")
                    .min_h(theme.metrics.control_height)
                    .tooltip("Search the world (Enter)")
                    .on_click(cx.listener(|panel, _, _, cx| panel.do_search(cx))),
            );

        panel = panel.child(input_row);

        // A limited search can return no rows without ruling out a match.
        let status = |id: &'static str, text: String, color| {
            div()
                .id(id)
                .flex()
                .flex_none()
                .items_center()
                .min_h(px(22.0))
                .px_3()
                .child(
                    Label::new(text)
                        .w_full()
                        .whitespace_normal()
                        .text_sm()
                        .text_color(color),
                )
        };
        panel = match self.status() {
            Some(SearchPanelStatus::Searching) => panel.child(status(
                "search-status",
                "Searching…".into(),
                theme.colors.text_muted,
            )),
            Some(SearchPanelStatus::Failed(err)) => {
                panel.child(status("search-error", err, theme.colors.danger))
            }
            Some(SearchPanelStatus::Degraded(hint)) => {
                let detail = self
                    .stage_outcomes
                    .as_ref()
                    .map(degradation_detail)
                    .unwrap_or_else(|| hint.clone());
                let message = if self.empty {
                    format!("{hint}\nTry searching again.")
                } else {
                    hint
                };
                panel.child(
                    status("search-degradation", message, theme.colors.warning)
                        .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx)),
                )
            }
            None if self.empty => panel.child(status(
                "search-empty",
                "No matches. Try different words.".into(),
                theme.colors.text_muted,
            )),
            None => panel,
        };

        // ── Results list ──────────────────────────────────────────────────────
        let entity = cx.entity().clone();
        let mut result_rows = list(
            self.results_list.clone(),
            move |idx, _window, cx: &mut App| {
                let panel = entity.read(cx);
                let Some(result) = panel.results.get(idx).cloned() else {
                    return div().into_any_element();
                };
                let node_id = result.node_id;
                let selection = panel.selection.read(cx);
                let is_selected = selection.selected_node_id == Some(node_id);
                let type_color = selection
                    .snapshot
                    .read()
                    .type_marker(&result.object_type)
                    .color;
                let label = match &result.cue {
                    Some(cue) => format!("{} — {cue}", result.name),
                    None => result.name.clone(),
                };
                let selection = panel.selection.clone();
                let select = move |cx: &mut App| {
                    selection.update(cx, |selection, cx| {
                        selection.select_by_id(Some(node_id), cx)
                    });
                };
                let press = select.clone();
                let navigate = entity.clone();

                ListItem::new(("search-result", idx))
                    .accessibility_label(label)
                    .track_focus(&result.focus)
                    .focus_visible(|style| style.bg(cx.theme().selection).underline())
                    .selected(is_selected)
                    .aria_selected(is_selected)
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| press(cx))
                    .on_click(move |event, _, cx| {
                        if matches!(event, gpui::ClickEvent::Keyboard(_)) {
                            select(cx);
                        }
                    })
                    .on_key_down(move |event, window, cx| {
                        if event.keystroke.modifiers.modified() {
                            return;
                        }
                        let next = match event.keystroke.key.as_str() {
                            "up" => idx.saturating_sub(1),
                            "down" => idx + 1,
                            _ => return,
                        };
                        let panel = navigate.read(cx);
                        if let Some(row) = panel.results.get(next) {
                            panel.results_list.scroll_to_reveal_item(next);
                            row.focus.clone().focus(window, cx);
                        }
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .h(px(22.0))
                            .gap_1()
                            .child(
                                div()
                                    .flex_none()
                                    .size(px(6.))
                                    .rounded_full()
                                    .bg(gpui::rgb(type_color)),
                            )
                            .child(div().min_w_0().truncate().child(result.name))
                            .when_some(result.cue, |row, cue| {
                                row.child(
                                    div()
                                        .flex_none()
                                        .max_w(relative(0.45))
                                        .text_sm()
                                        .text_color(theme.colors.text_muted)
                                        .truncate()
                                        .text_ellipsis_middle()
                                        .child(cue),
                                )
                            }),
                    )
                    .when_some(result.evidence, |row, evidence| {
                        row.tooltip({
                            let text = evidence.tooltip;
                            move |window, cx| Tooltip::new(text.clone()).build(window, cx)
                        })
                        .on_mouse_down(
                            MouseButton::Right,
                            move |_, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    evidence.citation.to_string(),
                                ));
                            },
                        )
                    })
                    .map(dock_list_row)
            },
        );
        result_rows.style().flex_grow = Some(1.0);
        result_rows.style().flex_shrink = Some(1.0);
        result_rows.style().flex_basis = Some(relative(0.0).into());

        let mut scroll_area = div()
            .id("search-results")
            .role(gpui::Role::List)
            .flex()
            .flex_col()
            .min_h_0()
            .overflow_hidden()
            .child(result_rows);
        scroll_area.style().flex_grow = Some(1.0);
        scroll_area.style().flex_shrink = Some(1.0);
        scroll_area.style().flex_basis = Some(relative(0.).into());
        panel.child(scroll_area)
    }
}

#[cfg(test)]
mod tests {
    use super::{degradation_detail, degradation_hint};
    use u_forge_core::{SearchStageOutcome, SearchStageOutcomes, SearchStageStatus};

    #[test]
    fn multiline_evidence_keeps_the_whole_cited_chunk() {
        let doc = "/properties/conditions/0/when: first line\n/properties/fake: lore\nTailmoon";
        let node = u_forge_core::ObjectId::new_v4();
        let chunk = u_forge_core::ChunkId::new_v4();
        let evidence = super::SearchEvidence::new(node, chunk, doc, "Tailmoon");
        assert!(evidence.tooltip.starts_with(doc));
        let long = format!(
            "/properties/conditions/0/when (continued): {}\nTailmoon",
            "字\n/properties/fake: lore\n".repeat(60)
        );
        let evidence = super::SearchEvidence::new(node, chunk, &long, "Tailmoon");
        assert!(evidence.tooltip.starts_with("Tailmoon\n"));
        assert_eq!(
            &*evidence.citation,
            format!("Node: {node}\nChunk: {chunk}\n{long}")
        );
    }

    #[test]
    fn long_evidence_includes_the_literal_hit() {
        let doc = format!(
            "/properties/conditions/0/when: {}Tailmoon",
            "字İ".repeat(150)
        );
        let excerpt = super::evidence_excerpt(&doc, "tailmoon");
        assert!(excerpt.chars().count() <= 240);
        assert!(excerpt.starts_with("/properties/conditions/0/when:"));
        assert!(excerpt.contains("Tailmoon"));
    }

    #[test]
    fn evidence_prefers_matching_paths_to_the_node_header() {
        let doc = "Name: Oath\n/properties/conditions/0/when: Moonrise\n/relationships/guards/a/b: Oath guards Tower";
        assert_eq!(
            super::evidence_excerpt(doc, "moonrise"),
            "/properties/conditions/0/when: Moonrise"
        );
        assert_eq!(
            super::evidence_excerpt(doc, "Tower"),
            "/relationships/guards/a/b: Oath guards Tower"
        );
    }

    fn outcome(status: SearchStageStatus, diagnostic: Option<&str>) -> SearchStageOutcome {
        SearchStageOutcome {
            status,
            diagnostic: diagnostic.map(str::to_string),
        }
    }

    #[test]
    fn degradation_hint_lists_only_unavailable_or_failed_stages() {
        let outcomes = SearchStageOutcomes {
            fts: outcome(SearchStageStatus::Applied, None),
            standard_semantic: outcome(SearchStageStatus::Failed, Some("safe detail")),
            high_quality_semantic: outcome(SearchStageStatus::Unavailable, Some("safe detail")),
            reranking: outcome(SearchStageStatus::IntentionallySkipped, None),
        };

        assert_eq!(
            degradation_hint(&outcomes).as_deref(),
            Some("Search limited · meaning")
        );
        assert_eq!(
            degradation_detail(&outcomes),
            "Words: used\nMeaning: could not complete — safe detail\nResult ordering: not needed"
        );
    }

    #[test]
    fn degradation_hint_is_absent_for_applied_and_intentional_stages() {
        let outcomes = SearchStageOutcomes {
            fts: outcome(SearchStageStatus::Applied, None),
            standard_semantic: outcome(SearchStageStatus::IntentionallySkipped, None),
            high_quality_semantic: outcome(SearchStageStatus::IntentionallySkipped, None),
            reranking: outcome(SearchStageStatus::Applied, None),
        };

        assert_eq!(degradation_hint(&outcomes), None);
    }

    #[test]
    fn compatible_hq_lane_prevents_false_semantic_degradation() {
        let outcomes = SearchStageOutcomes {
            fts: outcome(SearchStageStatus::IntentionallySkipped, None),
            standard_semantic: outcome(SearchStageStatus::Unavailable, Some("safe detail")),
            high_quality_semantic: outcome(SearchStageStatus::Applied, None),
            reranking: outcome(SearchStageStatus::IntentionallySkipped, None),
        };

        assert_eq!(degradation_hint(&outcomes), None);
    }
}
