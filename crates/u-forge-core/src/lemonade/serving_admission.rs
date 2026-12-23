//! Admission context carried by a normalized Lemonade connection. Queue and
//! provider generations borrow or clone this context, not the other way around.

use std::sync::LazyLock;

use super::{LemonadeConnection, topology::FabricClaim};
use crate::queue::admission::FabricAdmission;

pub(crate) mod transport;

// Until serving hosts can be proven independent, every Lemonade connection in
// this process shares the same conflict table. A replacement connection must
// wait for live transports, including those draining after cancellation.
static LEMONADE_ADMISSION: LazyLock<FabricAdmission> = LazyLock::new(FabricAdmission::default);

#[cfg(test)]
pub(crate) static SHARED_OWNER_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone)]
pub(crate) struct ServingAdmission {
    owner: FabricAdmission,
    claim: FabricClaim,
}

impl std::fmt::Debug for ServingAdmission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServingAdmission").finish_non_exhaustive()
    }
}

impl LemonadeConnection {
    /// Cross the same admission boundary as a replacement load, without
    /// dispatching one. A joined producer may still have a draining transport.
    /// This is not a lease: subsequent providers still acquire normal admission.
    pub async fn wait_for_serving_drain(&self) -> crate::queue::InferenceResult<()> {
        let serving = self.serving_admission();
        let _idle = serving
            .owner()
            .admit_exclusive(serving.claim(), &crate::queue::CancellationToken::new())
            .await?;
        Ok(())
    }

    pub(crate) fn serving_admission(&self) -> ServingAdmission {
        ServingAdmission {
            owner: LEMONADE_ADMISSION.clone(),
            claim: FabricClaim::for_connection(self),
        }
    }
}

impl ServingAdmission {
    pub(super) fn with_claim(&self, claim: FabricClaim) -> Self {
        debug_assert_eq!(self.claim.server(), claim.server());
        Self {
            owner: self.owner.clone(),
            claim,
        }
    }

    pub(crate) fn owner(&self) -> &FabricAdmission {
        &self.owner
    }

    pub(crate) fn claim(&self) -> FabricClaim {
        self.claim.clone()
    }

    #[cfg(any(test, all(target_os = "linux", feature = "native-search-fixture")))]
    pub(crate) fn fixture(connection: &LemonadeConnection, owner: FabricAdmission) -> Self {
        // Keep intentionally unrecoverable fixture fences off the process owner.
        Self {
            owner,
            claim: FabricClaim::for_connection(connection),
        }
    }
}

#[cfg(test)]
mod tests {
    use futures::poll;
    use tokio::sync::oneshot;

    use super::{transport::ServiceSession, *};
    use crate::{
        lemonade::{LemonadeHttpClient, LemonadeOwnership, LemonadeTimeouts},
        queue::{CancellationToken, InferenceError},
    };

    fn connect(url: &str) -> LemonadeConnection {
        LemonadeConnection::with_credentials(
            url,
            LemonadeOwnership::External,
            None,
            None,
            LemonadeTimeouts::default(),
        )
        .unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn replacement_connections_wait_for_stop_drain_but_not_a_lost_reply() {
        let _isolated = SHARED_OWNER_TEST.lock().await;
        let connection = connect("http://localhost:8080/");
        let old = connection.serving_admission();
        assert_eq!(old.claim().server().api_base(), "http://localhost:8080/v1");
        let client = LemonadeHttpClient::from_connection(connection.into());
        let token = CancellationToken::new();
        let session = ServiceSession::generation(&old, &token).await.unwrap();
        let (sent, seen) = oneshot::channel();
        let (discarding, draining) = oneshot::channel();
        let attempt = tokio::spawn({
            let token = token.clone();
            async move {
                session
                    .request(&token, &client, |wire| async move {
                        sent.send(()).unwrap();
                        wire.discard_output.cancelled().await;
                        discarding.send(()).unwrap();
                        std::future::pending::<anyhow::Result<()>>().await
                    })
                    .await
            }
        });
        seen.await.unwrap();
        token.cancel();
        assert!(matches!(
            attempt.await.unwrap(),
            Err(InferenceError::Cancelled)
        ));
        draining.await.unwrap();

        // Even a different URL shares admission while the body is draining.
        let alias = connect("http://127.0.0.1:8081/api/v0/");
        let replacement = connect("http://localhost:8080/v1");
        let waiting = alias.wait_for_serving_drain();
        let drain = replacement.wait_for_serving_drain();
        tokio::pin!(waiting, drain);
        assert!(poll!(&mut waiting).is_pending());
        assert!(poll!(&mut drain).is_pending());
        // Paused time advances to the drain deadline. No reply or backend
        // restart ever arrives; both waiters and fresh work can proceed.
        waiting.await.unwrap();
        drain.await.unwrap();
        connect("http://localhost:8080/v1")
            .wait_for_serving_drain()
            .await
            .unwrap();
    }
}
