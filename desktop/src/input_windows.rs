//! P9 on Windows: low-level mouse and keyboard hooks on their own thread (capture, with the
//! pointer parked while it is on another computer) and SendInput (injection).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use ferry_core::fsp2::{self, Action, Edge, Injector};
use ferry_core::keymap;
use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_SWITCHDESKTOP, OpenInputDesktop,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSE_EVENT_FLAGS,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN,
    MOUSEEVENTF_XUP, MOUSEINPUT, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, GetSystemMetrics, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED,
    LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, SetCursorPos, SetWindowsHookExW, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN,
    WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
    WM_XBUTTONDOWN, WM_XBUTTONUP, XBUTTON1,
};

use crate::control::{CaptureEvent, EdgePush, Input, Platform, is_hotkey};

/// The hooks' shared state (hook procedures are plain functions).
struct Hooks {
    tx: Sender<CaptureEvent>,
    grabbed: AtomicBool,
    inner: Mutex<HookState>,
}

#[derive(Default)]
struct HookState {
    park: (i32, i32),
    last: Option<(i32, i32)>,
    push: EdgePush,
    modifiers: u8,
    armed: Vec<Edge>,
}

static HOOKS: OnceLock<Hooks> = OnceLock::new();

/// The whole desktop across monitors: (x, y, width, height).
fn desk() -> (i32, i32, i32, i32) {
    // SAFETY: plain metric queries.
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        )
    }
}

pub fn start(tx: Sender<CaptureEvent>) -> Result<Platform, String> {
    if HOOKS
        .set(Hooks {
            tx,
            grabbed: AtomicBool::new(false),
            inner: Mutex::new(HookState {
                armed: vec![Edge::Left, Edge::Right, Edge::Top, Edge::Bottom],
                ..Default::default()
            }),
        })
        .is_err()
    {
        return Err("input hooks already running".into());
    }
    std::thread::Builder::new()
        .name("ferry-input-hooks".into())
        .spawn(|| {
            // SAFETY: the hooks live as long as this thread's message loop, which never ends.
            unsafe {
                let m = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0);
                let k = SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_proc), None, 0);
                if let (Err(e), _) | (_, Err(e)) = (&m, &k) {
                    tracing::warn!("input hooks: {e}");
                    return;
                }
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {}
            }
        })
        .map_err(|e| e.to_string())?;
    let me = Arc::new(Win);
    Ok((me.clone(), me))
}

struct Win;

