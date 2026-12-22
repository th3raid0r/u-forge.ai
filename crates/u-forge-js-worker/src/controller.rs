use std::{
    io,
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::mpsc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use async_channel::{Receiver, Sender, bounded};
use serde::Deserialize;

use super::{Failure, MAX_CALLS, MAX_CODE_BYTES, wire};
use Failure::*;

/// The monitor owns the process, never the pipes. Neither a blocked write,
/// a stalled dispatcher nor an unpolled executor can prevent kill + wait.
pub struct Worker {
    input: Sender<String>,
    events: Receiver<String>,
    stop: mpsc::SyncSender<Failure>,
    monitor: Option<JoinHandle<Failure>>,
    pump: Option<JoinHandle<()>>,
    deadline: Instant,
    terminal: Option<Failure>,
}

struct Reap(Child);

impl Drop for Reap {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Worker {
    pub(super) fn start(program: &Path, timeout: Duration) -> Result<Self, Failure> {
        let deadline = Instant::now() + timeout.min(Duration::from_secs(5));
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let parent = std::process::id();
        // SAFETY: only raw Linux syscalls between fork and exec. CLOEXEC
        // preserves Rust's exec-error pipe until the executable starts.
        unsafe {
            cmd.pre_exec(move || {
                if libc::syscall(
                    libc::SYS_close_range,
                    3u32,
                    u32::MAX,
                    libc::CLOSE_RANGE_CLOEXEC,
                ) != 0
                    || libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                    || libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0
                    || libc::getppid() as u32 != parent
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = Reap(cmd.spawn().map_err(|_| Unavailable)?);
        let stdin = child.0.stdin.take().ok_or(Unavailable)?;
        let stdout = child.0.stdout.take().ok_or(Unavailable)?;
        let (input, commands) = bounded(1);
        let (events_tx, events) = bounded(18); // ready, 16 logs, call or done
        let (stop, stopped) = mpsc::sync_channel(1);
        let interrupt = input.clone();
        let monitor = thread::Builder::new()
            .spawn(move || {
                let reason = stopped
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap_or(Timeout);
                drop(child);
                interrupt.close();
                reason
            })
            .map_err(|_| Unavailable)?;
        let finished = stop.clone();
        let pump = thread::Builder::new().spawn(move || {
            let reason = exchange(stdin, stdout, commands, &events_tx)
                .err()
                .unwrap_or(Gone);
            let _ = finished.try_send(reason);
        });
        let Ok(pump) = pump else {
            let _ = stop.try_send(Unavailable);
            let _ = monitor.join();
            return Err(Unavailable);
        };
        Ok(Self {
            input,
            events,
            stop,
            monitor: Some(monitor),
            pump: Some(pump),
            deadline,
            terminal: None,
        })
    }

    /// One Rig HostToWorker JSON text. Termination never queues behind a reply.
    pub fn post(&mut self, message: String) -> Result<(), Failure> {
        if message.len() > wire::FRAME {
            return Err(self.finish(FrameLimit));
        }
        if Instant::now() >= self.deadline {
            return Err(self.finish(Timeout));
        }
        if let Some(reason) = self.terminal {
            return Err(reason);
        }
        if matches!(serde_json::from_str(&message), Ok(CommandKind::Terminate)) {
            self.terminate();
            return Ok(());
        }
        self.input
            .try_send(message)
            .map_err(|_| self.finish(Protocol))
    }

    /// Cancellation-safe: a dropped receive does not consume a message.
    pub async fn next(&mut self) -> Result<String, Failure> {
        if let Some(reason) = self.terminal {
            return Err(reason);
        }
        let event = self.events.recv().await;
        if Instant::now() >= self.deadline {
            return Err(self.finish(Timeout));
        }
        event.map_err(|_| self.finish(Gone))
    }

    /// Idempotent and synchronous, including reaping.
    pub fn terminate(&mut self) {
        self.finish(Gone);
    }

    fn finish(&mut self, reason: Failure) -> Failure {
        let _ = self.stop.try_send(reason);
        if let Some(monitor) = self.monitor.take() {
            self.terminal = Some(monitor.join().unwrap_or(Gone));
        }
        if let Some(pump) = self.pump.take() {
            let _ = pump.join();
        }
        self.terminal.unwrap_or(reason)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.terminate();
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum CommandKind {
    Exec {
        code: String,
        tools: Vec<String>,
        #[serde(default, rename = "bindings")]
        _bindings: Option<serde::de::IgnoredAny>,
    },
    ToolReply {
        id: u64,
        result: Reply,
    },
    Terminate,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
enum Reply {
    Ok {
        #[serde(rename = "text")]
        _text: String,
    },
    Error {
        #[serde(rename = "message")]
        _message: String,
    },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Event {
    Ready,
    CallTool {
        id: u64,
        name: String,
        args: serde_json::Value,
    },
    Log {
        text: String,
    },
    Done {
        ok: bool,
        value: Option<String>,
        error: Option<String>,
    },
}

fn exchange(
    mut stdin: ChildStdin,
    mut stdout: ChildStdout,
    commands: Receiver<String>,
    events: &Sender<String>,
) -> Result<(), Failure> {
    let ready = wire::read(&mut stdout).map_err(|_| Unavailable)?;
    if !matches!(serde_json::from_str(&ready), Ok(Event::Ready)) {
        return Err(Unavailable);
    }
    events.try_send(ready).map_err(|_| Gone)?;
    let exec = commands.recv_blocking().map_err(|_| Gone)?;
    let CommandKind::Exec { code, tools, .. } =
        serde_json::from_str(&exec).map_err(|_| Protocol)?
    else {
        return Err(Protocol);
    };
    if code.len() > MAX_CODE_BYTES || tools.len() > 64 || tools.iter().any(|name| name.len() > 128)
    {
        return Err(Limit);
    }
    wire::write(&mut stdin, &exec).map_err(|_| Gone)?;
    let mut calls = 0;
    let mut logs = 0;
    let mut bytes = 0;
    loop {
        let frame = wire::read(&mut stdout).map_err(|_| Gone)?;
        match serde_json::from_str(&frame).map_err(|_| Protocol)? {
            Event::Ready => return Err(Protocol),
            Event::Log { text } => {
                logs += 1;
                bytes += text.len();
                if logs > 16 || bytes > 4096 {
                    return Err(ConsoleLimit);
                }
                events.try_send(frame).map_err(|_| Limit)?;
            }
            Event::CallTool { id, name, args } => {
                calls += 1;
                if calls > u64::from(MAX_CALLS) {
                    return Err(CallLimit);
                }
                if name.len() > 128 {
                    return Err(Limit);
                }
                if id != calls || !args.is_object() {
                    return Err(Protocol);
                }
                // Only the trusted host decides whether to dispatch this name.
                events.try_send(frame).map_err(|_| Limit)?;
                let reply = commands.recv_blocking().map_err(|_| Gone)?;
                match serde_json::from_str(&reply).map_err(|_| Protocol)? {
                    CommandKind::ToolReply {
                        id: reply_id,
                        result: Reply::Ok { .. } | Reply::Error { .. },
                    } if id == reply_id => {}
                    _ => return Err(Protocol),
                }
                wire::write(&mut stdin, &reply).map_err(|_| Gone)?;
            }
            Event::Done { ok, value, error } => {
                if !matches!(
                    (ok, value, error),
                    (true, Some(_), None) | (false, None, Some(_))
                ) {
                    return Err(Protocol);
                }
                return events.try_send(frame).map_err(|_| Limit);
            }
        }
    }
}
