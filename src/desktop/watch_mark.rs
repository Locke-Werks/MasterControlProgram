//! The "Watching" mark: a small steady label shown while a visual wait reads
//! the screen.
//!
//! The activity glow is hidden during a wait, so something else has to tell the
//! person at the keyboard that the screen is being watched. The label never
//! animates, never takes focus and lets clicks through. Captures do contain it,
//! so waits leave its area out of every comparison.
//!
//! It is found by window class rather than through a process-local list: every
//! MCP client runs its own server, and a mark drawn by one must not look like a
//! change to a wait in another.

use crate::win32::display::{DpiScope, Geometry, Rect};
use crate::win32::to_wide;
use ::windows::core::{w, PCWSTR};
use ::windows::Win32::Foundation::{
    GetLastError, COLORREF, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, RECT,
    WPARAM,
};
use ::windows::Win32::Graphics::Gdi::*;
use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
use ::windows::Win32::UI::WindowsAndMessaging::*;
use anyhow::{bail, Context, Result};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

const CLASS_NAME: PCWSTR = w!("MCPmcpWatchMark");
const WIDTH: u32 = 104;
const HEIGHT: u32 = 26;
const MARGIN: u32 = 8;
const WM_STOP: u32 = WM_APP + 1;
const MAX_MARKS: usize = 64;

pub(super) struct WatchMark {
    hwnd: isize,
    thread: Option<JoinHandle<()>>,
}

impl WatchMark {
    /// Returns once the mark is on screen.
    pub fn show(geometry: &Geometry, target: Rect) -> Result<Self> {
        let bounds = place(geometry, target)?;
        let (ready, response) = mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("watch-mark".into())
            .spawn(move || {
                let created = DpiScope::enter().and_then(|dpi| Ok((dpi, create(bounds)?)));
                match created {
                    Ok((_dpi, hwnd)) => {
                        let _ = ready.send(Ok(hwnd.0 as isize));
                        pump();
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                    }
                }
            })
            .context("Cannot start the watching mark")?;
        let hwnd = response
            .recv_timeout(Duration::from_secs(2))
            .context("The watching mark did not appear")??;
        // Let the compositor show it before the first frame is read.
        if let Err(error) = unsafe { ::windows::Win32::Graphics::Dwm::DwmFlush() } {
            tracing::warn!(%error, "Could not synchronize the watching mark");
        }
        Ok(Self {
            hwnd,
            thread: Some(thread),
        })
    }

    pub fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(HWND(self.hwnd as *mut _)) }.as_bool()
    }
}

impl Drop for WatchMark {
    fn drop(&mut self) {
        let hwnd = HWND(self.hwnd as *mut _);
        // Failure means the window is already gone, and its thread with it.
        let _ = unsafe { PostMessageW(Some(hwnd), WM_STOP, WPARAM(0), LPARAM(0)) };
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                tracing::warn!("The watching mark thread panicked");
            }
        }
    }
}

/// Bounds of every visible mark on this desktop, from any server process.
pub(super) fn visible_marks() -> Vec<Rect> {
    let Ok(_dpi) = DpiScope::enter() else {
        return Vec::new();
    };
    let mut marks = Vec::new();
    let mut previous = None;
    while marks.len() < MAX_MARKS {
        let Ok(hwnd) = (unsafe { FindWindowExW(None, previous, CLASS_NAME, None) }) else {
            break;
        };
        previous = Some(hwnd);
        let mut rect = RECT::default();
        if unsafe { IsWindowVisible(hwnd) }.as_bool()
            && unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok()
        {
            marks.extend(Rect::from_native(rect));
        }
    }
    marks
}

/// Top center of a monitor, primary first. Prefers a spot outside the target,
/// because the area under the mark cannot be watched.
fn place(geometry: &Geometry, target: Rect) -> Result<Rect> {
    let mut monitors: Vec<_> = geometry.monitors.iter().collect();
    monitors.sort_by_key(|monitor| !monitor.primary);
    let mut spots = monitors.iter().flat_map(|monitor| {
        let dpi = monitor.dpi_x.unwrap_or(96);
        let area = monitor.work_area;
        let width = (WIDTH * dpi / 96).min(area.width);
        let height = (HEIGHT * dpi / 96).min(area.height);
        let margin = (MARGIN * dpi / 96).min((area.height - height) / 2);
        let left = area.x;
        let right = area.x + (area.width - width) as i32;
        let center = area.x + ((area.width - width) / 2) as i32;
        let top = area.y + margin as i32;
        let bottom = area.y + (area.height - height - margin) as i32;
        [
            (center, top),
            (center, bottom),
            (left, top),
            (right, top),
            (left, bottom),
            (right, bottom),
        ]
        .map(|(x, y)| Rect {
            x,
            y,
            width,
            height,
        })
    });
    let first = spots
        .next()
        .context("No monitor can show the watching mark")?;
    if first.intersect(&target).is_none() {
        return Ok(first);
    }
    Ok(spots
        .find(|spot| spot.intersect(&target).is_none())
        .unwrap_or(first))
}

