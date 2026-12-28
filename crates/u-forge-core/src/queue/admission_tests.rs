use std::{
    cell::Cell,
    future::pending,
    sync::atomic::{AtomicUsize, Ordering},
    task::{Context, Wake, Waker},
};

use futures::poll;
use tokio::sync::oneshot;

use super::*;
use crate::lemonade::{
    LemonadeServerCatalog,
    topology::{AdapterId, MemoryFabric, PhysicalFabricId},
};

fn claim(host: &str) -> FabricClaim {
    LemonadeServerCatalog {
        base_url: format!("https://{host}.example/v1"),
        ..Default::default()
    }
    .topology()
    .exclusive_claim()
}

fn verified(ids: &[&str]) -> Claims {
    let server = claim("fixture").server().clone();
    Claims::Verified(
        ids.iter()
            .map(|id| PhysicalFabricId {
                server: server.clone(),
                memory: MemoryFabric::DedicatedVram(AdapterId::PciBus((*id).into())),
            })
            .collect(),
    )
}

#[tokio::test]
async fn only_current_stream_can_open_the_retained_budget() {
    let owner = FabricAdmission::default();
    let mut chat = owner
        .admit_generation(claim("chat"), &CancellationToken::new())
        .await
        .unwrap();
    let id = chat.0.id;
    let charge = |ms| {
        owner
            .0
            .state
            .lock()
            .active
            .get_mut(&id)
            .unwrap()
            .charge(Duration::from_millis(ms))
    };
    let (turn, first) = chat.begin_dispatch().unwrap();
    assert!(!charge(1));
    first.streaming(Some("chat"));
    assert!(!charge(0));
    assert!(!charge(26));
    assert!(charge(25));
    first.streaming(None);
    assert!(!charge(1));
    turn.confirm_chat_terminal();
    drop(chat.try_awaited_chat_search().unwrap());
    let (turn, second) = chat.begin_dispatch().unwrap();
    first.streaming(Some("chat"));
    assert!(!charge(1));
    second.streaming(Some("chat"));
    assert!(charge(25));
    assert!(!charge(1));
    turn.confirm_quiescent();
}

fn semantic_shape() -> SearchShape {
    SearchShape {
        stage: SearchStage::Semantic,
        profile: crate::lemonade::LoadedProfileKey {
            model_id: "embed".into(),
            checkpoint: Some("weights".into()),
            recipe: "flm".into(),
            backend: None,
            device: Some("npu".into()),
            load_options: Default::default(),
            reasoning: None,
        },
        query_bytes: 32,
        documents: 0,
        document_bytes: 0,
    }
}

#[tokio::test]
async fn burst_grant_is_atomic_revocable_and_stays_charged_during_drain() {
    let owner = FabricAdmission::default();
    let token = CancellationToken::new();
    let mut chat = owner
        .admit_generation(claim("shared"), &token)
        .await
        .unwrap();
    let (turn, wire) = chat.begin_dispatch().unwrap();
    let stage = |name: &'static str, shape| {
        owner.admit_search_stage(claim(name), SearchAdmission::Immediate, shape, &token)
    };
    let estimate = WarmEstimate {
        envelope: semantic_shape(),
        added_stall: Duration::from_millis(25),
        expires: Instant::now() + Duration::from_secs(30),
        invalidated: CancellationToken::new(),
    };
    let snapshot = || owner.streaming_turn(&claim("shared"), "chat");
    let bind = |estimate| snapshot().is_some_and(|turn| turn.bind_estimates(vec![estimate]));
    assert!(!bind(estimate.clone()));
    wire.streaming(Some("chat"));
    assert!(bind(estimate.clone()));
    let old = snapshot().unwrap();
    assert!(stage("alias", semantic_shape()).await.is_err());
    assert!(
        stage(
            "shared",
            SearchShape {
                query_bytes: 33,
                ..semantic_shape()
            }
        )
        .await
        .is_err()
    );
    let mut first = stage("shared", semantic_shape()).await.unwrap();
    assert!(stage("shared", semantic_shape()).await.is_err());
    estimate.invalidated.cancel();
    assert!(matches!(
        first.begin_dispatch(),
        Err(InferenceError::FabricBusy)
    ));
    drop(first);
    assert!(bind(WarmEstimate {
        invalidated: CancellationToken::new(),
        ..estimate
    }));
    let mut second = stage("shared", semantic_shape()).await.unwrap();
    let (post, _) = second.begin_dispatch().unwrap();
    turn.confirm_quiescent();
    assert!(poll!(Box::pin(chat.wait_for_burst())).is_pending());
    post.confirm_quiescent();
    assert!(second.begin_dispatch().is_err());
    drop(second);
    chat.wait_for_burst().await.unwrap();
    let (next, wire) = chat.begin_dispatch().unwrap();
    wire.streaming(Some("chat"));
    assert!(!old.bind_estimates(vec![]));
    assert!(bind(WarmEstimate {
        envelope: semantic_shape(),
        added_stall: Duration::from_millis(1),
        expires: Instant::now() + Duration::from_secs(30),
        invalidated: CancellationToken::new()
    }));
    assert!(stage("shared", semantic_shape()).await.is_err());
    next.confirm_quiescent();
}

