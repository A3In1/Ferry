//! Instant hotspot on Windows and Linux: keep the hotspot an Android phone shared with this
//! computer (in the OS key store, never in settings.json), tell whether the computer is online,
//! and join or leave the phone's hotspot. When to do which is `ferry_core::hotspot::Watch`.
//!
//! The join uses its own profile, "Ferry phone hotspot", that never connects by itself: Linux
//! through NetworkManager (a normal connection, so the phone becomes the internet route while
//! it's up), Windows through `netsh wlan` like the direct link. Leaving deletes the profile and
//! the usual Wi-Fi comes back.

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// The profile name on both systems.
pub const PROFILE: &str = "Ferry phone hotspot";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Details {
    pub ssid: String,
    pub password: String,
}

fn entry_name(peer: &str) -> String {
    format!("hotspot-{peer}")
}

/// What the phone shared, or `None`. `store`: the OS key store (`crate::keys::OsKeyStore`).
pub fn load(store: &dyn ferry_core::keystore::KeyStore, peer: &str) -> Option<Details> {
    let bytes = store.get(&entry_name(peer)).ok().flatten()?;
    let d: Details = serde_json::from_slice(&bytes).ok()?;
    // kept before open hotspots were refused: not joined any more
    ferry_core::hotspot::valid_details(&d.ssid, &d.password).ok()?;
    Some(d)
}

/// Saves `details`, or forgets them when the name is empty (the phone stopped sharing).
pub fn save(
    store: &dyn ferry_core::keystore::KeyStore,
    peer: &str,
    details: &Details,
) -> Result<()> {
    if details.ssid.is_empty() {
        return store.delete(&entry_name(peer));
    }
    if let Err(why) = ferry_core::hotspot::valid_details(&details.ssid, &details.password) {
        anyhow::bail!("{why}");
    }
    store.put(&entry_name(peer), &serde_json::to_vec(details)?)
}

#[cfg(target_os = "linux")]
mod sys {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    use anyhow::{Context, Result, bail};
    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    use super::{Details, PROFILE};

    const NM: &str = "org.freedesktop.NetworkManager";
    const NM_PATH: &str = "/org/freedesktop/NetworkManager";
    const SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
    /// NM_DEVICE_TYPE_WIFI
    const WIFI: u32 = 2;
    /// NM_ACTIVE_CONNECTION_STATE_ACTIVATED, _DEACTIVATED
    const ACTIVATED: u32 = 2;
    const DEACTIVATED: u32 = 4;

    fn bus() -> Result<Connection> {
        Connection::system().context("D-Bus system bus")
    }

