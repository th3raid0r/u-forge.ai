use futures::TryStreamExt;
use rig::http_client as http;
use u_forge_core::lemonade::chat::AgentChat;

// Neither the URI nor provider headers are forwarded. Core owns admission,
// credentials, cancellation and settlement on every continuation.
pub(crate) fn chat_body(req: http::Request<http::RequestBody>) -> http::Result<serde_json::Value> {
    if req.method() != http::Method::POST || req.uri().path() != "/v1/chat/completions" {
        return Err(http::Error::Permanent("not chat".into()));
    }
    let http::RequestBody::Bytes(bytes) = req.into_body() else {
        return Err(http::Error::Permanent("not JSON".into()));
    };

    serde_json::from_slice(&bytes).map_err(|e| http::Error::Permanent(e.into()))
}
pub(crate) struct AgentHttp(pub(crate) AgentChat);
impl http::HttpClientExt for AgentHttp {
    fn send(
        &self,
        req: http::Request<http::RequestBody>,
    ) -> impl Future<Output = http::Result<http::Response<http::BoxedStream>>> + Send + 'static
    {
        let chat = self.0.clone();
        async move {
            let body = chat_body(req)?;
            let stream = chat
                .stream(body)
                .map_ok(http::Bytes::from)
                .map_err(|e| http::Error::Permanent(e.into()));
            Ok(http::Response::builder()
                .header("content-type", "text/event-stream")
                .body(Box::pin(stream) as http::BoxedStream)?)
        }
    }
}
