//! The direct Wi-Fi link on Linux (P6.6) through NetworkManager over D-Bus.
//!
//! - Host: an access-point connection with Ferry's name and passphrase and `ipv4.method shared`
//!   (NetworkManager's own DHCP on 10.42.0.0/24). Only when the Wi-Fi adapter can do AP mode.
//! - Join: a connection with `never-default` and `ignore-auto-dns` on IPv4, IPv6 off, so the
//!   phone's network never takes over routing or DNS. Asks first, like the Mac.
//! - Both are temporary profiles named "Ferry direct link"; deleting one lets NetworkManager
//!   reconnect the usual Wi-Fi. Any left behind by a crash are deleted at the next start.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use ferry_core::upgrade::{BoxFuture, DirectLink, Hosted, Purpose};
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
const PROFILE: &str = crate::logic::DIRECT_PROFILE;
/// NM_DEVICE_TYPE_WIFI
const WIFI: u32 = 2;
/// NM_WIFI_DEVICE_CAP_AP
const CAP_AP: u32 = 0x40;
/// NM_ACTIVE_CONNECTION_STATE_ACTIVATED, _DEACTIVATED
const ACTIVATED: u32 = 2;
const DEACTIVATED: u32 = 4;

type Section<'a> = HashMap<&'a str, Value<'a>>;
type Profile<'a> = HashMap<&'a str, Section<'a>>;

/// Asks the person whether to leave Wi-Fi: (peer id, peer name, bytes, purpose) → allowed.
pub type AskFn =
    Arc<dyn Fn(String, String, u64, Purpose) -> BoxFuture<'static, bool> + Send + Sync>;

pub struct NmDirect {
    ask: AskFn,
    /// The temporary profile we made, to delete on stop or leave.
    profile: Arc<Mutex<Option<OwnedObjectPath>>>,
}

fn bus() -> Result<Connection> {
    Connection::system().context("D-Bus system bus")
}

fn nm(c: &Connection) -> Result<Proxy<'static>> {
    Ok(Proxy::new(c, NM, NM_PATH, NM)?)
}

/// The first Wi-Fi adapter and its capabilities.
fn wifi_device(c: &Connection) -> Result<(OwnedObjectPath, u32)> {
    let devices: Vec<OwnedObjectPath> = nm(c)?.call("GetDevices", &())?;
    for d in devices {
        let dev = Proxy::new(c, NM, d.clone(), "org.freedesktop.NetworkManager.Device")?;
        if dev.get_property::<u32>("DeviceType")? == WIFI {
            let w = Proxy::new(
                c,
                NM,
                d.clone(),
                "org.freedesktop.NetworkManager.Device.Wireless",
            )?;
            let caps: u32 = w.get_property("WirelessCapabilities").unwrap_or(0);
            return Ok((d, caps));
        }
    }
    bail!("no Wi-Fi adapter")
}

/// (can host, can join) for LinkInfo; both false without NetworkManager or Wi-Fi.
pub fn abilities() -> (bool, bool) {
    match bus().and_then(|c| wifi_device(&c)) {
        Ok((_, caps)) => (caps & CAP_AP != 0, true),
        Err(_) => (false, false),
    }
}

fn delete(c: &Connection, path: &OwnedObjectPath) {
    let r = Proxy::new(
        c,
        NM,
        path.clone(),
        "org.freedesktop.NetworkManager.Settings.Connection",
    )
    .and_then(|p| p.call::<_, _, ()>("Delete", &()));
    if let Err(e) = r {
        tracing::debug!("delete direct-link profile: {e}");
    }
}

