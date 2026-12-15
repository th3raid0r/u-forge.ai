//! Admission context carried by a normalized Lemonade connection. Queue and
//! provider generations borrow or clone this context, not the other way around.

use std::sync::LazyLock;

use super::{LemonadeConnection, topology::FabricClaim};
use crate::queue::admission::FabricAdmission;

pub(crate) mod transport;

// Until serving hosts can be proven independent, every Lemonade connection in
// this process shares the same conflict table. A strong process-lifetime owner
// also preserves uncertainty when the last client handle is dropped. Neither
// fresh credentials nor a different URL establishes a new admission domain.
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

    use super::*;
    use crate::{
        lemonade::{LemonadeOwnership, LemonadeTimeouts},
        queue::{CancellationToken, InferenceError, admission::AttemptOutcome},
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

    #[tokio::test]
    async fn replacement_connections_conflict_and_cannot_forget_a_fence() {
        let _isolated = SHARED_OWNER_TEST.lock().await;
        let old = connect("http://localhost:8080/").serving_admission();
        assert_eq!(old.claim().server().api_base(), "http://localhost:8080/v1");
        let (sent, seen) = oneshot::channel();
        let (fail, failed) = oneshot::channel();
        let attempt = tokio::spawn(async move {
            old.owner()
                .run_exclusive(old.claim(), &CancellationToken::new(), |recovery| async {
                    assert!(sent.send(recovery).is_ok());
                    failed.await.unwrap();
                    AttemptOutcome::<()>::Uncertain(InferenceError::WorkerDropped)
                })
                .await
        });
        let recovery = seen.await.unwrap();

        let token = CancellationToken::new();
        {
            // Distinct endpoint, port and API prefix; none prove physical
            // independence. Poll the contender while old work is live.
            let alias = connect("http://127.0.0.1:8081/api/v0/").serving_admission();
            let waiting = alias
                .owner()
                .run_exclusive(alias.claim(), &token, |_| async {
                    panic!("replacement must not enter while old work runs or is uncertain");
                });
            tokio::pin!(waiting);
            assert!(poll!(waiting.as_mut()).is_pending());
            let replacement = connect("http://localhost:8080/v1");
            let drain = replacement.wait_for_serving_drain();
            tokio::pin!(drain);
            assert!(poll!(drain.as_mut()).is_pending());
            fail.send(()).unwrap();
            assert!(matches!(drain.await, Err(InferenceError::FabricUncertain)));
            assert!(matches!(
                attempt.await.unwrap(),
                Err(InferenceError::WorkerDropped)
            ));
            let result: Result<(), _> = waiting.await;
            assert!(matches!(result, Err(InferenceError::FabricUncertain)));
        }

        let fresh = connect("http://localhost:8080/v1").serving_admission();
        let probe = || async {
            fresh
                .owner()
                .run_exclusive(fresh.claim(), &token, |_| async {
                    AttemptOutcome::Quiescent(Ok(()))
                })
                .await
        };
        assert!(matches!(
            probe().await,
            Err(InferenceError::FabricUncertain)
        ));
        assert!(recovery.confirm_quiescent()); // mock correlated backend proof
        assert!(probe().await.is_ok());
    }
}
