use std::future::pending;

use futures::poll;

use super::*;
use crate::lemonade::{
    LemonadeConnection, LemonadeOwnership, LemonadeTimeouts, topology::FabricClaim,
};

fn serving() -> ServingAdmission {
    let connection = LemonadeConnection::with_credentials(
        "http://unused.invalid",
        LemonadeOwnership::External,
        None,
        None,
        LemonadeTimeouts::default(),
    )
    .unwrap();
    // Isolate fixtures that deliberately hold fences. Production reconstruction
    // against the shared owner is covered in serving_admission::tests.
    ServingAdmission {
        owner: Default::default(),
        claim: FabricClaim::for_connection(&connection),
    }
}

async fn probe(serving: &ServingAdmission) -> InferenceResult<()> {
    serving
        .owner()
        .run_exclusive(serving.claim(), &CancellationToken::new(), |_| async {
            AttemptOutcome::Quiescent(Ok(()))
        })
        .await
}

#[tokio::test(start_paused = true)]
async fn cancellation_during_preparation_is_not_sent() {
    let serving = serving();
    let token = CancellationToken::new();
    let (preparing, entered) = oneshot::channel();
    let job = tokio::spawn({
        let serving = serving.clone();
        let token = token.clone();
        async move {
            serving
                .run_exclusive_transport(&token, || async move {
                    preparing.send(()).unwrap();
                    // The prepare future is still pending and no wire factory exists.
                    pending::<()>().await;
                    Ok(|_| async { panic!("pre-send cancellation must not dispatch") })
                })
                .await
        }
    });
    entered.await.unwrap();
    token.supersede();
    let result: InferenceResult<()> = job.await.unwrap();
    assert!(matches!(result, Err(InferenceError::Superseded)));
    assert!(probe(&serving).await.is_ok());
}

#[tokio::test]
async fn cancellation_between_preparation_and_dispatch_does_not_start_drain() {
    let serving = serving();
    let token = CancellationToken::new();
    let prepared_token = token.clone();
    let result: InferenceResult<()> = serving
        .run_exclusive_transport(&token, || async move {
            prepared_token.cancel();
            Ok(|_| async { panic!("an unpolled exchange must not start during cleanup") })
        })
        .await;
    assert!(matches!(result, Err(InferenceError::Cancelled)));
    assert!(probe(&serving).await.is_ok());
}

#[tokio::test(start_paused = true)]
async fn logical_cancel_returns_while_owned_drain_blocks_a_replacement() {
    let serving = serving();
    let token = CancellationToken::new();
    let (sent, on_wire) = oneshot::channel();
    let (discarding, draining) = oneshot::channel();
    let (complete, backend_terminal) = oneshot::channel();
    let job = tokio::spawn({
        let serving = serving.clone();
        let token = token.clone();
        async move {
            serving
                .run_exclusive_transport(&token, || async move {
                    Ok(|wire: OnWire| async move {
                        sent.send(()).unwrap();
                        // Model a blocked publication that only ends in drain mode.
                        wire.discard_output.cancelled().await;
                        discarding.send(()).unwrap();
                        backend_terminal.await.unwrap();
                        WireOutcome::TrustedCompletion(Ok(42))
                    })
                })
                .await
        }
    });
    on_wire.await.unwrap();
    token.cancel();
    draining.await.unwrap();
    let logical_time = tokio::time::Instant::now();
    assert!(matches!(job.await.unwrap(), Err(InferenceError::Cancelled)));
    assert_eq!(tokio::time::Instant::now(), logical_time);
    let replacement = probe(&serving);
    tokio::pin!(replacement);
    assert!(poll!(replacement.as_mut()).is_pending());
    complete.send(()).unwrap();
    assert!(replacement.await.is_ok());
}

struct TransportDrop(Option<oneshot::Sender<()>>);

impl Drop for TransportDrop {
    fn drop(&mut self) {
        let _ = self.0.take().unwrap().send(());
    }
}

#[tokio::test(start_paused = true)]
async fn receiver_drop_bounds_drain_and_stale_evidence_cannot_clear_new_fence() {
    let serving = serving();
    let (sent, on_wire) = oneshot::channel();
    let (discarding, draining) = oneshot::channel();
    let (drop_signal, mut dropped) = oneshot::channel();
    let job = tokio::spawn({
        let serving = serving.clone();
        async move {
            serving
                .run_exclusive_transport(&CancellationToken::new(), || async move {
                    Ok(|wire: OnWire| async move {
                        let _transport = TransportDrop(Some(drop_signal));
                        assert!(sent.send(wire.recovery).is_ok());
                        wire.discard_output.cancelled().await;
                        discarding.send(()).unwrap();
                        // Stopped forwarding; fake backend work is still live.
                        pending::<WireOutcome<()>>().await
                    })
                })
                .await
        }
    });
    let prior = on_wire.await.unwrap();
    job.abort();
    assert!(job.await.unwrap_err().is_cancelled());
    draining.await.unwrap();

    let replacement = probe(&serving);
    tokio::pin!(replacement);
    assert!(poll!(replacement.as_mut()).is_pending());
    assert_eq!(dropped.try_recv(), Err(oneshot::error::TryRecvError::Empty));
    tokio::time::advance(DRAIN_LIMIT).await;
    dropped.await.unwrap();
    // The bound ended the local drain; it did not release the backend claim.
    assert!(matches!(
        replacement.await,
        Err(InferenceError::FabricUncertain)
    ));
    assert!(prior.confirm_quiescent()); // late backend terminal for prior
    assert!(probe(&serving).await.is_ok());

    let (sent, on_wire) = oneshot::channel();
    let result: InferenceResult<()> = serving
        .run_exclusive_transport(&CancellationToken::new(), || async move {
            Ok(|wire: OnWire| async move {
                assert!(sent.send(wire.recovery).is_ok());
                // A proxy disconnect is not backend completion.
                WireOutcome::Uncertain(InferenceError::WorkerDropped)
            })
        })
        .await;
    assert!(matches!(result, Err(InferenceError::WorkerDropped)));
    let current = on_wire.await.unwrap();
    assert!(!prior.confirm_quiescent());
    assert!(matches!(
        probe(&serving).await,
        Err(InferenceError::FabricUncertain)
    ));
    assert!(current.confirm_quiescent());
    assert!(probe(&serving).await.is_ok());
}

#[tokio::test]
async fn a_trusted_terminal_error_releases_the_claim() {
    let serving = serving();
    let result: InferenceResult<()> = serving
        .run_exclusive_transport(&CancellationToken::new(), || async {
            Ok(|_| async {
                WireOutcome::TrustedCompletion(Err(InferenceError::provider(
                    "backend rejected request",
                )))
            })
        })
        .await;
    assert!(matches!(result, Err(InferenceError::ProviderFailed { .. })));
    assert!(probe(&serving).await.is_ok());
}
