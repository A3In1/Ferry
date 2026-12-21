//! Download marks on received files (S8, T28 to T30): what the OS uses to warn before opening a
//! file that came from elsewhere.
//!
//! - Windows: Mark of the Web, a `Zone.Identifier` alternate data stream with `ZoneId=3`
//!   (Internet), so SmartScreen and Office treat the file like a download.
//! - Linux: the `user.xdg.origin.url` extended attribute (freedesktop's convention, read by file
//!   managers), set to `ferry://device/<peer id>`.
//! - macOS: the app sets the quarantine attribute itself (Foundation), so this does nothing there.
//!
//! A file system without alternate streams or user xattrs (FAT, some network shares, tmpfs on
//! older kernels) just goes without a mark; that is logged, never an error for the transfer.

use std::path::Path;
use std::sync::Arc;

use crate::file::manifest::{DownloadOrigin, MarkFn};

/// What the mark says the file came from.
pub fn origin_url(peer_id: &str) -> String {
    format!("ferry://device/{peer_id}")
}

/// The Mark of the Web stream's contents.
pub fn zone_identifier(peer_id: &str) -> String {
    format!(
        "[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl={}\r\nHostUrl={}\r\n",
        origin_url(peer_id),
        origin_url(peer_id)
    )
}

/// Marks one placed file.
pub fn mark(path: &Path, origin: &DownloadOrigin) -> std::io::Result<()> {
    imp::mark(path, &origin.peer_id)
}

/// The [`MarkFn`] apps install with `Receiver::set_download_mark` on Windows and Linux.
pub fn mark_fn() -> MarkFn {
    Arc::new(|path, origin| {
        if let Err(e) = mark(path, origin) {
            tracing::warn!("download mark not set on {}: {e}", path.display());
        }
    })
}

#[cfg(windows)]
mod imp {
    use std::path::Path;

    pub fn mark(path: &Path, peer_id: &str) -> std::io::Result<()> {
        let mut stream = path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        std::fs::write(stream, super::zone_identifier(peer_id))
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios"))))]
mod imp {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    pub const ATTR: &str = "user.xdg.origin.url";

    pub fn mark(path: &Path, peer_id: &str) -> std::io::Result<()> {
        let p = CString::new(path.as_os_str().as_bytes())?;
        let name = CString::new(ATTR)?;
        let value = super::origin_url(peer_id);
        // SAFETY: both strings are NUL-terminated and outlive the call; value is a plain buffer.
        let r = unsafe {
            libc::setxattr(
                p.as_ptr(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        };
        if r == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    /// The mark on `path`, if any (tests, diagnostics).
    pub fn read(path: &Path) -> Option<String> {
        let p = CString::new(path.as_os_str().as_bytes()).ok()?;
        let name = CString::new(ATTR).ok()?;
        let mut buf = vec![0u8; 512];
        // SAFETY: buf is valid for buf.len() bytes.
        let n = unsafe {
            libc::getxattr(
                p.as_ptr(),
                name.as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        };
        if n < 0 {
            return None;
        }
        buf.truncate(n as usize);
        String::from_utf8(buf).ok()
    }
}

#[cfg(any(target_os = "macos", target_os = "ios", not(any(unix, windows))))]
mod imp {
    use std::path::Path;

    pub fn mark(_path: &Path, _peer_id: &str) -> std::io::Result<()> {
        Ok(()) // the app quarantines (macOS) or there is no convention
    }
}

/// The mark on `path`, if this platform's mark can be read back (Linux).
pub fn read(path: &Path) -> Option<String> {
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios"))))]
    return imp::read(path);
    #[cfg(windows)]
    {
        let mut stream = path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        return std::fs::read_to_string(stream).ok();
    }
    #[allow(unreachable_code)]
    {
        let _ = path;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::manifest::Origin;

    #[test]
    fn zone_identifier_says_internet() {
        let z = zone_identifier("abc");
        assert!(z.starts_with("[ZoneTransfer]\r\nZoneId=3\r\n"));
        assert!(z.contains("ReferrerUrl=ferry://device/abc\r\n"));
    }

    #[cfg(any(windows, all(unix, not(any(target_os = "macos", target_os = "ios")))))]
    #[test]
    fn marks_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.txt");
        std::fs::write(&f, b"x").unwrap();
        let origin = DownloadOrigin {
            peer_id: "peer1".into(),
            origin: Origin::User,
        };
        match mark(&f, &origin) {
            Ok(()) => {
                let m = read(&f).unwrap();
                assert!(m.contains("ferry://device/peer1"), "{m}");
            }
            // a file system without user xattrs (some CI tmpfs): nothing to check
            Err(e) => eprintln!("no xattrs here: {e}"),
        }
    }
}
