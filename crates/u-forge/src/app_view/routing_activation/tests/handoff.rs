use super::*;
use tokio::sync::{Mutex as AsyncMutex, Semaphore};

struct FakeTransport {
    admission: AsyncMutex<()>,
    ready: Semaphore,
    terminal: Semaphore,
    armed: Cell<usize>,
    sent: std::cell::RefCell<Vec<String>>,
}

impl FakeTransport {
    fn new() -> Self {
        Self {
            admission: AsyncMutex::new(()),
            ready: Semaphore::new(0),
            terminal: Semaphore::new(0),
            armed: Cell::new(0),
            sent: Default::default(),
        }
    }

    async fn drive(
        &self,
        prepared: PreparedRoute,
        admitted: AdmittedProfile<'_>,
    ) -> Result<(), HandoffFailed<()>> {
        // Like the real session, own admission before waiting for local
        // readiness. Neither wait can perform a route-dependent mutation.
        let claim = self.admission.lock().await;
        self.ready.acquire().await.unwrap().forget();
        let target_id = admitted.target_id;
        let (sent, claim) = prepared.first_handoff(admitted, || {
            self.armed.set(self.armed.get() + 1);
            Ok(claim)
        })?;
        // First opaque operation (could instead be an activation/unload).
        self.sent.borrow_mut().push(target_id.into());
        self.terminal.acquire().await.unwrap().forget();
        drop(claim);
        sent.confirm_completion();
        Ok(())
    }
}

fn performance() -> (RoutingActivation, RoutingControl) {
    let driver = RoutingActivation::for_admitted_operation(RoutingOperation::Chat);
    let control = driver.control();
    control.request(RoutingMode::Performance);
    driver.settle(|| Ok(cpu_and_gpu()));
    (driver, control)
}

#[tokio::test]
async fn newer_policy_revokes_before_first_send_while_waiting_for_admission_or_readiness() {
    for change_before_admission in [true, false] {
        let (driver, control) = performance();
        let fake = FakeTransport::new();
        let busy = fake.admission.lock().await;
        let old = driver.try_prepare(None).unwrap();
        assert_eq!(old.target().id, "gpu");
        let old = fake.drive(
            old,
            AdmittedProfile {
                target_id: "gpu",
                generation: ProfileGeneration(1),
            },
        );
        tokio::pin!(old);
        assert!(futures::poll!(&mut old).is_pending());
        if change_before_admission {
            control.request(RoutingMode::PowerSaver);
            drop(busy);
        } else {
            drop(busy);
            assert!(futures::poll!(&mut old).is_pending());
            assert!(
                fake.admission.try_lock().is_err(),
                "old profile now holds admission"
            );
            control.request(RoutingMode::PowerSaver);
        }
        assert_eq!(
            control.status().phase,
            RoutingPhase::Pending,
            "not an on-wire drain"
        );
        driver.settle(|| Ok(cpu_and_gpu()));
        let new = driver.try_prepare(None).unwrap();
        assert_eq!(new.target().id, "cpu");

        fake.ready.add_permits(1);
        assert_eq!(
            futures::poll!(&mut old),
            Poll::Ready(Err(HandoffFailed::Revoked))
        );
        assert_eq!(fake.armed.get(), 0);
        assert!(fake.sent.borrow().is_empty());
        assert_eq!(
            driver.try_prepare(None).err(),
            Some(DispatchBlocked::Preparing)
        );

        fake.ready.add_permits(1);
        let new = fake.drive(
            new,
            AdmittedProfile {
                target_id: "cpu",
                generation: ProfileGeneration(1),
            },
        );
        tokio::pin!(new);
        assert!(futures::poll!(&mut new).is_pending());
        assert_eq!(&*fake.sent.borrow(), &["cpu"]);
        assert_eq!(fake.armed.get(), 1);
        control.request(RoutingMode::Performance);
        assert_eq!(control.status().phase, RoutingPhase::Draining);
        assert_eq!(
            driver.try_prepare(None).err(),
            Some(DispatchBlocked::Switching)
        );
        driver.settle(|| panic!("cannot settle before the terminal"));
        fake.terminal.add_permits(1);
        assert_eq!(futures::poll!(&mut new), Poll::Ready(Ok(())));
        assert_eq!(control.status().phase, RoutingPhase::Pending);
    }
}

#[test]
fn profile_replacement_and_mode_aba_cannot_reuse_a_prepared_claim() {
    let (driver, control) = performance();
    let aba = driver.try_prepare(None).unwrap();
    control.request(RoutingMode::PowerSaver);
    control.request(RoutingMode::Performance);
    let superseded = driver.try_prepare(None).unwrap();
    let admitted = |generation, target_id| AdmittedProfile {
        target_id,
        generation: ProfileGeneration(generation),
    };
    let must_not_arm = || -> Result<(), ()> { panic!("stale route attempted to arm") };
    assert_eq!(
        aba.first_handoff(admitted(1, "gpu"), must_not_arm).err(),
        Some(HandoffFailed::Revoked)
    );
    driver.invalidate();
    driver.settle(|| {
        Ok(BoundaryRoutes {
            profile_generation: ProfileGeneration(2),
            ..cpu_and_gpu()
        })
    });
    assert_eq!(
        superseded
            .first_handoff(admitted(1, "gpu"), must_not_arm)
            .err(),
        Some(HandoffFailed::Revoked)
    );

    for wrong in [admitted(1, "gpu"), admitted(2, "cpu")] {
        let current = driver.try_prepare(None).unwrap();
        assert_eq!(
            current.first_handoff(wrong, must_not_arm).err(),
            Some(HandoffFailed::ProfileMismatch)
        );
    }
    let current = driver.try_prepare(None).unwrap();
    assert_eq!(
        current
            .first_handoff(admitted(2, "gpu"), || Err::<(), _>("admission denied"))
            .err(),
        Some(HandoffFailed::NotArmed("admission denied"))
    );
    assert_eq!(control.status().phase, RoutingPhase::Effective);
    let current = driver.try_prepare(None).unwrap();
    let (handed_off, ()) = current
        .first_handoff(admitted(2, "gpu"), || Ok::<_, ()>(()))
        .unwrap();
    // A switch here, even before the opaque factory runs, must drain/fence.
    control.request(RoutingMode::PowerSaver);
    assert_eq!(control.status().phase, RoutingPhase::Draining);
    drop(handed_off);
    assert_eq!(control.status().phase, RoutingPhase::RecoveryRequired);
}