fn done() -> AttemptOutcome<()> {
    AttemptOutcome::Quiescent(Ok(()))
}

fn provider_error() -> InferenceError {
    InferenceError::provider("test failure")
}

fn fence_count(owner: &FabricAdmission) -> usize {
    owner
        .0
        .state
        .lock()
        .active
        .values()
        .filter(|entry| matches!(entry.activity, Activity::Fenced(_)))
        .count()
}

#[derive(Default)]
struct Probe {
    entries: Cell<usize>,
    active: Cell<usize>,
    peak: Cell<usize>,
}

impl Probe {
    async fn serve(&self, release: oneshot::Receiver<()>) -> AttemptOutcome<()> {
        let _entry = self.enter();
        release.await.unwrap();
        done()
    }

    fn enter(&self) -> impl Drop + '_ {
        struct Entry<'a>(&'a Cell<usize>);
        impl Drop for Entry<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get() - 1);
            }
        }
        self.entries.set(self.entries.get() + 1);
        self.active.set(self.active.get() + 1);
        self.peak.set(self.peak.get().max(self.active.get()));
        Entry(&self.active)
    }
}

#[tokio::test]
async fn generations_and_endpoint_aliases_share_actual_execution_exclusion() {
    let owner = FabricAdmission::default();
    let replacement = owner.clone();
    let token = CancellationToken::new();
    let probe = Probe::default();
    let mut chat = owner
        .reserve_generation(claim("old"), &token)
        .await
        .unwrap();
    let (end_chat, chat_gate) = oneshot::channel();
    let mut turn = Box::pin(chat.run_turn(|_| probe.serve(chat_gate)));
    assert!(poll!(turn.as_mut()).is_pending());
    assert_eq!(probe.entries.get(), 1);

    let (end_bulk, bulk_gate) = oneshot::channel();
    let mut bulk_gate = Some(bulk_gate);
    let mut bulk = Box::pin(replacement.run_bulk_embedding(claim("new"), &token, |_| {
        probe.serve(bulk_gate.take().unwrap())
    }));
    assert!(poll!(bulk.as_mut()).is_pending());
    assert_eq!(probe.entries.get(), 1);
    end_chat.send(()).unwrap();
    turn.await.unwrap();
    assert!(
        poll!(bulk.as_mut()).is_pending(),
        "paused is still reserved"
    );
    assert_eq!(probe.active.get(), 0);
    drop(chat);
    assert!(poll!(bulk.as_mut()).is_pending());
    assert_eq!(probe.entries.get(), 2);
    end_bulk.send(()).unwrap();
    bulk.await.unwrap();
    assert_eq!(probe.peak.get(), 1);
    assert_eq!(probe.active.get(), 0);
}

#[tokio::test]
async fn ingress_close_removes_a_queued_waiter_without_granting_it() {
    // Both wake orders: close while the incumbent remains reserved, and
    // close with the incumbent already released before the next grant poll.
    for release_before_poll in [false, true] {
        let owner = FabricAdmission::default();
        let token = CancellationToken::new();
        let gate = AdmissionGate::default();
        let mut incumbent = Some(
            owner
                .admit_exclusive(claim("incumbent"), &token)
                .await
                .unwrap(),
        );
        let mut queued =
            Box::pin(owner.admit_exclusive_with_gate(claim("queued"), &token, Some(&gate)));
        assert!(poll!(&mut queued).is_pending());
        assert_eq!(owner.pending_count(), 1);
        gate.close();
        if release_before_poll {
            drop(incumbent.take());
        }
        assert!(matches!(
            poll!(&mut queued),
            std::task::Poll::Ready(Err(InferenceError::FabricUncertain))
        ));
        assert_eq!(owner.pending_count(), 0);
        assert_eq!(
            owner.0.state.lock().active.len(),
            usize::from(incumbent.is_some())
        );
        drop(incumbent);
        assert!(poll!(Box::pin(owner.admit_exclusive(claim("other"), &token))).is_ready());
    }
}

