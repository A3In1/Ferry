//! `pam_ferry.so`: unlocking a Linux lock screen with the phone (spec 12).
//!
//! The lock screen's PAM stack asks this module first (`auth sufficient pam_ferry.so` in the
//! screen locker's own PAM file, never in login, sudo or polkit, where it refuses to answer:
//! see [`REFUSED`]). It asks the Ferry app of the
//! same user over a socket in that user's runtime folder; Ferry asks the phone, which signs only
//! after its own fingerprint, face or screen-lock check. Anything but a clear "ok" falls through
//! to the password: the module never returns an authentication failure, never answers for root,
//! and never waits longer than [`WAIT_S`] seconds. No Ferry running (after a restart, before
//! the first sign-in) means no answer, so the first sign-in is always the password.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Longest wait for the phone before the password prompt.
pub const WAIT_S: u64 = 25;
/// The socket's name in the user's runtime folder (`/run/user/<uid>`).
pub const SOCKET: &str = "ferry-unlock.sock";

/// Services this module never answers for, even when it was added to their PAM file. The answer
/// comes from the user's own session, so any program running as that user could give it: fine for
/// their lock screen, but for these it would mean root or a new sign-in without the password.
pub const REFUSED: &[&str] = &[
    "atd",
    "chfn",
    "chpasswd",
    "chsh",
    "cockpit",
    "cron",
    "crond",
    "doas",
    "gdm-autologin",
    "groupadd",
    "login",
    "lightdm-autologin",
    "newusers",
    "other",
    "passwd",
    "pkexec",
    "polkit-1",
    "remote",
    "runuser",
    "runuser-l",
    "samba",
    "sddm-autologin",
    "sshd",
    "su",
    "su-l",
    "sudo",
    "sudo-i",
    "systemd-user",
    "useradd",
    "usermod",
    "vsftpd",
    "xrdp-sesman",
];

/// Whether to answer for the PAM service `name` (None: it couldn't be read).
pub fn answers_for(name: Option<&str>) -> bool {
    name.is_some_and(|n| !n.is_empty() && !REFUSED.contains(&n.to_ascii_lowercase().as_str()))
}

pub fn socket_path(uid: u32) -> PathBuf {
    Path::new("/run/user").join(uid.to_string()).join(SOCKET)
}

/// Ferry's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Unlock,
    /// Not unlocked, with Ferry's reason (shown on the lock screen where it shows text).
    No(String),
}

/// The line Ferry's socket reads: `{"v":1,"user":"…"}`.
pub fn request_line(user: &str) -> String {
    format!("{}\n", serde_json::json!({ "v": 1, "user": user }))
}

/// Ferry's reply line: `ok`, or `no <reason>`; anything else is a no.
pub fn parse_reply(line: &str) -> Answer {
    match line.trim_end_matches(['\r', '\n']) {
        "ok" => Answer::Unlock,
        l => Answer::No(
            l.strip_prefix("no ")
                .unwrap_or("Ferry didn't answer.")
                .chars()
                .filter(|c| !c.is_control())
                .take(120)
                .collect(),
        ),
    }
}

/// Asks the Ferry app listening at `path` for `user`, waiting at most `wait`.
pub fn ask(path: &Path, user: &str, wait: Duration) -> Answer {
    let r = (|| -> std::io::Result<Answer> {
        let mut s = UnixStream::connect(path)?;
        s.set_read_timeout(Some(wait))?;
        s.set_write_timeout(Some(Duration::from_secs(2)))?;
        s.write_all(request_line(user).as_bytes())?;
        let mut line = String::new();
        BufReader::new(s.take_limit()).read_line(&mut line)?;
        Ok(parse_reply(&line))
    })();
    r.unwrap_or_else(|_| Answer::No("Ferry isn't running or didn't answer.".into()))
}

/// A reply is one short line.
trait TakeLimit {
    fn take_limit(self) -> std::io::Take<UnixStream>;
}
impl TakeLimit for UnixStream {
    fn take_limit(self) -> std::io::Take<UnixStream> {
        std::io::Read::take(self, 512)
    }
}

#[cfg(target_os = "linux")]
mod module {
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::os::unix::fs::MetadataExt;
    use std::time::Duration;

