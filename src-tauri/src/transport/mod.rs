//! v1 transport: kernel TCP + TLS 1.3 (rustls on aws-lc-rs).
//!
//! Each receiver session uses a fresh self-signed certificate. The client does not
//! trust it by itself: the TLS session is authenticated afterwards by SPAKE2 pairing,
//! which is bound to this exact TLS session through the RFC 5705 keying-material
//! exporter (see `pairing`). A man-in-the-middle gets two different TLS sessions,
//! so the exporters differ and pairing confirmation fails.

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{
    ClientConfig, ClientConnection, ConnectionCommon, DigitallySignedStruct, ServerConfig,
    ServerConnection, SignatureScheme, StreamOwned,
};
use serde::{de::DeserializeOwned, Serialize};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

pub type TlsServerStream = StreamOwned<ServerConnection, TcpStream>;
pub type TlsClientStream = StreamOwned<ClientConnection, TcpStream>;

/// Default TCP port the receiver listens on (falls back to any free port if taken).
pub const DEFAULT_TCP_PORT: u16 = 47_820;

/// Largest control message we will accept from a peer (manifests for huge trees fit).
pub const MAX_FRAME_BYTES: u32 = 64 * 1024 * 1024;

const EXPORTER_LABEL: &[u8] = b"EXPORTER-freshmove-pairing-v1";

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

fn tls_err(e: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e.to_string())
}

/// TLS 1.3-only server config with a fresh, in-memory self-signed certificate.
pub fn server_config() -> io::Result<Arc<ServerConfig>> {
    let ck =
        rcgen::generate_simple_self_signed(vec!["freshmove.local".to_string()]).map_err(tls_err)?;
    let cert = ck.cert.der().clone();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(ck.signing_key.serialize_der()));
    let cfg = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(tls_err)?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .map_err(tls_err)?;
    Ok(Arc::new(cfg))
}

/// TLS 1.3-only client config. Server identity is proven later by pairing (see module docs).
pub fn client_config() -> io::Result<Arc<ClientConfig>> {
    let provider = provider();
    let cfg = ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(tls_err)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PairingBoundVerifier(provider)))
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

/// Accepts any certificate but still checks the TLS 1.3 handshake signature, so the
/// server must hold the private key of the cert it presented.
#[derive(Debug)]
struct PairingBoundVerifier(Arc<CryptoProvider>);

impl ServerCertVerifier for PairingBoundVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.2 is not allowed".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn tune(tcp: &TcpStream) -> io::Result<()> {
    tcp.set_nodelay(true)?;
    // A peer that sends nothing for this long is treated as disconnected. No write
    // timeout: a slow disk on the other side legitimately stalls our writes.
    tcp.set_read_timeout(Some(IDLE_TIMEOUT))
}

pub const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

fn finish_handshake<C, D>(stream: &mut StreamOwned<C, TcpStream>) -> io::Result<()>
where
    C: std::ops::DerefMut<Target = ConnectionCommon<D>>,
    D: rustls::SideData,
{
    while stream.conn.is_handshaking() {
        stream.conn.complete_io(&mut stream.sock)?;
    }
    Ok(())
}

/// Connect to a receiver and complete the TLS 1.3 handshake.
pub fn connect(addr: SocketAddr) -> io::Result<TlsClientStream> {
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(5))?;
    tune(&tcp)?;
    let name = ServerName::try_from("freshmove.local").map_err(tls_err)?;
    let conn = ClientConnection::new(client_config()?, name).map_err(tls_err)?;
    let mut stream = StreamOwned::new(conn, tcp);
    finish_handshake(&mut stream)?;
    Ok(stream)
}

/// Wrap an accepted TCP socket in TLS 1.3 and complete the handshake.
pub fn accept(tcp: TcpStream, cfg: Arc<ServerConfig>) -> io::Result<TlsServerStream> {
    tune(&tcp)?;
    let conn = ServerConnection::new(cfg).map_err(tls_err)?;
    let mut stream = StreamOwned::new(conn, tcp);
    finish_handshake(&mut stream)?;
    Ok(stream)
}

/// 32 bytes unique to this TLS session; both honest peers compute the same value.
pub fn channel_binding<D: rustls::SideData>(conn: &ConnectionCommon<D>) -> io::Result<[u8; 32]> {
    conn.export_keying_material([0u8; 32], EXPORTER_LABEL, None)
        .map_err(tls_err)
}

/// Write one length-prefixed frame.
pub fn write_frame(w: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    let len = u32::try_from(bytes.len())
        .ok()
        .filter(|l| *l <= MAX_FRAME_BYTES)
        .ok_or_else(|| tls_err("frame too large"))?;
    w.write_all(&len.to_be_bytes())?;
    w.write_all(bytes)
}

/// Read one length-prefixed frame, refusing anything over `MAX_FRAME_BYTES`.
pub fn read_frame(r: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len);
    if len > MAX_FRAME_BYTES {
        return Err(tls_err("peer sent an oversized frame"));
    }
    let mut buf = vec![0u8; len as usize];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

pub fn write_json<T: Serialize>(w: &mut impl Write, value: &T) -> io::Result<()> {
    write_frame(w, &serde_json::to_vec(value).map_err(tls_err)?)
}

pub fn read_json<T: DeserializeOwned>(r: &mut impl Read) -> io::Result<T> {
    serde_json::from_slice(&read_frame(r)?).map_err(tls_err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn tls13_roundtrip_and_matching_channel_binding() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let cfg = server_config().unwrap();

        let server = std::thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            let mut s = accept(tcp, cfg).unwrap();
            let msg = read_frame(&mut s).unwrap();
            write_frame(&mut s, &msg).unwrap();
            s.flush().unwrap();
            assert_eq!(
                s.conn.protocol_version(),
                Some(rustls::ProtocolVersion::TLSv1_3)
            );
            channel_binding(&s.conn).unwrap()
        });

        let mut c = connect(addr).unwrap();
        write_frame(&mut c, b"hello").unwrap();
        c.flush().unwrap();
        assert_eq!(read_frame(&mut c).unwrap(), b"hello");
        let client_binding = channel_binding(&c.conn).unwrap();
        assert_eq!(server.join().unwrap(), client_binding);
    }

    #[test]
    fn rejects_oversized_frame_header() {
        let mut data = (MAX_FRAME_BYTES + 1).to_be_bytes().to_vec();
        data.extend_from_slice(b"x");
        assert!(read_frame(&mut data.as_slice()).is_err());
    }
}