    fn nm(c: &Connection) -> Result<Proxy<'static>> {
        Ok(Proxy::new(c, NM, NM_PATH, NM)?)
    }

    /// Online by NetworkManager: connected to the internet, or to a network when it doesn't
    /// check connectivity. Without NetworkManager: assumed online (nothing to do).
    pub fn online() -> bool {
        let r = (|| -> Result<bool> {
            let c = bus()?;
            let nm = nm(&c)?;
            let state: u32 = nm.get_property("State")?;
            let connectivity: u32 = nm.get_property("Connectivity").unwrap_or(0);
            Ok(crate::logic::nm_online(state, connectivity))
        })();
        r.unwrap_or(true)
    }

    fn wifi_device(c: &Connection) -> Result<OwnedObjectPath> {
        let devices: Vec<OwnedObjectPath> = nm(c)?.call("GetDevices", &())?;
        for d in devices {
            let dev = Proxy::new(c, NM, d.clone(), "org.freedesktop.NetworkManager.Device")?;
            if dev.get_property::<u32>("DeviceType")? == WIFI {
                return Ok(d);
            }
        }
        bail!("this computer has no Wi-Fi adapter")
    }

    /// Our profiles, by path.
    fn ours(c: &Connection) -> Vec<OwnedObjectPath> {
        let r = (|| -> Result<Vec<OwnedObjectPath>> {
            let settings = Proxy::new(
                c,
                NM,
                SETTINGS_PATH,
                "org.freedesktop.NetworkManager.Settings",
            )?;
            let list: Vec<OwnedObjectPath> = settings.call("ListConnections", &())?;
            let mut out = Vec::new();
            for path in list {
                let p = Proxy::new(
                    c,
                    NM,
                    path.clone(),
                    "org.freedesktop.NetworkManager.Settings.Connection",
                )?;
                let s: HashMap<String, HashMap<String, OwnedValue>> = p.call("GetSettings", &())?;
                let id = s
                    .get("connection")
                    .and_then(|c| c.get("id"))
                    .and_then(|v| String::try_from(v.clone()).ok());
                if id.as_deref() == Some(PROFILE) {
                    out.push(path);
                }
            }
            Ok(out)
        })();
        r.unwrap_or_default()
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
            tracing::debug!("delete phone hotspot profile: {e}");
        }
    }

    /// True while our profile is the active Wi-Fi connection.
    pub fn joined() -> bool {
        let r = (|| -> Result<bool> {
            let c = bus()?;
            let active: Vec<OwnedObjectPath> = nm(&c)?.get_property("ActiveConnections")?;
            for a in active {
                let p = Proxy::new(
                    &c,
                    NM,
                    a,
                    "org.freedesktop.NetworkManager.Connection.Active",
                )?;
                let id: String = p.get_property("Id").unwrap_or_default();
                if id == PROFILE {
                    return Ok(true);
                }
            }
            Ok(false)
        })();
        r.unwrap_or(false)
    }

    /// Scans, then adds and activates our profile, waiting until it is up. Fails quickly when
    /// the phone's hotspot isn't on yet.
    pub fn join(d: &Details) -> Result<()> {
        let c = bus()?;
        let dev = wifi_device(&c)?;
        if let Ok(w) = Proxy::new(
            &c,
            NM,
            dev.clone(),
            "org.freedesktop.NetworkManager.Device.Wireless",
        ) {
            let opts: HashMap<&str, Value<'_>> = HashMap::new();
            let _ = w.call::<_, _, ()>("RequestScan", &(opts,));
            std::thread::sleep(Duration::from_secs(3));
        }
        for old in ours(&c) {
            delete(&c, &old);
        }
        type Section<'a> = HashMap<&'a str, Value<'a>>;
        let mut profile: HashMap<&str, Section<'_>> = HashMap::from([
            (
                "connection",
                HashMap::from([
                    ("id", Value::from(PROFILE)),
                    ("type", Value::from("802-11-wireless")),
                    ("autoconnect", Value::from(false)),
                ]),
            ),
            (
                "802-11-wireless",
                HashMap::from([
                    ("ssid", Value::from(d.ssid.as_bytes().to_vec())),
                    ("mode", Value::from("infrastructure")),
                ]),
            ),
            ("ipv4", HashMap::from([("method", Value::from("auto"))])),
            ("ipv6", HashMap::from([("method", Value::from("auto"))])),
        ]);
        if !d.password.is_empty() {
            profile.insert(
                "802-11-wireless-security",
                HashMap::from([
                    ("key-mgmt", Value::from("wpa-psk")),
                    ("psk", Value::from(d.password.clone())),
                ]),
            );
        }
        let root = OwnedObjectPath::try_from("/")?;
        let (conn, active): (OwnedObjectPath, OwnedObjectPath) = nm(&c)?
            .call("AddAndActivateConnection", &(profile, &dev, &root))
            .context("NetworkManager refused the phone's hotspot")?;
        let ac = Proxy::new(
            &c,
            NM,
            active,
            "org.freedesktop.NetworkManager.Connection.Active",
        )?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            match ac.get_property::<u32>("State") {
                Ok(ACTIVATED) => return Ok(()),
                Ok(DEACTIVATED) | Err(_) => {
                    delete(&c, &conn);
                    bail!("the phone's hotspot isn't on yet")
                }
                Ok(_) if Instant::now() > deadline => {
                    delete(&c, &conn);
                    bail!("joining the phone's hotspot timed out")
                }
                Ok(_) => std::thread::sleep(Duration::from_millis(300)),
            }
        }
    }

    /// Deletes our profile; NetworkManager goes back to the usual Wi-Fi.
    pub fn leave() {
        if let Ok(c) = bus() {
            for p in ours(&c) {
                delete(&c, &p);
            }
        }
    }
}

