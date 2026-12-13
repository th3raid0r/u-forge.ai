//! One HTTP/1 exchange on a fresh, preconnected socket. No general client
//! pool, DNS, proxy, redirect, replay or auth retry can enter this route.

use std::{
    net::{SocketAddr, SocketAddrV4},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, StatusCode, body::Bytes, client::conn::http1, header};
use hyper_util::rt::TokioIo;
use serde::de::DeserializeOwned;
use tokio::net::TcpStream;
use tokio_util::task::AbortOnDropHandle;

use super::{LemonadeConnection, owned_native::OwnedNative};

pub(super) struct OwnedHttp {
    pub(super) router: Arc<OwnedNative>,
    connection: Arc<LemonadeConnection>,
}

#[derive(Clone, Copy)]
pub(super) enum Credential {
    Inference,
    Admin,
}

impl Credential {
    pub(super) fn key(self, connection: &LemonadeConnection) -> Result<&str> {
        match self {
            Self::Inference => connection
                .api_key()
                .context("missing owned inference credential"),
            Self::Admin => connection
                .admin_api_key()
                .context("missing owned admin credential"),
        }
    }
}

pub(super) struct PreparedRequest {
    sender: http1::SendRequest<Full<Bytes>>,
    // Also close the socket when preparation, an armed drain, or its driver
    // is dropped; never let a detached HTTP driver keep a socket in use.
    _driver: AbortOnDropHandle<()>,
    request: Request<Full<Bytes>>,
    #[cfg(target_arch = "x86_64")]
    peer: SocketAddrV4,
}

#[cfg(target_arch = "x86_64")]
pub(super) struct OwnedStream {
    pub(super) response: hyper::Response<hyper::body::Incoming>,
    // Keep the one-shot HTTP driver alive while the route validates framing.
    _driver: AbortOnDropHandle<()>,
}

impl OwnedHttp {
    pub(super) fn new(
        router: Arc<OwnedNative>,
        connection: Arc<LemonadeConnection>,
    ) -> Result<Self> {
        ensure!(
            Arc::ptr_eq(&connection, &router.launcher.connection()),
            "staged HTTP requires the launcher's exact connection"
        );
        Credential::Inference.key(&connection)?;
        Ok(Self { router, connection })
    }

    pub(super) async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let operation = async {
            let request = PreparedRequest::connect(
                &self.connection,
                Some(&self.router),
                Method::GET,
                path,
                Vec::new(),
                Credential::Inference,
            )
            .await?;
            let value = request.success().await?;
            self.router.check_router()?;
            Ok(serde_json::from_slice(&value)?)
        };
        tokio::time::timeout(self.connection.timeouts().metadata, operation)
            .await
            .context("owned HTTP metadata timed out")?
    }
}

impl PreparedRequest {
    /// Preconnect and prove the peer while the serving reservation is still
    /// unarmed. TCP connect/accept sends no HTTP headers, body or credentials.
    pub(super) async fn connect(
        connection: &LemonadeConnection,
        router: Option<&OwnedNative>,
        method: Method,
        path: &str,
        body: Vec<u8>,
        credential: Credential,
    ) -> Result<Self> {
        Self::connect_inner(connection, router, method, path, body, credential, false).await
    }

    /// Used only for the fresh loopback listener in cross-crate agent tests.
    /// Do not relax `connect` for owned callers that lack router evidence.
    #[cfg(feature = "native-search-fixture")]
    pub(super) async fn connect_search_fixture(
        connection: &LemonadeConnection,
        method: Method,
        path: &str,
        body: Vec<u8>,
        credential: Credential,
    ) -> Result<Self> {
        Self::connect_inner(connection, None, method, path, body, credential, true).await
    }

    async fn connect_inner(
        connection: &LemonadeConnection,
        router: Option<&OwnedNative>,
        method: Method,
        path: &str,
        body: Vec<u8>,
        credential: Credential,
        fixture: bool,
    ) -> Result<Self> {
        let url = reqwest::Url::parse(&connection.api_url(path))?;
        ensure!(url.scheme() == "http" && url.host_str() == Some("127.0.0.1"));
        let address = SocketAddrV4::new(
            std::net::Ipv4Addr::LOCALHOST,
            url.port_or_known_default()
                .context("missing owned HTTP port")?,
        );
        if let Some(router) = router {
            ensure!(
                address == router.address(),
                "unexpected owned HTTP peer address"
            );
            ensure!(
                std::ptr::eq(connection, router.launcher.connection().as_ref()),
                "staged HTTP requires the launcher's exact connection"
            );
            router.check_router()?;
        } else {
            ensure!(
                cfg!(test) || fixture,
                "owned HTTP requires executing listener evidence"
            );
        }
        let key = credential.key(connection)?;
        let (peer, (sender, driver)) = tokio::time::timeout(connection.timeouts().connect, async {
            let stream = TcpStream::connect(address).await?;
            let SocketAddr::V4(peer) = stream.local_addr()? else {
                anyhow::bail!("unexpected local address for owned HTTP");
            };
            if let Some(router) = router {
                while !router.check_peer(peer)? {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
            let mut builder = http1::Builder::new();
            builder.max_headers(100);
            Ok::<_, anyhow::Error>((peer, builder.handshake(TokioIo::new(stream)).await?))
        })
        .await
        .context("owned HTTP connect/accept timed out")??;
        let driver = AbortOnDropHandle::new(tokio::spawn(async move {
            let _ = driver.await;
        }));

        let target = match url.query() {
            Some(query) => format!("{}?{query}", url.path()),
            None => url.path().to_owned(),
        };
        let mut request = Request::builder()
            .method(method)
            .uri(target)
            .header(header::HOST, address.to_string())
            .header(header::CONNECTION, "close")
            .header(header::ACCEPT_ENCODING, "identity");
        if !body.is_empty() {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        let mut value = header::HeaderValue::from_str(&format!("Bearer {key}"))
            .context("invalid owned HTTP credential")?;
        value.set_sensitive(true);
        request = request.header(header::AUTHORIZATION, value);
        #[cfg(not(target_arch = "x86_64"))]
        let _ = peer;
        Ok(Self {
            sender,
            _driver: driver,
            request: request.body(Full::new(Bytes::from(body)))?,
            #[cfg(target_arch = "x86_64")]
            peer,
        })
    }

    #[cfg(target_arch = "x86_64")]
    pub(super) fn peer(&self) -> SocketAddrV4 {
        self.peer
    }

    #[cfg(target_arch = "x86_64")]
    pub(super) async fn stream(mut self) -> Result<OwnedStream> {
        let response = self.sender.send_request(self.request).await?;
        Ok(OwnedStream {
            response,
            _driver: self._driver,
        })
    }

    pub(super) async fn success(mut self) -> Result<Bytes> {
        let response = self.sender.send_request(self.request).await?;
        let status = response.status();
        let headers = response.headers();
        let mut lengths = headers.get_all(header::CONTENT_LENGTH).iter();
        let length = lengths
            .next()
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<usize>().ok());
        let unambiguous = lengths.next().is_none()
            && !headers.contains_key(header::TRANSFER_ENCODING)
            && !headers.contains_key(header::CONTENT_ENCODING);
        // Drain even a rejected response, but do not certify it quiescent.
        let bytes = response.into_body().collect().await?.to_bytes();
        ensure!(
            status == StatusCode::OK && unambiguous && length == Some(bytes.len()),
            "unconfirmed owned HTTP terminal (status {status})"
        );
        Ok(bytes)
    }
}
