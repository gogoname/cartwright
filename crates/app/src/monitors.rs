//! Moving between monitors with different scaling, on Windows.
//!
//! A window is meant to change size as it crosses to a monitor with another scale. If
//! it's held by the right part of its title bar, growing moves most of it back to the
//! first monitor, so Windows has it shrink again, then grow, many times a second. Here
//! such a change waits until the window is let go.

use std::cell::Cell;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, MonitorFromWindow,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowRect, IsZoomed, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, WM_DPICHANGED,
    WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_NCDESTROY,
};

#[derive(Clone, Copy, Default)]
struct State {
    /// Scale the rest of the app has been told of, in dots per inch.
    known: u32,
    dragging: bool,
    /// A new scale waiting for the end of the drag, and the window's size back then.
    waiting: Option<(u32, (i32, i32))>,
}

thread_local! {
    // There is one window, and Windows calls back on its thread.
    static STATE: Cell<State> = const { Cell::new(State { known: 0, dragging: false, waiting: None }) };
}

pub fn steady_window(window: &impl HasWindowHandle) {
    let Ok(handle) = window.window_handle() else { return };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else { return };
    let window = handle.hwnd.get() as HWND;
    // SAFETY: the handle belongs to a live window of this thread, and the callback
    // removes itself when that window is destroyed.
    unsafe {
        STATE.set(State { known: GetDpiForWindow(window), ..State::default() });
        SetWindowSubclass(window, Some(callback), 1, 0);
    }
}

fn size(rect: RECT) -> (i32, i32) {
    (rect.right - rect.left, rect.bottom - rect.top)
}

/// Where a window ends up if scaled by `scale` with `anchor` staying put in it.
fn scaled(rect: RECT, anchor: (i32, i32), scale: f64) -> RECT {
    let apply = |edge: i32, anchor: i32| anchor + (f64::from(edge - anchor) * scale).round() as i32;
    RECT {
        left: apply(rect.left, anchor.0),
        top: apply(rect.top, anchor.1),
        right: apply(rect.right, anchor.0),
        bottom: apply(rect.bottom, anchor.1),
    }
}

/// SAFETY: always safe to call with any values.
unsafe fn dpi_of(monitor: HMONITOR) -> Option<u32> {
    let (mut x, mut y) = (0, 0);
    // SAFETY: both pointers are valid; an unknown monitor is reported as an error.
    let result = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) };
    (result == 0).then_some(x)
}

/// Whether a window held by the pointer would still be on a monitor of the new scale
/// after resizing for it.
unsafe fn settles(window: HWND, old: u32, new: u32) -> bool {
    let (mut rect, mut pointer) = (RECT::default(), POINT::default());
    // SAFETY: plain queries with valid pointers.
    unsafe {
        if GetWindowRect(window, &mut rect) == 0 || GetCursorPos(&mut pointer) == 0 {
            return true;
        }
        let after = scaled(rect, (pointer.x, pointer.y), f64::from(new) / f64::from(old));
        dpi_of(MonitorFromRect(&after, MONITOR_DEFAULTTONEAREST)).is_none_or(|dpi| dpi == new)
    }
}

/// Resizes the window for a scale that had to wait, keeping it on the monitor it was
/// dropped on.
unsafe fn catch_up(window: HWND, old: u32, new: u32, size_before: (i32, i32)) {
    let mut now = RECT::default();
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: plain queries with valid pointers, then a message just like the one held
    // back, whose rectangle outlives the call.
    unsafe {
        GetWindowRect(window, &mut now);
        GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST), &mut info);
        let scale = f64::from(new) / f64::from(old);
        let (x, y) = ((now.left + now.right) / 2, (now.top + now.bottom) / 2);
        // Leave the title bar where it is, unless the window would then belong to a
        // monitor below.
        let mut after = scaled(now, (x, now.top), scale);
        if dpi_of(MonitorFromRect(&after, MONITOR_DEFAULTTONEAREST)) != Some(new) {
            after = scaled(now, (x, y), scale);
        }
        // Keep the title bar within reach.
        let lower = (info.rcWork.top - after.top).max(0);
        (after.top, after.bottom) = (after.top + lower, after.bottom + lower);
        let both = (new | new << 16) as WPARAM;
        DefSubclassProc(window, WM_DPICHANGED, both, &raw const after as LPARAM);
        if IsZoomed(window) == 0 {
            // Exactly in proportion, or the window would shrink a little each time. If
            // dropped against a screen edge, Windows has already given it its size.
            let rect = if size(now) == size_before { after } else { now };
            let (width, height) = size(rect);
            let flags = SWP_NOZORDER | SWP_NOACTIVATE;
            SetWindowPos(window, std::ptr::null_mut(), rect.left, rect.top, width, height, flags);
        }
    }
}

unsafe extern "system" fn callback(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    let mut state = STATE.get();
    // SAFETY: called by Windows with a valid window and message, which are passed on.
    unsafe {
        match message {
            WM_ENTERSIZEMOVE => STATE.set(State { dragging: true, ..state }),
            WM_DPICHANGED => {
                let new = (wparam & 0xFFFF) as u32;
                state.waiting = None;
                if state.dragging && new != state.known && !settles(window, state.known, new) {
                    let mut rect = RECT::default();
                    GetWindowRect(window, &mut rect);
                    state.waiting = Some((new, size(rect)));
                    STATE.set(state);
                    return 0;
                }
                state.known = new;
                STATE.set(state);
            }
            WM_EXITSIZEMOVE => {
                let result = DefSubclassProc(window, message, wparam, lparam);
                let mut state = STATE.get();
                let (old, waiting) = (state.known, state.waiting.take());
                state.dragging = false;
                state.known = waiting.map_or(old, |(new, _)| new);
                STATE.set(state);
                if let Some((new, size_before)) = waiting {
                    catch_up(window, old, new, size_before);
                }
                return result;
            }
            WM_NCDESTROY => {
                RemoveWindowSubclass(window, Some(callback), id);
            }
            _ => {}
        }
        DefSubclassProc(window, message, wparam, lparam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaling_keeps_the_anchor_in_place() {
        let rect = RECT { left: 1000, top: 100, right: 2000, bottom: 900 };
        let held_right = scaled(rect, (1900, 100), 1.5);
        assert_eq!((held_right.left, held_right.top), (550, 100));
        assert_eq!(size(held_right), (1500, 1200));
        let back = scaled(held_right, (1900, 100), 1.0 / 1.5);
        assert_eq!((back.left, back.top, back.right, back.bottom), (1000, 100, 2000, 900));
    }
}