#[cfg(windows)]
mod sys {
    use std::io::Write;
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use std::time::{Duration, Instant};

    use anyhow::{Context, Result, bail};
    use windows::Networking::Connectivity::{NetworkConnectivityLevel, NetworkInformation};

    use super::{Details, PROFILE};

    /// No console window for netsh.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn netsh(args: &[&str]) -> Result<String> {
        let out = Command::new("netsh")
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .context("netsh")?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        if !out.status.success() {
            bail!("netsh {}: {}", args.first().unwrap_or(&""), text.trim());
        }
        Ok(text)
    }

    /// Online by Windows' own check (the network icon's "No internet" when it isn't).
    pub fn online() -> bool {
        match NetworkInformation::GetInternetConnectionProfile() {
            Ok(p) => p.GetNetworkConnectivityLevel().is_ok_and(|l| {
                l == NetworkConnectivityLevel::InternetAccess
                    || l == NetworkConnectivityLevel::ConstrainedInternetAccess
            }),
            Err(_) => false,
        }
    }

    pub fn joined() -> bool {
        netsh(&["wlan", "show", "interfaces"])
            .is_ok_and(|o| crate::logic::netsh_profile_in_use(&o, PROFILE))
    }

    pub fn join(d: &Details) -> Result<()> {
        let path = std::env::temp_dir().join(format!("ferry-hotspot-{}.xml", std::process::id()));
        {
            let mut f = std::fs::File::create(&path)?;
            f.write_all(crate::logic::wlan_profile_for(PROFILE, &d.ssid, &d.password).as_bytes())?;
        }
        let added = netsh(&[
            "wlan",
            "add",
            "profile",
            &format!("filename={}", path.display()),
            "user=current",
        ]);
        let _ = std::fs::remove_file(&path); // the password never stays on disk
        added?;
        let _ = netsh(&["wlan", "connect", &format!("name={PROFILE}")]);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if joined() {
                return Ok(());
            }
            if Instant::now() > deadline {
                leave();
                bail!("the phone's hotspot isn't on yet");
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    pub fn leave() {
        if joined() {
            let _ = netsh(&["wlan", "disconnect"]);
        }
        let _ = netsh(&["wlan", "delete", "profile", &format!("name={PROFILE}")]);
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod sys {
    use super::Details;
    pub fn online() -> bool {
        true
    }
    pub fn joined() -> bool {
        false
    }
    pub fn join(_: &Details) -> anyhow::Result<()> {
        anyhow::bail!("not on this system")
    }
    pub fn leave() {}
}

pub use sys::{join, joined, leave, online};

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Mem(Mutex<HashMap<String, Vec<u8>>>);
    impl ferry_core::keystore::KeyStore for Mem {
        fn get(&self, name: &str) -> Result<Option<Vec<u8>>> {
            Ok(self.0.lock().unwrap().get(name).cloned())
        }
        fn put(&self, name: &str, value: &[u8]) -> Result<()> {
            self.0.lock().unwrap().insert(name.into(), value.into());
            Ok(())
        }
        fn delete(&self, name: &str) -> Result<()> {
            self.0.lock().unwrap().remove(name);
            Ok(())
        }
    }

    #[test]
    fn saves_checks_and_forgets() {
        let m = Mem::default();
        let d = Details {
            ssid: "Pixel".into(),
            password: "longenough".into(),
        };
        save(&m, "p1", &d).unwrap();
        assert_eq!(load(&m, "p1"), Some(d));
        assert_eq!(load(&m, "p2"), None);
        let bad = Details {
            ssid: "Pixel".into(),
            password: "short".into(),
        };
        assert!(save(&m, "p1", &bad).is_err());
        save(
            &m,
            "p1",
            &Details {
                ssid: String::new(),
                password: String::new(),
            },
        )
        .unwrap();
        assert_eq!(load(&m, "p1"), None);
    }
}
