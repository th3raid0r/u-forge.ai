//! Rig still builds the OpenAI request and interprets every tool/usage delta.
//! Its HTTP seam is the last point before dispatch, not a logical run hook.
use bytes::Bytes;
use futures::TryStreamExt;
use rig::http_client::{
    self, HttpClientExt, LazyBody, MultipartForm, Request, Response, StreamingResponse,
};
use u_forge_core::lemonade::chat::AgentChat;

// Rig requires Default even for custom clients. An unbound client must
// never fall through to an ordinary reqwest send.
#[derive(Clone, Default)]
pub(crate) struct AgentHttp(pub(crate) Option<AgentChat>);

impl std::fmt::Debug for AgentHttp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentHttp")
            .field("bound", &self.0.is_some())
            .finish()
    }
}

impl HttpClientExt for AgentHttp {
    fn send<T, U>(
        &self,
        _: Request<T>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody<U>>>> + Send + 'static
    where
        T: Into<Bytes> + Send,
        U: From<Bytes> + Send + 'static,
    {
        std::future::ready(Err(http_client::Error::Instance(
            "expected a streaming chat request".into(),
        )))
    }

    fn send_multipart<U>(
        &self,
        _: Request<MultipartForm>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody<U>>>> + Send + 'static
    where
        U: From<Bytes> + Send + 'static,
    {
        std::future::ready(Err(http_client::Error::Instance(
            "multipart chat is not supported".into(),
        )))
    }

    async fn send_streaming<T: Into<Bytes> + Send>(
        &self,
        req: Request<T>,
    ) -> http_client::Result<StreamingResponse> {
        if req.method() != http_client::Method::POST
            || !req.uri().path().ends_with("/chat/completions")
        {
            return Err(http_client::Error::Instance(
                "unexpected agent endpoint".into(),
            ));
        }
        // Core binds the endpoint and credentials, validates the service
        // terminal, and propagates failures through this bounded SSE body.
        let body = serde_json::from_slice(&req.into_body().into())
            .map_err(|error| http_client::Error::Instance(error.into()))?;
        let events = self
            .0
            .as_ref()
            .ok_or_else(|| http_client::Error::Instance("missing chat reservation".into()))?
            .stream(body)
            .map_ok(Bytes::from)
            .map_err(|error| http_client::Error::Instance(error.into()));
        Ok(Response::builder()
            .header("content-type", "text/event-stream")
            .body(Box::pin(events) as rig::http_client::sse::BoxedStream)?)
    }
}
