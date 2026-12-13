//! Linux listener ownership for an exact, freshly connected IPv4 loopback hop.

use std::{fs, net::SocketAddrV4, path::Path};

use anyhow::{Context, Result, ensure};

pub(super) fn check_loopback_listener(pid: u32, port: u16) -> Result<()> {
    loopback_listener(pid, port).map(|_| ())
}

pub(super) fn loopback_listener(pid: u32, port: u16) -> Result<u64> {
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
    let inode = exact.context("no exact owned loopback listener")?.parse()?;
    ensure!(
        has_socket(&proc, inode)?,
        "loopback listener is not held by the executing process"
    );
    Ok(inode)
}

/// TCP connect only proves that a listener completed a handshake. Before
/// sending any HTTP bytes, require the *accepted* socket for this connection
/// to be held by the attested process. A new TCP stream has a unique tuple.
pub(super) fn owns_accepted_socket(
    pid: u32,
    server: SocketAddrV4,
    client: SocketAddrV4,
) -> Result<bool> {
    Ok(owned_established_inode(pid, server, client)?.is_some())
}

/// Retain the socket inode when an attestation must recheck the same hop
/// later, not merely a new connection which reused its local/remote tuple.
pub(super) fn owned_established_inode(
    pid: u32,
    local: SocketAddrV4,
    remote: SocketAddrV4,
) -> Result<Option<u64>> {
    fn address(addr: SocketAddrV4) -> String {
        format!(
            "{:08X}:{:04X}",
            u32::from_ne_bytes(addr.ip().octets()),
            addr.port()
        )
    }

    let proc = std::path::PathBuf::from(format!("/proc/{pid}"));
    let table = fs::read_to_string(proc.join("net/tcp"))?;
    let local = address(local);
    let remote = address(remote);
    for row in table.lines().skip(1) {
        let mut fields = row.split_whitespace().skip(1);
        if fields.next() == Some(local.as_str())
            && fields.next() == Some(remote.as_str())
            && fields.next() == Some("01")
        {
            let inode = fields
                .nth(5)
                .context("missing accepted socket inode")?
                .parse()?;
            return Ok(has_socket(&proc, inode)?.then_some(inode));
        }
    }
    Ok(None)
}

fn has_socket(proc: &Path, inode: u64) -> Result<bool> {
    let socket = format!("socket:[{inode}]");
    Ok(inode != 0
        && fs::read_dir(proc.join("fd"))?
            .filter_map(|entry| entry.ok())
            .any(|entry| fs::read_link(entry.path()).is_ok_and(|link| link == Path::new(&socket))))
}

#[cfg(test)]
#[tokio::test]
async fn connecting_to_an_owned_listener_is_not_accepted_peer_evidence() {
    use std::net::SocketAddr;
    use tokio::net::{TcpListener, TcpStream};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let SocketAddr::V4(server) = listener.local_addr().unwrap() else {
        unreachable!()
    };
    let client = TcpStream::connect(server).await.unwrap();
    let SocketAddr::V4(peer) = client.local_addr().unwrap() else {
        unreachable!()
    };
    let pid = std::process::id();
    loopback_listener(pid, server.port()).unwrap();
    assert!(!owns_accepted_socket(pid, server, peer).unwrap());
    let (_accepted, actual_peer) = listener.accept().await.unwrap();
    assert_eq!(actual_peer, SocketAddr::V4(peer));
    assert!(owns_accepted_socket(pid, server, peer).unwrap());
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
