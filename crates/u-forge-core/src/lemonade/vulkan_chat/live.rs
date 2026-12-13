//! The cached lab drives the real staged owner. The first-text barrier and
//! retirement poll acknowledgement only synchronize the test; neither supplies proof.
use std::{net::SocketAddrV4, time::Duration};

use tokio::{net::TcpStream, sync::oneshot};
use tokio_util::sync::CancellationToken as Discard;

use super::*;
use crate::lemonade::{
    listener::loopback_listener, owned_native::test_fixture::Paused, vulkan_trust::Pid,
};

const IO: Duration = Duration::from_secs(10);
const PROMPT: &str = "Write a numbered list of one hundred distinct common animals. Put each animal on its own line. Start at one.";

pub(super) struct FirstTextBarrier {
    paused: oneshot::Sender<Paused>,
    discarded: oneshot::Sender<()>,
    resume: oneshot::Receiver<()>,
}

impl FirstTextBarrier {
    pub(super) async fn hold(self, child: u32, router: u32, discard: &Discard) -> Result<()> {
        let pause = Paused::new(child, router);
        pause.wait_stopped(child).await;
        self.paused
            .send(pause)
            .map_err(|_| anyhow::anyhow!("missing cancellation coordinator"))?;
        discard.cancelled().await;
        self.discarded
            .send(())
            .map_err(|_| anyhow::anyhow!("missing discard observer"))?;
        self.resume.await.context("missing resume signal")
    }
}

async fn cancel(owner: &OwnedVulkanChat, drain: bool) -> Result<()> {
    let (paused, first_text) = oneshot::channel();
    let (discarded, saw_discard) = oneshot::channel();
    let (resume, wait) = oneshot::channel();
    let barrier = FirstTextBarrier {
        paused,
        discarded,
        resume: wait,
    };
    let launcher = &owner.session.http.router.launcher;
    let serving = launcher.connection().serving_admission();
    let cancellation = CancellationToken::new();
    let run = owner.drive(PROMPT, &cancellation, Some(barrier));
    tokio::pin!(run);
    let pause = tokio::select! {
        result = &mut run => anyhow::bail!("chat ended before the observed first text: {:?}", result.err()),
        stopped = timeout(REQUEST_LIMIT, first_text) => stopped??,
    };
    let contender_token = CancellationToken::new();
    let mut contender = Box::pin(
        serving
            .owner()
            .admit_exclusive(serving.claim(), &contender_token),
    );
    ensure!(futures::poll!(&mut contender).is_pending() && serving.owner().pending_count() == 1);
    cancellation.cancel();
    ensure!(matches!(
        timeout(IO, &mut run).await?,
        Err(InferenceError::Cancelled)
    ));
    timeout(IO, saw_discard).await??;
    ensure!(
        futures::poll!(&mut contender).is_pending() && serving.owner().pending_count() == 1,
        "discard released native admission before a framed terminal"
    );
    if drain {
        drop(pause);
        resume
            .send(())
            .map_err(|_| anyhow::anyhow!("request did not retain its drain"))?;
        let _lease = timeout(IO, contender).await??;
        ensure!(!launcher.has_fenced_native_attempt());
    } else {
        // Keep the child stopped and the same body unread past cleanup expiry.
        ensure!(matches!(
            timeout(IO, contender).await?,
            Err(InferenceError::FabricUncertain)
        ));
        ensure!(launcher.has_fenced_native_attempt());
        ensure!(matches!(
            owner.chat(PROMPT, &CancellationToken::new()).await,
            Err(InferenceError::FabricUncertain)
        ));
        drop((pause, resume));
    }
    Ok(())
}

