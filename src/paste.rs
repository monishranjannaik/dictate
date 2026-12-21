//! Inserts longer text in one step by lending it to the clipboard.
//!
//! The text is offered with delayed rendering: Windows asks our window for it
//! only when the target application really reads it. So we know the paste
//! happened before we put the user's own clipboard back. Content that cannot be
//! put back exactly (images, spreadsheets, password managers) is never touched;
//! the caller types the text instead.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, GetClipboardOwner,
    OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};

const CF_UNICODETEXT: u32 = 13;
/// Formats whose handle is plain memory: text, locale, file list and the like.
const PLAIN_STANDARD: [u32; 5] = [1, 7, CF_UNICODETEXT, 15, 16];
const REGISTERED: std::ops::RangeInclusive<u32> = 0xC000..=0xFFFF;
const MAX_FORMATS: usize = 12;
const MAX_BYTES: usize = 1 << 20;

/// Keeps clipboard history, cloud sync and clipboard managers out of it.
const PRIVATE: [PCWSTR; 3] = [
    w!("ExcludeClipboardContentFromMonitorProcessing"),
    w!("CanIncludeInClipboardHistory"),
    w!("CanUploadToCloudClipboard"),
];

pub struct Loan {
    pub text: String,
    /// The target has read the text.
    pub taken: bool,
    saved: Vec<(u32, Vec<u8>)>,
}

impl Loan {
    /// Puts `text` on the clipboard, or returns it if that is not safe.
    pub fn start(hwnd: HWND, text: String) -> Result<Self, String> {
        let Some(_open) = Open::new(hwnd) else { return Err(text) };
        let Some(saved) = snapshot() else { return Err(text) };
        unsafe {
            if EmptyClipboard().is_err() {
                return Err(text);
            }
            mark_private(&PRIVATE);
            // No data yet: that is what asks for WM_RENDERFORMAT later. The
            // call reports a null handle, which is expected here.
            let _ = SetClipboardData(CF_UNICODETEXT, HANDLE::default());
        }
        Ok(Self { text, taken: false, saved })
    }

    /// Answers WM_RENDERFORMAT. The reader has the clipboard open, not us.
    pub fn render(&mut self, format: u32) {
        if format == CF_UNICODETEXT {
            let wide: Vec<u16> = self.text.encode_utf16().chain([0]).collect();
            put(CF_UNICODETEXT, unsafe {
                std::slice::from_raw_parts(wide.as_ptr().cast(), wide.len() * 2)
            });
            self.taken = true;
        }
    }

    /// Gives the clipboard back, unless someone copied something new meanwhile.
    pub fn end(self, hwnd: HWND) {
        let Some(_open) = Open::new(hwnd) else { return };
        unsafe {
            if GetClipboardOwner().ok() != Some(hwnd) || EmptyClipboard().is_err() {
                return;
            }
        }
        if !self.saved.is_empty() {
            mark_private(&PRIVATE[1..]); // the history has it from when it was copied
        }
        for (format, data) in &self.saved {
            put(*format, data);
        }
    }
}

/// Copies every format, or `None` if any could not be restored as it was.
fn snapshot() -> Option<Vec<(u32, Vec<u8>)>> {
    unsafe {
        let confidential = RegisterClipboardFormatW(PRIVATE[0]);
        let mut formats = Vec::new();
        let mut format = EnumClipboardFormats(0);
        while format != 0 {
            let plain = PLAIN_STANDARD.contains(&format) || REGISTERED.contains(&format);
            if !plain || format == confidential || formats.len() == MAX_FORMATS {
                return None;
            }
            formats.push(format);
            format = EnumClipboardFormats(format);
        }
        let mut saved = Vec::with_capacity(formats.len());
        let mut total = 0;
        for format in formats {
            let memory = HGLOBAL(GetClipboardData(format).ok()?.0);
            let size = GlobalSize(memory);
            total += size;
            if total > MAX_BYTES {
                return None;
            }
            let data = GlobalLock(memory);
            if data.is_null() {
                return None;
            }
            saved.push((format, std::slice::from_raw_parts(data.cast::<u8>(), size).to_vec()));
            let _ = GlobalUnlock(memory);
        }
        Some(saved)
    }
}

fn mark_private(names: &[PCWSTR]) {
    for name in names {
        put(unsafe { RegisterClipboardFormatW(*name) }, &0u32.to_le_bytes());
    }
}

fn put(format: u32, data: &[u8]) {
    unsafe {
        let Ok(memory) = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1)) else { return };
        let to = GlobalLock(memory);
        if !to.is_null() {
            std::ptr::copy_nonoverlapping(data.as_ptr(), to.cast(), data.len());
            let _ = GlobalUnlock(memory);
        }
        // On success the system owns the memory.
        if SetClipboardData(format, HANDLE(memory.0)).is_err() {
            let _ = GlobalFree(memory);
        }
    }
}

struct Open;

impl Open {
    /// Another program may hold the clipboard for a moment.
    fn new(hwnd: HWND) -> Option<Self> {
        for _ in 0..10 {
            if unsafe { OpenClipboard(hwnd) }.is_ok() {
                return Some(Self);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        None
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}
