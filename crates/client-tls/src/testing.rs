// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Real handshakes on loopback, for the tests of whatever builds a client
//! configuration: a rustls server on 127.0.0.1 that takes one connection,
//! offers the key exchange groups it is given, and tells which group was
//! agreed, whether it asked again (HelloRetryRequest) and what the first
//! ClientHello listed. Nothing leaves the machine.
//!
//! The server has no certificate a client could check: a client with its
//! real roots stops at the certificate, after the key exchange was agreed
//! (what these tests are about); [`trusting`] gives a configuration the
//! verifier that lets the handshake end, its signature schemes those of
//! the provider, so the ClientHello stays the same.

use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::ClientConnectionData;
use rustls::crypto::{aws_lc_rs, CryptoProvider, SupportedKxGroup};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::{ClientHello, ResolvesServerCert, ServerConnectionData};
use rustls::sign::CertifiedKey;
use rustls::{
    CipherSuite, ClientConfig, ClientConnection, ConnectionCommon, DigitallySignedStruct,
    HandshakeKind, NamedGroup, ServerConfig, ServerConnection, SignatureScheme,
};

/// The name a client of [`handshake`] asks for.
pub const HOST: &str = "relay.test";

/// How long either side waits for the other.
const PATIENCE: Duration = Duration::from_secs(10);

/// A server as nginx with OpenSSL 3.5 is on our hosts: the hybrid first,
/// then the classical groups.
pub fn hybrid_server() -> Vec<&'static dyn SupportedKxGroup> {
    vec![
        aws_lc_rs::kx_group::X25519MLKEM768,
        aws_lc_rs::kx_group::X25519,
        aws_lc_rs::kx_group::SECP256R1,
    ]
}

/// A server that knows no ML-KEM and offers X25519 alone.
pub fn classical_server() -> Vec<&'static dyn SupportedKxGroup> {
    vec![aws_lc_rs::kx_group::X25519]
}

/// A server of P-256 alone: no share a client sends first fits it, so it
/// asks again. It shows that a HelloRetryRequest is seen when there is one.
pub fn p256_server() -> Vec<&'static dyn SupportedKxGroup> {
    vec![aws_lc_rs::kx_group::SECP256R1]
}

/// What the server read in the first ClientHello.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hello {
    pub groups: Vec<NamedGroup>,
    pub signature_schemes: Vec<SignatureScheme>,
    pub cipher_suites: Vec<CipherSuite>,
}

/// What one side of a handshake ended with.
#[derive(Debug)]
pub struct Side {
    /// The group of the key exchange, once the ServerHello was made or read.
    pub group: Option<NamedGroup>,
    /// The server asked again (HelloRetryRequest).
    pub retried: bool,
    /// `Ok` when the handshake ended on this side.
    pub outcome: Result<(), String>,
}

/// What the server of [`serve`] saw.
#[derive(Debug)]
pub struct Served {
    pub side: Side,
    pub hello: Option<Hello>,
}

/// A server on loopback for one connection, offering `groups`: its address
/// and the thread that tells what it saw once the connection is over.
pub fn serve(groups: Vec<&'static dyn SupportedKxGroup>) -> (SocketAddr, JoinHandle<Served>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port on loopback");
    let addr = listener.local_addr().expect("the address of the port");
    let hello = Arc::new(Mutex::new(None));
    let config = Arc::new(server_config(groups, hello.clone()));
    let thread = std::thread::spawn(move || {
        let mut conn = ServerConnection::new(config).expect("a server connection");
        let outcome = accept(&listener)
            .and_then(|mut sock| drive::<ServerConnectionData>(&mut conn, &mut sock));
        let side = side(&conn, outcome);
        let hello = hello.lock().expect("the hello").clone();
        Served { side, hello }
    });
    (addr, thread)
}

/// One handshake of `config` with a server on loopback offering `groups`:
/// what the client ended with and what the server saw.
pub fn handshake(
    config: ClientConfig,
    groups: Vec<&'static dyn SupportedKxGroup>,
) -> (Side, Served) {
    let (addr, server) = serve(groups);
    let name = ServerName::try_from(HOST).expect("a name");
    let mut conn = ClientConnection::new(Arc::new(config), name).expect("a client connection");
    let mut sock = TcpStream::connect(addr).expect("the server on loopback");
    sock.set_read_timeout(Some(PATIENCE))
        .expect("a read timeout");
    let outcome = drive::<ClientConnectionData>(&mut conn, &mut sock);
    if outcome.is_err() {
        let _ = sock.shutdown(std::net::Shutdown::Both);
    }
    // The socket lives until the server has read the last flight.
    let served = server.join().expect("the server thread");
    (side(&conn, outcome), served)
}

