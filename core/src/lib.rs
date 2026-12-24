//! Ferry core: identity, pairing, sessions and channels shared by the Mac and Android apps.

#[cfg(not(target_os = "android"))]
pub mod adb;
pub mod audio;
pub mod camera;
pub mod capabilities;
pub mod channel;
pub mod codes;
pub mod discovery;
pub mod drop;
pub mod file;
pub mod fsp2;
#[cfg(feature = "fuzzing")]
pub mod fuzz;
pub mod hotspot;
pub mod identity;
pub mod keymap;
pub mod keystore;
pub mod marks;
pub mod media;
pub mod migrate;
pub mod node;
pub mod pairing;
pub mod photos;
pub mod relay;
pub mod remote;
pub mod sanitize;
pub mod services;
pub mod trust;
pub mod tunnel;
pub mod unlock;
pub mod upgrade;
pub mod usb;
#[cfg(test)]
mod vectors;

pub use ferry_proto::v1 as proto;

/// ALPN for a session between already-paired devices.
pub const ALPN_SESSION: &[u8] = b"ferry/1";
/// ALPN for the one-time pairing exchange.
pub const ALPN_PAIR: &[u8] = b"ferry/pair/1";
/// ALPN for pairing with a typed 8-digit code (SPAKE2).
pub const ALPN_PAIR_CODE: &[u8] = b"ferry/pair/2";
pub const PROTOCOL_VERSION: u32 = 1;
/// mDNS service type, also what the native apps register with Bonjour/NsdManager.
pub const MDNS_SERVICE: &str = "_ferry._udp.local.";

/// The TLS crypto provider the core's own connections use (ring, with the post-quantum key exchange
/// first). The desktop app hands it to reqwest for the update check, so the app has one provider, not two.
pub fn tls_provider() -> std::sync::Arc<rustls::crypto::CryptoProvider> {
    iroh::tls::default_provider()
}