#[tokio::test]
async fn ingress_grant_that_wins_before_close_stays_owned() {
    let owner = FabricAdmission::default();
    let token = CancellationToken::new();
    let gate = AdmissionGate::default();
    let incumbent = owner
        .admit_exclusive(claim("incumbent"), &token)
        .await
        .unwrap();
    let mut queued =
        Box::pin(owner.admit_exclusive_with_gate(claim("queued"), &token, Some(&gate)));
    assert!(poll!(&mut queued).is_pending());
    drop(incumbent);
    let granted = queued.await.unwrap();
    gate.close();
    let mut other = Box::pin(owner.admit_exclusive(claim("other"), &token));
    assert!(poll!(&mut other).is_pending());
    drop(granted);
    assert!(matches!(poll!(&mut other), std::task::Poll::Ready(Ok(_))));
}

#[tokio::test]
async fn ordinary_search_borrows_only_while_its_exact_parent_is_paused() {
    let owner = FabricAdmission::default();
    let token = CancellationToken::new();
    let parent = Arc::new(tokio::sync::Mutex::new(
        owner.admit_generation(claim("chat"), &token).await.unwrap(),
    ));
    let stage = || {
        owner.admit_embedding(
            claim("retrieval"),
            EmbeddingOrigin::Search(SearchPolicy {
                parent: Some(Arc::downgrade(&parent)),
                ..SearchPolicy::UNBOUND
            }),
            &token,
        )
    };
    assert!(matches!(stage().await, Err(InferenceError::FabricBusy)));
    parent.lock().await.set_chat_paused(true).unwrap();
    let mut bulk = Box::pin(owner.admit_embedding(claim("bulk"), EmbeddingOrigin::Bulk, &token));
    assert!(poll!(bulk.as_mut()).is_pending());
    for _ in 0..2 {
        let mut child = stage().await.unwrap();
        let (request, _) = child.begin_dispatch().unwrap();
        assert!(parent.try_lock().is_err());
        assert!(matches!(stage().await, Err(InferenceError::FabricBusy)));
        request.confirm_quiescent();
        drop(child);
        assert!(poll!(bulk.as_mut()).is_pending());
    }
    parent.lock().await.set_chat_paused(false).unwrap();
    assert!(matches!(stage().await, Err(InferenceError::FabricBusy)));
    drop(parent);
    assert!(poll!(bulk.as_mut()).is_ready());
}

#[tokio::test]
async fn owned_child_requires_a_chat_terminal_and_keeps_bulk_reserved() {
    let owner = FabricAdmission::default();
    let token = CancellationToken::new();
    let mut parent = owner.admit_exclusive(claim("chat"), &token).await.unwrap();
    parent.begin_dispatch().unwrap().0.confirm_quiescent();
    assert!(matches!(
        parent.try_awaited_chat_search(),
        Err(InferenceError::FabricBusy)
    ));

    let (turn, _) = parent.begin_dispatch().unwrap();
    let mut bulk = Box::pin(owner.admit_embedding(claim("bulk"), EmbeddingOrigin::Bulk, &token));
    assert!(poll!(bulk.as_mut()).is_pending());
    turn.confirm_chat_terminal();

    let mut child = parent.try_awaited_chat_search().unwrap();
    let (request, _) = child.attempt().begin_dispatch().unwrap();
    assert!(poll!(bulk.as_mut()).is_pending());
    request.confirm_quiescent();
    drop(child);
    assert!(poll!(bulk.as_mut()).is_pending());
    assert!(matches!(
        parent.try_awaited_chat_search(),
        Err(InferenceError::FabricBusy)
    ));
    parent.begin_dispatch().unwrap().0.confirm_chat_terminal();
    drop(parent);
    assert!(poll!(bulk.as_mut()).is_ready());
}

