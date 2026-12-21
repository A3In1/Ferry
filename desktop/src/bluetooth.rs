//! Bluetooth on Linux (P6.5): the computer as a BLE peripheral, exactly like the Mac, so the
//! Android app needs nothing new.
//!
//! - Advertises the rotating presence UUID (no name) and re-advertises when it rotates.
//! - Serves the fixed Ferry GATT service with Apple's standard L2CAP PSM characteristic
//!   (two bytes, little endian), which the phone reads before opening the channel.
//! - Listens for LE credit-based L2CAP channels on that PSM, unencrypted (Android can't open a
//!   secure channel without bonding; QUIC's TLS protects the session), and hands each to the
//!   core as a `ble:` stream bridge, which the core accepts only from paired devices.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use bluer::gatt::local::{Application, Characteristic, CharacteristicRead, Service};
use bluer::l2cap::{SocketAddr, StreamListener};
use ferry_core::node::Node;

/// The fixed GATT service holding the PSM (same as the Mac's).
pub const SERVICE: bluer::Uuid = bluer::Uuid::from_u128(0xf377e501_0000_1000_8000_00805f9b34fb);
/// Apple's CBUUIDL2CAPPSMCharacteristicString, which the Android app reads.
pub const PSM_CHAR: bluer::Uuid = bluer::Uuid::from_u128(0xabdd3056_28fa_441d_a470_55a75a52553a);
/// P7: nonce || tag, read by a backgrounded iPhone that found the fixed service.
pub const PRESENCE_CHAR: bluer::Uuid =
    bluer::Uuid::from_u128(0xf377e502_0000_1000_8000_00805f9b34fb);
/// A fixed PSM in the LE dynamic range (0x80 to 0xff); the phone reads it, so any free one works.
pub const PSM: u16 = 0x00f7;

/// The PSM characteristic's value.
pub fn psm_value(psm: u16) -> Vec<u8> {
    psm.to_le_bytes().to_vec()
}

/// The core's label for a channel from `addr`.
pub fn label(addr: &bluer::Address) -> String {
    let s = addr.to_string().replace(':', "");
    format!("ble:{}", &s[s.len().saturating_sub(8)..])
}

/// Runs until the process ends; logs and retries when Bluetooth is off or missing.
pub async fn run(node: Arc<Node>) {
    loop {
        if let Err(e) = serve(&node).await {
            tracing::info!("Bluetooth unavailable: {e:#}");
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}

async fn serve(node: &Arc<Node>) -> Result<()> {
    let session = bluer::Session::new().await.context("BlueZ")?;
    let adapter = session
        .default_adapter()
        .await
        .context("no Bluetooth adapter")?;
    anyhow::ensure!(adapter.is_powered().await?, "Bluetooth is off");
    let addr = adapter.address().await?;
    let kind = adapter.address_type().await?;

    let listener = StreamListener::bind(SocketAddr::new(addr, kind, PSM))
        .await
        .context("L2CAP listen")?;
    let psm = listener.as_ref().local_addr()?.psm;

    let app = Application {
        services: vec![Service {
            uuid: SERVICE,
            primary: true,
            characteristics: vec![
                Characteristic {
                    uuid: PSM_CHAR,
                    read: Some(CharacteristicRead {
                        read: true,
                        fun: Box::new(move |_req| Box::pin(async move { Ok(psm_value(psm)) })),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                Characteristic {
                    uuid: PRESENCE_CHAR,
                    read: Some(CharacteristicRead {
                        read: true,
                        fun: {
                            let node = node.clone();
                            Box::new(move |_req| {
                                let v = node.presence_char_value();
                                Box::pin(async move { Ok(v) })
                            })
                        },
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };
    let _gatt = adapter
        .serve_gatt_application(app)
        .await
        .context("GATT service")?;
    tracing::info!("Bluetooth up (L2CAP PSM {psm})");

    let mut advertised: Option<(String, bluer::adv::AdvertisementHandle)> = None;
    let mut tick = tokio::time::interval(Duration::from_secs(60));
    loop {
        tokio::select! {
            _ = tick.tick() => {
                // the presence UUID rotates; advertise the current one
                let uuid = node.presence_ble_uuid();
                // P7: with an iPhone or iPad paired, the fixed Ferry service goes in too
                let iphone = node.apple_phone_paired();
                let key = if iphone { format!("{uuid}+fixed") } else { uuid.clone() };
                if advertised.as_ref().is_some_and(|(u, _)| *u == key) {
                    continue;
                }
                let parsed: bluer::Uuid = uuid.parse().context("presence UUID")?;
                drop(advertised.take()); // the old advertisement goes first
                let mut uuids = BTreeSet::from([parsed]);
                if iphone {
                    uuids.insert(SERVICE);
                }
                let adv = bluer::adv::Advertisement {
                    advertisement_type: bluer::adv::Type::Peripheral,
                    service_uuids: uuids,
                    discoverable: Some(true),
                    ..Default::default()
                };
                let h = adapter.advertise(adv).await.context("advertise")?;
                advertised = Some((key, h));
            }
            accepted = listener.accept() => {
                let (stream, from) = accepted.context("L2CAP accept")?;
                let (node, label) = (node.clone(), label(&from.addr));
                tracing::info!("L2CAP channel open ({label})");
                tokio::spawn(async move {
                    match node.attach_stream(stream, label.clone()).await {
                        Ok(peer) => tracing::info!("Bluetooth bridge up ({label}, {})", &peer[..peer.len().min(10)]),
                        Err(e) => tracing::info!("Bluetooth bridge closed ({label}): {e:#}"),
                    }
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_mac_and_android() {
        // the Android app's BLE_SERVICE and BLE_PSM_CHAR
        assert_eq!(SERVICE.to_string(), "f377e501-0000-1000-8000-00805f9b34fb");
        assert_eq!(PSM_CHAR.to_string(), "abdd3056-28fa-441d-a470-55a75a52553a");
        // and the core's P7 constants
        assert_eq!(SERVICE.to_string(), ferry_core::discovery::FERRY_SERVICE);
        assert_eq!(
            PRESENCE_CHAR.to_string(),
            ferry_core::discovery::PRESENCE_CHAR
        );
        // Android's parsePsm: two bytes, little endian, non-zero
        assert_eq!(psm_value(0x00f7), vec![0xf7, 0x00]);
        assert!((0x80..=0xff).contains(&PSM));
        let a: bluer::Address = "AA:BB:CC:DD:EE:FF".parse().unwrap();
        assert_eq!(label(&a), "ble:CCDDEEFF");
    }
}