async fn retire_with_caller_loss(owner: &Arc<OwnedVulkanChat>) -> Result<()> {
    let (paused, first_text) = oneshot::channel();
    let (discarded, saw_discard) = oneshot::channel();
    let (resume, wait) = oneshot::channel();
    let barrier = FirstTextBarrier {
        paused,
        discarded,
        resume: wait,
    };
    let (shutdown, stop) = oneshot::channel::<()>();
    let caller = {
        let owner = owner.clone();
        std::thread::spawn(move || -> Result<()> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let exchange = runtime.spawn(async move {
                owner
                    .drive(PROMPT, &CancellationToken::new(), Some(barrier))
                    .await
            });
            runtime.block_on(async {
                tokio::select! {
                    result = exchange => anyhow::bail!("chat ended before caller runtime loss: {result:?}"),
                    _ = stop => Ok(()),
                }
            })
            // Dropping the runtime drops its reply future, not the armed task.
        })
    };
    let pause = timeout(REQUEST_LIMIT, first_text).await??;
    let launcher = &owner.session.http.router.launcher;
    let serving = launcher.connection().serving_admission();
    let token = CancellationToken::new();
    let contender = owner.chat(PROMPT, &token);
    tokio::pin!(contender);
    ensure!(futures::poll!(&mut contender).is_pending());
    timeout(IO, async {
        while serving.owner().pending_count() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await?;

    let retirement = owner.retire();
    tokio::pin!(retirement);
    ensure!(futures::poll!(&mut retirement).is_pending());
    timeout(IO, owner.supervisor.retirement_polled.notified()).await?;
    ensure!(
        !launcher.is_shutting_down(),
        "retirement bypassed the armed profile guard"
    );
    ensure!(matches!(
        owner.chat(PROMPT, &token).await,
        Err(InferenceError::FabricUncertain)
    ));

    // The incumbent still owns the exclusive claim and has not started its
    // discard deadline. A rejection now cannot have come after a late grant.
    ensure!(matches!(
        timeout(IO, contender)
            .await
            .context("close did not cancel the queued call before the incumbent released")?,
        Err(InferenceError::FabricUncertain)
    ));
    ensure!(serving.owner().pending_count() == 0 && !launcher.has_fenced_native_attempt());

    drop(shutdown);
    tokio::task::spawn_blocking(move || caller.join().expect("caller thread panicked")).await??;
    timeout(IO, saw_discard).await??;
    ensure!(futures::poll!(&mut retirement).is_pending() && !launcher.is_shutting_down());
    // The barrier only withholds observation of the terminal; first text is
    // not evidence that the backend had not generated its terminal already.
    drop(pause);
    resume
        .send(())
        .map_err(|_| anyhow::anyhow!("lost the same-exchange drain"))?;
    timeout(IO, retirement).await?
}

async fn retire(
    owner: &OwnedVulkanChat,
    fenced: bool,
    shutdown: impl Future<Output = Result<()>>,
) -> Result<()> {
    let launcher = &owner.session.http.router.launcher;
    let root = launcher.data_root().parent().context("missing snapshot")?;
    let address = owner.session.http.router.address();
    let router = Pid::open(owner.session.http.router.pid())?;
    let (child, child_address) = {
        let resident = owner.session.resident.lock().await;
        let child = resident
            .as_ref()
            .context("no resident child")?
            .child
            .clone();
        let (_, _, address) = child.process();
        (child, address)
    };
    shutdown.await?;
    ensure!(router.exited()? && child.exited()? && !root.exists());
    ensure!(child.check_process().is_err());
    for address in [address, child_address] {
        refused(address).await?;
    }
    ensure!(owner.chat(PROMPT, &CancellationToken::new()).await.is_err());
    if fenced {
        ensure!(!launcher.has_fenced_native_attempt());
        let serving = launcher.connection().serving_admission();
        let token = CancellationToken::new();
        let _lease =
            timeout(IO, serving.owner().admit_exclusive(serving.claim(), &token)).await??;
    }
    Ok(())
}

async fn refused(address: SocketAddrV4) -> Result<()> {
    let result = timeout(IO, TcpStream::connect(address)).await?;
    ensure!(result.is_err_and(|err| err.kind() == std::io::ErrorKind::ConnectionRefused));
    Ok(())
}

#[tokio::test]
#[ignore = "use make test-owned-vulkan-chat with checksum-pinned cached Linux inputs"]
async fn private_pinned_owned_vulkan_chat_proof() -> Result<()> {
    let root = std::env::var_os("UFORGE_VULKAN_PROOF_ROOT")
        .map(PathBuf::from)
        .context("use make test-owned-vulkan-chat")?;
    let outer = std::env::var("UFORGE_VULKAN_OUTER_NETNS")?;
    ensure!(fs::read_link("/proc/self/ns/net")? != Path::new(&outer));
    let token = CancellationToken::new();
    // The callable must survive complete shutdown of the launch executor.
    let launch_root = root.clone();
    let first = Arc::new(
        tokio::task::spawn_blocking(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(OwnedVulkanChat::launch(
                    &launch_root,
                    &CancellationToken::new(),
                ))
        })
        .await??,
    );
    let first_listener = loopback_listener(
        first.session.http.router.pid(),
        first.session.http.router.address().port(),
    )?;
    cancel(&first, true)
        .await
        .context("same-attempt cancellation and drain")?;
    // The cancelled exchange cannot qualify the next one. This no-pause call
    // must supply its *own* real authenticated POST, compute and terminal.
    let answer = first
        .chat(PROMPT, &token)
        .await
        .context("same-owner unpaused chat")?;
    ensure!(answer.contains("1."));
    let old = first
        .session
        .resident
        .lock()
        .await
        .as_ref()
        .unwrap()
        .child
        .clone();
    eprintln!(
        "Vulkan: launch executor gone; logical cancel drained and an unpaused same-owner chat independently completed"
    );
    retire(&first, false, retire_with_caller_loss(&first))
        .await
        .context("retirement concurrent with a possibly-sent exchange and caller executor loss")?;
    eprintln!(
        "Vulkan: armed caller runtime gone; retirement waited through drain, queued call rejected before release and new calls refused, exact tree retired"
    );

    let replacement = OwnedVulkanChat::launch(&root, &token).await?;
    let next_listener = loopback_listener(
        replacement.session.http.router.pid(),
        replacement.session.http.router.address().port(),
    )?;
    ensure!(first_listener != next_listener);
    let error = old
        .check_ready(&replacement.session.http)
        .await
        .expect_err("replacement inherited old readiness");
    ensure!(error.to_string() == "not the attested Vulkan owner");
    ensure!(
        replacement
            .chat(PROMPT, &token)
            .await
            .context("replacement unpaused chat")?
            .contains("1.")
    );
    ensure!(
        old.process().1
            != replacement
                .session
                .resident
                .lock()
                .await
                .as_ref()
                .unwrap()
                .child
                .process()
                .1
    );
    eprintln!(
        "Vulkan: replacement refused old readiness, independently completed pinned unpaused chat and used distinct router/child sockets"
    );

    cancel(&replacement, false)
        .await
        .context("lost terminal after first text")?;
    retire(&replacement, true, replacement.retire()).await?;
    eprintln!("Vulkan: timed-out drain fenced the exact exchange until confirmed tree retirement");
    Ok(())
}