#[tokio::test]
async fn atomic_union_and_disjoint_execution_with_unknown_as_wildcard() {
    let owner = FabricAdmission::default();
    let token = CancellationToken::new();
    let probe = Probe::default();
    let (end_a, gate_a) = oneshot::channel();
    let mut a = Box::pin(owner.run(verified(&["a"]), Work::Exclusive, &token, |_| {
        probe.serve(gate_a)
    }));
    assert!(poll!(a.as_mut()).is_pending());
    let (end_union, gate_union) = oneshot::channel();
    let mut union = Box::pin(
        owner.run(verified(&["b", "a"]), Work::Exclusive, &token, |_| {
            probe.serve(gate_union)
        }),
    );
    assert!(poll!(union.as_mut()).is_pending());
    assert_eq!(
        owner.0.state.lock().active.len(),
        1,
        "no partial reservation"
    );

    let (end_c, gate_c) = oneshot::channel();
    let mut c = Box::pin(owner.run(verified(&["c"]), Work::Exclusive, &token, |_| {
        probe.serve(gate_c)
    }));
    assert!(poll!(c.as_mut()).is_pending());
    assert_eq!((probe.entries.get(), probe.active.get()), (2, 2));
    end_a.send(()).unwrap();
    a.await.unwrap();
    assert!(poll!(union.as_mut()).is_pending());
    assert_eq!((probe.entries.get(), probe.active.get()), (3, 2));

    let b_entered = Cell::new(false);
    let mut b = Box::pin(
        owner.run(verified(&["b"]), Work::Exclusive, &token, |_| async {
            b_entered.set(true);
            done()
        }),
    );
    assert!(poll!(b.as_mut()).is_pending());
    assert!(!b_entered.get());
    let mut unknown = Box::pin(owner.run_exclusive(claim("unknown"), &token, |_| async { done() }));
    assert!(poll!(unknown.as_mut()).is_pending());
    end_union.send(()).unwrap();
    union.await.unwrap();
    b.await.unwrap();
    assert!(b_entered.get());
    assert!(
        poll!(unknown.as_mut()).is_pending(),
        "unknown also conflicts with c"
    );
    end_c.send(()).unwrap();
    c.await.unwrap();
    unknown.await.unwrap();
    assert_eq!(probe.peak.get(), 2);
}

#[tokio::test]
async fn uncalibrated_search_times_out_only_while_queued_and_never_enters() {
    let owner = FabricAdmission::default();
    let token = CancellationToken::new();
    let mut chat = owner
        .reserve_generation(claim("chat"), &token)
        .await
        .unwrap();
    let probe = Probe::default();
    let (end, gate) = oneshot::channel();
    let mut turn = Box::pin(chat.run_turn(|_| probe.serve(gate)));
    assert!(poll!(turn.as_mut()).is_pending());
    let result = owner
        .run_user_search(claim("search"), &token, |_| async {
            panic!("conflicting uncalibrated search must not enter")
        })
        .await;
    assert!(matches!(
        result,
        Err::<(), _>(InferenceError::TimedOut {
            class: TimeoutClass::QueueWait
        })
    ));
    assert_eq!(probe.active.get(), 1);
    end.send(()).unwrap();
    turn.await.unwrap();
    drop(chat);
    let (end_search, search_gate) = oneshot::channel();
    let mut search =
        Box::pin(owner.run_user_search(claim("search"), &token, |_| probe.serve(search_gate)));
    assert!(poll!(search.as_mut()).is_pending());
    assert_eq!(probe.active.get(), 1);
    tokio::time::sleep(SEARCH_WAIT).await;
    assert!(
        poll!(search.as_mut()).is_pending(),
        "queue wait limit is not a provider timeout"
    );
    end_search.send(()).unwrap();
    search.await.unwrap();
}

