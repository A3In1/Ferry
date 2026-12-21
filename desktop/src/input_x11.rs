//! P9 on Linux with X11: XInput 2 raw events (seen even at the screen edge and under our own
//! grab) for capture, pointer and keyboard grabs while the pointer is on another computer, and
//! XTest to post input. Wayland needs the input-capture and remote-desktop portals (later).

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ferry_core::fsp2::{self, Action, Edge, Injector};
use ferry_core::keymap;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xinput::{self, ConnectionExt as _, Fp3232, XIEventMask};
use x11rb::protocol::xproto::{self, ConnectionExt as _, EventMask, GrabMode, GrabStatus, Window};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

use crate::control::{CaptureEvent, EdgePush, Input, Platform, is_hotkey};

struct X11 {
    conn: RustConnection,
    root: Window,
    width: u16,
    height: u16,
    grabbed: AtomicBool,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    park: (i16, i16),
    push: EdgePush,
    modifiers: u8,
    /// XTest's own devices: input we post must not be captured again.
    xtest: BTreeSet<u16>,
}

pub fn start(tx: Sender<CaptureEvent>) -> Result<Platform, String> {
    let (conn, screen) = x11rb::connect(None).map_err(|e| format!("X11: {e}"))?;
    let setup = &conn.setup().roots[screen];
    let (root, width, height) = (setup.root, setup.width_in_pixels, setup.height_in_pixels);
    let err = |e: &dyn std::fmt::Display| format!("X11 input: {e}");
    conn.xtest_get_version(2, 2)
        .map_err(|e| err(&e))?
        .reply()
        .map_err(|_| "The X server has no XTest extension.".to_string())?;
    let v = (conn.xinput_xi_query_version(2, 2))
        .map_err(|e| err(&e))?
        .reply()
        .map_err(|_| "The X server has no XInput 2.".to_string())?;
    if (v.major_version, v.minor_version) < (2, 1) {
        return Err("The X server's XInput is older than 2.1.".into());
    }
    let xtest: BTreeSet<u16> = (conn.xinput_xi_query_device(xinput::Device::ALL))
        .map_err(|e| err(&e))?
        .reply()
        .map_err(|e| err(&e))?
        .infos
        .into_iter()
        .filter(|d| String::from_utf8_lossy(&d.name).contains("XTEST"))
        .map(|d| d.deviceid)
        .collect();
    let mask = XIEventMask::RAW_MOTION
        | XIEventMask::RAW_BUTTON_PRESS
        | XIEventMask::RAW_BUTTON_RELEASE
        | XIEventMask::RAW_KEY_PRESS
        | XIEventMask::RAW_KEY_RELEASE;
    conn.xinput_xi_select_events(
        root,
        &[xinput::EventMask {
            deviceid: 1, // all master devices
            mask: vec![mask],
        }],
    )
    .map_err(|e| err(&e))?;
    conn.flush().map_err(|e| err(&e))?;
    let me = Arc::new(X11 {
        conn,
        root,
        width,
        height,
        grabbed: AtomicBool::new(false),
        state: Mutex::new(State {
            xtest,
            ..Default::default()
        }),
    });
    let x = me.clone();
    std::thread::Builder::new()
        .name("ferry-x11-input".into())
        .spawn(move || x.events(tx))
        .map_err(|e| e.to_string())?;
    Ok((me.clone(), me))
}

fn fp(v: &Fp3232) -> f64 {
    v.integral as f64 + v.frac as f64 / 4_294_967_296.0
}

/// x and y movement from a raw event's valuators (axes 0 and 1), as the desktop applies them.
fn raw_xy(mask: &[u32], values: &[Fp3232]) -> (f64, f64) {
    let (mut dx, mut dy, mut i) = (0.0, 0.0, 0);
    for axis in 0..(mask.len() * 32).min(2) {
        if mask[axis / 32] & (1 << (axis % 32)) == 0 {
            continue;
        }
        if let Some(v) = values.get(i) {
            if axis == 0 {
                dx = fp(v);
            } else {
                dy = fp(v);
            }
        }
        i += 1;
    }
    (dx, dy)
}

/// An X button as a wire button, or a scroll step (dx, dy).
fn x_button(detail: u32) -> Option<Result<u8, (f32, f32)>> {
    Some(match detail {
        1 => Ok(fsp2::BUTTON_LEFT),
        2 => Ok(fsp2::BUTTON_MIDDLE),
        3 => Ok(fsp2::BUTTON_RIGHT),
        8 => Ok(fsp2::BUTTON_BACK),
        9 => Ok(fsp2::BUTTON_FORWARD),
        4 => Err((0.0, 1.0)),
        5 => Err((0.0, -1.0)),
        6 => Err((-1.0, 0.0)),
        7 => Err((1.0, 0.0)),
        _ => return None,
    })
}

