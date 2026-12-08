use anyhow::Result;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::ring;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{ClientConfig, DigitallySignedStruct, DistinguishedName, ServerConfig, SignatureScheme};
use seamkvm_core::config::Config;
use seamkvm_core::ipc::PendingPairing;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
pub struct TrustStore {
    trusted: Arc<Mutex<Vec<String>>>,
    pending: Arc<Mutex<HashMap<String, PendingPairing>>>,
}

impl TrustStore {
    pub fn new(initial: Vec<String>) -> Self {
        Self {
            trusted: Arc::new(Mutex::new(initial)),
            pending: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn is_trusted(&self, fp: &str) -> bool {
        self.trusted.lock().unwrap().iter().any(|t| t == fp)
    }

    pub fn add_trusted(&self, fp: String) {
        let mut guard = self.trusted.lock().unwrap();
        if !guard.contains(&fp) {
            guard.push(fp);
        }
    }

    pub fn trusted_list(&self) -> Vec<String> {
        self.trusted.lock().unwrap().clone()
    }

    pub fn register_pending(&self, fp: String, address: String) {
        let pin = pin_from_fingerprint(&fp);
        tracing::warn!("pending pairing registered for {} — PIN: {}", address, pin);
        let mut guard = self.pending.lock().unwrap();
        guard.insert(
            fp.clone(),
            PendingPairing {
                fingerprint: fp,
                pin,
                address,
            },
        );
    }

    pub fn pending_list(&self) -> Vec<PendingPairing> {
        self.pending.lock().unwrap().values().cloned().collect()
    }

    pub fn approve(&self, pin_or_prefix: &str) -> Option<String> {
        let mut guard = self.pending.lock().unwrap();
        let key = guard
            .iter()
            .find(|(fp, p)| p.pin == pin_or_prefix || fp.starts_with(pin_or_prefix))
            .map(|(fp, _)| fp.clone())?;
        guard.remove(&key);
        self.add_trusted(key.clone());
        Some(key)
    }

    pub fn reject(&self, pin_or_prefix: &str) -> bool {
        let mut guard = self.pending.lock().unwrap();
        if let Some(key) = guard
            .iter()
            .find(|(fp, p)| p.pin == pin_or_prefix || fp.starts_with(pin_or_prefix))
            .map(|(fp, _)| fp.clone())
        {
            guard.remove(&key);
            true
        } else {
            false
        }
    }
}

pub fn fingerprint_sha256(cert: &CertificateDer<'_>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(cert.as_ref());
    hex::encode(hasher.finalize())
}

pub fn pin_from_fingerprint(fp: &str) -> String {
    let bytes = fp.as_bytes();
    let mut acc: u32 = 0;
    for (i, b) in bytes.iter().take(8).enumerate() {
        acc = acc.wrapping_add((*b as u32) << ((i % 4) * 8));
    }
    format!("{:06}", acc % 1_000_000)
}

fn certs_dir() -> PathBuf {
    Config::config_dir().join("certs")
}

pub fn load_or_generate_identity(
    device_name: &str,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)> {
    let dir = certs_dir();
    std::fs::create_dir_all(&dir)?;
    let cert_path = dir.join("cert.pem");
    let key_path = dir.join("key.pem");

    if !cert_path.exists() || !key_path.exists() {
        let certified = rcgen::generate_simple_self_signed(vec![
            device_name.to_string(),
            "localhost".to_string(),
        ])?;
        std::fs::write(&cert_path, certified.cert.pem())?;
        std::fs::write(&key_path, certified.key_pair.serialize_pem())?;
    }

    let cert_pem = std::fs::read(&cert_path)?;
    let key_pem = std::fs::read(&key_path)?;

    let mut cert_reader = std::io::BufReader::new(cert_pem.as_slice());
    let certs: Vec<CertificateDer<'static>> =
        rustls_pki_types::pem::PemObject::pem_slice_iter(&cert_pem)
            .collect::<std::result::Result<Vec<_>, _>>()?;
    let _ = &mut cert_reader;

    let key = PrivateKeyDer::from_pem_slice(&key_pem)?;
    Ok((certs, key))
}

use rustls_pki_types::pem::PemObject;

#[derive(Debug)]
struct PinServerVerifier {
    trust: TrustStore,
    peer_addr: String,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for PinServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let fp = fingerprint_sha256(end_entity);
        if self.trust.is_trusted(&fp) {
            Ok(ServerCertVerified::assertion())
        } else {
            self.trust.register_pending(fp, self.peer_addr.clone());
            Err(rustls::Error::General("peer certificate not yet trusted (PIN pairing required)".into()))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

#[derive(Debug)]
struct PinClientVerifier {
    trust: TrustStore,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ClientCertVerifier for PinClientVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> std::result::Result<ClientCertVerified, rustls::Error> {
        let fp = fingerprint_sha256(end_entity);
        if self.trust.is_trusted(&fp) {
            Ok(ClientCertVerified::assertion())
        } else {
            self.trust.register_pending(fp, "inbound-peer".into());
            Err(rustls::Error::General("client certificate not yet trusted (PIN pairing required)".into()))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

pub fn build_server_config(
    certs: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    trust: TrustStore,
) -> Result<Arc<ServerConfig>> {
    let provider = Arc::new(ring::default_provider());
    let verifier = Arc::new(PinClientVerifier {
        trust,
        provider: provider.clone(),
    });
    let cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_client_cert_verifier(verifier)
        .with_single_cert(certs, key)?;
    Ok(Arc::new(cfg))
}

pub fn build_client_config(
    certs: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    trust: TrustStore,
    peer_addr: String,
) -> Result<Arc<ClientConfig>> {
    let provider = Arc::new(ring::default_provider());
    let verifier = Arc::new(PinServerVerifier {
        trust,
        peer_addr,
        provider: provider.clone(),
    });
    let cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(certs, key)?;
    Ok(Arc::new(cfg))
}