#[tokio::test]
async fn pending_cancellation_and_drop_never_enter_or_fence() {
    let owner = FabricAdmission::default();
    let live = CancellationToken::new();
    let cancelled = CancellationToken::new();
    let hold = owner
        .reserve_generation(claim("chat"), &live)
        .await
        .unwrap();
    let never = |_| async { panic!("pending provider entered") };
    let mut first = Box::pin(owner.run_exclusive::<(), _>(claim("first"), &live, never));
    let mut next = Box::pin(owner.run_exclusive::<(), _>(claim("next"), &cancelled, never));
    assert!(poll!(first.as_mut()).is_pending());
    assert!(poll!(next.as_mut()).is_pending());
    drop(first);
    cancelled.supersede();
    assert!(matches!(next.await, Err(InferenceError::Superseded)));
    drop(hold);
    assert!(owner.0.state.lock().waiting.is_empty());
    assert_eq!(fence_count(&owner), 0);
    owner
        .run_exclusive(claim("peer"), &live, |_| async { done() })
        .await
        .unwrap();
}

#[tokio::test]
async fn cancellation_drop_and_explicit_uncertainty_fence_before_release() {
    let owner = FabricAdmission::default();
    let replacement = owner.clone();
    let live = CancellationToken::new();
    let interrupted = CancellationToken::new();
    let sent = Cell::new(None);
    let provider = |recovery| {
        sent.set(Some(recovery));
        pending::<AttemptOutcome<()>>()
    };
    let mut inflight = Box::pin(owner.run_exclusive(claim("old"), &interrupted, provider));
    assert!(poll!(inflight.as_mut()).is_pending());
    let stale = sent.take().unwrap();
    assert!(!stale.confirm_quiescent(), "cannot clear a running attempt");
    let mut contender = Box::pin(replacement.run_exclusive::<(), _>(
        claim("new"),
        &live,
        |_| async { panic!("uncertain backend still holds the fabric") },
    ));
    assert!(poll!(contender.as_mut()).is_pending());
    interrupted.time_out(TimeoutClass::FirstToken);
    assert!(matches!(
        inflight.await,
        Err(InferenceError::TimedOut {
            class: TimeoutClass::FirstToken
        })
    ));
    assert!(matches!(
        contender.await,
        Err(InferenceError::FabricUncertain)
    ));
    assert!(stale.confirm_quiescent());

    let mut dropped = Box::pin(replacement.run_exclusive(claim("old"), &live, provider));
    assert!(poll!(dropped.as_mut()).is_pending());
    let recovery = sent.take().unwrap();
    drop(dropped);
    assert!(
        !stale.confirm_quiescent(),
        "cannot clear a later attempt on the same scope"
    );
    assert!(matches!(
        owner
            .run_exclusive::<(), _>(claim("new"), &live, |_| async {
                panic!("the newer fence still blocks provider entry")
            })
            .await,
        Err(InferenceError::FabricUncertain)
    ));
    assert!(recovery.confirm_quiescent());
    assert_eq!(fence_count(&owner), 0);

    assert!(matches!(
        owner
            .run_exclusive::<(), _>(claim("old"), &live, |recovery| async {
                sent.set(Some(recovery));
                AttemptOutcome::Uncertain(provider_error())
            })
            .await,
        Err(InferenceError::ProviderFailed { .. })
    ));
    assert!(sent.take().unwrap().confirm_quiescent());
    assert_eq!(fence_count(&owner), 0);
}