impl Input for Win {
    fn grab(&self, on: bool) {
        let h = HOOKS.get().expect("hooks");
        if on {
            let mut p = POINT::default();
            // SAFETY: plain query.
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p);
            }
            let mut s = h.inner.lock().unwrap();
            s.park = (p.x, p.y);
            s.push = EdgePush::default();
        }
        h.grabbed.store(on, Ordering::SeqCst);
    }

    fn place(&self, edge: Edge, fraction: f32) {
        let (x, y, w, h) = desk();
        let f = fraction.clamp(0.0, 1.0);
        let (px, py) = match edge {
            Edge::Left => (x + 2, y + (f * h as f32) as i32),
            Edge::Right => (x + w - 3, y + (f * h as f32) as i32),
            Edge::Top => (x + (f * w as f32) as i32, y + 2),
            Edge::Bottom => (x + (f * w as f32) as i32, y + h - 3),
        };
        // SAFETY: plain call.
        unsafe {
            let _ = SetCursorPos(px, py);
        }
        if let Some(hk) = HOOKS.get() {
            hk.inner.lock().unwrap().last = Some((px, py));
        }
    }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: Windows passes a valid MSLLHOOKSTRUCT for HC_ACTION.
    unsafe {
        if code >= 0
            && let Some(h) = HOOKS.get()
        {
            let m = &*(lparam.0 as *const MSLLHOOKSTRUCT);
            if m.flags & LLMHF_INJECTED == 0 && on_mouse(h, wparam.0 as u32, m) {
                return LRESULT(1); // swallowed: the pointer is on another computer
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }
}

/// True to swallow the event.
fn on_mouse(h: &Hooks, msg: u32, m: &MSLLHOOKSTRUCT) -> bool {
    let grabbed = h.grabbed.load(Ordering::SeqCst);
    let pt = (m.pt.x, m.pt.y);
    let wheel = ((m.mouseData >> 16) as i16) as f32 / 120.0;
    let xbutton = if (m.mouseData >> 16) as u16 == XBUTTON1 {
        fsp2::BUTTON_BACK
    } else {
        fsp2::BUTTON_FORWARD
    };
    let button = |b: u8, down: bool| {
        if grabbed {
            let _ = h.tx.send(CaptureEvent::Button { button: b, down });
        }
        grabbed
    };
    match msg {
        WM_MOUSEMOVE => {
            let mut s = h.inner.lock().unwrap();
            if grabbed {
                let (dx, dy) = (pt.0 - s.park.0, pt.1 - s.park.1);
                if dx != 0 || dy != 0 {
                    let _ = h.tx.send(CaptureEvent::Motion {
                        dx: dx as f32,
                        dy: dy as f32,
                    });
                }
                return true;
            }
            let last = s.last.replace(pt).unwrap_or(pt);
            let (x, y, w, hh) = desk();
            let mut d = ((pt.0 - last.0) as f64, (pt.1 - last.1) as f64);
            // Windows clips the pointer at the desktop edge, so a push there reports no
            // movement: count each still-at-the-edge event as a small push outward.
            let push = 2.0;
            if d.1.abs() < 2.0 {
                if pt.0 <= x && d.0 <= 0.0 {
                    d.0 = -push;
                } else if pt.0 >= x + w - 1 && d.0 >= 0.0 {
                    d.0 = push;
                }
            }
            if d.0.abs() < 2.0 {
                if pt.1 <= y && d.1 <= 0.0 {
                    d.1 = -push;
                } else if pt.1 >= y + hh - 1 && d.1 >= 0.0 {
                    d.1 = push;
                }
            }
            let armed = s.armed.clone();
            if let Some((edge, fraction)) = s.push.feed(
                (pt.0 as f64, pt.1 as f64),
                (x as f64, y as f64, w as f64, hh as f64),
                d,
                &armed,
                Instant::now(),
            ) {
                let _ = h.tx.send(CaptureEvent::EdgeHit { edge, fraction });
            }
            false
        }
        WM_LBUTTONDOWN => button(fsp2::BUTTON_LEFT, true),
        WM_LBUTTONUP => button(fsp2::BUTTON_LEFT, false),
        WM_RBUTTONDOWN => button(fsp2::BUTTON_RIGHT, true),
        WM_RBUTTONUP => button(fsp2::BUTTON_RIGHT, false),
        WM_MBUTTONDOWN => button(fsp2::BUTTON_MIDDLE, true),
        WM_MBUTTONUP => button(fsp2::BUTTON_MIDDLE, false),
        WM_XBUTTONDOWN => button(xbutton, true),
        WM_XBUTTONUP => button(xbutton, false),
        WM_MOUSEWHEEL if grabbed => {
            let _ = h.tx.send(CaptureEvent::Scroll { dx: 0.0, dy: wheel });
            true
        }
        WM_MOUSEHWHEEL if grabbed => {
            let _ = h.tx.send(CaptureEvent::Scroll { dx: wheel, dy: 0.0 });
            true
        }
        _ => grabbed,
    }
}

unsafe extern "system" fn key_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: Windows passes a valid KBDLLHOOKSTRUCT for HC_ACTION.
    unsafe {
        if code >= 0
            && let Some(h) = HOOKS.get()
        {
            let k = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            if !k.flags.contains(LLKHF_INJECTED) && on_key(h, wparam.0 as u32, k) {
                return LRESULT(1);
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }
}

fn on_key(h: &Hooks, msg: u32, k: &KBDLLHOOKSTRUCT) -> bool {
    let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
    if !down && !matches!(msg, WM_KEYUP | WM_SYSKEYUP) {
        return false;
    }
    let Some(hid) = keymap::win_scan_to_hid(k.scanCode as u16, k.flags.contains(LLKHF_EXTENDED))
    else {
        return h.grabbed.load(Ordering::SeqCst);
    };
    let modifiers = {
        let mut s = h.inner.lock().unwrap();
        let bit = keymap::modifier_bit(hid);
        if down {
            s.modifiers |= bit;
        } else {
            s.modifiers &= !bit;
        }
        s.modifiers
    };
    if down && is_hotkey(hid, modifiers) {
        let _ = h.tx.send(CaptureEvent::Hotkey);
        return true;
    }
    if !h.grabbed.load(Ordering::SeqCst) {
        return false;
    }
    let _ = h.tx.send(CaptureEvent::Key {
        hid,
        down,
        modifiers,
    });
    true
}

// --- injection ---

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// A media key by its virtual-key code (volume, play/pause, next, previous).
fn media_key(vk: u16, up: bool) -> INPUT {
    let mut flags = KEYEVENTF_EXTENDEDKEY;
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn key(scan: u16, up: bool) -> INPUT {
    let mut flags = KEYEVENTF_SCANCODE;
    if scan & 0xFF00 == 0xE000 {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: scan & 0xFF,
                dwFlags: flags | KEYBD_EVENT_FLAGS(0),
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send(inputs: &[INPUT]) {
    // SAFETY: well-formed INPUT structs.
    unsafe {
        SendInput(inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

impl Injector for Win {
    fn size(&self) -> (u32, u32) {
        let (_, _, w, h) = desk();
        (w as u32, h as u32)
    }

    fn act(&self, a: &Action) {
        match *a {
            Action::Enter { x, y } | Action::MoveTo { x, y } => {
                // absolute over the whole virtual desktop, 0…65535
                let nx = (x.clamp(0.0, 1.0) * 65535.0) as i32;
                let ny = (y.clamp(0.0, 1.0) * 65535.0) as i32;
                send(&[mouse(
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    nx,
                    ny,
                    0,
                )]);
            }
            Action::Button { button, down } => {
                let (flags, data) = match (button, down) {
                    (fsp2::BUTTON_LEFT, true) => (MOUSEEVENTF_LEFTDOWN, 0),
                    (fsp2::BUTTON_LEFT, false) => (MOUSEEVENTF_LEFTUP, 0),
                    (fsp2::BUTTON_RIGHT, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
                    (fsp2::BUTTON_RIGHT, false) => (MOUSEEVENTF_RIGHTUP, 0),
                    (fsp2::BUTTON_MIDDLE, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
                    (fsp2::BUTTON_MIDDLE, false) => (MOUSEEVENTF_MIDDLEUP, 0),
                    (fsp2::BUTTON_BACK, d) => (
                        if d {
                            MOUSEEVENTF_XDOWN
                        } else {
                            MOUSEEVENTF_XUP
                        },
                        1,
                    ),
                    (fsp2::BUTTON_FORWARD, d) => (
                        if d {
                            MOUSEEVENTF_XDOWN
                        } else {
                            MOUSEEVENTF_XUP
                        },
                        2,
                    ),
                    _ => return,
                };
                send(&[mouse(flags, 0, 0, data)]);
            }
            Action::Key {
                hid_usage, down, ..
            } => {
                if let Some(vk) = keymap::hid_to_win_media_vk(hid_usage) {
                    send(&[media_key(vk, !down)]);
                } else if let Some(scan) = keymap::hid_to_win_scan(hid_usage) {
                    send(&[key(scan, !down)]);
                }
            }
            Action::Scroll { dx, dy, .. } => {
                if dy != 0.0 {
                    send(&[mouse(MOUSEEVENTF_WHEEL, 0, 0, (dy * 120.0) as i32)]);
                }
                if dx != 0.0 {
                    send(&[mouse(MOUSEEVENTF_HWHEEL, 0, 0, (dx * 120.0) as i32)]);
                }
            }
            Action::Leave | Action::Send(_) => {}
        }
    }
}

/// The lock screen or a secure desktop (UAC) is showing: post nothing there.
pub fn locked() -> bool {
    // SAFETY: open and close a handle.
    unsafe {
        match OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_SWITCHDESKTOP) {
            Ok(d) => {
                let _ = CloseDesktop(d);
                false
            }
            Err(_) => true,
        }
    }
}
