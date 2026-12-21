//! P10: using an Android phone, even locked and far away, from a computer (developer mode).
//!
//! The computer reaches the phone's adb daemon through the Ferry session ([`crate::tunnel`]) or,
//! as the fallback, the wireless debugging port on the same Wi-Fi. It starts Ferry's own server
//! inside the installed app (`app_process` as the shell user, scrcpy's approach), which encodes the
//! screen into the media frame format ([`crate::media`]) on one socket and takes input on another
//! ([`Control`]). When the session ends the server stops and wireless debugging is turned off.
//! The phone's lock screen is never bypassed: the user types the PIN in the viewer, and Ferry
//! doesn't keep it.

#[cfg(not(target_os = "android"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_os = "android"))]
use std::sync::Arc;
#[cfg(not(target_os = "android"))]
use std::time::Duration;

#[cfg(not(target_os = "android"))]
use anyhow::{Context, Result, bail, ensure};
#[cfg(not(target_os = "android"))]
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(not(target_os = "android"))]
use tokio::net::TcpStream;
#[cfg(not(target_os = "android"))]
use tokio::net::tcp::OwnedWriteHalf;
#[cfg(not(target_os = "android"))]
use tokio::process::{Child, Command};
#[cfg(not(target_os = "android"))]
use tokio::sync::Mutex;
#[cfg(not(target_os = "android"))]
use tracing::{debug, info};

#[cfg(not(target_os = "android"))]
use crate::adb;
#[cfg(not(target_os = "android"))]
use crate::media::{self, Record};
#[cfg(not(target_os = "android"))]
use crate::tunnel::AdbTunnel;

/// The app whose APK carries the server.
pub const PACKAGE: &str = "dev.ferry.android";
/// The server's main class (android/app/src/main/java/dev/ferry/android/remote/Server.kt).
pub const SERVER_CLASS: &str = "dev.ferry.android.remote.Server";
/// The abstract socket the server listens on.
pub const SOCKET: &str = "ferry_remote";
/// The control stream starts with these bytes (both ways).
pub const CONTROL_MAGIC: &[u8; 4] = b"FRC1";

/// What the viewer asks the phone for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// Longest side of the video in pixels (0 = the phone's own).
    pub max_size: u16,
    pub bitrate: u32,
    pub fps: u8,
    /// Turn the phone's own screen off while viewing (the video keeps going).
    pub screen_off: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            max_size: 1920,
            bitrate: 8_000_000,
            fps: 60,
            screen_off: false,
        }
    }
}