#[tokio::test]
async fn paused_chat_lends_to_awaited_tool_not_to_bulk_and_uncertainty_blocks_resume() {
    let owner = FabricAdmission::default();
    let token = CancellationToken::new();
    let mut chat = owner
        .reserve_generation(claim("chat"), &token)
        .await
        .unwrap();
    assert!(matches!(
        chat.run_awaited_search::<(), _>(claim("tool"), |_| async {
            panic!("no confirmed turn boundary")
        })
        .await,
        Err(InferenceError::FabricBusy)
    ));
    chat.run_turn(|_| async { done() }).await.unwrap();
    let mut bulk = Box::pin(owner.run_bulk_embedding(claim("bulk"), &token, |_| async { done() }));
    assert!(poll!(bulk.as_mut()).is_pending());
    let probe = Probe::default();
    let (end_tool, gate) = oneshot::channel();
    let mut tool = Box::pin(chat.run_awaited_search(claim("tool"), |_| probe.serve(gate)));
    assert!(poll!(tool.as_mut()).is_pending());
    assert_eq!(probe.active.get(), 1);
    assert!(poll!(bulk.as_mut()).is_pending());
    end_tool.send(()).unwrap();
    tool.await.unwrap();
    assert!(poll!(bulk.as_mut()).is_pending());
    chat.run_turn(|_| async { done() }).await.unwrap();

    let sent = Cell::new(None);
    let mut dropped_tool = Box::pin(chat.run_awaited_search(claim("tool"), |recovery| {
        sent.set(Some(recovery));
        pending::<AttemptOutcome<()>>()
    }));
    assert!(poll!(dropped_tool.as_mut()).is_pending());
    drop(dropped_tool);
    assert!(matches!(
        chat.run_turn::<(), _>(|_| async { panic!("tool may still be running") })
            .await,
        Err(InferenceError::FabricUncertain)
    ));
    assert!(matches!(bulk.await, Err(InferenceError::FabricUncertain)));

    assert!(sent.take().unwrap().confirm_quiescent());
    let (end_bulk, gate) = oneshot::channel();
    let mut gate = Some(gate);
    let mut bulk = Box::pin(
        owner.run_bulk_embedding(claim("bulk"), &token, |_| probe.serve(gate.take().unwrap())),
    );
    assert!(
        poll!(bulk.as_mut()).is_pending(),
        "clearing the child retains the parent"
    );
    chat.run_turn(|_| async {
        let _entry = probe.enter();
        done()
    })
    .await
    .unwrap();
    assert_eq!(
        probe.entries.get(),
        2,
        "same parent can resume provider work"
    );
    assert!(poll!(bulk.as_mut()).is_pending());
    drop(chat);
    assert!(poll!(bulk.as_mut()).is_pending());
    assert_eq!(probe.active.get(), 1, "bulk enters after parent release");
    end_bulk.send(()).unwrap();
    bulk.await.unwrap();
}

#[tokio::test]
async fn clearing_turn_fence_requires_a_new_generation_reservation() {
    let owner = FabricAdmission::default();
    let token = CancellationToken::new();
    let mut chat = owner
        .reserve_generation(claim("chat"), &token)
        .await
        .unwrap();
    let sent = Cell::new(None);
    chat.run_turn(|recovery| async {
        sent.set(Some(recovery));
        done()
    })
    .await
    .unwrap();
    let stale = sent.take().unwrap();
    let mut dropped_turn = Box::pin(chat.run_turn(|recovery| {
        sent.set(Some(recovery));
        pending::<AttemptOutcome<()>>()
    }));
    assert!(poll!(dropped_turn.as_mut()).is_pending());
    drop(dropped_turn);
    assert!(
        !stale.confirm_quiescent(),
        "an earlier turn cannot clear a later turn on the same reservation"
    );
    assert!(matches!(
        owner.reserve_generation(claim("replacement"), &token).await,
        Err(InferenceError::FabricUncertain)
    ));

    assert!(sent.take().unwrap().confirm_quiescent());
    assert!(matches!(
        chat.run_turn::<(), _>(|_| async { panic!("the cleared reservation cannot resume") })
            .await,
        Err(InferenceError::FabricUncertain)
    ));
    assert!(matches!(
        chat.run_awaited_search::<(), _>(claim("tool"), |_| async {
            panic!("the cleared reservation cannot lend")
        })
        .await,
        Err(InferenceError::FabricUncertain)
    ));

    let mut fresh = owner
        .reserve_generation(claim("replacement"), &token)
        .await
        .unwrap();
    drop(chat);
    let probe = Probe::default();
    let (release, gate) = oneshot::channel();
    let mut fresh_turn = Box::pin(fresh.run_turn(|_| probe.serve(gate)));
    assert!(poll!(fresh_turn.as_mut()).is_pending());
    assert_eq!(
        probe.active.get(),
        1,
        "new reservation lets the provider enter"
    );
    release.send(()).unwrap();
    fresh_turn.await.unwrap();
}

#[tokio::test]
async fn paused_chat_cannot_lend_an_unrelated_busy_fabric() {
    let owner = FabricAdmission::default();
    let token = CancellationToken::new();
    let mut parent = owner.reserve(verified(&["a"]), &token).await.unwrap();
    parent.run_turn(|_| async { done() }).await.unwrap();
    let probe = Probe::default();
    let (end, gate) = oneshot::channel();
    let mut unrelated_chat = owner.reserve(verified(&["b"]), &token).await.unwrap();
    let mut other = Box::pin(unrelated_chat.run_turn(|_| probe.serve(gate)));
    assert!(poll!(other.as_mut()).is_pending());
    assert_eq!(probe.active.get(), 1);
    assert!(matches!(
        parent
            .run_child::<(), _>(verified(&["a", "b"]), |_| async {
                panic!("child would overlap an unrelated active stream")
            })
            .await,
        Err(InferenceError::FabricBusy)
    ));
    parent
        .run_child(verified(&["a"]), |_| async { done() })
        .await
        .unwrap();
    end.send(()).unwrap();
    other.await.unwrap();
}

