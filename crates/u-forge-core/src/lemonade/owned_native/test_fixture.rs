//! Kernel-observed barriers for the private live proof fixtures.

use std::{
    fs,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    time::Duration,
};

pub(in crate::lemonade) struct Paused(OwnedFd);
impl Paused {
    pub(in crate::lemonade) fn new(pid: u32, router: u32) -> Self {
        // A pidfd keeps signals tied to this exact private Linux process, not
        // a pathname, the occupant of a recycled PID, or a host server.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0_u32) };
        assert!(fd >= 0, "cannot open private backend pidfd");
        let pause = Self(unsafe { OwnedFd::from_raw_fd(fd as i32) });
        assert_eq!(unsafe { libc::getpgid(pid as i32) }, router as i32);
        assert!(pause.signal(libc::SIGSTOP), "cannot pause private backend");
        pause
    }

    fn signal(&self, signal: i32) -> bool {
        unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.0.as_raw_fd(),
                signal,
                std::ptr::null::<libc::siginfo_t>(),
                0_u32,
            ) == 0
        }
    }
}
impl Drop for Paused {
    fn drop(&mut self) {
        self.signal(libc::SIGCONT);
    }
}

impl Paused {
    pub(in crate::lemonade) async fn wait_stopped(&self, pid: u32) {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let stopped = fs::read_dir(format!("/proc/{pid}/task"))
                    .unwrap()
                    .all(|entry| {
                        fs::read_to_string(entry.unwrap().path().join("status"))
                            .unwrap()
                            .lines()
                            .any(|line| line.starts_with("State:\tT"))
                    });
                if stopped {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the private CPU child never stopped");
    }

    // With all threads stopped, a nonempty receive queue marks an actual
    // forwarded request with no possibility of computing a terminal yet.
    pub(in crate::lemonade) async fn wait_for_queued_request(&self, pid: u32, port: u16) {
        let local = format!("{:08X}:{port:04X}", u32::from_ne_bytes([127, 0, 0, 1]));
        loop {
            let tcp = fs::read_to_string(format!("/proc/{pid}/net/tcp")).unwrap();
            if tcp.lines().skip(1).any(|line| {
                let mut fields = line.split_whitespace().skip(1);
                let address = fields.next();
                fields.next();
                address == Some(&local)
                    && fields.next() == Some("01")
                    && fields
                        .next()
                        .and_then(|queues| queues.split_once(':'))
                        .is_some_and(|(_, rx)| u32::from_str_radix(rx, 16).unwrap() > 0)
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}
