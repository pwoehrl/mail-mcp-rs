//! TLS setup for the Bridge's self-signed certificate.
//!
//! The Bridge serves a self-signed certificate. Instead of trusting it as a
//! CA (which fails on hostname or CA-flag checks), we pin it: the handshake
//! is accepted only if the server presents exactly one of the certificates
//! from `cert_path`. Handshake signatures are always verified.

use std::sync::Arc;

use anyhow::{Context, bail};
use tokio_rustls::rustls::{
    self, ClientConfig, DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, ring, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
};

use crate::config::Config;

#[derive(Debug)]
struct PinnedVerifier {
    /// `None` accepts any certificate (`accept_invalid_certs`, localhost only).
    pinned: Option<Vec<CertificateDer<'static>>>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match &self.pinned {
            None => Ok(ServerCertVerified::assertion()),
            Some(certs) if certs.iter().any(|c| c.as_ref() == end_entity.as_ref()) => {
                Ok(ServerCertVerified::assertion())
            }
            Some(_) => Err(rustls::Error::General(
                "server certificate does not match the pinned Bridge certificate (cert_path)"
                    .into(),
            )),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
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
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub fn load_pem_certs(pem: &[u8]) -> anyhow::Result<Vec<CertificateDer<'static>>> {
    let certs: Vec<_> = rustls_pemfile::certs(&mut &pem[..])
        .collect::<Result<_, _>>()
        .context("invalid PEM certificate")?;
    if certs.is_empty() {
        bail!("no certificate found in PEM data");
    }
    Ok(certs)
}

pub fn client_config(cfg: &Config) -> anyhow::Result<ClientConfig> {
    let pinned = match (&cfg.cert_path, cfg.accept_invalid_certs) {
        (Some(path), _) => {
            let pem = std::fs::read(path)
                .with_context(|| format!("cannot read cert_path {}", path.display()))?;
            Some(load_pem_certs(&pem).with_context(|| format!("in {}", path.display()))?)
        }
        (None, true) => None,
        (None, false) => bail!(
            "set `cert_path` to the certificate exported from Proton Mail Bridge \
             (Settings → Advanced → Export TLS certificates), \
             or `accept_invalid_certs = true` for a local Bridge"
        ),
    };
    // ring is deprecated in rustls for lacking post-quantum key exchange; the
    // Bridge connection never leaves the local machine, so ring is kept to
    // avoid the aws-lc C toolchain dependency.
    #[allow(deprecated)]
    let provider = Arc::new(ring::default_provider());
    let verifier = Arc::new(PinnedVerifier {
        pinned,
        provider: provider.clone(),
    });
    Ok(ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .context("TLS setup failed")?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_pem_is_rejected() {
        assert!(load_pem_certs(b"").is_err());
        assert!(load_pem_certs(b"not a cert").is_err());
    }

    #[test]
    fn config_without_trust_setting_is_rejected() {
        let cfg = Config::from_toml_str(r#"username = "me""#).unwrap();
        let err = client_config(&cfg).unwrap_err().to_string();
        assert!(err.contains("cert_path"), "{err}");
    }

    #[test]
    fn accept_invalid_certs_builds_config() {
        let cfg = Config::from_toml_str("username = \"me\"\naccept_invalid_certs = true").unwrap();
        assert!(client_config(&cfg).is_ok());
    }
}
