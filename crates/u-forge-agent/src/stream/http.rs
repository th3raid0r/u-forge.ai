use rig::http_client as http;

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