impl X11 {
    fn is_xtest(&self, id: u16) -> bool {
        self.state.lock().unwrap().xtest.contains(&id)
    }

    fn events(&self, tx: Sender<CaptureEvent>) {
        loop {
            let ev = match self.conn.wait_for_event() {
                Ok(ev) => ev,
                Err(e) => {
                    tracing::warn!("X11 input stopped: {e}");
                    return;
                }
            };
            let grabbed = self.grabbed.load(Ordering::SeqCst);
            match ev {
                Event::XinputRawMotion(m) if !self.is_xtest(m.sourceid) => {
                    let (dx, dy) = raw_xy(&m.valuator_mask, &m.axisvalues);
                    if grabbed {
                        let _ = tx.send(CaptureEvent::Motion {
                            dx: dx as f32,
                            dy: dy as f32,
                        });
                        // keep our own pointer parked while it is over there
                        let park = self.state.lock().unwrap().park;
                        let _ = self.conn.warp_pointer(
                            x11rb::NONE,
                            self.root,
                            0,
                            0,
                            0,
                            0,
                            park.0,
                            park.1,
                        );
                        let _ = self.conn.flush();
                        continue;
                    }
                    let Ok(Ok(p)) = self.conn.query_pointer(self.root).map(|c| c.reply()) else {
                        continue;
                    };
                    let hit = self.state.lock().unwrap().push.feed(
                        (p.root_x as f64, p.root_y as f64),
                        (0.0, 0.0, self.width as f64, self.height as f64),
                        (dx, dy),
                        &[Edge::Left, Edge::Right, Edge::Top, Edge::Bottom],
                        Instant::now(),
                    );
                    if let Some((edge, fraction)) = hit {
                        let _ = tx.send(CaptureEvent::EdgeHit { edge, fraction });
                    }
                }
                Event::XinputRawButtonPress(b) | Event::XinputRawButtonRelease(b)
                    if grabbed && !self.is_xtest(b.sourceid) =>
                {
                    let down = b.event_type == xinput::RAW_BUTTON_PRESS_EVENT;
                    match x_button(b.detail) {
                        Some(Ok(button)) => {
                            let _ = tx.send(CaptureEvent::Button { button, down });
                        }
                        Some(Err((dx, dy))) if down => {
                            let _ = tx.send(CaptureEvent::Scroll { dx, dy });
                        }
                        _ => {}
                    }
                }
                Event::XinputRawKeyPress(k) | Event::XinputRawKeyRelease(k)
                    if !self.is_xtest(k.sourceid) =>
                {
                    let down = k.event_type == xinput::RAW_KEY_PRESS_EVENT;
                    let Some(hid) = u16::try_from(k.detail)
                        .ok()
                        .and_then(|c| c.checked_sub(8))
                        .and_then(keymap::evdev_to_hid)
                    else {
                        continue;
                    };
                    let modifiers = {
                        let mut s = self.state.lock().unwrap();
                        let bit = keymap::modifier_bit(hid);
                        if down {
                            s.modifiers |= bit;
                        } else {
                            s.modifiers &= !bit;
                        }
                        s.modifiers
                    };
                    if down && is_hotkey(hid, modifiers) {
                        let _ = tx.send(CaptureEvent::Hotkey);
                    } else if grabbed {
                        let _ = tx.send(CaptureEvent::Key {
                            hid,
                            down,
                            modifiers,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    fn fake(&self, type_: u8, detail: u8, x: i16, y: i16) {
        let _ =
            (self.conn).xtest_fake_input(type_, detail, x11rb::CURRENT_TIME, self.root, x, y, 0);
    }
}

impl Input for X11 {
    fn grab(&self, on: bool) {
        if on {
            if let Ok(Ok(p)) = self.conn.query_pointer(self.root).map(|c| c.reply()) {
                self.state.lock().unwrap().park = (p.root_x, p.root_y);
            }
            let mask =
                EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION;
            let pointer = (self.conn)
                .grab_pointer(
                    false,
                    self.root,
                    mask,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                    x11rb::NONE,
                    x11rb::NONE,
                    x11rb::CURRENT_TIME,
                )
                .ok()
                .and_then(|c| c.reply().ok())
                .is_some_and(|r| r.status == GrabStatus::SUCCESS);
            let keyboard = (self.conn)
                .grab_keyboard(
                    false,
                    self.root,
                    x11rb::CURRENT_TIME,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                )
                .ok()
                .and_then(|c| c.reply().ok())
                .is_some_and(|r| r.status == GrabStatus::SUCCESS);
            if !(pointer && keyboard) {
                tracing::warn!("X11 grab failed (pointer {pointer}, keyboard {keyboard})");
            }
        } else {
            let _ = self.conn.ungrab_pointer(x11rb::CURRENT_TIME);
            let _ = self.conn.ungrab_keyboard(x11rb::CURRENT_TIME);
        }
        let _ = self.conn.flush();
        self.grabbed.store(on, Ordering::SeqCst);
    }

    fn place(&self, edge: Edge, fraction: f32) {
        let (w, h) = (self.width as f32, self.height as f32);
        let f = fraction.clamp(0.0, 1.0);
        let (x, y) = match edge {
            Edge::Left => (2.0, f * h),
            Edge::Right => (w - 3.0, f * h),
            Edge::Top => (f * w, 2.0),
            Edge::Bottom => (f * w, h - 3.0),
        };
        let _ = (self.conn).warp_pointer(x11rb::NONE, self.root, 0, 0, 0, 0, x as i16, y as i16);
        let _ = self.conn.flush();
    }
}

impl Injector for X11 {
    fn size(&self) -> (u32, u32) {
        (self.width as u32, self.height as u32)
    }

    fn act(&self, a: &Action) {
        match *a {
            Action::Enter { x, y } | Action::MoveTo { x, y } => {
                let px = (x.clamp(0.0, 1.0) * (self.width as f32 - 1.0)) as i16;
                let py = (y.clamp(0.0, 1.0) * (self.height as f32 - 1.0)) as i16;
                self.fake(xproto::MOTION_NOTIFY_EVENT, 0, px, py);
            }
            Action::Button { button, down } => {
                let detail = match button {
                    fsp2::BUTTON_LEFT => 1,
                    fsp2::BUTTON_MIDDLE => 2,
                    fsp2::BUTTON_RIGHT => 3,
                    fsp2::BUTTON_BACK => 8,
                    fsp2::BUTTON_FORWARD => 9,
                    _ => return,
                };
                let t = if down {
                    xproto::BUTTON_PRESS_EVENT
                } else {
                    xproto::BUTTON_RELEASE_EVENT
                };
                self.fake(t, detail, 0, 0);
            }
            Action::Key {
                hid_usage, down, ..
            } => {
                let Some(keycode) =
                    keymap::hid_to_evdev(hid_usage).and_then(|c| u8::try_from(c + 8).ok())
                else {
                    return;
                };
                let t = if down {
                    xproto::KEY_PRESS_EVENT
                } else {
                    xproto::KEY_RELEASE_EVENT
                };
                self.fake(t, keycode, 0, 0);
            }
            Action::Scroll { dx, dy, .. } => {
                // one wheel click per line: 4 up, 5 down, 6 left, 7 right
                let steps = [
                    (dy, if dy > 0.0 { 4 } else { 5 }),
                    (dx, if dx > 0.0 { 7 } else { 6 }),
                ];
                for (n, button) in steps {
                    for _ in 0..(n.abs().round() as u32).min(20) {
                        self.fake(xproto::BUTTON_PRESS_EVENT, button, 0, 0);
                        self.fake(xproto::BUTTON_RELEASE_EVENT, button, 0, 0);
                    }
                }
            }
            Action::Leave | Action::Send(_) => {}
        }
        let _ = self.conn.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_valuators() {
        let v = |i: i32| Fp3232 {
            integral: i,
            frac: 1 << 31,
        };
        assert_eq!(raw_xy(&[0b11], &[v(3), v(-2)]), (3.5, -1.5));
        assert_eq!(raw_xy(&[0b10], &[v(4)]), (0.0, 4.5), "only y");
        assert_eq!(
            raw_xy(&[0b1001], &[v(1), v(7)]),
            (1.5, 0.0),
            "a wheel axis after x"
        );
    }

    #[test]
    fn buttons() {
        assert_eq!(x_button(3), Some(Ok(fsp2::BUTTON_RIGHT)));
        assert_eq!(x_button(5), Some(Err((0.0, -1.0))));
        assert_eq!(x_button(12), None);
    }
}