    use super::{Answer, WAIT_S, answers_for, ask, socket_path};

    const PAM_SUCCESS: c_int = 0;
    const PAM_AUTHINFO_UNAVAIL: c_int = 9;
    const PAM_SERVICE: c_int = 1;
    const PAM_CONV: c_int = 5;
    const PAM_TEXT_INFO: c_int = 4;

    #[repr(C)]
    struct PamMessage {
        msg_style: c_int,
        msg: *const c_char,
    }
    #[repr(C)]
    struct PamResponse {
        resp: *mut c_char,
        resp_retcode: c_int,
    }
    type ConvFn = unsafe extern "C" fn(
        c_int,
        *mut *const PamMessage,
        *mut *mut PamResponse,
        *mut c_void,
    ) -> c_int;
    #[repr(C)]
    struct PamConv {
        conv: Option<ConvFn>,
        appdata_ptr: *mut c_void,
    }
    type GetUserFn = unsafe extern "C" fn(*mut c_void, *mut *const c_char, *const c_char) -> c_int;
    type GetItemFn = unsafe extern "C" fn(*const c_void, c_int, *mut *const c_void) -> c_int;

    /// libpam's own functions, found in the process that loaded us (no link-time dependency,
    /// so the crate builds and tests without libpam's headers).
    unsafe fn sym<T>(name: &CStr) -> Option<T> {
        let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
        (!p.is_null()).then(|| unsafe { std::mem::transmute_copy::<*mut c_void, T>(&p) })
    }

    unsafe fn user(pamh: *mut c_void) -> Option<String> {
        let get: GetUserFn = unsafe { sym(c"pam_get_user")? };
        let mut u: *const c_char = std::ptr::null();
        if unsafe { get(pamh, &mut u, std::ptr::null()) } != PAM_SUCCESS || u.is_null() {
            return None;
        }
        Some(unsafe { CStr::from_ptr(u) }.to_str().ok()?.to_string())
    }

    /// The PAM file being used ("gdm-password", "kde", "sudo", …).
    unsafe fn service(pamh: *mut c_void) -> Option<String> {
        let get: GetItemFn = unsafe { sym(c"pam_get_item")? };
        let mut item: *const c_void = std::ptr::null();
        if unsafe { get(pamh, PAM_SERVICE, &mut item) } != PAM_SUCCESS || item.is_null() {
            return None;
        }
        Some(
            unsafe { CStr::from_ptr(item as *const c_char) }
                .to_str()
                .ok()?
                .to_string(),
        )
    }

    /// Shows `text` on the lock screen, where it shows information lines.
    unsafe fn say(pamh: *mut c_void, text: &str) {
        let Some(get): Option<GetItemFn> = (unsafe { sym(c"pam_get_item") }) else {
            return;
        };
        let mut item: *const c_void = std::ptr::null();
        if unsafe { get(pamh, PAM_CONV, &mut item) } != PAM_SUCCESS || item.is_null() {
            return;
        }
        let conv = unsafe { &*(item as *const PamConv) };
        let (Some(f), Ok(c)) = (conv.conv, CString::new(text)) else {
            return;
        };
        let m = PamMessage {
            msg_style: PAM_TEXT_INFO,
            msg: c.as_ptr(),
        };
        let mut mp: *const PamMessage = &m;
        let mut resp: *mut PamResponse = std::ptr::null_mut();
        unsafe { f(1, &mut mp, &mut resp, conv.appdata_ptr) };
        if !resp.is_null() {
            unsafe {
                if !(*resp).resp.is_null() {
                    libc::free((*resp).resp as *mut c_void);
                }
                libc::free(resp as *mut c_void);
            }
        }
    }

    fn uid_of(user: &str) -> Option<u32> {
        let name = CString::new(user).ok()?;
        let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
        let mut buf = vec![0 as c_char; 16 << 10];
        let mut out: *mut libc::passwd = std::ptr::null_mut();
        let r = unsafe {
            libc::getpwnam_r(
                name.as_ptr(),
                &mut pw,
                buf.as_mut_ptr(),
                buf.len(),
                &mut out,
            )
        };
        (r == 0 && !out.is_null()).then_some(pw.pw_uid)
    }

