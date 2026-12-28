#[cfg(test)]
use futures::TryStreamExt;
use rig::http_client as http;
#[cfg(test)]
use u_forge_core::lemonade::chat::AgentChat;

// Neither the URI nor provider headers are forwarded. Core owns admission,
// credentials, cancellation and settlement on every continuation.
pub(crate) fn chat_body(
    req: http::Request<http::RequestBody>,
) -> anyhow::Result<serde_json::Value> {
    if req.method() != http::Method::POST || req.uri().path() != "/v1/chat/completions" {
        anyhow::bail!("expected a chat POST");
    }
    let http::RequestBody::Bytes(bytes) = req.into_body() else {
        anyhow::bail!("expected a JSON chat body");
    };

    Ok(serde_json::from_slice(&bytes)?)
}
#[cfg(test)]
pub(crate) struct AgentHttp(pub(crate) AgentChat, pub(crate) crate::budget::ContextHook);
#[cfg(test)]
impl http::HttpClientExt for AgentHttp {
    fn send(
        &self,
        req: http::Request<http::RequestBody>,
    ) -> impl Future<Output = http::Result<http::Response<http::BoxedStream>>> + Send + 'static
    {
        let chat = self.0.clone();
        let input = self.1.fitted_input();
        async move {
            let body = chat_body(req).map_err(|e| http::Error::Permanent(e.into()))?;
            let stream = chat
                .stream_fitted(body, input)
                .map_ok(http::Bytes::from)
                .map_err(|e| http::Error::Permanent(e.into()));
            Ok(http::Response::builder()
                .header("content-type", "text/event-stream")
                .body(Box::pin(stream) as http::BoxedStream)?)
        }
    }
}