#[tokio::test]
async fn one_generation_handoff_then_conflicting_bulk_progresses() {
    let owner = FabricAdmission::default();
    let token = CancellationToken::new();
    let probe = Probe::default();
    let (end_current, current_gate) = oneshot::channel();
    let mut current =
        Box::pin(owner.run_exclusive(claim("held"), &token, |_| probe.serve(current_gate)));
    assert!(poll!(current.as_mut()).is_pending());
    let (end_bulk, bulk_gate) = oneshot::channel();
    let mut bulk_gate = Some(bulk_gate);
    let mut bulk = Box::pin(owner.run_bulk_embedding(claim("bulk"), &token, |_| {
        probe.serve(bulk_gate.take().unwrap())
    }));
    assert!(poll!(bulk.as_mut()).is_pending());
    let mut chat = Box::pin(owner.reserve_generation(claim("chat"), &token));
    assert!(poll!(chat.as_mut()).is_pending());
    end_current.send(()).unwrap();
    current.await.unwrap();
    assert!(poll!(bulk.as_mut()).is_pending());
    assert_eq!(
        probe.entries.get(),
        1,
        "chat wins even if the bulk waiter wakes first"
    );
    let mut chat = chat.await.unwrap();
    chat.run_turn(|_| async {
        let _entry = probe.enter();
        done()
    })
    .await
    .unwrap();
    let mut younger = Box::pin(owner.reserve_generation(claim("later"), &token));
    assert!(poll!(younger.as_mut()).is_pending());
    drop(chat);
    assert!(
        poll!(younger.as_mut()).is_pending(),
        "bulk can only be passed once"
    );
    assert!(poll!(bulk.as_mut()).is_pending());
    assert_eq!(probe.entries.get(), 3);
    end_bulk.send(()).unwrap();
    bulk.await.unwrap();
    drop(younger.await.unwrap());
    assert_eq!(probe.peak.get(), 1);
}

#[tokio::test]
async fn disjoint_grant_wakes_bulk_waiter_when_bypass_changes_eligibility() {
    struct BulkWake {
        owner: FabricAdmission,
        count: AtomicUsize,
    }

    impl Wake for BulkWake {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            assert!(
                self.owner.0.state.try_lock().is_some(),
                "wake outside state lock"
            );
            self.count.fetch_add(1, Ordering::Relaxed);
        }
    }

    let owner = FabricAdmission::default();
    let token = CancellationToken::new();
    let hold = owner
        .acquire(verified(&["x", "y"]), Work::Exclusive, &token, None)
        .await
        .unwrap();
    let probe = Probe::default();
    let (release, gate) = oneshot::channel();
    let mut gate = Some(gate);
    // Register B1(x), B2(x,y), Gx(x), Gy(y) in that order. B1 has a
    // separate waker so waking any other waiter cannot satisfy the test.
    let mut b1 = Box::pin(owner.run_bulk(verified(&["x"]), &token, |_| {
        probe.serve(gate.take().unwrap())
    }));
    let wake = Arc::new(BulkWake {
        owner: owner.clone(),
        count: AtomicUsize::new(0),
    });
    let waker = Waker::from(wake.clone());
    let mut cx = Context::from_waker(&waker);
    assert!(b1.as_mut().poll(&mut cx).is_pending());
    let mut b2 = Box::pin(
        owner.run_bulk::<(), _>(verified(&["x", "y"]), &token, |_| async {
            panic!("B2 must not enter while Gy holds y")
        }),
    );
    assert!(poll!(b2.as_mut()).is_pending());
    let mut gx = Box::pin(owner.reserve(verified(&["x"]), &token));
    assert!(poll!(gx.as_mut()).is_pending());
    let mut gy = Box::pin(owner.reserve(verified(&["y"]), &token));
    assert!(poll!(gy.as_mut()).is_pending());

    drop(hold);
    assert!(wake.count.load(Ordering::Relaxed) > 0);
    assert!(b1.as_mut().poll(&mut cx).is_pending(), "B1 yields to Gx");
    assert_eq!(probe.entries.get(), 0);
    wake.count.store(0, Ordering::Relaxed);

    // Gy marks B2 bypassed, blocking Gx behind B2 and letting B1 run on x.
    // Do not start a turn or release Gy: the grant itself must wake B1.
    let std::task::Poll::Ready(Ok(gy_reservation)) = poll!(gy.as_mut()) else {
        panic!("Gy must be granted on y");
    };
    assert!(
        wake.count.load(Ordering::Relaxed) > 0,
        "Gy's grant must wake B1"
    );
    assert!(poll!(gx.as_mut()).is_pending());
    assert!(b1.as_mut().poll(&mut cx).is_pending());
    assert_eq!(probe.active.get(), 1, "B1 enters while Gy holds y");
    release.send(()).unwrap();
    b1.await.unwrap();
    drop(gy_reservation);
}

