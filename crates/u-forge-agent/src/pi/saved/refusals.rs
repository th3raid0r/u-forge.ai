//! Count finalized graph calls in native start order, even for Promise.all.
//! Neither guest return values nor the plugin's completion order are evidence.
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

use futures::future::BoxFuture;
use rpi_agent::{
    AgentEmitter, AgentEvent, AgentToolResult,
    tool_program_observation::{ToolProgramChild, ToolProgramObservation, ToolProgramObserver},
};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

#[cfg(test)]
#[derive(Clone, Default)]
pub(crate) struct ScriptCost {
    pub starts: Arc<std::sync::atomic::AtomicUsize>,
    pub payload_bytes: Arc<std::sync::atomic::AtomicUsize>,
}

#[derive(Clone, Default)]
pub(super) struct Calls(
    Arc<Mutex<Starts>>,
    #[cfg(test)] Option<crate::tests::ordinary::asterion::Reads>,
    #[cfg(test)] Option<ScriptCost>,
);

#[derive(Default)]
struct Starts {
    bootstrap: bool,
    refused: BTreeSet<u64>,
}

impl Calls {
    pub(super) fn for_agent(_agent: &crate::GraphAgent) -> Self {
        Self(
            Default::default(),
            #[cfg(test)]
            _agent.asterion_reads.clone(),
            #[cfg(test)]
            _agent.script_cost.clone(),
        )
    }

    pub(super) fn take_refused(&self) -> Vec<u64> {
        std::mem::take(&mut *self.0.lock().unwrap())
            .refused
            .into_iter()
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

// Both Forge reports and native refusals use this invocation-local number,
// never a guest argument or Pi's private request ID.
pub(super) fn script_call() -> Option<u64> {
    let observation = rpi_agent::tool_program_observation::current_observation()?;
    observation.id().parse().ok()
}

struct Call {
    id: String,
    number: u64,
    calls: Calls,
    #[cfg(test)]
    read: Option<(String, Value)>,
}

impl ToolProgramObserver for Calls {
    fn begin<'a>(
        &'a self,
        child: ToolProgramChild,
        args: &'a Value,
        _: CancellationToken,
    ) -> BoxFuture<'a, Result<Arc<dyn ToolProgramObservation>, String>> {
        #[cfg(not(test))]
        let _ = args;
        #[cfg(test)]
        if let Some(cost) = &self.2 {
            cost.starts
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let mut starts = self.0.lock().unwrap();
        // Only the first snapshot is internal. The guest may call it again.
        if child.ordinal == 1 && child.name == "saved_script" {
            starts.bootstrap = true;
        }
        let number = child.ordinal as u64 - u64::from(starts.bootstrap);
        let call: Arc<dyn ToolProgramObservation> = Arc::new(Call {
            id: number.to_string(),
            number,
            calls: self.clone(),
            #[cfg(test)]
            read: (self.1.is_some() && matches!(child.name.as_str(), "read" | "viewpoint"))
                .then(|| (child.name, args.clone())),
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
        result: &'a AgentToolResult,
        is_error: bool,
        cancelled: bool,
    ) -> BoxFuture<'a, Result<(), String>> {
        #[cfg(not(test))]
        let _ = (result, cancelled);
        #[cfg(test)]
        if !is_error
            && !cancelled
            && let Some((name, args)) = &self.read
            && let [rpi_agent::TextContentOrImage::Text(child)] = &result.content[..]
        {
            self.calls
                .1
                .as_ref()
                .unwrap()
                .observe(name, args, &child.text);
        }
        #[cfg(test)]
        if let Some(cost) = &self.calls.2
            && let [rpi_agent::TextContentOrImage::Text(child)] = &result.content[..]
        {
            cost.payload_bytes
                .fetch_add(child.text.len(), std::sync::atomic::Ordering::Relaxed);
        }
        if is_error && self.number != 0 {
            self.calls.0.lock().unwrap().refused.insert(self.number);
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
