//! Ferry for Windows and Linux (P6): a Tauri 2 shell over ferry-core.
//!
//! The window is plain HTML in `ui/` talking to the commands in [`app`]; everything that can be
//! tested without a screen lives in [`logic`].

pub mod app;
#[cfg(target_os = "linux")]
pub mod bluetooth;
pub mod clip;
pub mod control;
#[cfg(target_os = "linux")]
pub mod direct;
#[cfg(windows)]
pub mod direct_windows;
pub mod dnd;
pub mod hotspot;
#[cfg(windows)]
pub mod input_windows;
#[cfg(target_os = "linux")]
pub mod input_x11;
pub mod keys;
pub mod logic;
pub mod phone;
#[cfg(target_os = "linux")]
pub mod screenlock;
pub mod unlock;
pub mod updates;
pub mod vcam;

pub use app::run;
