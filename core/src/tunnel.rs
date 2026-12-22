//! P10.1: the phone's adb daemon carried inside the Ferry session.
//!
//! A computer that the phone allows (Remote phone, off by default per device) opens bi streams on
//! [`CH_TUNNEL`]; the phone connects each one to its own adb daemon (the wireless debugging port,
//! which the app finds and sets) and copies bytes both ways. On the computer, [`AdbTunnel`] is a
//! local TCP port: `adb connect 127.0.0.1:<port>` then reaches the phone over whatever path the
//! session uses (Wi-Fi, USB, Bluetooth, the direct link). adb's own TLS and key check still run
//! end to end, so the tunnel grants nothing adb itself wouldn't.

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use iroh::endpoint::{RecvStream, SendStream};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tracing::debug;

use crate::channel::write_prefix;
use crate::services::{BoxFuture, Service};

/// Channel 0x05: byte tunnels to the phone's adb daemon.
pub const CH_TUNNEL: u8 = 0x05;

/// Phone side: where adbd listens and who may reach it.
#[derive(Debug, Default)]
pub struct TunnelConfig {
    /// The wireless debugging port on this phone (127.0.0.1 or its own address); `None` = off.
    pub target: Option<SocketAddr>,
    /// Computers allowed to use it (Remote phone turned on for them).
    pub allowed: BTreeSet<String>,
}

pub type SharedTunnel = Arc<Mutex<TunnelConfig>>;

pub(crate) struct TunnelService {
    pub config: SharedTunnel,
    pub notices: crate::node::NoticeFn,
    /// Open tunnel streams per computer: the indicator shows while any is open.
    pub open: Mutex<std::collections::HashMap<String, usize>>,
}

impl TunnelService {
    fn opened(&self, peer: &str, delta: isize) {
        let now = {
            let mut o = self.open.lock().unwrap();
            let n = o.entry(peer.to_string()).or_default();
            let before = *n;
            *n = n.saturating_add_signed(delta);
            let after = *n;
            if after == 0 {
                o.remove(peer);
            }
            (before == 0) != (after == 0)
        };
        if now {
            (self.notices)(crate::node::Notice::RemotePhone {
                peer: peer.to_string(),
                active: delta > 0,
            });
        }
    }
}

impl Service for TunnelService {
    fn channel(&self) -> u8 {
        CH_TUNNEL
    }

    fn on_bi(
        self: Arc<Self>,
        peer: String,
        _version: u8,
        mut send: SendStream,
        mut recv: RecvStream,
    ) -> BoxFuture {
        Box::pin(async move {
            let target = {
                let c = self.config.lock().unwrap();
                c.target.filter(|_| c.allowed.contains(&peer))
            };
            let Some(target) = target else {
                debug!("adb tunnel refused: remote phone is off for this computer");
                let _ = recv.stop(crate::node::ERR_UNKNOWN_CHANNEL.into());
                let _ = send.reset(crate::node::ERR_UNKNOWN_CHANNEL.into());
                return;
            };
            match TcpStream::connect(target).await {
                Ok(tcp) => {
                    self.opened(&peer, 1);
                    pipe(tcp, send, recv).await;
                    self.opened(&peer, -1);
                }
                Err(e) => {
                    debug!("adb tunnel: can't reach adbd at {target}: {e}");
                    let _ = send.reset(1u32.into());
                }
            }
        })
    }
}

/// Copies both ways until either side ends.
async fn pipe(tcp: TcpStream, mut send: SendStream, mut recv: RecvStream) {
    let (mut r, mut w) = tcp.into_split();
    let up = async {
        let _ = tokio::io::copy(&mut r, &mut send).await;
        let _ = send.finish();
    };
    let down = async {
        let _ = tokio::io::copy(&mut recv, &mut w).await;
        let _ = w.shutdown().await;
    };
    tokio::join!(up, down);
}

/// Computer side: a local port that reaches the phone's adbd through the session.
///
/// Only this computer can reach the port (127.0.0.1), and adb's own key check still decides who may
/// use the phone. On a computer several people sign in to, another person's programs could still
/// connect, so on Linux the port takes connections only from programs of the user running Ferry
/// (whose adb key the phone accepted anyway). macOS and Windows have no cheap check for this.
pub struct AdbTunnel {
    pub port: u16,
    task: tokio::task::JoinHandle<()>,
}

impl AdbTunnel {
    pub async fn open(node: &Arc<crate::node::Node>, peer: &str) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .context("local port for the adb tunnel")?;
        let port = listener.local_addr()?.port();
        let (node, peer) = (node.clone(), peer.to_string());
        let task = tokio::spawn(async move {
            while let Ok((tcp, from)) = listener.accept().await {
                if !same_user(from, port) {
                    debug!("adb tunnel: refused a connection from another user's program");
                    continue;
                }
                let (node, peer) = (node.clone(), peer.clone());
                tokio::spawn(async move {
                    match node.open_bi_on(&peer, CH_TUNNEL).await {
                        Ok((mut send, recv)) => {
                            if write_prefix(&mut send, CH_TUNNEL).await.is_ok() {
                                pipe(tcp, send, recv).await;
                            }
                        }
                        Err(e) => debug!("adb tunnel stream: {e:#}"),
                    }
                });
            }
        });
        Ok(Self { port, task })
    }

    /// What adb connects to.
    pub fn addr(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }
}

/// Whether the program at `from` (connected to our `port` on loopback) runs as this user.
#[cfg(target_os = "linux")]
fn same_user(from: SocketAddr, port: u16) -> bool {
    // SAFETY: getuid has no preconditions and can't fail.
    let me = unsafe { libc::getuid() };
    let files = ["/proc/net/tcp", "/proc/net/tcp6"];
    files
        .iter()
        .filter_map(|f| std::fs::read_to_string(f).ok())
        .any(|t| loopback_owner(&t, from.port(), port) == Some(me))
}

/// Elsewhere there's no cheap way to ask.
#[cfg(not(target_os = "linux"))]
fn same_user(_from: SocketAddr, _port: u16) -> bool {
    true
}

/// The uid owning the socket at local port `client` connected to remote port `server`, from the
/// text of /proc/net/tcp or tcp6 (`sl local rem st ... uid ...`, ports in hex).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn loopback_owner(table: &str, client: u16, server: u16) -> Option<u32> {
    let port = |addr: &str| {
        addr.rsplit(':')
            .next()
            .and_then(|p| u16::from_str_radix(p, 16).ok())
    };
    table.lines().skip(1).find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        (f.len() > 7 && port(f[1]) == Some(client) && port(f[2]) == Some(server))
            .then(|| f[7].parse().ok())
            .flatten()
    })
}

impl Drop for AdbTunnel {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_owner_of_a_loopback_connection() {
        let table = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:B3F2 0100007F:A1B0 01 00000000:00000000 00:00000000 00000000  1000        0 111 1
   1: 0100007F:A1B0 0100007F:B3F2 01 00000000:00000000 00:00000000 00000000     0        0 222 1
";
        assert_eq!(loopback_owner(table, 0xB3F2, 0xA1B0), Some(1000));
        assert_eq!(loopback_owner(table, 0xA1B0, 0xB3F2), Some(0));
        assert_eq!(loopback_owner(table, 0xB3F2, 0x0001), None);
        assert_eq!(loopback_owner("", 1, 2), None);
    }

    /// The real table, for a connection this test makes itself.
    #[cfg(target_os = "linux")]
    #[test]
    fn this_users_connection_is_allowed() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (_s, from) = l.accept().unwrap();
        assert_eq!(from, c.local_addr().unwrap());
        assert!(same_user(from, port));
    }
}
