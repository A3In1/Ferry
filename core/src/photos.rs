//! Photos and scans from the phone: the rules both sides share. The phone lists its recent
//! photos with small previews (`PhotoList`), the computer asks for some (`PhotoGet`) and they
//! come as an ordinary file transfer. A photo or a scan taken on the phone for the computer
//! (`CaptureRequest`) also comes as a transfer, under the name the computer asked for, so the
//! computer can tell it from other files and put it on the clipboard.

use crate::proto::{Photo, PhotoList};

/// Most photos in one list, whatever the computer asks for (24 previews ≤ 32 KiB stay well
/// under the 1 MiB message limit).
pub const MAX_PHOTOS: usize = 24;
/// Longest side of a preview, in pixels.
pub const PREVIEW_PX: u32 = 256;
/// Largest preview.
pub const MAX_PREVIEW_BYTES: usize = 32 << 10;
/// How long a computer waits for a photo or a scan it asked for; a scan can have many pages.
pub const CAPTURE_WAIT_S: u64 = 1800;

/// How many photos the phone sends for a request of `limit` (0 = the most).
pub fn list_len(limit: u32) -> usize {
    match limit as usize {
        0 => MAX_PHOTOS,
        n => n.min(MAX_PHOTOS),
    }
}

/// The computer's side of a list from the phone: at most [`MAX_PHOTOS`], names made safe,
/// previews too large or not JPEG dropped (the photo stays, shown without a preview).
pub fn clean_list(mut list: PhotoList) -> PhotoList {
    list.photos.truncate(MAX_PHOTOS);
    for p in &mut list.photos {
        p.name = crate::sanitize::file_name(&p.name);
        if p.preview.len() > MAX_PREVIEW_BYTES || !p.preview.starts_with(&[0xFF, 0xD8, 0xFF]) {
            p.preview.clear();
        }
    }
    list.note = list.note.chars().take(200).collect(); // whole characters: cutting a byte count can panic
    list
}

/// A photo for the computer's list: the phone's values, with only what's sent.
pub fn photo(id: String, name: String, taken_ms: i64, size: u64, preview: Vec<u8>) -> Photo {
    Photo {
        id,
        name,
        taken_ms,
        size,
        preview: if preview.len() <= MAX_PREVIEW_BYTES {
            preview
        } else {
            Vec::new()
        },
    }
}

/// The file name a computer asks for: "Photo from Pixel 18.20.31.jpg", "Scan from Pixel
/// 18.20.31.pdf". `time` is the computer's local time, already formatted.
pub fn capture_name(scan: bool, phone: &str, time: &str) -> String {
    let what = if scan { "Scan" } else { "Photo" };
    let ext = if scan { "pdf" } else { "jpg" };
    let phone = phone.replace(['/', '\\'], "_");
    crate::sanitize::file_name(&format!("{what} from {phone} {time}.{ext}"))
}

/// True when `saved` (the file name the receiver used) is the capture named `expected`: the
/// same, or numbered because a file of that name was already there ("Scan … (2).pdf").
pub fn is_capture(saved: &str, expected: &str) -> bool {
    if saved == expected {
        return true;
    }
    (1..1000).any(|n| crate::sanitize::numbered(expected, n) == saved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_are_capped_and_cleaned() {
        assert_eq!(list_len(0), MAX_PHOTOS);
        assert_eq!(list_len(5), 5);
        assert_eq!(list_len(1000), MAX_PHOTOS);
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3].to_vec();
        let list = PhotoList {
            photos: (0..40)
                .map(|i| Photo {
                    id: i.to_string(),
                    name: if i == 1 {
                        "../../x.jpg".into()
                    } else {
                        format!("IMG_{i}.jpg")
                    },
                    taken_ms: 0,
                    size: 1,
                    preview: match i {
                        2 => vec![0u8; MAX_PREVIEW_BYTES + 1],
                        3 => b"<svg>".to_vec(),
                        _ => jpeg.clone(),
                    },
                })
                .collect(),
            note: "xé".repeat(500), // byte 200 is inside a character
        };
        let c = clean_list(list);
        assert_eq!(c.photos.len(), MAX_PHOTOS);
        assert_eq!(c.photos[1].name, "x.jpg");
        assert!(c.photos[2].preview.is_empty());
        assert!(c.photos[3].preview.is_empty());
        assert_eq!(c.photos[4].preview, jpeg);
        assert_eq!(c.note, "xé".repeat(100));
        assert!(
            photo("1".into(), "a".into(), 0, 1, vec![0; MAX_PREVIEW_BYTES + 1])
                .preview
                .is_empty()
        );
    }

    #[test]
    fn captures_are_recognised_even_when_numbered() {
        let n = capture_name(true, "Pixel 9", "18.20.31");
        assert_eq!(n, "Scan from Pixel 9 18.20.31.pdf");
        assert_eq!(capture_name(false, "a/b", "1"), "Photo from a_b 1.jpg");
        assert!(is_capture(&n, &n));
        assert!(is_capture("Scan from Pixel 9 18.20.31 (1).pdf", &n));
        assert!(is_capture("Scan from Pixel 9 18.20.31 (2).pdf", &n));
        assert!(!is_capture("Scan from Pixel 9 18.20.32.pdf", &n));
        assert!(!is_capture("IMG_1.jpg", &n));
    }
}
