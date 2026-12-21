//! P13.1: Ferry's self-hosted relay. iroh's relay server with:
//! - a self-signed certificate made on first start and kept in the data folder; devices pin its
//!   BLAKE3 hash (printed at start), so no certificate authority or domain is needed;
//! - an allow list (`allowed.txt`, one device id per line, read on every connection): an empty
//!   list admits nobody, and there is no password to guess or leave at a default.
//!
//! The relay only forwards encrypted QUIC packets between devices that are already paired; it
//! can't read them, and nearby devices never use it.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use iroh_base::EndpointId;
use iroh_relay::server::{
    Access, AccessControl, CertConfig, ClientRequest, RelayConfig, Server, ServerConfig, TlsConfig,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

pub const CERT: &str = "relay-cert.der";
pub const KEY: &str = "relay-key.der";
pub const ALLOWED: &str = "allowed.txt";

/// The certificate and key in `dir`, made (self-signed for `names`) if missing.
pub fn load_or_make_cert(
    dir: &Path,
    names: &[String],
) -> Result<(CertificateDer<'static>, PrivateKeyDer<'static>)> {
    let (cp, kp) = (dir.join(CERT), dir.join(KEY));
    if let (Ok(c), Ok(k)) = (std::fs::read(&cp), std::fs::read(&kp)) {
        return Ok((
            CertificateDer::from(c),
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(k)),
        ));
    }
    std::fs::create_dir_all(dir)?;
    let ck = rcgen::generate_simple_self_signed(names.to_vec()).context("make certificate")?;
    let cert = ck.cert.der().to_vec();
    let key = ck.signing_key.serialize_der();
    std::fs::write(&cp, &cert)?;
    write_private(&kp, &key)?;
    Ok((
        CertificateDer::from(cert),
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key)),
    ))
}

fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(data)?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, data)?;
        Ok(())
    }
}

/// The pin devices enter: BLAKE3 of the certificate, as ferry-core checks it.
pub fn pin(cert: &CertificateDer<'_>) -> String {
    blake3::hash(cert.as_ref()).to_hex().to_string()
}

/// Device ids in an allow list; lines that aren't ids (comments, blanks) are ignored.
pub fn parse_allowed(text: &str) -> HashSet<EndpointId> {
    text.lines()
        .map(|l| l.split('#').next().unwrap_or("").trim())
        .filter_map(|l| l.parse().ok())
        .collect()
}

/// Admits listed devices only; the list is read again on each connection.
#[derive(Debug)]
pub struct AllowList(pub PathBuf);

impl AccessControl for AllowList {
    async fn on_connect(&self, request: &ClientRequest) -> Access {
        let allowed = std::fs::read_to_string(&self.0)
            .map(|t| parse_allowed(&t))
            .unwrap_or_default();
        if allowed.contains(&request.endpoint_id()) {
            Access::Allow
        } else {
            Access::Deny {
                reason: Some("this device isn't on the relay's allow list".into()),
            }
        }
    }
}

/// Starts the relay: HTTPS on `https`, plain HTTP (captive-portal checks only) on `http`.
pub async fn serve(
    dir: &Path,
    names: &[String],
    http: SocketAddr,
    https: SocketAddr,
) -> Result<(Server, String)> {
    let (cert, key) = load_or_make_cert(dir, names)?;
    let pin = pin(&cert);
    let tls = rustls::ServerConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(vec![cert], key)?;
    let mut relay = RelayConfig::new(http);
    relay.tls = Some(TlsConfig::new(
        https,
        CertConfig::Manual { server_config: tls },
    ));
    relay.access = std::sync::Arc::new(AllowList(dir.join(ALLOWED)));
    let mut config = ServerConfig::default();
    config.relay = Some(relay);
    let server = Server::spawn(config).await.context("start the relay")?;
    Ok((server, pin))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_list_ignores_junk() {
        let k = iroh_base::SecretKey::from_bytes(&[7; 32]).public();
        let text = format!("# my phone\n{k}  # laptop\n\nnot-an-id\n");
        let set = parse_allowed(&text);
        assert_eq!(set.len(), 1);
        assert!(set.contains(&k));
        assert!(parse_allowed("").is_empty());
    }

    #[test]
    fn the_certificate_is_kept_and_pinned() {
        let dir = tempfile::tempdir().unwrap();
        let names = vec!["localhost".to_string()];
        let (c1, _) = load_or_make_cert(dir.path(), &names).unwrap();
        let (c2, _) = load_or_make_cert(dir.path(), &names).unwrap();
        assert_eq!(c1, c2);
        assert_eq!(pin(&c1).len(), 64);
        assert_eq!(pin(&c1), ferry_core::relay::pin_of(c1.as_ref()));
    }
}
