//! Linux listener ownership for an exact, freshly connected IPv4 loopback hop.

use std::{fs, path::Path};

use anyhow::{Context, Result, ensure};

pub(super) fn check_loopback_listener(pid: u32, port: u16) -> Result<()> {
    // /proc/<pid>/net/tcp{,6} is namespace-wide. A listening inode must
    // match the exact address, be unambiguous, and be open in this process.
    let proc = std::path::PathBuf::from(format!("/proc/{pid}"));
    let tcp = fs::read_to_string(proc.join("net/tcp"))?;
    let tcp6 = match fs::read_to_string(proc.join("net/tcp6")) {
        Ok(table) => table,
        // Linux can be built or booted without IPv6.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let loopback = format!("{:08X}", u32::from_ne_bytes([127, 0, 0, 1]));
    let mapped = format!(
        "0000000000000000{:08X}",
        u32::from_ne_bytes([0, 0, 255, 255])
    );
    let mut exact = None;
    for (address, inode) in listeners(&tcp, port) {
        if address == loopback {
            ensure!(
                exact.replace(inode).is_none(),
                "ambiguous owned loopback listener"
            );
        } else {
            ensure!(address != "00000000", "wildcard IPv4 loopback listener");
        }
    }
    // /proc/net/tcp6 does not give us IPV6_V6ONLY; fail closed on a
    // wildcard or v4-mapped listener that could accept this hop.
    for (address, _) in listeners(&tcp6, port) {
        ensure!(
            address != "00000000000000000000000000000000"
                && !address
                    .strip_prefix(&mapped)
                    .is_some_and(|ip| ip == loopback || ip == "00000000"),
            "ambiguous IPv6 loopback listener"
        );
    }
    let inode = exact.context("no exact owned loopback listener")?;
    let socket = format!("socket:[{inode}]");
    ensure!(
        fs::read_dir(proc.join("fd"))?
            .filter_map(|entry| entry.ok())
            .any(|entry| fs::read_link(entry.path()).is_ok_and(|link| link == Path::new(&socket))),
        "loopback listener is not held by the executing process"
    );
    Ok(())
}

fn listeners(table: &str, port: u16) -> impl Iterator<Item = (&str, &str)> {
    table.lines().skip(1).filter_map(move |line| {
        let mut fields = line.split_whitespace().skip(1);
        let (address, local_port) = fields.next()?.split_once(':')?;
        fields.next()?; // remote address
        if fields.next()? != "0A" || u16::from_str_radix(local_port, 16).ok()? != port {
            return None;
        }
        Some((address, fields.nth(5)?))
    })
}