    fn decide(pamh: *mut c_void) -> c_int {
        if !answers_for(unsafe { service(pamh) }.as_deref()) {
            return PAM_AUTHINFO_UNAVAIL; // not a lock screen
        }
        let Some(user) = (unsafe { user(pamh) }) else {
            return PAM_AUTHINFO_UNAVAIL;
        };
        let Some(uid) = uid_of(&user).filter(|&u| u != 0) else {
            return PAM_AUTHINFO_UNAVAIL; // never root
        };
        let path = socket_path(uid);
        // only a socket the user owns, in their own runtime folder
        if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.uid() == uid) {
            return PAM_AUTHINFO_UNAVAIL;
        }
        unsafe { say(pamh, "Confirm on your phone, or wait for the password.") };
        match ask(&path, &user, Duration::from_secs(WAIT_S)) {
            Answer::Unlock => PAM_SUCCESS,
            Answer::No(why) => {
                unsafe { say(pamh, &why) };
                PAM_AUTHINFO_UNAVAIL
            }
        }
    }

    /// # Safety
    /// Called by libpam with its handle.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn pam_sm_authenticate(
        pamh: *mut c_void,
        _flags: c_int,
        _argc: c_int,
        _argv: *const *const c_char,
    ) -> c_int {
        std::panic::catch_unwind(|| decide(pamh)).unwrap_or(PAM_AUTHINFO_UNAVAIL)
    }

    /// # Safety
    /// Called by libpam with its handle.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn pam_sm_setcred(
        _pamh: *mut c_void,
        _flags: c_int,
        _argc: c_int,
        _argv: *const *const c_char,
    ) -> c_int {
        PAM_SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn replies_other_than_ok_never_unlock() {
        assert_eq!(parse_reply("ok\n"), Answer::Unlock);
        assert_eq!(parse_reply("ok"), Answer::Unlock);
        assert_eq!(
            parse_reply("no The phone isn't nearby.\n"),
            Answer::No("The phone isn't nearby.".into())
        );
        assert!(matches!(parse_reply("OK"), Answer::No(_)));
        assert!(matches!(parse_reply("ok please"), Answer::No(_)));
        assert!(matches!(parse_reply(""), Answer::No(_)));
        assert_eq!(parse_reply("no a\u{1b}[2Jb"), Answer::No("a[2Jb".into()));
        assert_eq!(
            request_line("dum\"my"),
            "{\"user\":\"dum\\\"my\",\"v\":1}\n"
        );
        assert_eq!(
            socket_path(1000),
            PathBuf::from("/run/user/1000/ferry-unlock.sock")
        );
    }

    #[test]
    fn only_lock_screens_get_an_answer() {
        for ok in [
            "gdm-password",
            "kde",
            "swaylock",
            "xscreensaver",
            "i3lock",
            "hyprlock",
        ] {
            assert!(answers_for(Some(ok)), "{ok}");
        }
        for no in [
            "sudo",
            "sudo-i",
            "SUDO",
            "su",
            "su-l",
            "polkit-1",
            "login",
            "sshd",
            "passwd",
            "cockpit",
            "xrdp-sesman",
            "",
        ] {
            assert!(!answers_for(Some(no)), "{no}");
        }
        assert!(!answers_for(None));
    }

    #[test]
    fn asks_ferry_and_gives_up_on_silence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SOCKET);
        let l = UnixListener::bind(&path).unwrap();
        let t = std::thread::spawn(move || {
            for (i, s) in l.incoming().take(2).enumerate() {
                let mut s = s.unwrap();
                let mut line = String::new();
                BufReader::new(&s).read_line(&mut line).unwrap();
                assert!(line.contains("\"user\":\"dummy\""));
                if i == 0 {
                    s.write_all(b"ok\n").unwrap();
                } else {
                    std::thread::sleep(Duration::from_millis(600)); // never answers in time
                }
            }
        });
        assert_eq!(ask(&path, "dummy", Duration::from_secs(5)), Answer::Unlock);
        assert!(matches!(
            ask(&path, "dummy", Duration::from_millis(200)),
            Answer::No(_)
        ));
        t.join().unwrap();
        assert!(matches!(
            ask(
                &dir.path().join("nothing"),
                "dummy",
                Duration::from_millis(200)
            ),
            Answer::No(_)
        ));
    }
}
