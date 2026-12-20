//! TLS setup for the Bridge's self-signed certificate.
//!
//! The Bridge serves a self-signed certificate. Instead of trusting it as a
//! CA (which fails on hostname or CA-flag checks), we pin it: the handshake
//! is accepted only if the server presents exactly one of the certificates
//! from `cert_path`. Handshake signatures are always verified.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, bail};
use tokio_rustls::rustls::{
    self, ClientConfig, DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, ring, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
};

use crate::config::{Config, TlsMode};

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

/// Accepts any server certificate but remembers it; handshake signatures
/// are still verified. Only for fetching the certificate once during setup,
/// never for a session.
#[derive(Debug)]
struct CaptureVerifier {
    seen: Mutex<Option<CertificateDer<'static>>>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for CaptureVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        *self.seen.lock().unwrap() = Some(end_entity.clone().into_owned());
        Ok(ServerCertVerified::assertion())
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

/// Connects to the Bridge and returns the certificate it presents
/// (trust on first use, like exporting it with `openssl s_client`).
pub async fn fetch_server_cert(
    host: &str,
    port: u16,
    mode: TlsMode,
    timeout: Duration,
) -> anyhow::Result<CertificateDer<'static>> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let host = host.trim_matches(['[', ']']);
    let fetch = async {
        let tcp = tokio::net::TcpStream::connect((host, port))
            .await
            .with_context(|| {
                format!("cannot connect to {host}:{port} – is Proton Mail Bridge running?")
            })?;
        let tcp = match mode {
            TlsMode::Tls => tcp,
            TlsMode::Starttls => {
                let mut r = BufReader::new(tcp);
                let mut line = String::new();
                r.read_line(&mut line).await?;
                if !line.starts_with("* OK") {
                    bail!(
                        "unexpected IMAP greeting from {host}:{port}: {}",
                        line.trim_end()
                    );
                }
                r.get_mut().write_all(b"a1 STARTTLS\r\n").await?;
                loop {
                    line.clear();
                    if r.read_line(&mut line).await? == 0 {
                        bail!("connection closed during STARTTLS");
                    }
                    if line.starts_with("a1 ") {
                        break;
                    }
                }
                if !line.starts_with("a1 OK") {
                    bail!("STARTTLS failed: {} – try tls = \"tls\"", line.trim_end());
                }
                r.into_inner()
            }
        };
        #[allow(deprecated)]
        let provider = Arc::new(ring::default_provider());
        let verifier = Arc::new(CaptureVerifier {
            seen: Mutex::new(None),
            provider: provider.clone(),
        });
        let cfg = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .context("TLS setup failed")?
            .dangerous()
            .with_custom_certificate_verifier(verifier.clone())
            .with_no_client_auth();
        let name = ServerName::try_from(host.to_string())
            .with_context(|| format!("invalid host {host:?}"))?;
        tokio_rustls::TlsConnector::from(Arc::new(cfg))
            .connect(name, tcp)
            .await
            .context("TLS handshake failed")?;
        verifier
            .seen
            .lock()
            .unwrap()
            .take()
            .context("server presented no certificate")
    };
    tokio::time::timeout(timeout, fetch)
        .await
        .with_context(|| format!("no answer from {host}:{port} within {timeout:?}"))?
}

fn base64(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// PEM encoding of a DER certificate.
pub fn to_pem(der: &[u8]) -> String {
    let b64 = base64(der);
    let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
    for line in b64.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(line).expect("base64 is ASCII"));
        pem.push('\n');
    }
    pem.push_str("-----END CERTIFICATE-----\n");
    pem
}

/// SHA-256 fingerprint as colon-separated upper-case hex.
pub fn fingerprint(der: &[u8]) -> String {
    ::ring::digest::digest(&::ring::digest::SHA256, der)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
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

    #[test]
    fn base64_vectors() {
        assert_eq!(base64(b"M"), "TQ==");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b""), "");
    }

    #[test]
    fn pem_round_trips() {
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["127.0.0.1".into()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let der = cert.der().to_vec();
        let pem = to_pem(&der);
        assert!(pem.starts_with("-----BEGIN CERTIFICATE-----\n"));
        assert!(pem.ends_with("-----END CERTIFICATE-----\n"));
        assert!(pem.lines().all(|l| l.len() <= 64));
        assert_eq!(
            load_pem_certs(pem.as_bytes()).unwrap()[0].as_ref(),
            &der[..]
        );
    }

    #[test]
    fn fingerprint_format() {
        let fp = fingerprint(b"abc");
        assert!(fp.starts_with("BA:78:16:BF"), "{fp}");
        assert_eq!(fp.len(), 95);
    }

    #[tokio::test]
    async fn fetches_cert_over_starttls() {
        let fake = crate::testutil::fake_server(None).await;
        let cert = fetch_server_cert(
            "127.0.0.1",
            fake.port,
            crate::config::TlsMode::Starttls,
            std::time::Duration::from_secs(5),
        )
        .await
        .unwrap();
        let expected = load_pem_certs(fake.cert_pem.as_bytes()).unwrap();
        assert_eq!(cert, expected[0]);
    }

    #[tokio::test]
    async fn fetch_reports_missing_bridge() {
        let err = fetch_server_cert(
            "127.0.0.1",
            1,
            crate::config::TlsMode::Starttls,
            std::time::Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("Bridge running"), "{err:#}");
    }
}
