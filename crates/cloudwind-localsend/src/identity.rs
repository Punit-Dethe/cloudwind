use crate::Result;
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{verify_tls12_signature, verify_tls13_signature},
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, ServerName, UnixTime},
    server::{
        danger::{ClientCertVerified, ClientCertVerifier},
        ParsedCertificate,
    },
    CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName, Error, ServerConfig,
    SignatureScheme,
};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    io::Write,
    path::Path,
    sync::{Arc, Mutex},
};

pub(crate) struct Identity {
    pub cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
}

impl Identity {
    pub fn load_or_create(path: &Path) -> Result<Self> {
        let contents = match fs::read(path) {
            Ok(contents) => contents,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let parent = path
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."));
                fs::create_dir_all(parent)?;
                let generated = rcgen::generate_simple_self_signed(vec!["cloudwind.local".into()])?;
                let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
                temporary.write_all(generated.cert.pem().as_bytes())?;
                temporary.write_all(generated.signing_key.serialize_pem().as_bytes())?;
                temporary.as_file().sync_all()?;
                match temporary.persist_noclobber(path) {
                    Ok(_) => {}
                    Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(err) => return Err(err.error.into()),
                }
                fs::read(path)?
            }
            Err(err) => return Err(err.into()),
        };
        Ok(Self {
            cert: CertificateDer::from_pem_slice(&contents)?,
            key: PrivateKeyDer::from_pem_slice(&contents)?,
        })
    }

    pub fn fingerprint(&self) -> String {
        fingerprint(&self.cert)
    }

    pub fn server_config(&self) -> Result<Arc<ServerConfig>> {
        let mut config = ServerConfig::builder_with_provider(Arc::new(provider()))
            .with_safe_default_protocol_versions()?
            .with_client_cert_verifier(Arc::new(PeerCertificate))
            .with_single_cert(vec![self.cert.clone()], self.key.clone_key())?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Arc::new(config))
    }

    pub fn client_config(&self, expected: String) -> Result<Arc<ClientConfig>> {
        let config = ClientConfig::builder_with_provider(Arc::new(provider()))
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedCertificate(expected)))
            .with_client_auth_cert(vec![self.cert.clone()], self.key.clone_key())?;
        Ok(Arc::new(config))
    }

    /// Client config for probing an unknown host: accepts any server certificate and records
    /// its fingerprint in `seen`, so the caller can bind the response to the presented key.
    pub fn capturing_client_config(
        &self,
        seen: Arc<Mutex<Option<String>>>,
    ) -> Result<Arc<ClientConfig>> {
        let config = ClientConfig::builder_with_provider(Arc::new(provider()))
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(CapturedCertificate(seen)))
            .with_client_auth_cert(vec![self.cert.clone()], self.key.clone_key())?;
        Ok(Arc::new(config))
    }
}

pub(crate) fn fingerprint(cert: &CertificateDer<'_>) -> String {
    format!("{:X}", Sha256::digest(cert.as_ref()))
}

fn provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

macro_rules! handshake_signatures {
    () => {
        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            signature: &DigitallySignedStruct,
        ) -> std::result::Result<HandshakeSignatureValid, Error> {
            verify_tls12_signature(
                message,
                cert,
                signature,
                &provider().signature_verification_algorithms,
            )
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            signature: &DigitallySignedStruct,
        ) -> std::result::Result<HandshakeSignatureValid, Error> {
            verify_tls13_signature(
                message,
                cert,
                signature,
                &provider().signature_verification_algorithms,
            )
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            provider()
                .signature_verification_algorithms
                .supported_schemes()
        }
    };
}

#[derive(Debug)]
struct PeerCertificate;

impl ClientCertVerifier for PeerCertificate {
    fn client_auth_mandatory(&self) -> bool {
        false
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        cert: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> std::result::Result<ClientCertVerified, Error> {
        // A device certificate has no CA. Rustls verifies proof of possession below,
        // and the policy separately decides whether the leaf fingerprint is trusted.
        ParsedCertificate::try_from(cert)?;
        Ok(ClientCertVerified::assertion())
    }

    handshake_signatures!();
}

#[derive(Debug)]
struct PinnedCertificate(String);

impl ServerCertVerifier for PinnedCertificate {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, Error> {
        if fingerprint(cert).eq_ignore_ascii_case(&self.0) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    handshake_signatures!();
}

#[derive(Debug)]
struct CapturedCertificate(Arc<Mutex<Option<String>>>);

impl ServerCertVerifier for CapturedCertificate {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, Error> {
        ParsedCertificate::try_from(cert)?;
        *self.0.lock().unwrap_or_else(|err| err.into_inner()) = Some(fingerprint(cert));
        Ok(ServerCertVerified::assertion())
    }

    handshake_signatures!();
}
