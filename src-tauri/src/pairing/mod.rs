//! 6-digit pairing: SPAKE2 (password-authenticated key exchange) bound to the TLS session.
//!
//! The new PC (receiver) shows a code; the old PC (sender) types it. SPAKE2 turns the
//! code into a shared key without ever sending the code, so an eavesdropper cannot
//! test guesses offline. Both sides then prove they hold the same key *and* the same
//! TLS exporter value, which defeats a man-in-the-middle. After 5 wrong tries the
//! receiver throws the code away and shows a new one.

use crate::transport::{self, TlsClientStream, TlsServerStream};
use rustls::ServerConfig;
use serde::Serialize;
use spake2::{Ed25519Group, Identity, Password, Spake2};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub const MAX_FAILED_ATTEMPTS: u32 = 5;
const ID_SENDER: &[u8] = b"freshmove-sender";
const ID_RECEIVER: &[u8] = b"freshmove-receiver";
const PAIRING_TIMEOUT: Duration = Duration::from_secs(15);

const COLORS: [&str; 8] = [
    "Blue", "Green", "Orange", "Purple", "Red", "Teal", "Yellow", "Pink",
];
const ANIMALS: [&str; 16] = [
    "Fox", "Owl", "Bear", "Whale", "Tiger", "Panda", "Otter", "Koala", "Eagle", "Wolf", "Lion",
    "Rabbit", "Turtle", "Penguin", "Deer", "Dolphin",
];

#[derive(Debug, thiserror::Error)]
pub enum PairError {
    #[error("the pairing code was wrong")]
    WrongCode,
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Shown on both screens after pairing, e.g. "Blue Fox". Same on both PCs only if
/// they are really talking to each other.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VisualMatch {
    pub color: String,
    pub animal: String,
}

/// The receiver's current code plus its wrong-guess counter.
pub struct PairingCode {
    code: String,
    failures: u32,
}

impl PairingCode {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            code: random_code()?,
            failures: 0,
        })
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    /// Returns true when the code was rotated because of too many wrong guesses.
    fn record_failure(&mut self) -> io::Result<bool> {
        self.failures += 1;
        if self.failures >= MAX_FAILED_ATTEMPTS {
            *self = Self::new()?;
            return Ok(true);
        }
        Ok(false)
    }
}

/// Uniform 6-digit code from the OS random generator.
fn random_code() -> io::Result<String> {
    // Largest multiple of 1_000_000 below 2^32, so every code is equally likely.
    const LIMIT: u32 = 4_294_000_000;
    loop {
        let mut b = [0u8; 4];
        getrandom::fill(&mut b).map_err(|e| io::Error::other(e.to_string()))?;
        let n = u32::from_be_bytes(b);
        if n < LIMIT {
            return Ok(format!("{:06}", n % 1_000_000));
        }
    }
}

fn confirm_key(spake_key: &[u8], binding: &[u8; 32]) -> [u8; 32] {
    let mut material = spake_key.to_vec();
    material.extend_from_slice(binding);
    blake3::derive_key("freshmove pairing v1 confirm", &material)
}

fn visual_match(key: &[u8; 32]) -> VisualMatch {
    let h = blake3::keyed_hash(key, b"visual-match");
    let b = h.as_bytes();
    VisualMatch {
        color: COLORS[b[0] as usize % COLORS.len()].to_string(),
        animal: ANIMALS[b[1] as usize % ANIMALS.len()].to_string(),
    }
}

/// Sender side: run SPAKE2 with the typed code over an established TLS stream.
fn pair_as_sender(
    s: &mut (impl Read + Write),
    code: &str,
    binding: &[u8; 32],
) -> Result<VisualMatch, PairError> {
    let (spake, msg) = Spake2::<Ed25519Group>::start_a(
        &Password::new(code.trim().as_bytes()),
        &Identity::new(ID_SENDER),
        &Identity::new(ID_RECEIVER),
    );
    transport::write_frame(s, &msg)?;
    s.flush()?;
    let peer_msg = transport::read_frame(s)?;
    let k = spake.finish(&peer_msg).map_err(|_| PairError::WrongCode)?;
    let key = confirm_key(&k, binding);

    transport::write_frame(s, blake3::keyed_hash(&key, b"sender-confirm").as_bytes())?;
    s.flush()?;
    let reply = transport::read_frame(s)?;
    let expected = blake3::keyed_hash(&key, b"receiver-confirm");
    // blake3::Hash equality is constant-time.
    match <[u8; 32]>::try_from(reply.as_slice()) {
        Ok(bytes) if blake3::Hash::from(bytes) == expected => Ok(visual_match(&key)),
        _ => Err(PairError::WrongCode),
    }
}

/// Receiver side. Only reveals its own confirmation after the sender proved the code.
fn pair_as_receiver(
    s: &mut (impl Read + Write),
    code: &str,
    binding: &[u8; 32],
) -> Result<VisualMatch, PairError> {
    let (spake, msg) = Spake2::<Ed25519Group>::start_b(
        &Password::new(code.as_bytes()),
        &Identity::new(ID_SENDER),
        &Identity::new(ID_RECEIVER),
    );
    let peer_msg = transport::read_frame(s)?;
    transport::write_frame(s, &msg)?;
    s.flush()?;
    let k = spake.finish(&peer_msg).map_err(|_| PairError::WrongCode)?;
    let key = confirm_key(&k, binding);

    let their = transport::read_frame(s)?;
    let ok = <[u8; 32]>::try_from(their.as_slice())
        .map(|b| blake3::Hash::from(b) == blake3::keyed_hash(&key, b"sender-confirm"))
        .unwrap_or(false);
    if !ok {
        let _ = transport::write_frame(s, &[]);
        let _ = s.flush();
        return Err(PairError::WrongCode);
    }
    transport::write_frame(s, blake3::keyed_hash(&key, b"receiver-confirm").as_bytes())?;
    s.flush()?;
    Ok(visual_match(&key))
}

