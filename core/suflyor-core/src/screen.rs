//! Shared screenshot encoding, thumbnails and change detection.

use anyhow::Result;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::webp::WebPEncoder;
use image::imageops::{self, FilterType};
use image::{ImageEncoder, RgbImage, RgbaImage};
use std::io::Cursor;

#[cfg(windows)]
#[path = "screen_windows.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "screen_macos.rs"]
mod platform;
pub use platform::{affinity, capture, capture_rect, dpi_aware};

/// Larger images are scaled down server-side anyway; tokens ≈ w·h/750.
const MAX_SIDE: u32 = 1568;
const THUMB_SIDE: u32 = 320;

/// Lossless WebP: on a real screen about half the bytes of a PNG at the same encode time (measured
/// 442 KB against 804 KB, 8 ms each, 1568x882), and text stays exact, unlike JPEG. Every API request
/// resends the images of its history, so the bytes count on every later turn too.
pub const MEDIA_TYPE: &str = "image/webp";
pub const EXTENSION: &str = "webp";

pub struct Shot {
    /// The picture sent to Claude (`MEDIA_TYPE`).
    pub image: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// dHash of the picture: close hashes mean the screen did not change.
    pub hash: u64,
    /// Small JPEG for the UI card.
    pub thumb: Vec<u8>,
    /// What was captured, for the log.
    pub source: String,
}

/// Long side at most `max`; never upscales.
pub fn fit(img: &RgbaImage, max: u32, filter: FilterType) -> RgbaImage {
    let (w, h) = img.dimensions();
    if w.max(h) <= max {
        return img.clone();
    }
    let k = max as f64 / w.max(h) as f64;
    imageops::resize(img, ((w as f64 * k).round() as u32).max(1), ((h as f64 * k).round() as u32).max(1), filter)
}

/// Difference hash: 9×8 grayscale, one bit per horizontal neighbour pair.
pub fn dhash(img: &RgbaImage) -> u64 {
    let small = imageops::grayscale(&imageops::resize(img, 9, 8, FilterType::Triangle));
    let mut h = 0u64;
    for y in 0..8 {
        for x in 0..8 {
            h = (h << 1) | (small.get_pixel(x, y)[0] < small.get_pixel(x + 1, y)[0]) as u64;
        }
    }
    h
}

/// Hashes this close (Hamming distance) are the same screen; cursor blinks and clocks stay under it.
pub fn same_screen(a: u64, b: u64) -> bool {
    (a ^ b).count_ones() <= 4
}

pub fn encode(img: &RgbaImage, source: String) -> Result<Shot> {
    let big = fit(img, MAX_SIDE, FilterType::Lanczos3);
    // The screen is opaque: RGB, no alpha channel to encode.
    let rgb: RgbImage = image::DynamicImage::ImageRgba8(big.clone()).to_rgb8();
    let mut image = Vec::new();
    WebPEncoder::new_lossless(Cursor::new(&mut image)).write_image(rgb.as_raw(), rgb.width(), rgb.height(), image::ExtendedColorType::Rgb8)?;
    let small: RgbImage = image::DynamicImage::ImageRgba8(fit(&big, THUMB_SIDE, FilterType::Triangle)).to_rgb8();
    let mut thumb = Vec::new();
    JpegEncoder::new_with_quality(&mut thumb, 80).write_image(small.as_raw(), small.width(), small.height(), image::ExtendedColorType::Rgb8)?;
    Ok(Shot { image, width: big.width(), height: big.height(), hash: dhash(&big), thumb, source })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stripes(w: u32, h: u32, period: u32) -> RgbaImage {
        RgbaImage::from_fn(w, h, |x, _| if (x / period).is_multiple_of(2) { image::Rgba([0, 0, 0, 255]) } else { image::Rgba([255, 255, 255, 255]) })
    }

    #[test]
    fn fit_keeps_aspect_and_never_upscales() {
        assert_eq!(fit(&stripes(3840, 2160, 8), MAX_SIDE, FilterType::Triangle).dimensions(), (1568, 882));
        assert_eq!(fit(&stripes(800, 600, 8), MAX_SIDE, FilterType::Triangle).dimensions(), (800, 600));
        assert_eq!(fit(&stripes(1000, 3000, 8), MAX_SIDE, FilterType::Triangle).dimensions(), (523, 1568));
    }

    #[test]
    fn dhash_tells_screens_apart() {
        let a = stripes(1600, 900, 200);
        let mut b = a.clone();
        b.put_pixel(5, 5, image::Rgba([10, 10, 10, 255])); // a blinking cursor
        assert!(same_screen(dhash(&a), dhash(&b)));
        let c = RgbaImage::from_fn(1600, 900, |x, y| image::Rgba([(x / 7) as u8, (y / 4) as u8, 0, 255]));
        assert!(!same_screen(dhash(&a), dhash(&c)));
    }

    #[test]
    fn encode_webp_and_thumb() {
        let s = encode(&stripes(1920, 1080, 16), "test".into()).unwrap();
        assert_eq!((s.width, s.height), (1568, 882));
        assert_eq!((&s.image[..4], &s.image[8..12]), (&b"RIFF"[..], &b"WEBP"[..]));
        assert_eq!(&s.thumb[..2], &[0xff, 0xd8]);
    }
}