/// A client configuration of `provider` with [`trusting`]'s verifier.
pub fn client(provider: CryptoProvider) -> ClientConfig {
    let provider = Arc::new(provider);
    let schemes = provider
        .signature_verification_algorithms
        .supported_schemes();
    ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("the provider's versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Trusting(schemes)))
        .with_no_client_auth()
}

/// `config` with a verifier that takes the test server's certificate and
/// lists the signature schemes of the config's own provider, as the
/// verifier of its roots does.
pub fn trusting(mut config: ClientConfig) -> ClientConfig {
    let schemes = config
        .crypto_provider()
        .signature_verification_algorithms
        .supported_schemes();
    config
        .dangerous()
        .set_certificate_verifier(Arc::new(Trusting(schemes)));
    config
}

fn side<D>(conn: &ConnectionCommon<D>, outcome: Result<(), String>) -> Side {
    Side {
        group: conn.negotiated_key_exchange_group().map(|g| g.name()),
        retried: conn.handshake_kind() == Some(HandshakeKind::FullWithHelloRetryRequest),
        outcome,
    }
}

fn accept(listener: &TcpListener) -> Result<TcpStream, String> {
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let until = Instant::now() + PATIENCE;
    loop {
        match listener.accept() {
            Ok((sock, _)) => {
                sock.set_nonblocking(false).map_err(|e| e.to_string())?;
                sock.set_read_timeout(Some(PATIENCE))
                    .map_err(|e| e.to_string())?;
                return Ok(sock);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(format!("no client came: {e}")),
        }
    }
}

fn drive<D>(conn: &mut ConnectionCommon<D>, sock: &mut TcpStream) -> Result<(), String> {
    while conn.is_handshaking() {
        match conn.complete_io(sock) {
            Ok((0, 0)) => return Err("the peer closed the connection".into()),
            Ok(_) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    while conn.wants_write() {
        conn.write_tls(sock).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn server_config(
    groups: Vec<&'static dyn SupportedKxGroup>,
    hello: Arc<Mutex<Option<Hello>>>,
) -> ServerConfig {
    let provider = Arc::new(CryptoProvider {
        kx_groups: groups,
        ..aws_lc_rs::default_provider()
    });
    let key = provider
        .key_provider
        .load_private_key(PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            ed25519_pkcs8(),
        )))
        .expect("an Ed25519 key");
    let certified = Arc::new(CertifiedKey::new(
        vec![CertificateDer::from(b"no certificate".to_vec())],
        key,
    ));
    ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("the provider's versions")
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(Recorder { certified, hello }))
}

/// An Ed25519 key in PKCS#8 v1 (RFC 8410) with a fixed seed: made for a
/// test server that lives as long as one test.
fn ed25519_pkcs8() -> Vec<u8> {
    let mut der = vec![
        0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04,
        0x20,
    ];
    der.extend_from_slice(&[0x5a; 32]);
    der
}

/// Gives the one key and writes down the first ClientHello.
#[derive(Debug)]
struct Recorder {
    certified: Arc<CertifiedKey>,
    hello: Arc<Mutex<Option<Hello>>>,
}

impl ResolvesServerCert for Recorder {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let mut seen = self.hello.lock().expect("the hello");
        if seen.is_none() {
            *seen = Some(Hello {
                groups: hello
                    .named_groups()
                    .map(<[NamedGroup]>::to_vec)
                    .unwrap_or_default(),
                signature_schemes: hello.signature_schemes().to_vec(),
                cipher_suites: hello.cipher_suites().to_vec(),
            });
        }
        Some(self.certified.clone())
    }
}

/// Takes any certificate and any signature; lists the schemes it is given.
#[derive(Debug)]
struct Trusting(Vec<SignatureScheme>);

impl ServerCertVerifier for Trusting {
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
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.clone()
    }
}
