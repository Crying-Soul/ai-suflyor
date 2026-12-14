//! Windows foreground-window and monitor capture through DWM.

use super::{Shot, encode};
use anyhow::{Context, Result, bail};
use image::RgbaImage;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC,
    GetDIBits, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MonitorFromWindow, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetForegroundWindow, GetWindowDisplayAffinity, GetWindowTextW, WDA_EXCLUDEFROMCAPTURE};

/// Physical pixels: without this a scaled display reports and blits virtualized coordinates.
pub fn dpi_aware() {
    // Fails harmlessly if the process already has a DPI mode.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// The display affinity of a window (0x11 = WDA_EXCLUDEFROMCAPTURE, hidden from capture).
pub fn affinity(hwnd: isize) -> Result<u32> {
    let mut a = 0u32;
    unsafe { GetWindowDisplayAffinity(HWND(hwnd as _), &mut a) }?;
    Ok(a)
}

fn monitor_rect(m: HMONITOR) -> Result<RECT> {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !unsafe { GetMonitorInfoW(m, &mut info) }.as_bool() {
        bail!("GetMonitorInfoW failed");
    }
    Ok(info.rcMonitor)
}

fn cursor_monitor() -> Result<RECT> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }?;
    monitor_rect(unsafe { MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST) })
}

fn title(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// The rectangle to capture: the foreground window's visible frame clipped to its monitor, or a
/// whole monitor (`monitor`, or when the foreground window is one of ours, which capture skips anyway).
fn target(monitor: bool) -> Result<(RECT, String)> {
    let hwnd = unsafe { GetForegroundWindow() };
    if monitor || hwnd.0.is_null() {
        return Ok((cursor_monitor()?, "монитор".into()));
    }
    let mut a = 0u32;
    if unsafe { GetWindowDisplayAffinity(hwnd, &mut a) }.is_ok() && a == WDA_EXCLUDEFROMCAPTURE.0 {
        return Ok((cursor_monitor()?, "монитор (в фокусе окно ассистента)".into()));
    }
    let mut r = RECT::default();
    unsafe { DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut RECT as *mut _, size_of::<RECT>() as u32) }?;
    let m = monitor_rect(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) })?;
    let clipped = RECT { left: r.left.max(m.left), top: r.top.max(m.top), right: r.right.min(m.right), bottom: r.bottom.min(m.bottom) };
    if clipped.right - clipped.left < 64 || clipped.bottom - clipped.top < 64 {
        return Ok((m, "монитор (окно свёрнуто или за экраном)".into()));
    }
    Ok((clipped, title(hwnd)))
}

/// Screen pixels of `r` (virtual-screen coordinates) as RGBA.
fn grab(r: RECT) -> Result<RgbaImage> {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp.into());
        // CAPTUREBLT: include layered windows, as the user sees them.
        let blit = BitBlt(mem, 0, 0, w, h, Some(screen), r.left, r.top, SRCCOPY | CAPTUREBLT);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down rows
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut buf = vec![0u8; (w * h * 4) as usize];
        SelectObject(mem, old);
        let lines = GetDIBits(mem, bmp, 0, h as u32, Some(buf.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        blit.context("BitBlt")?;
        if lines != h {
            bail!("GetDIBits returned {lines} of {h} lines");
        }
        // BGRA -> RGBA, opaque.
        for px in buf.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
            px[3] = 255;
        }
        RgbaImage::from_raw(w as u32, h as u32, buf).context("bitmap size")
    }
}

/// The foreground window (or the monitor under the cursor), ready to send.
pub fn capture(monitor: bool) -> Result<Shot> {
    let (r, source) = target(monitor)?;
    encode(&grab(r)?, source)
}

/// A rectangle in physical virtual-screen pixels (the privacy self-test passes a display's bounds).
pub fn capture_rect(x: i32, y: i32, w: i32, h: i32) -> Result<Shot> {
    if w < 1 || h < 1 {
        bail!("empty rectangle");
    }
    encode(&grab(RECT { left: x, top: y, right: x + w, bottom: y + h })?, format!("{w}x{h} at {x},{y}"))
}