/// Deletes "Ferry direct link" profiles left by a crash (the usual Wi-Fi then reconnects).
pub fn clean_up_after_crash() {
    let Ok(c) = bus() else { return };
    let Ok(settings) = Proxy::new(
        &c,
        NM,
        SETTINGS_PATH,
        "org.freedesktop.NetworkManager.Settings",
    ) else {
        return;
    };
    let Ok(list) = settings.call::<_, _, Vec<OwnedObjectPath>>("ListConnections", &()) else {
        return;
    };
    for path in list {
        let Ok(p) = Proxy::new(
            &c,
            NM,
            path.clone(),
            "org.freedesktop.NetworkManager.Settings.Connection",
        ) else {
            continue;
        };
        let Ok(s) =
            p.call::<_, _, HashMap<String, HashMap<String, OwnedValue>>>("GetSettings", &())
        else {
            continue;
        };
        let id = s
            .get("connection")
            .and_then(|c| c.get("id"))
            .and_then(|v| String::try_from(v.clone()).ok());
        if id.as_deref() == Some(PROFILE) {
            tracing::info!("removing a direct-link profile left from an earlier run");
            delete(&c, &path);
        }
    }
}

fn connection_section(kind: &'static str) -> Section<'static> {
    HashMap::from([
        ("id", Value::from(PROFILE)),
        ("type", Value::from(kind)),
        ("autoconnect", Value::from(false)),
    ])
}

fn security(passphrase: &str) -> Section<'static> {
    HashMap::from([
        ("key-mgmt", Value::from("wpa-psk")),
        ("psk", Value::from(passphrase.to_string())),
        ("proto", Value::from(vec!["rsn"])),
        ("pairwise", Value::from(vec!["ccmp"])),
        ("group", Value::from(vec!["ccmp"])),
    ])
}

/// Adds and activates `profile` on the Wi-Fi adapter, waiting until it is up.
fn activate(c: &Connection, profile: Profile<'_>) -> Result<(OwnedObjectPath, OwnedObjectPath)> {
    let (dev, _) = wifi_device(c)?;
    let root = OwnedObjectPath::try_from("/")?;
    let (conn, active): (OwnedObjectPath, OwnedObjectPath) = nm(c)?
        .call("AddAndActivateConnection", &(profile, &dev, &root))
        .context("NetworkManager refused the profile")?;
    let ac = Proxy::new(
        c,
        NM,
        active.clone(),
        "org.freedesktop.NetworkManager.Connection.Active",
    )?;
    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
        match ac.get_property::<u32>("State") {
            Ok(ACTIVATED) => return Ok((conn, active)),
            Ok(DEACTIVATED) | Err(_) => {
                delete(c, &conn);
                bail!("the Wi-Fi connection didn't come up")
            }
            Ok(_) if Instant::now() > deadline => {
                delete(c, &conn);
                bail!("the Wi-Fi connection timed out")
            }
            Ok(_) => std::thread::sleep(Duration::from_millis(300)),
        }
    }
}

/// IPv4 addresses of an active connection.
fn addresses(c: &Connection, active: &OwnedObjectPath) -> Vec<std::net::IpAddr> {
    let r = (|| -> Result<Vec<std::net::IpAddr>> {
        let ac = Proxy::new(
            c,
            NM,
            active.clone(),
            "org.freedesktop.NetworkManager.Connection.Active",
        )?;
        let cfg: OwnedObjectPath = ac.get_property("Ip4Config")?;
        let ip4 = Proxy::new(c, NM, cfg, "org.freedesktop.NetworkManager.IP4Config")?;
        let data: Vec<HashMap<String, OwnedValue>> = ip4.get_property("AddressData")?;
        Ok(data
            .iter()
            .filter_map(|m| m.get("address"))
            .filter_map(|v| String::try_from(v.clone()).ok())
            .filter_map(|s| s.parse().ok())
            .collect())
    })();
    r.unwrap_or_default()
}

impl NmDirect {
    pub fn new(ask: AskFn) -> Arc<Self> {
        Arc::new(Self {
            ask,
            profile: Arc::new(Mutex::new(None)),
        })
    }

