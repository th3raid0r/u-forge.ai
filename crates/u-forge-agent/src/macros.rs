use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use u_forge_core::{
    MutationRun,
    lemonade::{ChatRunContext, ChatRunError, ChatRunHandle},
};

use crate::GraphAgent;

/// A saved async function body and its JSON parameter defaults. The desktop
/// owns persistence; each turn sees one snapshot, including nested calls.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScriptMacro {
    pub name: String,
    pub description: String,
    pub params: Map<String, Value>,
    pub code: String,
}

impl ScriptMacro {
    pub fn examples() -> Vec<Self> {
        vec![
            Self {
                name: "characterBrief".into(),
                description: "GM character brief: identity and properties by exact name".into(),
                params: Map::from_iter([("name".into(), json!("Rhea Olos"))]),
                code: "const hit = await graph.resolve(params.name);\n\
                    if (!hit.id) return hit;\n\
                    const n = await graph.node(hit);\n\
                    if (!n) return null;\n\
                    return {id:n.id, name:n.name, type:n.object_type, properties:n.properties};"
                    .into(),
            },
            Self {
                name: "worldReport".into(),
                description: "GM world report: current node and relationship counts".into(),
                params: Map::new(),
                code: "return await graph.read({op:'stats'});".into(),
            },
        ]
    }
}

impl GraphAgent {
    pub fn set_macros(&mut self, macros: Arc<[ScriptMacro]>) {
        self.macros = macros;
    }

    /// A desktop invocation is one ordinary bound tool execution, without
    /// model admission, prompting or an answer completion.
    pub fn start_macro(
        self: Arc<Self>,
        context: ChatRunContext,
        run: MutationRun,
        script: ScriptMacro,
    ) -> ChatRunHandle {
        self.start_macro_reported(context, run, script).0
    }

    /// Shares the same host write evidence as a model-driven turn.
    pub fn start_macro_reported(
        self: Arc<Self>,
        context: ChatRunContext,
        run: MutationRun,
        script: ScriptMacro,
    ) -> (ChatRunHandle, crate::WriteReportHandle) {
        let tools = crate::stream::AgentTools::new(
            run,
            self.graph.ontology(),
            context.cancellation.clone(),
        );
        let report = tools.writes.handle(self.graph.clone());
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        {
            let _ = script;
            let chat = context.start(|_| async {
                Err(ChatRunError::Agent(
                    "Code Mode requires Linux x86-64".into(),
                ))
            });
            (chat, report)
        }
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            use u_forge_core::lemonade::ChatEvent;
            let chat = context.start(move |sink| async move {
                let internal_id = script.name.clone();
                let args_display = json!({"code":script.code,"params":script.params}).to_string();
                let execute = self.prepare_macro(&tools, script)?;
                sink.send(ChatEvent::ToolCallStart {
                    internal_id: internal_id.clone(),
                    name: "run_js".into(),
                    args_display,
                })
                .await?;
                let result = execute.await;
                self.finish_indexing(&tools).await;
                let content = result
                    .map_err(|e| ChatRunError::Agent(e.to_string()))?
                    .to_string();
                sink.send(ChatEvent::ToolResult {
                    internal_id,
                    content,
                })
                .await?;
                Ok(None)
            });
            (chat, report)
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn prepare_macro<'a>(
        &'a self,
        tools: &'a crate::stream::AgentTools,
        script: ScriptMacro,
    ) -> Result<futures::future::BoxFuture<'a, Result<Value, crate::ToolError>>, ChatRunError> {
        #[cfg(test)]
        if let Some(plugin) = &self.macro_plugin {
            return Ok(Box::pin(crate::pi::saved::run(
                plugin.clone(),
                self,
                tools,
                script,
            )));
        }
        let path = self
            .worker
            .as_ref()
            .ok_or_else(|| ChatRunError::Agent("Code Mode worker unavailable".into()))?;
        let host = self.code_host(path, tools);
        Ok(Box::pin(async move {
            host.run(script.code, Some(script.params)).await
        }))
    }
}
