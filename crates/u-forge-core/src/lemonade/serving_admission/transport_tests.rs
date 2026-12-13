use std::future::pending;

use futures::poll;

use super::*;
use crate::lemonade::{
    LemonadeConnection, LemonadeOwnership, LemonadeTimeouts, topology::FabricClaim,
};
use crate::queue::admission::AttemptOutcome;

fn dispatch_ready<D>(dispatch: D) -> std::future::Ready<InferenceResult<D>> {
    std::future::ready(Ok(dispatch))
}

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
                    Ok(dispatch_ready(|_| async {
                        panic!("pre-send cancellation must not dispatch")
                    }))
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
    let ready_token = token.clone();
    let result: InferenceResult<()> = serving
        .run_exclusive_transport(&token, || async move {
            Ok(async move {
                // Select already polled cancellation. The dispatch gate must
                // still see cancellation by the time readiness yields the factory.
                ready_token.cancel();
                Ok(|_| -> std::future::Ready<WireOutcome<()>> {
                    panic!("an ineligible dispatch factory must not be called")
                })
            })
        })
        .await;
    assert!(matches!(result, Err(InferenceError::Cancelled)));
    assert!(probe(&serving).await.is_ok());
}

#[tokio::test]
async fn cancellation_cannot_send_after_local_readiness_opens() {
    let serving = serving();
    let token = CancellationToken::new();
    let (waiting, waiting_for_send) = oneshot::channel();
    let (ready, send_ready) = oneshot::channel();
    let (sent, mut on_wire) = oneshot::channel();
    let job = tokio::spawn({
        let serving = serving.clone();
        let token = token.clone();
        async move {
            serving
                .run_exclusive_transport(&token, || async move {
                    // This is the exchange's local send-readiness barrier,
                    // after prepare. It does not hand off a dispatch factory yet.
                    Ok(async move {
                        waiting.send(()).unwrap();
                        send_ready.await.unwrap();
                        Ok(|_: OnWire| async move {
                            sent.send(()).unwrap();
                            WireOutcome::TrustedCompletion(Ok(()))
                        })
                    })
                })
                .await
        }
    });
    waiting_for_send.await.unwrap();
    token.cancel();
    assert!(matches!(job.await.unwrap(), Err(InferenceError::Cancelled)));
    // Open the first-send barrier only after observing logical cancellation.
    // A correct driver might already have dropped the readiness receiver.
    let _ = ready.send(());
    assert!(probe(&serving).await.is_ok());
    assert_eq!(
        on_wire.try_recv(),
        Err(oneshot::error::TryRecvError::Closed)
    );
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
async fn close_at_ready_boundary(after_load: bool) {
    let serving = serving();
    let gate = AdmissionGate::default();
    let result: InferenceResult<()> = serving
        .run_owned_exclusive_on(
            &tokio::runtime::Handle::current(),
            gate.clone(),
            &CancellationToken::new(),
            move |session| {
                Box::pin(async move {
                    if after_load {
                        session
                            .exchange(|_| async { WireOutcome::TrustedCompletion(Ok(())) })
                            .await?;
                    }
                    session.prepare(std::future::ready(Ok(()))).await?;
                    // Close on another thread after readiness and the last
                    // open observation, but before the POST arm.
                    gate.check_open()?;
                    std::thread::spawn(move || gate.close()).join().unwrap();
                    session
                        .exchange(|_| -> std::future::Ready<WireOutcome<()>> {
                            panic!("closure must keep this POST's factory uncalled")
                        })
                        .await
                })
            },
        )
        .await;
    assert!(matches!(result, Err(InferenceError::FabricUncertain)));
    assert!(
        probe(&serving).await.is_ok(),
        "an unarmed POST cannot fence"
    );
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[tokio::test]
async fn vulkan_ingress_close_before_load_arm() {
    close_at_ready_boundary(false).await;
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[tokio::test]
async fn vulkan_ingress_close_before_chat_arm_after_a_settled_load() {
    close_at_ready_boundary(true).await;
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[tokio::test]
async fn vulkan_ingress_close_after_arm_preserves_the_exchange() {
    let serving = serving();
    let gate = AdmissionGate::default();
    let (armed, on_wire) = oneshot::channel();
    let (release, terminal) = oneshot::channel();
    let token = CancellationToken::new();
    let executor = tokio::runtime::Handle::current();
    let mut job =
        Box::pin(
            serving.run_owned_exclusive_on(&executor, gate.clone(), &token, |session| {
                Box::pin(async move {
                    session
                        .exchange(|wire| async move {
                            armed.send(()).unwrap();
                            terminal.await.unwrap();
                            assert!(
                                !wire.discard_output.is_cancelled(),
                                "close is not caller cancellation"
                            );
                            WireOutcome::TrustedCompletion(Ok(()))
                        })
                        .await
                })
            }),
        );
    assert!(poll!(&mut job).is_pending());
    on_wire.await.unwrap();
    gate.close();
    let mut contender = Box::pin(probe(&serving));
    assert!(poll!(&mut contender).is_pending());
    release.send(()).unwrap();
    job.await.unwrap();
    assert!(contender.await.is_ok());
}

#[tokio::test]
async fn preparation_panic_releases_a_reserved_claim() {
    let serving = serving();
    let (preparing, entered) = oneshot::channel();
    let (unwind, panic_now) = oneshot::channel();
    let job = tokio::spawn({
        let serving = serving.clone();
        async move {
            let result: InferenceResult<()> = serving
                .run_exclusive_transport(&CancellationToken::new(), || async move {
                    preparing.send(()).unwrap();
                    if panic_now.await.is_ok() {
                        panic!("panic during preparation");
                    }
                    Ok(dispatch_ready(|_| async {
                        panic!("preparation must not dispatch")
                    }))
                })
                .await;
            result
        }
    });
    entered.await.unwrap();
    let replacement = probe(&serving);
    tokio::pin!(replacement);
    assert!(poll!(replacement.as_mut()).is_pending());
    unwind.send(()).unwrap();
    assert!(matches!(
        job.await.unwrap(),
        Err(InferenceError::WorkerDropped)
    ));
    assert!(replacement.await.is_ok());
}

#[test]
fn runtime_drop_during_preparation_releases_a_reserved_claim() {
    let serving = serving();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let (preparing, entered) = oneshot::channel();
    let job = runtime.spawn({
        let serving = serving.clone();
        async move {
            let result: InferenceResult<()> = serving
                .run_exclusive_transport(&CancellationToken::new(), || async move {
                    preparing.send(()).unwrap();
                    pending::<()>().await;
                    Ok(dispatch_ready(|_| async {
                        panic!("preparation must not dispatch")
                    }))
                })
                .await;
            result
        }
    });
    runtime.block_on(entered).unwrap();
    let replacement = probe(&serving);
    tokio::pin!(replacement);
    runtime.block_on(async { assert!(poll!(replacement.as_mut()).is_pending()) });
    drop(runtime);

    let fresh_runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    fresh_runtime.block_on(async {
        assert!(job.await.unwrap_err().is_cancelled());
        assert!(replacement.await.is_ok());
    });
}

async fn cannot_enter_provider(serving: &ServingAdmission) -> InferenceResult<()> {
    serving
        .owner()
        .run_exclusive(serving.claim(), &CancellationToken::new(), |_| async {
            panic!("a possibly-sent attempt must fence before competing provider entry")
        })
        .await
}

#[tokio::test]
async fn panic_after_dispatch_fences_before_provider_entry() {
    let serving = serving();
    let (sent, on_wire) = oneshot::channel();
    let (unwind, panic_now) = oneshot::channel();
    let job = tokio::spawn({
        let serving = serving.clone();
        async move {
            let result: InferenceResult<()> = serving
                .run_exclusive_transport(&CancellationToken::new(), || async move {
                    Ok(dispatch_ready(|wire: OnWire| {
                        // An opaque adapter can dispatch in its factory, before
                        // the first poll of its returned exchange.
                        assert!(sent.send(wire.recovery).is_ok());
                        async move {
                            panic_now.await.unwrap();
                            panic!("panic after dispatch")
                        }
                    }))
                })
                .await;
            result
        }
    });
    let recovery = on_wire.await.unwrap();
    assert!(!recovery.confirm_quiescent()); // evidence before fencing is not a reset
    let replacement = cannot_enter_provider(&serving);
    tokio::pin!(replacement);
    assert!(poll!(replacement.as_mut()).is_pending());
    unwind.send(()).unwrap();
    assert!(matches!(
        job.await.unwrap(),
        Err(InferenceError::WorkerDropped)
    ));
    assert!(matches!(
        replacement.await,
        Err(InferenceError::FabricUncertain)
    ));
    assert!(recovery.confirm_quiescent()); // correlated mock evidence
    assert!(probe(&serving).await.is_ok());
}

#[test]
fn runtime_drop_after_dispatch_fences_before_provider_entry() {
    let serving = serving();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let (sent, on_wire) = oneshot::channel();
    let job = runtime.spawn({
        let serving = serving.clone();
        async move {
            serving
                .run_exclusive_transport(&CancellationToken::new(), || async move {
                    Ok(dispatch_ready(|wire: OnWire| async move {
                        assert!(sent.send(wire.recovery).is_ok());
                        pending::<WireOutcome<()>>().await
                    }))
                })
                .await
        }
    });
    let recovery = runtime.block_on(on_wire).unwrap();
    let replacement = cannot_enter_provider(&serving);
    tokio::pin!(replacement);
    runtime.block_on(async { assert!(poll!(replacement.as_mut()).is_pending()) });
    drop(runtime);

    let fresh_runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    fresh_runtime.block_on(async {
        assert!(job.await.unwrap_err().is_cancelled());
        assert!(matches!(
            replacement.await,
            Err(InferenceError::FabricUncertain)
        ));
        assert!(recovery.confirm_quiescent());
        assert!(probe(&serving).await.is_ok());
    });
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
                    Ok(dispatch_ready(|wire: OnWire| async move {
                        sent.send(()).unwrap();
                        // Model a blocked publication that only ends in drain mode.
                        wire.discard_output.cancelled().await;
                        discarding.send(()).unwrap();
                        backend_terminal.await.unwrap();
                        WireOutcome::TrustedCompletion(Ok(42))
                    }))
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
                    Ok(dispatch_ready(|wire: OnWire| async move {
                        let _transport = TransportDrop(Some(drop_signal));
                        assert!(sent.send(wire.recovery).is_ok());
                        wire.discard_output.cancelled().await;
                        discarding.send(()).unwrap();
                        // Stopped forwarding; fake backend work is still live.
                        pending::<WireOutcome<()>>().await
                    }))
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
            Ok(dispatch_ready(|wire: OnWire| async move {
                assert!(sent.send(wire.recovery).is_ok());
                // A proxy disconnect is not backend completion.
                WireOutcome::Uncertain(InferenceError::WorkerDropped)
            }))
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
            Ok(dispatch_ready(|_| async {
                WireOutcome::TrustedCompletion(Err(InferenceError::provider(
                    "backend rejected request",
                )))
            }))
        })
        .await;
    assert!(matches!(result, Err(InferenceError::ProviderFailed { .. })));
    assert!(probe(&serving).await.is_ok());
}
