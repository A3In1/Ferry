//! P11.2: the phone camera as a camera other apps (Zoom, Meet, Teams) can pick.
//!
//! Linux: a v4l2loopback device (the user installs the module; Ferry never loads kernel
//! modules), fed by ffmpeg, which decodes the phone's H.264 and writes raw frames to it.
//! Windows: the MFCreateVirtualCamera media source isn't built yet, so the video shows in
//! Ferry's camera window only.

use std::path::{Path, PathBuf};

/// The loopback device to use among `(device node, name)` pairs from /sys/class/video4linux:
/// one named for Ferry first, then any v4l2loopback device.
pub fn pick_loopback(devices: &[(PathBuf, String)]) -> Option<PathBuf> {
    let named = |want: &str| {
        devices
            .iter()
            .find(|(_, n)| n.to_lowercase().contains(want))
            .map(|(p, _)| p.clone())
    };
    named("ferry")
        .or_else(|| named("loopback"))
        .or_else(|| named("dummy video device"))
}

/// The ffmpeg filter that turns the sensor's picture upright (`rotation` from the header, in
/// degrees clockwise).
pub fn rotate_filter(rotation: u16) -> Option<&'static str> {
    match rotation % 360 {
        90 => Some("transpose=1"),
        180 => Some("hflip,vflip"),
        270 => Some("transpose=2"),
        _ => None,
    }
}

/// The ffmpeg arguments that decode `codec` (1 H.264, 2 HEVC) from stdin into `device`.
pub fn ffmpeg_args(codec: u8, rotation: u16, device: &Path) -> Vec<String> {
    let mut a: Vec<String> = [
        "-hide_banner",
        "-loglevel",
        "error",
        "-fflags",
        "nobuffer",
        "-flags",
        "low_delay",
        "-f",
        if codec == 2 { "hevc" } else { "h264" },
        "-i",
        "pipe:0",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if let Some(f) = rotate_filter(rotation) {
        a.extend(["-vf".into(), f.into()]);
    }
    a.extend(["-pix_fmt", "yuv420p", "-f", "v4l2"].map(String::from));
    a.push(device.to_string_lossy().into_owned());
    a
}

#[cfg(target_os = "linux")]
fn loopback_devices() -> Vec<(PathBuf, String)> {
    let Ok(dir) = std::fs::read_dir("/sys/class/video4linux") else {
        return vec![];
    };
    let mut out: Vec<(PathBuf, String)> = dir
        .flatten()
        .filter_map(|e| {
            let name = std::fs::read_to_string(e.path().join("name")).ok()?;
            Some((
                Path::new("/dev").join(e.file_name()),
                name.trim().to_string(),
            ))
        })
        .collect();
    out.sort();
    out
}

/// A running virtual camera; frames are dropped rather than queued when ffmpeg falls behind.
pub struct VirtualCamera {
    tx: std::sync::mpsc::SyncSender<Vec<u8>>,
    pub device: String,
}

impl VirtualCamera {
    #[cfg(target_os = "linux")]
    pub fn start(codec: u8, rotation: u16) -> Result<Self, String> {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let device = pick_loopback(&loopback_devices()).ok_or(
            "No virtual camera device. Install v4l2loopback (for example: sudo modprobe v4l2loopback \
             card_label=Ferry exclusive_caps=1), then start the camera again.",
        )?;
        let mut child = Command::new("ffmpeg")
            .args(ffmpeg_args(codec, rotation, &device))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .map_err(
                |_| "The virtual camera needs ffmpeg. Install it, then start the camera again.",
            )?;
        let mut stdin = child.stdin.take().ok_or("ffmpeg has no input")?;
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(30);
        std::thread::spawn(move || {
            for data in rx {
                if stdin.write_all(&data).is_err() {
                    break;
                }
            }
            drop(stdin);
            let _ = child.kill();
            let _ = child.wait();
        });
        Ok(Self {
            tx,
            device: device.to_string_lossy().into_owned(),
        })
    }

    #[cfg(not(target_os = "linux"))]
    pub fn start(_codec: u8, _rotation: u16) -> Result<Self, String> {
        Err(
            "Other apps can't pick the phone camera on this computer yet; it shows in this window."
                .into(),
        )
    }

    /// One Annex-B access unit (parameter sets included).
    pub fn write(&self, data: &[u8]) {
        let _ = self.tx.try_send(data.to_vec());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_ferrys_loopback_first() {
        let d = |n: &str, name: &str| (PathBuf::from(format!("/dev/{n}")), name.to_string());
        let devs = vec![
            d("video0", "Integrated Camera"),
            d("video2", "Dummy video device (0x0000)"),
            d("video4", "Ferry"),
        ];
        assert_eq!(pick_loopback(&devs), Some(PathBuf::from("/dev/video4")));
        assert_eq!(
            pick_loopback(&devs[..2]),
            Some(PathBuf::from("/dev/video2"))
        );
        assert_eq!(pick_loopback(&devs[..1]), None);
    }

    #[test]
    fn ffmpeg_turns_the_picture_upright() {
        let a = ffmpeg_args(1, 90, Path::new("/dev/video4"));
        assert!(a.windows(2).any(|w| w == ["-f", "h264"]));
        assert!(a.windows(2).any(|w| w == ["-vf", "transpose=1"]));
        assert_eq!(a.last().unwrap(), "/dev/video4");
        let a = ffmpeg_args(2, 0, Path::new("/dev/video4"));
        assert!(a.windows(2).any(|w| w == ["-f", "hevc"]));
        assert!(!a.iter().any(|s| s == "-vf"));
        assert_eq!(rotate_filter(270), Some("transpose=2"));
    }
}
