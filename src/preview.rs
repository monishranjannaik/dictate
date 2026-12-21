//! The window that floats beside the mouse pointer while you speak. It never
//! takes focus and clicks pass through it. Everything is freed when it closes.

use crate::card::Card;
use crate::dictation;
use std::time::Instant;
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, KillTimer, RegisterClassW,
    SetTimer, SetWindowPos, UpdateLayeredWindow, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, ULW_ALPHA, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

/// Long enough that shortcuts and the first tap of a double tap don't flash it.
const DELAY_MS: u32 = 180;
/// As often as Windows timers allow, about 64 times a second.
const FRAME_MS: u32 = 10;
/// The card fades in over this many seconds.
const FADE_IN: f32 = 0.12;

pub struct Preview {
    owner: HWND,
    timer: usize,
    text: String,
    open: Option<Open>,
}

struct Open {
    hwnd: HWND,
    card: Card,
    dpi: u32,
    since: Instant,
    shown: bool,
}

impl Preview {
    /// `owner` receives the timer that drives `tick`.
    pub fn new(owner: HWND, timer: usize) -> Self {
        unsafe extern "system" fn window_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            DefWindowProcW(h, m, w, l)
        }
        unsafe {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
                lpszClassName: w!("DictatePreview"),
                ..Default::default()
            });
        }
        Self { owner, timer, text: String::new(), open: None }
    }

    /// A dictation has begun; the card appears a moment later.
    pub fn start(&mut self) {
        self.close();
        unsafe { SetTimer(self.owner, self.timer, DELAY_MS, None) };
    }

    pub fn set_text(&mut self, text: String) {
        if text != self.text {
            self.text = text;
            if let Some(open) = &mut self.open {
                open.card.set_text(&self.text, Instant::now());
            }
        }
    }

    pub fn close(&mut self) {
        self.text.clear();
        self.open = None;
        unsafe {
            let _ = KillTimer(self.owner, self.timer);
        }
    }

    /// Draws the next frame wherever the pointer is now.
    pub fn tick(&mut self) {
        let mut pointer = POINT::default();
        let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let (mut dpi, mut dpi_y) = (96, 96);
        unsafe {
            if GetCursorPos(&mut pointer).is_err() {
                return; // the lock screen or a UAC prompt is showing
            }
            let handle = MonitorFromPoint(pointer, MONITOR_DEFAULTTONEAREST);
            let _ = GetMonitorInfoW(handle, &mut monitor);
            let _ = GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
        }
        if self.open.as_ref().map_or(true, |open| open.dpi != dpi) {
            self.open = None;
            let Some(mut open) = Open::new(dpi) else { return self.close() };
            open.card.set_text(&self.text, Instant::now());
            self.open = Some(open);
            unsafe { SetTimer(self.owner, self.timer, FRAME_MS, None) };
        }
        if let Some(open) = &mut self.open {
            open.show(pointer, monitor.rcWork);
        }
    }
}

impl Open {
    fn new(dpi: u32) -> Option<Self> {
        let card = Card::new(dpi)?;
        let style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        let hwnd = unsafe {
            let module = GetModuleHandleW(None).ok()?;
            let class = w!("DictatePreview");
            CreateWindowExW(style, class, None, WS_POPUP, 0, 0, 0, 0, None, None, module, None).ok()?
        };
        Some(Self { hwnd, card, dpi, since: Instant::now(), shown: false })
    }

    fn show(&mut self, pointer: POINT, area: RECT) {
        let now = Instant::now();
        let size = self.card.draw(now, dictation::loudness());
        let at = place(pointer, size, area, self.dpi as f32 / 96.0);
        let opacity = ((now - self.since).as_secs_f32() / FADE_IN).min(1.0);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: (opacity * 255.0) as u8,
            AlphaFormat: AC_SRC_ALPHA as u8,
            ..Default::default()
        };
        unsafe {
            let _ = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&at),
                Some(&size),
                self.card.dc(),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            if !std::mem::replace(&mut self.shown, true) {
                let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
                let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags);
            }
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Top left corner of the window: right of the pointer and a little below, or on
/// the other side if the card could run off the screen there. Going by the
/// largest size keeps it from jumping across as it grows.
fn place(pointer: POINT, size: SIZE, area: RECT, scale: f32) -> POINT {
    let margin = Card::margin(scale);
    let (widest, highest) = Card::largest(scale);
    let axis = |at: i32, length: i32, most: i32, low: i32, high: i32, after: f32, before: f32| {
        let (after, before) = ((after * scale) as i32, (before * scale) as i32);
        let length = length - 2 * margin;
        let fits = at + after + most - 2 * margin <= high;
        let start = if fits { at + after } else { at - before - length };
        start.min(high - length).max(low) - margin
    };
    POINT {
        x: axis(pointer.x, size.cx, widest, area.left, area.right, 16.0, 8.0),
        y: axis(pointer.y, size.cy, highest, area.top, area.bottom, 14.0, 8.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stays_beside_the_pointer_and_on_the_screen() {
        let screen = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let margin = Card::margin(scale);
            let (widest, highest) = Card::largest(scale);
            for size in [SIZE { cx: 90, cy: 70 }, SIZE { cx: widest, cy: highest }] {
                for x in (0..1920).step_by(7).chain([1919]) {
                    for y in (0..1080).step_by(7).chain([1079]) {
                        let at = place(POINT { x, y }, size, screen, scale);
                        let (left, top) = (at.x + margin, at.y + margin);
                        let (right, bottom) = (at.x + size.cx - margin, at.y + size.cy - margin);
                        assert!(left >= 0 && top >= 0 && right <= 1920 && bottom <= 1040, "{x},{y} {scale}");
                        let covers = (left..right).contains(&x) && (top..bottom).contains(&y);
                        assert!(!covers, "covers the pointer at {x},{y} {scale}");
                    }
                }
            }
        }
    }
}