/// Viewer → server input. Positions are 0…1 of the video.
#[derive(Debug, Clone, PartialEq)]
pub enum Control {
    Touch {
        action: TouchAction,
        x: f32,
        y: f32,
    },
    /// Android key code and meta state (see [`crate::keymap::hid_to_android`]).
    Key {
        code: u16,
        down: bool,
        meta: u32,
    },
    Scroll {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
    },
    Text(String),
    Button(PhoneButton),
    /// The phone's own screen on or off (the video keeps going).
    Screen {
        on: bool,
    },
    /// Ask the encoder for a keyframe (after a decoder error).
    Keyframe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchAction {
    Down = 0,
    Up = 1,
    Move = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhoneButton {
    Back = 0,
    Home = 1,
    Recents = 2,
    Power = 3,
}

impl Control {
    /// `u8 type, u32 length, payload` (big-endian), like FSP2.
    pub fn encode(&self) -> Vec<u8> {
        let mut p = Vec::new();
        let t = match self {
            Self::Touch { action, x, y } => {
                p.push(*action as u8);
                p.extend(x.to_be_bytes());
                p.extend(y.to_be_bytes());
                1
            }
            Self::Key { code, down, meta } => {
                p.extend(code.to_be_bytes());
                p.push(*down as u8);
                p.extend(meta.to_be_bytes());
                2
            }
            Self::Scroll { x, y, dx, dy } => {
                for v in [x, y, dx, dy] {
                    p.extend(v.to_be_bytes());
                }
                3
            }
            Self::Text(t) => {
                p.extend(t.as_bytes());
                4
            }
            Self::Button(b) => {
                p.push(*b as u8);
                5
            }
            Self::Screen { on } => {
                p.push(*on as u8);
                6
            }
            Self::Keyframe => 7,
        };
        let mut out = vec![t];
        out.extend((p.len() as u32).to_be_bytes());
        out.extend(p);
        out
    }

    /// For tests and the fake server.
    pub fn decode(t: u8, p: &[u8]) -> Option<Self> {
        let f = |i: usize| -> Option<f32> {
            Some(f32::from_be_bytes(p.get(i..i + 4)?.try_into().ok()?))
        };
        Some(match t {
            1 => Self::Touch {
                action: match *p.first()? {
                    0 => TouchAction::Down,
                    1 => TouchAction::Up,
                    _ => TouchAction::Move,
                },
                x: f(1)?,
                y: f(5)?,
            },
            2 => Self::Key {
                code: u16::from_be_bytes(p.get(0..2)?.try_into().ok()?),
                down: *p.get(2)? != 0,
                meta: u32::from_be_bytes(p.get(3..7)?.try_into().ok()?),
            },
            3 => Self::Scroll {
                x: f(0)?,
                y: f(4)?,
                dx: f(8)?,
                dy: f(12)?,
            },
            4 => Self::Text(String::from_utf8(p.to_vec()).ok()?),
            5 => Self::Button(match *p.first()? {
                0 => PhoneButton::Back,
                1 => PhoneButton::Home,
                2 => PhoneButton::Recents,
                _ => PhoneButton::Power,
            }),
            6 => Self::Screen {
                on: *p.first()? != 0,
            },
            7 => Self::Keyframe,
            _ => return None,
        })
    }
}

/// `package:/data/app/…/base.apk` (first line) → the APK path.
pub fn parse_pm_path(out: &str) -> Option<String> {
    out.lines()
        .map(str::trim)
        .find_map(|l| l.strip_prefix("package:"))
        .filter(|p| p.starts_with('/') && p.ends_with(".apk"))
        .map(str::to_string)
}

#[cfg(not(target_os = "android"))]
/// The shell command that starts the server from the installed APK.
pub fn server_command(apk: &str, o: &Options) -> Result<String> {
    ensure!(
        apk.starts_with('/') && apk.ends_with(".apk"),
        "unexpected APK path"
    );
    Ok(format!(
        "CLASSPATH={} app_process / {SERVER_CLASS} socket={SOCKET} max_size={} bitrate={} fps={} screen_off={}",
        adb::quote_shell_arg(apk)?,
        o.max_size,
        o.bitrate,
        o.fps,
        o.screen_off as u8
    ))
}

#[cfg(not(target_os = "android"))]
/// A running remote-phone session.
pub struct RemotePhone {
    adb: PathBuf,
    serial: String,
    forward_port: u16,
    server: Child,
    control: Mutex<OwnedWriteHalf>,
    video: tokio::task::JoinHandle<()>,
    _tunnel: Option<AdbTunnel>,
}

#[cfg(not(target_os = "android"))]
impl RemotePhone {
    /// Through the Ferry session with `peer` (works on any path the session has).
    pub async fn start(
        node: &Arc<crate::node::Node>,
        peer: &str,
        adb_path: &Path,
        options: &Options,
        on_video: impl FnMut(Record) + Send + 'static,
    ) -> Result<Self> {
        let tunnel = AdbTunnel::open(node, peer).await?;
        let serial = tunnel.addr();
        let out = adb::run(adb_path, &["connect", &serial]).await?;
        if !out.contains("connected") {
            bail!(
                "the phone didn't accept this computer's adb key ({}): turn on wireless debugging on the phone and allow this computer",
                out.trim()
            );
        }
        Self::launch(adb_path, serial, Some(tunnel), options, on_video).await
    }

    /// Fallback on the same Wi-Fi: straight to the wireless debugging port (`host:port`).
    pub async fn start_direct(
        adb_path: &Path,
        addr: &str,
        options: &Options,
        on_video: impl FnMut(Record) + Send + 'static,
    ) -> Result<Self> {
        let out = adb::run(adb_path, &["connect", addr]).await?;
        ensure!(
            out.contains("connected"),
            "adb connect {addr}: {}",
            out.trim()
        );
        Self::launch(adb_path, addr.to_string(), None, options, on_video).await
    }

    async fn launch(
        adb_path: &Path,
        serial: String,
        tunnel: Option<AdbTunnel>,
        options: &Options,
        mut on_video: impl FnMut(Record) + Send + 'static,
    ) -> Result<Self> {
        let s = serial.as_str();
        let apk =
            parse_pm_path(&adb::run(adb_path, &["-s", s, "shell", "pm", "path", PACKAGE]).await?)
                .context("Ferry isn't installed on the phone")?;
        let fwd = adb::run(
            adb_path,
            &[
                "-s",
                s,
                "forward",
                "tcp:0",
                &format!("localabstract:{SOCKET}"),
            ],
        )
        .await?;
        let forward_port: u16 = fwd.trim().parse().context("adb forward gave no port")?;
        let cmd = server_command(&apk, options)?;
        info!("remote phone: starting the server on {s}");
        let server = Command::new(adb_path)
            .args(["-s", s, "shell", &cmd])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("start the remote-phone server")?;
        // the server accepts the video socket first, then control; each says hello first
        let mut video = connect_with_hello(forward_port, media::MAGIC).await?;
        let control = connect_with_hello(forward_port, CONTROL_MAGIC).await?;
        let (_r, mut w) = control.into_split();
        w.write_all(CONTROL_MAGIC).await?;
        let task = tokio::spawn(async move {
            let mut rd = media::Reader::default();
            rd.push(media::MAGIC);
            let mut buf = vec![0u8; 256 * 1024];
            loop {
                match video.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => rd.push(&buf[..n]),
                }
                loop {
                    match rd.next_record() {
                        Ok(Some(r)) => on_video(r),
                        Ok(None) => break,
                        Err(e) => {
                            debug!("remote video: {e:#}");
                            return;
                        }
                    }
                }
            }
            debug!("remote video ended");
        });
        Ok(Self {
            adb: adb_path.into(),
            serial,
            forward_port,
            server,
            control: Mutex::new(w),
            video: task,
            _tunnel: tunnel,
        })
    }

    pub async fn send(&self, c: &Control) -> Result<()> {
        self.control.lock().await.write_all(&c.encode()).await?;
        Ok(())
    }

    /// Ends the session: the server stops, then wireless debugging is turned off on the phone.
    pub async fn stop(mut self) {
        let _ = self.send(&Control::Screen { on: true }).await;
        let _ = self.server.start_kill();
        self.video.abort();
        let s = self.serial.as_str();
        let _ = adb::run(
            &self.adb,
            &[
                "-s",
                s,
                "forward",
                "--remove",
                &format!("tcp:{}", self.forward_port),
            ],
        )
        .await;
        // turning it off drops this very connection, so it goes last
        let _ = adb::run(
            &self.adb,
            &[
                "-s",
                s,
                "shell",
                "settings",
                "put",
                "global",
                "adb_wifi_enabled",
                "0",
            ],
        )
        .await;
        let _ = adb::run(&self.adb, &["disconnect", s]).await;
        info!("remote phone: session ended, wireless debugging off");
    }
}

/// adb's forward accepts at once even before the server listens (then closes): retry until the
/// expected hello arrives.
#[cfg(not(target_os = "android"))]
async fn connect_with_hello(port: u16, hello: &[u8; 4]) -> Result<TcpStream> {
    for _ in 0..100 {
        if let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)).await {
            let mut got = [0u8; 4];
            let read = tokio::time::timeout(Duration::from_secs(2), s.read_exact(&mut got)).await;
            if matches!(read, Ok(Ok(_))) {
                ensure!(
                    &got == hello,
                    "the phone's server answered with something else"
                );
                return Ok(s);
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    bail!("the phone's remote server didn't start")
}

/// On a phone there is no controller side; this stand-in keeps the FFI the same everywhere.
#[cfg(target_os = "android")]
pub struct RemotePhone(());

#[cfg(target_os = "android")]
impl RemotePhone {
    pub async fn send(&self, _c: &Control) -> anyhow::Result<()> {
        anyhow::bail!("a phone can't control another phone")
    }

    pub async fn stop(self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_round_trip() {
        let cs = vec![
            Control::Touch {
                action: TouchAction::Down,
                x: 0.25,
                y: 0.75,
            },
            Control::Key {
                code: 29,
                down: true,
                meta: 0x41,
            },
            Control::Scroll {
                x: 0.5,
                y: 0.5,
                dx: 0.0,
                dy: -3.0,
            },
            Control::Text("héllo".into()),
            Control::Button(PhoneButton::Home),
            Control::Screen { on: false },
            Control::Keyframe,
        ];
        for c in cs {
            let b = c.encode();
            let len = u32::from_be_bytes(b[1..5].try_into().unwrap()) as usize;
            assert_eq!(b.len(), 5 + len);
            assert_eq!(Control::decode(b[0], &b[5..]), Some(c));
        }
    }

    #[test]
    fn apk_path_and_command() {
        let out = "package:/data/app/~~x==/dev.ferry.android-y==/base.apk\n";
        let apk = parse_pm_path(out).unwrap();
        assert_eq!(apk, "/data/app/~~x==/dev.ferry.android-y==/base.apk");
        assert_eq!(parse_pm_path("Error: package not found"), None);
        let cmd = server_command(&apk, &Options::default()).unwrap();
        assert_eq!(
            cmd,
            "CLASSPATH='/data/app/~~x==/dev.ferry.android-y==/base.apk' app_process / dev.ferry.android.remote.Server socket=ferry_remote max_size=1920 bitrate=8000000 fps=60 screen_off=0"
        );
        assert!(server_command("base.apk; reboot", &Options::default()).is_err());
        // quoting keeps a path with a quote one argument
        assert!(
            server_command("/data/app/a'b.apk", &Options::default())
                .unwrap()
                .contains(r#"'/data/app/a'"'"'b.apk'"#)
        );
    }
}
