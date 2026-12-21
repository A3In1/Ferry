//! P13.1: the user's own relay, for devices far apart (opt-in; off by default).
//!
//! Ferry never uses public relays. A user who wants their devices to reach each other across
//! networks runs `ferry-relay` (relay/, with a container image) on a server they control and
//! enters its address and pin on each device. The pin is the BLAKE3 hash of the relay's TLS
//! certificate (self-signed, made on the relay's first start); the TLS check accepts that
//! certificate and nothing else, so no certificate authority is trusted. The relay itself admits
//! only the device ids listed in its `allowed.txt` (empty = nobody; there is no password).
//! What crosses the relay is still the end-to-end QUIC session pinned to the paired keys.
//!
//! The setting lives in `<data dir>/relay.json` and takes effect when the node starts.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use iroh::RelayUrl;
use rustls::DigitallySignedStruct;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use serde::{Deserialize, Serialize};

pub const FILE: &str = "relay.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelaySettings {
    /// `https://relay.example.com` (or with a port).
    pub url: String,
    /// BLAKE3 of the relay's certificate, 64 hex digits (`ferry-relay` prints it).
    pub pin: String,
}

impl RelaySettings {
    pub fn validate(&self) -> Result<RelayUrl> {
        let url: RelayUrl = self.url.parse().context("relay address")?;
        ensure!(
            url.scheme() == "https",
            "the relay address must start with https://"
        );
        ensure!(
            self.pin.len() == 64 && self.pin.bytes().all(|b| b.is_ascii_hexdigit()),
            "the relay pin is 64 hex digits"
        );
        Ok(url)
    }

    pub fn load(data_dir: &Path) -> Result<Option<Self>> {
        match std::fs::read(data_dir.join(FILE)) {
            Ok(b) => Ok(Some(serde_json::from_slice(&b).context("relay.json")?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Saves (or with `None` removes) the setting; the node uses it from its next start.
    pub fn save(data_dir: &Path, s: Option<&Self>) -> Result<()> {
        let p = data_dir.join(FILE);
        match s {
            Some(s) => {
                s.validate()?;
                std::fs::write(&p, serde_json::to_vec_pretty(s)?)?;
            }
            None => match std::fs::remove_file(&p) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            },
        }
        Ok(())
    }
}

/// The pin of a certificate: BLAKE3 of its DER bytes, in hex.
pub fn pin_of(cert: &[u8]) -> String {
    blake3::hash(cert).to_hex().to_string()
}

/// Accepts exactly the pinned certificate (its signatures still checked with the provider).
#[derive(Debug)]
struct Pinned {
    pin: String,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if pin_of(end_entity).eq_ignore_ascii_case(&self.pin) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "the relay's certificate doesn't match its pin".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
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
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// The TLS setting for the relay connection: only the pinned certificate.
pub fn pinned_tls(pin: &str) -> iroh::tls::CaTlsConfig {
    let pin = pin.to_ascii_lowercase();
    iroh::tls::CaTlsConfig::custom_server_cert_verifier(Arc::new(move |provider| {
        Ok(Arc::new(Pinned {
            pin: pin.clone(),
            provider,
        }) as Arc<dyn ServerCertVerifier>)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_checked_and_saved() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(RelaySettings::load(dir.path()).unwrap(), None);
        let ok = RelaySettings {
            url: "https://relay.example.com".into(),
            pin: "a".repeat(64),
        };
        RelaySettings::save(dir.path(), Some(&ok)).unwrap();
        assert_eq!(RelaySettings::load(dir.path()).unwrap(), Some(ok));
        for bad in [
            RelaySettings {
                url: "http://relay.example.com".into(),
                pin: "a".repeat(64),
            },
            RelaySettings {
                url: "https://relay.example.com".into(),
                pin: "password".into(),
            },
        ] {
            assert!(RelaySettings::save(dir.path(), Some(&bad)).is_err());
        }
        RelaySettings::save(dir.path(), None).unwrap();
        assert_eq!(RelaySettings::load(dir.path()).unwrap(), None);
    }
}