    /// Deletes our temporary profile on a plain thread (D-Bus calls block).
    fn drop_profile(&self) {
        let Some(path) = self.profile.lock().unwrap().take() else {
            return;
        };
        std::thread::spawn(move || {
            if let Ok(c) = bus() {
                delete(&c, &path);
            }
        });
    }
}

fn host_blocking(ssid: &str, passphrase: &str) -> Result<(Hosted, OwnedObjectPath)> {
    let c = bus()?;
    let (_, caps) = wifi_device(&c)?;
    anyhow::ensure!(
        caps & CAP_AP != 0,
        "this Wi-Fi adapter can't host a network"
    );
    let profile: Profile<'_> = HashMap::from([
        ("connection", connection_section("802-11-wireless")),
        (
            "802-11-wireless",
            HashMap::from([
                ("ssid", Value::from(ssid.as_bytes().to_vec())),
                ("mode", Value::from("ap")),
            ]),
        ),
        ("802-11-wireless-security", security(passphrase)),
        ("ipv4", HashMap::from([("method", Value::from("shared"))])),
        ("ipv6", HashMap::from([("method", Value::from("ignore"))])),
    ]);
    let (conn, active) = activate(&c, profile)?;
    let mut ips = addresses(&c, &active);
    if ips.is_empty() {
        ips.push([10, 42, 0, 1].into()); // NetworkManager's shared-mode default
    }
    Ok((
        Hosted {
            channel_mhz: 0,
            ips,
        },
        conn,
    ))
}

fn join_blocking(ssid: &str, passphrase: &str) -> Result<OwnedObjectPath> {
    let c = bus()?;
    let profile: Profile<'_> = HashMap::from([
        ("connection", connection_section("802-11-wireless")),
        (
            "802-11-wireless",
            HashMap::from([
                ("ssid", Value::from(ssid.as_bytes().to_vec())),
                ("mode", Value::from("infrastructure")),
            ]),
        ),
        ("802-11-wireless-security", security(passphrase)),
        (
            "ipv4",
            HashMap::from([
                ("method", Value::from("auto")),
                ("never-default", Value::from(true)),
                ("ignore-auto-dns", Value::from(true)),
            ]),
        ),
        ("ipv6", HashMap::from([("method", Value::from("ignore"))])),
    ]);
    Ok(activate(&c, profile)?.0)
}

impl DirectLink for NmDirect {
    fn host<'a>(
        &'a self,
        ssid: &'a str,
        passphrase: &'a str,
        _peer_platform: &'a str,
    ) -> BoxFuture<'a, Result<Hosted>> {
        let (s, p) = (ssid.to_string(), passphrase.to_string());
        let slot = self.profile.clone();
        Box::pin(async move {
            let (hosted, conn) =
                tokio::task::spawn_blocking(move || host_blocking(&s, &p)).await??;
            *slot.lock().unwrap() = Some(conn);
            Ok(hosted)
        })
    }

    fn stop_host(&self) {
        self.drop_profile();
    }

    fn allow_join<'a>(
        &'a self,
        peer_id: &'a str,
        peer_name: &'a str,
        bytes: u64,
        purpose: Purpose,
    ) -> BoxFuture<'a, bool> {
        (self.ask)(peer_id.into(), peer_name.into(), bytes, purpose)
    }

    fn join<'a>(
        &'a self,
        ssid: &'a str,
        passphrase: &'a str,
        _channel_mhz: u32,
    ) -> BoxFuture<'a, Result<()>> {
        let (s, p) = (ssid.to_string(), passphrase.to_string());
        let slot = self.profile.clone();
        Box::pin(async move {
            anyhow::ensure!(s.starts_with("DIRECT-Fy-"), "not a Ferry network");
            let conn = tokio::task::spawn_blocking(move || join_blocking(&s, &p)).await??;
            *slot.lock().unwrap() = Some(conn);
            Ok(())
        })
    }

    fn leave(&self) {
        self.drop_profile();
    }
}