/// Old PC: connect to the new PC and pair with the code the user typed.
pub fn connect_paired(
    addr: SocketAddr,
    code: &str,
) -> Result<(TlsClientStream, VisualMatch), PairError> {
    let mut stream = transport::connect(addr)?;
    let binding = transport::channel_binding(&stream.conn)?;
    let visual = pair_as_sender(&mut stream, code, &binding)?;
    Ok((stream, visual))
}

/// New PC: accept connections one at a time until one pairs successfully.
/// `on_code_rotated` is called with the new code after too many wrong guesses.
/// One-at-a-time accepting also stops an attacker from guessing in parallel.
/// Returns `Interrupted` once `stop` is set (see `stop_waiting`).
pub fn accept_paired(
    listener: &TcpListener,
    cfg: Arc<ServerConfig>,
    code: &mut PairingCode,
    stop: &AtomicBool,
    mut on_code_rotated: impl FnMut(&str),
) -> io::Result<(TlsServerStream, VisualMatch)> {
    loop {
        let (tcp, _) = listener.accept()?;
        // `stop_waiting` sets the flag, then connects once to wake this accept().
        if stop.load(Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "stopped waiting for the old PC",
            ));
        }
        let attempt = (|| -> Result<_, PairError> {
            tcp.set_read_timeout(Some(PAIRING_TIMEOUT))?;
            let mut stream = transport::accept(tcp, cfg.clone())?;
            stream.sock.set_read_timeout(Some(PAIRING_TIMEOUT))?;
            let binding = transport::channel_binding(&stream.conn)?;
            let visual = pair_as_receiver(&mut stream, code.code(), &binding)?;
            stream
                .sock
                .set_read_timeout(Some(transport::IDLE_TIMEOUT))?;
            Ok((stream, visual))
        })();
        match attempt {
            Ok(ok) => return Ok(ok),
            Err(PairError::WrongCode) => {
                if code.record_failure()? {
                    on_code_rotated(code.code());
                }
            }
            // Broken/aborted connections (port scans, dropped Wi-Fi) don't count as guesses.
            Err(PairError::Io(_)) => {}
        }
    }
}

/// Make a blocked `accept_paired` return: set its stop flag, then poke the listener.
pub fn stop_waiting(stop: &AtomicBool, port: u16) {
    stop.store(true, Ordering::Relaxed);
    let _ = std::net::TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_secs(1),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn start_receiver() -> (
        SocketAddr,
        String,
        mpsc::Receiver<String>,
        std::thread::JoinHandle<VisualMatch>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut code = PairingCode::new().unwrap();
        let first = code.code().to_string();
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let cfg = transport::server_config().unwrap();
            let (_s, v) = accept_paired(&listener, cfg, &mut code, &AtomicBool::new(false), |c| {
                tx.send(c.to_string()).unwrap();
            })
            .unwrap();
            v
        });
        (addr, first, rx, handle)
    }

    fn wrong(code: &str) -> String {
        format!("{:06}", (code.parse::<u32>().unwrap() + 1) % 1_000_000)
    }

    #[test]
    fn stop_waiting_unblocks_the_receiver() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let t = std::thread::spawn(move || {
            let mut code = PairingCode::new().unwrap();
            let cfg = transport::server_config().unwrap();
            accept_paired(&listener, cfg, &mut code, &stop2, |_| {}).map(|_| ())
        });
        std::thread::sleep(Duration::from_millis(100));
        stop_waiting(&stop, port);
        let err = t.join().unwrap().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn codes_are_six_digits() {
        for _ in 0..50 {
            let c = random_code().unwrap();
            assert_eq!(c.len(), 6);
            assert!(c.chars().all(|ch| ch.is_ascii_digit()));
        }
    }

    #[test]
    fn correct_code_pairs_with_matching_badge() {
        let (addr, code, _rx, handle) = start_receiver();
        let (_s, sender_visual) = connect_paired(addr, &code).unwrap();
        assert_eq!(handle.join().unwrap(), sender_visual);
    }

    #[test]
    fn five_wrong_codes_rotate_the_code() {
        let (addr, code, rx, handle) = start_receiver();
        for _ in 0..MAX_FAILED_ATTEMPTS {
            assert!(matches!(
                connect_paired(addr, &wrong(&code)),
                Err(PairError::WrongCode)
            ));
        }
        let new_code = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        // The old code no longer works (unless the new one happens to be equal: 1 in a million).
        if new_code != code {
            assert!(matches!(
                connect_paired(addr, &code),
                Err(PairError::WrongCode)
            ));
        }
        let (_s, v) = connect_paired(addr, &new_code).unwrap();
        assert_eq!(handle.join().unwrap(), v);
    }

    #[test]
    fn mismatched_channel_binding_fails_like_a_mitm() {
        // Same code, but each side sees a different TLS session (what a MITM causes).
        let (mut a, mut b) = duplex();
        let t = std::thread::spawn(move || pair_as_receiver(&mut b, "123456", &[1u8; 32]));
        assert!(matches!(
            pair_as_sender(&mut a, "123456", &[2u8; 32]),
            Err(PairError::WrongCode)
        ));
        assert!(matches!(t.join().unwrap(), Err(PairError::WrongCode)));
    }

    /// Bidirectional pipe built from a loopback TCP pair.
    fn duplex() -> (std::net::TcpStream, std::net::TcpStream) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (b, _) = l.accept().unwrap();
        (a, b)
    }
}
