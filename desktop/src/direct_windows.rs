//! The direct Wi-Fi link on Windows (P6.6).
//!
//! - Host: a Wi-Fi Direct legacy access point (WinRT `WiFiDirectAdvertisementPublisher`) with
//!   Ferry's name and passphrase; Macs and other computers join it like any Wi-Fi. Windows gives
//!   the hosted network 192.168.137.1.
//! - Join: a temporary WLAN profile (manual, never auto-connect) added and connected with
//!   `netsh wlan`, the WLAN API's own command line, after asking; leaving deletes the profile and
//!   Windows reconnects its usual network. Profiles left by a crash are removed at start.
//!
//! Windows has no per-profile "no default route" switch; the phone's network has no internet,
//! so Windows keeps any wired connection as its route and marks this one "No internet".

use std::io::Write;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use ferry_core::upgrade::{BoxFuture, DirectLink, Hosted, Purpose};
use windows::Devices::WiFiDirect::{
    WiFiDirectAdvertisementListenStateDiscoverability, WiFiDirectAdvertisementPublisher,
    WiFiDirectAdvertisementPublisherStatus,
};
use windows::Security::Credentials::PasswordCredential;
use windows::core::HSTRING;

use crate::logic::{AskFn, DIRECT_PROFILE, wlan_profile};

/// No console window for netsh.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// The hosted network's address (Windows' Internet Connection Sharing range).
const HOST_IP: [u8; 4] = [192, 168, 137, 1];

fn netsh(args: &[&str]) -> Result<String> {
    let out = Command::new("netsh")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .context("netsh")?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() {
        bail!("netsh {}: {}", args.join(" "), text.trim());
    }
    Ok(text)
}

/// (can host, can join): a Wi-Fi adapter is needed for both.
pub fn abilities() -> (bool, bool) {
    let wifi = netsh(&["wlan", "show", "interfaces"]).is_ok_and(|o| o.contains(':'));
    (wifi, wifi)
}

/// Removes a profile left by a crash; Windows then reconnects its usual network.
pub fn clean_up_after_crash() {
    if netsh(&["wlan", "show", "profiles"]).is_ok_and(|o| o.contains(DIRECT_PROFILE)) {
        tracing::info!("removing a direct-link Wi-Fi profile left from an earlier run");
        let _ = netsh(&["wlan", "disconnect"]);
        let _ = netsh(&[
            "wlan",
            "delete",
            "profile",
            &format!("name={DIRECT_PROFILE}"),
        ]);
    }
}

struct Publisher(WiFiDirectAdvertisementPublisher);
// WinRT objects are agile (usable from any thread).
unsafe impl Send for Publisher {}

pub struct WinDirect {
    ask: AskFn,
    publisher: Arc<Mutex<Option<Publisher>>>,
    joined: Arc<Mutex<bool>>,
}

fn start_publisher(ssid: &str, passphrase: &str) -> Result<Publisher> {
    let p = WiFiDirectAdvertisementPublisher::new()?;
    let adv = p.Advertisement()?;
    adv.SetListenStateDiscoverability(WiFiDirectAdvertisementListenStateDiscoverability::Normal)?;
    let legacy = adv.LegacySettings()?;
    legacy.SetIsEnabled(true)?;
    legacy.SetSsid(&HSTRING::from(ssid))?;
    let cred = PasswordCredential::new()?;
    cred.SetPassword(&HSTRING::from(passphrase))?;
    legacy.SetPassphrase(&cred)?;
    p.Start()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let s = p.Status()?;
        if s == WiFiDirectAdvertisementPublisherStatus::Started {
            return Ok(Publisher(p));
        }
        if s == WiFiDirectAdvertisementPublisherStatus::Aborted || Instant::now() > deadline {
            let _ = p.Stop();
            bail!("Wi-Fi Direct access point didn't start");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn join_blocking(ssid: &str, passphrase: &str) -> Result<()> {
    let path = std::env::temp_dir().join(format!("ferry-wlan-{}.xml", std::process::id()));
    {
        let mut f = std::fs::File::create(&path)?;
        f.write_all(wlan_profile(ssid, passphrase).as_bytes())?;
    }
    let added = netsh(&[
        "wlan",
        "add",
        "profile",
        &format!("filename={}", path.display()),
        "user=current",
    ]);
    let _ = std::fs::remove_file(&path); // the passphrase never stays on disk
    added?;
    netsh(&[
        "wlan",
        "connect",
        &format!("name={DIRECT_PROFILE}"),
        &format!("ssid={ssid}"),
    ])?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let o = netsh(&["wlan", "show", "interfaces"]).unwrap_or_default();
        if o.lines()
            .any(|l| l.contains("SSID") && !l.contains("BSSID") && l.trim_end().ends_with(ssid))
        {
            return Ok(());
        }
        if Instant::now() > deadline {
            leave_blocking();
            bail!("couldn't join the phone's network");
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn leave_blocking() {
    let _ = netsh(&["wlan", "disconnect"]);
    let _ = netsh(&[
        "wlan",
        "delete",
        "profile",
        &format!("name={DIRECT_PROFILE}"),
    ]);
}

impl WinDirect {
    pub fn new(ask: AskFn) -> Arc<Self> {
        Arc::new(Self {
            ask,
            publisher: Arc::default(),
            joined: Arc::default(),
        })
    }
}

impl DirectLink for WinDirect {
    fn host<'a>(
        &'a self,
        ssid: &'a str,
        passphrase: &'a str,
        _peer_platform: &'a str,
    ) -> BoxFuture<'a, Result<Hosted>> {
        let (s, p) = (ssid.to_string(), passphrase.to_string());
        let slot = self.publisher.clone();
        Box::pin(async move {
            let publisher = tokio::task::spawn_blocking(move || start_publisher(&s, &p)).await??;
            *slot.lock().unwrap() = Some(publisher);
            Ok(Hosted {
                channel_mhz: 0,
                ips: vec![HOST_IP.into()],
            })
        })
    }

    fn stop_host(&self) {
        if let Some(Publisher(p)) = self.publisher.lock().unwrap().take() {
            let _ = p.Stop();
        }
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
        let joined = self.joined.clone();
        Box::pin(async move {
            anyhow::ensure!(s.starts_with("DIRECT-Fy-"), "not a Ferry network");
            tokio::task::spawn_blocking(move || join_blocking(&s, &p)).await??;
            *joined.lock().unwrap() = true;
            Ok(())
        })
    }

    fn leave(&self) {
        if std::mem::take(&mut *self.joined.lock().unwrap()) {
            std::thread::spawn(leave_blocking);
        }
    }
}
