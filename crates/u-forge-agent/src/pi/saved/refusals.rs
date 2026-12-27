//! Count finalized graph calls in native start order, even for Promise.all.
//! Neither guest return values nor the plugin's completion order are evidence.
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use futures::future::BoxFuture;
use rpi_agent::{
    AgentEmitter, AgentEvent, AgentToolResult,
    tool_program_observation::{ToolProgramChild, ToolProgramObservation, ToolProgramObserver},
};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Default)]
pub(super) struct Calls(Arc<Mutex<BTreeMap<usize, bool>>>);

impl Calls {
    pub(super) fn refused(&self) -> Vec<u64> {
        self.0
            .lock()
            .unwrap()
            .values()
            .enumerate()
            .filter_map(|(i, failed)| failed.then_some(i as u64 + 1))
            .collect()
    }
}

impl AgentEmitter for Calls {
    fn tool_program_observer(&self) -> Option<Arc<dyn ToolProgramObserver>> {
        Some(Arc::new(self.clone()))
    }

    fn emit(&self, _: AgentEvent) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
}

// This invocation's public observation ID is the native start ordinal,
// independent of the private Pi request ID. Only the bootstrap precedes
// user calls, so the second native start is script call one.
pub(super) fn script_call() -> Option<u64> {
    let observation = rpi_agent::tool_program_observation::current_observation()?;
    observation.id().parse::<u64>().ok()?.checked_sub(1)
}

struct Call {
    id: String,
    child: ToolProgramChild,
    calls: Calls,
}

impl ToolProgramObserver for Calls {
    fn begin<'a>(
        &'a self,
        child: ToolProgramChild,
        _: &'a Value,
        _: CancellationToken,
    ) -> BoxFuture<'a, Result<Arc<dyn ToolProgramObservation>, String>> {
        let call: Arc<dyn ToolProgramObservation> = Arc::new(Call {
            id: child.ordinal.to_string(),
            child,
            calls: self.clone(),
        });
        Box::pin(async move { Ok(call) })
    }
}

impl ToolProgramObservation for Call {
    fn id(&self) -> &str {
        &self.id
    }

    fn finish<'a>(
        &'a self,
        _: &'a AgentToolResult,
        is_error: bool,
        _: bool,
    ) -> BoxFuture<'a, Result<(), String>> {
        if self.child.name != "saved_script" {
            self.calls
                .0
                .lock()
                .unwrap()
                .insert(self.child.ordinal, is_error);
        }
        Box::pin(async { Ok(()) })
    }

    fn update(&self, _: Arc<AgentToolResult>) -> Result<(), String> {
        Ok(())
    }
    fn prepared<'a>(&'a self, _: &'a Value) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn close<'a>(&'a self, _: Option<&'a str>) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}
