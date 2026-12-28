//! The qualified CPU path offers exactly one ordinary search, not Code Mode.
//! Its owner, not the extension, issues the move-only search and answer rights.
use super::{
    transport::{Route, Snapshot},
    *,
};
use crate::{budget::ContextHook, tools::validation};
use rpi_agent::{AgentError, AgentToolResult, ToolResultPartial};
use rpi_ai::{AssistantMessage, Content, DoneReason, Tool};
use serde_json::json;
use std::sync::Mutex;
use u_forge_core::lemonade::{
    ChatEventSink, ChatRunError, ChatRunOutcome, ChatUsage, NativeAnswer, NativeCall,
    NativeSearchRun,
};

pub(crate) async fn drive_search(
    run: NativeSearchRun,
    sink: ChatEventSink,
    snapshot: Snapshot,
    budget: ContextHook,
) -> ChatRunOutcome {
    let stage = Arc::new(Staged {
        run,
        phase: Mutex::new(Phase::Start),
        schema: read::schema(validation::HYBRID_NAME),
    });
    let result = transport::drive_with(
        snapshot,
        Route::Staged(stage.clone()),
        &sink,
        &budget,
        None,
        |turn| turn.context.tools.push(stage),
    )
    .await;
    match transport::finish(result, &budget, &sink).await {
        Err(ChatRunError::TurnLimit { max_turns }) => Err(ChatRunError::Agent(format!(
            "Native search reached its turn limit ({max_turns})."
        ))),
        other => other,
    }
}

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
        snapshot: &Snapshot,
        reply: &mut AssistantMessage,
    ) -> Result<(DoneReason, Option<ChatUsage>)> {
        let turn = match self.take() {
            Phase::Start => {
                let mut original = snapshot.history.clone();
                original.push(json!({"role":"user","content":snapshot.prompt}));
                self.run.first(body, original).await?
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