fn create(bounds: Rect) -> Result<HWND> {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None)
            .context("GetModuleHandleW failed")?
            .into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            let error = GetLastError();
            if error != ERROR_CLASS_ALREADY_EXISTS {
                bail!("RegisterClassW failed with Win32 error {}", error.0);
            }
        }
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLASS_NAME,
            w!("MasterControlProgram is watching the screen"),
            WS_POPUP,
            bounds.x,
            bounds.y,
            bounds.width as i32,
            bounds.height as i32,
            None,
            None,
            Some(instance),
            None,
        )
        .context("CreateWindowExW failed for the watching mark")?;
        if let Err(error) = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA) {
            let _ = DestroyWindow(hwnd);
            return Err(error).context("Cannot show the watching mark");
        }
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = UpdateWindow(hwnd);
        Ok(hwnd)
    }
}

fn pump() {
    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
        unsafe { DispatchMessageW(&message) };
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_STOP => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            // Only the wait that owns the mark may remove it.
            WM_CLOSE => LRESULT(0),
            WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_PAINT => {
                paint(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

unsafe fn paint(hwnd: HWND) {
    unsafe {
        let mut state = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut state);
        let mut area = RECT::default();
        let _ = GetClientRect(hwnd, &mut area);
        let height = area.bottom;
        let background = CreateSolidBrush(COLORREF(0x0020_2020));
        FillRect(dc, &area, background);
        let _ = DeleteObject(background.into());

        let red = CreateSolidBrush(COLORREF(0x001C_26FF));
        let old_brush = SelectObject(dc, red.into());
        let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
        let dot = height / 3;
        let _ = Ellipse(dc, dot, dot, 2 * dot + 1, 2 * dot + 1);
        SelectObject(dc, old_pen);
        SelectObject(dc, old_brush);
        let _ = DeleteObject(red.into());

        let face = to_wide("Segoe UI");
        let font = CreateFontW(
            -(height * 6 / 11),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            PCWSTR(face.as_ptr()),
        );
        let old_font = SelectObject(dc, font.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0x00FF_FFFF));
        area.left = height;
        let mut label: Vec<u16> = "Watching".encode_utf16().collect();
        DrawTextW(
            dc,
            &mut label,
            &mut area,
            DT_SINGLELINE | DT_VCENTER | DT_LEFT,
        );
        SelectObject(dc, old_font);
        let _ = DeleteObject(font.into());
        let _ = EndPaint(hwnd, &state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win32::display;

    #[test]
    fn the_mark_avoids_a_target_that_leaves_room_for_it() {
        let _desktop = crate::desktop::desktop_test_lock();
        let geometry = display::geometry().unwrap();
        let usual = place(
            &geometry,
            Rect {
                x: i32::MAX - 1,
                y: 0,
                width: 1,
                height: 1,
            },
        )
        .unwrap();
        assert!(place(&geometry, usual).unwrap().intersect(&usual).is_none());
        // A whole-desktop target leaves nowhere else to go.
        assert_eq!(place(&geometry, geometry.virtual_screen).unwrap(), usual);
    }

    #[test]
    fn the_mark_is_listed_only_while_it_is_shown() {
        let _desktop = crate::desktop::desktop_test_lock();
        let geometry = display::geometry().unwrap();
        let expected = place(&geometry, geometry.virtual_screen).unwrap();
        let count = || {
            visible_marks()
                .iter()
                .filter(|mark| **mark == expected)
                .count()
        };
        let before = count();
        let mark = WatchMark::show(&geometry, geometry.virtual_screen).unwrap();
        assert!(mark.is_visible());
        assert_eq!(count(), before + 1);
        drop(mark);
        assert_eq!(count(), before);
    }
}
