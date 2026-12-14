//! ScreenCaptureKit capture. The ordinary action captures a single work window;
//! explicit display captures exclude Suflyor through their content filter.

use std::ffi::{CStr, c_char, c_int};

use anyhow::{Context, Result, bail};
use image::RgbaImage;

use super::{Shot, encode};

unsafe extern "C" {
    fn suflyor_capture_screen(
        mode: c_int,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        pixels: *mut *mut u8,
        width: *mut u32,
        height: *mut u32,
        source: *mut c_char,
        source_size: usize,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
    fn suflyor_free_screen(pixels: *mut u8);
}

pub fn dpi_aware() {}

pub fn affinity(_window: isize) -> Result<u32> {
    bail!("macOS does not expose a capture-exclusion status; verify the receiving call client")
}

fn grab(mode: c_int, rect: [i32; 4]) -> Result<Shot> {
    let mut pixels = std::ptr::null_mut();
    let (mut width, mut height) = (0, 0);
    let mut source = [0 as c_char; 512];
    let mut error = [0 as c_char; 1024];
    // Native code returns an owned RGBA allocation on success. All asynchronous
    // work completes before it fills these output parameters.
    let status = unsafe {
        suflyor_capture_screen(
            mode,
            rect[0].into(),
            rect[1].into(),
            rect[2].into(),
            rect[3].into(),
            &mut pixels,
            &mut width,
            &mut height,
            source.as_mut_ptr(),
            source.len(),
            error.as_mut_ptr(),
            error.len(),
        )
    };
    if status != 0 {
        let error = unsafe { CStr::from_ptr(error.as_ptr()) }.to_string_lossy();
        bail!("{error}. Разрешите запись экрана для Suflyor в настройках macOS, если доступ ещё не предоставлен.");
    }
    if pixels.is_null() || width == 0 || height == 0 || width > 8192 || height > 8192 {
        unsafe { suflyor_free_screen(pixels) };
        bail!("invalid ScreenCaptureKit bitmap");
    }
    let bytes = unsafe { std::slice::from_raw_parts(pixels, width as usize * height as usize * 4) }.to_vec();
    unsafe { suflyor_free_screen(pixels) };
    let image = RgbaImage::from_raw(width, height, bytes).context("ScreenCaptureKit bitmap size")?;
    let source = unsafe { CStr::from_ptr(source.as_ptr()) }.to_string_lossy().into_owned();
    encode(&image, source)
}

pub fn capture(monitor: bool) -> Result<Shot> {
    grab(i32::from(monitor), [0; 4])
}

/// The rectangle uses macOS logical screen points, including display offsets.
pub fn capture_rect(x: i32, y: i32, w: i32, h: i32) -> Result<Shot> {
    if w < 1 || h < 1 {
        bail!("empty rectangle");
    }
    grab(2, [x, y, w, h])
}
