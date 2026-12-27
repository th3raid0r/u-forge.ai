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
    pub(super) fn refused(&self) -> Vec<usize> {
        self.0
            .lock()
            .unwrap()
            .values()
            .enumerate()
            .filter_map(|(i, failed)| failed.then_some(i + 1))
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

struct Call {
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
            child,
            calls: self.clone(),
        });
        Box::pin(async move { Ok(call) })
    }
}

impl ToolProgramObservation for Call {
    fn id(&self) -> &str {
        &self.child.request_id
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
