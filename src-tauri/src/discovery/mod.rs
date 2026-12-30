//! LAN discovery over UDP broadcast.
//!
//! The old PC shouts "is anyone running FreshMove?" once to the whole Wi-Fi; every
//! new PC that is waiting replies with its friendly name and TCP port. Replies are not
//! trusted for anything except "where to connect": pairing proves who is who.
//!
//! shortcut: only the limited broadcast 255.255.255.255 is used, which Windows sends on
//! the primary adapter only, and mDNS is not implemented. PCs with VPN/Hyper-V adapters
//! may need the manual IP fallback; add per-adapter subnet broadcast/mDNS if that's common.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const DISCOVERY_PORT: u16 = 47_821;
const QUERY: &[u8] = b"FRESHMOVE?v1";
const MAX_NAME_CHARS: usize = 64;

#[derive(Debug, Serialize, Deserialize)]
struct Announce {
    app: String,
    v: u32,
    name: String,
    port: u16,
}

/// A receiver found on the network.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Peer {
    pub name: String,
    pub addr: SocketAddr,
}

pub fn broadcast_target() -> SocketAddr {
    SocketAddr::from((Ipv4Addr::BROADCAST, DISCOVERY_PORT))
}

/// Bind the receiver's discovery socket on all interfaces.
pub fn bind_responder() -> io::Result<UdpSocket> {
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT))
}

/// New PC: answer discovery queries until `stop` is set.
pub fn respond(socket: &UdpSocket, name: &str, tcp_port: u16, stop: &AtomicBool) -> io::Result<()> {
    socket.set_read_timeout(Some(Duration::from_millis(300)))?;
    let reply = serde_json::to_vec(&Announce {
        app: "freshmove".into(),
        v: 1,
        name: name.chars().take(MAX_NAME_CHARS).collect(),
        port: tcp_port,
    })
    .map_err(io::Error::other)?;
    let mut buf = [0u8; 64];
    while !stop.load(Ordering::Relaxed) {
        match socket.recv_from(&mut buf) {
            Ok((n, from)) if &buf[..n] == QUERY => {
                let _ = socket.send_to(&reply, from);
            }
            Ok(_) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            // Windows reports ICMP "port unreachable" from earlier sends as a recv error.
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Old PC: send one query to each target and collect replies for `wait`.
pub fn discover(targets: &[SocketAddr], wait: Duration) -> io::Result<Vec<Peer>> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.set_broadcast(true)?;
    for t in targets {
        let _ = socket.send_to(QUERY, t);
    }

    let deadline = Instant::now() + wait;
    let mut seen = HashSet::new();
    let mut peers = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        socket.set_read_timeout(Some(left))?;
        let (n, from) = match socket.recv_from(&mut buf) {
            Ok(r) => r,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                break
            }
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => continue,
            Err(e) => return Err(e),
        };
        let Ok(a) = serde_json::from_slice::<Announce>(&buf[..n]) else {
            continue;
        };
        if a.app != "freshmove" || a.v != 1 || a.port == 0 {
            continue;
        }
        let peer = Peer {
            name: a.name.chars().take(MAX_NAME_CHARS).collect(),
            addr: SocketAddr::new(from.ip(), a.port),
        };
        if seen.insert(peer.addr) {
            peers.push(peer);
        }
    }
    Ok(peers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn finds_responder_on_loopback() {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let target = sock.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let t = std::thread::spawn(move || respond(&sock, "Alex's PC", 47_820, &stop2).unwrap());

        let peers = discover(&[target], Duration::from_millis(800)).unwrap();
        stop.store(true, Ordering::Relaxed);
        t.join().unwrap();

        assert_eq!(
            peers,
            vec![Peer {
                name: "Alex's PC".into(),
                addr: "127.0.0.1:47820".parse().unwrap()
            }]
        );
    }
}
