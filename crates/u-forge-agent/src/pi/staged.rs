//! The qualified CPU path offers exactly one ordinary search, not Code Mode.
//! Its owner, not the extension, issues the move-only search and answer rights.
use super::{
    transport::{Route, Snapshot, drive},
    *,
};
use crate::{AgentParams, native_search, tools::validation};
use rpi_agent::{AgentError, AgentToolResult, ToolResultPartial};
use rpi_ai::{AssistantMessage, Content, DoneReason, Tool};
use serde_json::json;
use std::sync::Mutex;
use u_forge_core::{
    ReasoningPolicy,
    lemonade::{
        ChatEvent, ChatRunError, ChatUsage, NativeAnswer, NativeCall, NativeSearchFixture,
        NativeSearchPolicy, NativeSearchRun,
    },
    queue::CancellationToken,
};

enum Phase {
    Start,
    Search(NativeCall),
    Answer(NativeAnswer),
    Spent,
}

pub(super) struct Staged {
    run: NativeSearchRun,
    phase: Mutex<Phase>,
    schema: Tool,
}

impl Staged {
    fn take(&self) -> Phase {
        std::mem::replace(&mut *self.phase.lock().unwrap(), Phase::Spent)
    }

    pub(super) async fn turn(
        &self,
        body: Value,
        prompt: &str,
        reply: &mut AssistantMessage,
    ) -> Result<(DoneReason, Option<ChatUsage>)> {
        let turn = match self.take() {
            Phase::Start => {
                self.run
                    .first(body, vec![json!({"role":"user","content":prompt})])
                    .await?
            }
            Phase::Answer(answer) => answer.complete(&self.run, body).await?,
            _ => anyhow::bail!("unexpected staged turn"),
        };
        if !turn.text.is_empty() {
            reply.content.push(Content::text(turn.text));
        }
        let reason = if let Some(call) = turn.call {
            reply.content.push(Content::tool_call(
                call.id(),
                &self.schema.name,
                call.arguments().clone(),
            ));
            *self.phase.lock().unwrap() = Phase::Search(call);
            DoneReason::ToolUse
        } else {
            DoneReason::Stop
        };
        Ok((reason, turn.usage))
    }
}

#[async_trait::async_trait]
impl AgentTool for Staged {
    fn schema(&self) -> &Tool {
        &self.schema
    }
    fn label(&self) -> &str {
        &self.schema.name
    }
    async fn execute(
        &self,
        id: &str,
        args: Value,
        signal: tokio_util::sync::CancellationToken,
        _: Arc<dyn Fn(ToolResultPartial) + Send + Sync>,
    ) -> Result<AgentToolResult, AgentError> {
        if signal.is_cancelled() {
            return Err(AgentError::Abort);
        }
        let call = match self.take() {
            Phase::Search(call) if id == call.id() && &args == call.arguments() => call,
            _ => return Err(AgentError::Tool("uncorrelated staged search".into())),
        };
        let (result, answer) = call
            .search()
            .await
            .map_err(|e| AgentError::Tool(e.to_string()))?;
        *self.phase.lock().unwrap() = Phase::Answer(answer);
        Ok(AgentToolResult::text(result))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-owned-pi-search uses private cached CPU inputs"]
async fn private_cached_pi_search() -> Result<()> {
    let (_dir, graph) = world()?;
    let (route, launcher) = NativeSearchFixture::launch_cached().await?;
    let mut snapshot = Snapshot {
        history: vec![],
        model: route.model().into(),
        ontology: graph.ontology(),
        prompt: "Use search_hybrid with the query coral. Then answer only with the location name you found.".into(),
        params: AgentParams {
            assistant_mode: AssistantMode::Tool,
            max_tokens: Some(96),
            temperature: Some(0.),
            system_prompt: Some("Use search_hybrid once to look up relevant facts, then answer from the result.".into()),
            ..Default::default()
        },
        reasoning: ReasoningPolicy::Disabled,
    };
    snapshot.params.budget.context_tokens = route.context_tokens();
    let policy = NativeSearchPolicy {
        validate: native_search::validate,
        present: native_search::present,
    };
    let mut run = route.start(
        graph,
        policy,
        CancellationToken::new(),
        move |owner, sink| async move {
            let stage = Arc::new(Staged {
                run: owner,
                phase: Mutex::new(Phase::Start),
                schema: read::schema(validation::HYBRID_NAME),
            });
            drive(snapshot, Route::Staged(stage.clone()), sink, stage)
                .await
                .map(Some)
                .map_err(|e| ChatRunError::Agent(format!("{e:#}")))
        },
    );
    let result = tokio::time::timeout(std::time::Duration::from_secs(90), async {
        let mut tool = String::new();
        let mut answer = String::new();
        while let Some(event) = run.events.recv().await {
            eprintln!("{event:?}");
            match event {
                ChatEvent::ToolResult { content, .. } => tool = content,
                ChatEvent::TextDelta(text) => answer.push_str(&text),
                _ => (),
            }
        }
        (run.completion.await, tool, answer)
    })
    .await;
    run.cancellation.cancel();
    NativeSearchFixture::retire_cached(&launcher).await?;
    let (outcome, tool, streamed) = result?;
    ensure!(
        tool.contains(LOCATION) && tool.contains("[FTS]"),
        "{tool:?}"
    );
    ensure!(
        matches!(&outcome, Ok(Some(answer)) if answer.contains(LOCATION) && answer == &streamed),
        "{outcome:?}"
    );
    Ok(())
}
