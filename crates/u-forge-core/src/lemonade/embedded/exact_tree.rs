//! Exact Linux retirement for the pinned native chat process tree.

use std::{fs, io, os::unix::process::CommandExt, time::Duration};

use anyhow::{Context, Result, ensure};
use tokio::{
    process::{Child, Command},
    sync::Mutex,
    time::{sleep, timeout},
};

const POLL: Duration = Duration::from_millis(20);
const KILL_DEADLINE: Duration = Duration::from_secs(5);

pub(super) fn configure_private_session(command: &mut Command) {
    // The pinned native backend inherits the router's session and group.
    // Unrelated processes in the desktop session cannot join this group.
    // SAFETY: setsid is the only operation in the child before exec.
    unsafe {
        command.as_std_mut().pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

fn leader_id(child: &Child) -> Result<libc::pid_t> {
    child
        .id()
        .and_then(|id| libc::pid_t::try_from(id).ok())
        .context("missing unreaped owned chat router")
}

pub(super) fn has_exited(child: &Child) -> Result<bool> {
    let leader = leader_id(child)?;
    let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
    // WNOWAIT leaves the exit status for Child::wait. A dead but unreaped
    // router pins its numeric PID (thus its PGID) for exact group signaling.
    let rc = unsafe {
        libc::waitid(
            libc::P_PID,
            leader as libc::id_t,
            info.as_mut_ptr(),
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if rc == -1 {
        return Err(io::Error::last_os_error()).context("could not observe owned chat router exit");
    }
    Ok(unsafe { info.assume_init().si_pid() } == leader)
}

pub(super) async fn stop(
    child: &Mutex<Option<Child>>,
    private_session: bool,
    grace: Duration,
) -> Result<()> {
    // Hold the sole Child (including against the legacy exit monitor). If
    // someone already reaped it, refuse to signal or certify the old PGID.
    let mut guard = child.lock().await;
    let child = guard.as_mut().context("missing owned chat router")?;
    let leader = leader_id(child)?;
    let exited = has_exited(child)?;
    ensure!(
        unsafe { libc::getpgid(leader) } == leader,
        "owned chat group changed"
    );
    if private_session {
        ensure!(
            unsafe { libc::getsid(leader) } == leader,
            "owned chat session changed"
        );
    }
    if !exited && !grace.is_zero() {
        // Let the router normally reap its backend first, but do not reap
        // the router here, even if it dies promptly with a child still alive.
        signal(leader, libc::SIGTERM).context("could not stop owned chat router")?;
        if let Ok(result) = timeout(grace, wait_for_exit(child)).await {
            result?;
        }
    }
    signal(-leader, libc::SIGKILL).context("could not stop owned chat group")?;
    timeout(KILL_DEADLINE, async {
        wait_for_exit(child).await?;
        // The leader remains in the group as a zombie, so kill(-pgid, 0)
        // cannot prove quiescence. Check for serving processes instead. In
        // the private session even an unexpected group change blocks proof.
        while has_live_members(leader, private_session)? {
            sleep(POLL).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("owned chat tree did not quiesce")??;
    // No numerical PID/PGID operations after reaping.
    child.wait().await?;
    Ok(())
}

pub(super) async fn wait_for_exit(child: &Child) -> Result<()> {
    while !has_exited(child)? {
        sleep(POLL).await;
    }
    Ok(())
}

fn signal(pid: libc::pid_t, signal: libc::c_int) -> io::Result<()> {
    if unsafe { libc::kill(pid, signal) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn has_live_members(leader: libc::pid_t, private_session: bool) -> Result<bool> {
    ensure!(
        fs::read_link("/proc/self")?.as_os_str().as_encoded_bytes()
            == std::process::id().to_string().as_bytes(),
        "cannot inspect owned chat processes in this procfs PID namespace"
    );
    let identity = leader.to_string();
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        if !entry
            .file_name()
            .as_encoded_bytes()
            .iter()
            .all(u8::is_ascii_digit)
        {
            continue;
        }
        let stat = match fs::read(entry.path().join("stat")) {
            Ok(stat) => stat,
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    || error.raw_os_error() == Some(libc::ESRCH) =>
            {
                continue;
            }
            Err(error) => return Err(error).context("could not inspect owned chat tree"),
        };
        // comm can contain spaces, ')' and non-UTF-8 bytes. The last ')' ends
        // it; subsequent fields start with state (proc_pid_stat(5) field 3).
        let end = stat
            .iter()
            .rposition(|&b| b == b')')
            .context("invalid process stat")?;
        let mut fields = stat[end + 1..]
            .split(u8::is_ascii_whitespace)
            .filter(|f| !f.is_empty());
        let mut field = |number| {
            fields
                .next()
                .with_context(|| format!("missing process stat field {number}"))
        };
        let state = field(3)?;
        field(4)?; // ppid
        let group = field(5)?;
        let session = field(6)?;
        if (if private_session { session } else { group }) != identity.as_bytes() {
            continue;
        }
        // An exited thread-group leader can still have surviving threads.
        // Only a single-thread zombie/dead process is safe to disregard.
        let threads = fields
            .nth(20 - 7)
            .context("missing process stat num_threads")?;
        if !matches!(state, b"Z" | b"X") || threads != b"1" {
            return Ok(true);
        }
    }
    Ok(false)
}