#[tokio::test]
async fn retry_releases_during_backoff_then_readmits_and_remains_cancellable() {
    let owner = FabricAdmission::default();
    let live = CancellationToken::new();
    let retry_token = CancellationToken::new();
    let attempts = Cell::new(0);
    let mut retry = Box::pin(
        owner.run_bulk_embedding(claim("bulk"), &retry_token, |_| async {
            attempts.set(attempts.get() + 1);
            AttemptOutcome::<()>::RetryableQuiescent(provider_error())
        }),
    );
    assert!(poll!(retry.as_mut()).is_pending());
    assert_eq!(attempts.get(), 1);
    let hold = owner
        .reserve_generation(claim("chat"), &live)
        .await
        .unwrap();
    tokio::time::sleep(EMBEDDING_BACKOFF[0]).await;
    assert!(poll!(retry.as_mut()).is_pending());
    assert_eq!(
        attempts.get(),
        1,
        "the second attempt cannot enter while chat holds a reservation"
    );
    assert_eq!(
        owner.0.state.lock().waiting.len(),
        1,
        "retry must be queued again"
    );
    drop(hold);
    assert!(poll!(retry.as_mut()).is_pending());
    assert_eq!(attempts.get(), 2);
    retry_token.cancel();
    assert!(matches!(retry.await, Err(InferenceError::Cancelled)));
    assert_eq!(attempts.get(), 2);
    assert_eq!(fence_count(&owner), 0);
    owner
        .run_exclusive(claim("other"), &live, |_| async { done() })
        .await
        .unwrap();
}

#[tokio::test]
async fn explicit_presend_and_quiescent_errors_release_without_fencing() {
    let owner = FabricAdmission::default();
    let token = CancellationToken::new();
    for disposition in [
        AttemptOutcome::<()>::NotSent(provider_error()),
        AttemptOutcome::Quiescent(Err(provider_error())),
    ] {
        assert!(matches!(
            owner
                .run_exclusive(claim("failed"), &token, |_| async { disposition })
                .await,
            Err(InferenceError::ProviderFailed { .. })
        ));
        assert_eq!(fence_count(&owner), 0);
        owner
            .run_exclusive(claim("next"), &token, |_| async { done() })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn retry_is_bounded_and_not_granted_by_an_ambiguous_error() {
    let owner = FabricAdmission::default();
    let live = CancellationToken::new();
    let attempts = Cell::new(0);
    assert!(matches!(
        owner
            .run_bulk_embedding(claim("bulk"), &live, |_| async {
                attempts.set(attempts.get() + 1);
                AttemptOutcome::<()>::RetryableQuiescent(provider_error())
            })
            .await,
        Err(InferenceError::ProviderFailed { .. })
    ));
    assert_eq!(attempts.get(), 3);
    assert!(matches!(
        owner
            .run_bulk_embedding(claim("bulk"), &live, |_| async {
                attempts.set(attempts.get() + 1);
                AttemptOutcome::<()>::Uncertain(provider_error())
            })
            .await,
        Err(InferenceError::ProviderFailed { .. })
    ));
    assert_eq!(attempts.get(), 4);
    assert_eq!(fence_count(&owner), 1);
}
