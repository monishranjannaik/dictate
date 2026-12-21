//! Tray icon: its blob is red while listening. Right-click for the menu.

use crate::icon;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_WARNING, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIcon, CreatePopupMenu, DestroyMenu, GetCursorPos, GetSystemMetrics,
    SetForegroundWindow, TrackPopupMenu, HICON, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING,
    SM_CXSMICON, TPM_NONOTIFY, TPM_RETURNCMD, WM_APP,
};

const RED: [f32; 3] = [222.0, 38.0, 43.0];
const TIP: &str = "Dictate: hold Right Ctrl and speak";
pub const WM_TRAY: u32 = WM_APP + 1;
const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_NAME: PCWSTR = w!("Dictate");
const CMD_AUTOSTART: usize = 1;
const CMD_QUIT: usize = 2;

pub struct Tray {
    data: NOTIFYICONDATAW,
    idle: HICON,
    listening: HICON,
}

impl Tray {
    pub fn new(hwnd: HWND) -> Self {
        let (idle, listening) = (draw(icon::BLACK), draw(RED));
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE,
            uCallbackMessage: WM_TRAY,
            hIcon: idle,
            ..Default::default()
        };
        copy(&mut data.szTip, TIP);
        let tray = Self { data, idle, listening };
        tray.add();
        tray
    }

    /// Also called when Explorer restarts and forgets its icons.
    pub fn add(&self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_ADD, &self.data);
        }
    }

    pub fn set_listening(&mut self, on: bool) {
        let icon = if on { self.listening } else { self.idle };
        if self.data.hIcon == icon {
            return;
        }
        self.data.hIcon = icon;
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &self.data);
        }
    }

    /// Pointing at the icon shows what does the work.
    pub fn set_device(&mut self, name: &str) {
        copy(&mut self.data.szTip, &format!("{TIP}\nRuns on {name}"));
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &self.data);
        }
    }

    pub fn warn(&self, message: &str) {
        let mut data = self.data;
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = NIIF_WARNING;
        copy(&mut data.szInfoTitle, "Dictate");
        copy(&mut data.szInfo, message);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.data);
        }
    }
}

/// Shows the menu. Returns true if the user chose Quit.
pub fn menu(hwnd: HWND) -> bool {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return false };
        let autostart = autostart_enabled();
        let check = if autostart { MF_CHECKED } else { MF_STRING };
        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, w!("Hold Right Ctrl and speak"));
        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, w!("Double-tap it for hands-free"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING | check, CMD_AUTOSTART, w!("Start with Windows"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, w!("Quit"));
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        let _ = SetForegroundWindow(hwnd);
        let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, at.x, at.y, 0, hwnd, None);
        let _ = DestroyMenu(menu);
        if picked.0 as usize == CMD_AUTOSTART {
            set_autostart(!autostart);
        }
        picked.0 as usize == CMD_QUIT
    }
}

fn autostart_enabled() -> bool {
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, RRF_RT_REG_SZ, None, None, None).is_ok()
    }
}

fn set_autostart(on: bool) {
    unsafe {
        if !on {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME);
            return;
        }
        let Ok(exe) = std::env::current_exe() else { return };
        // Keep options such as --lang for the next start.
        let mut line = format!("\"{}\"", exe.display());
        for arg in std::env::args().skip(1) {
            line.push_str(&format!(" \"{arg}\""));
        }
        let wide: Vec<u16> = line.encode_utf16().chain([0]).collect();
        let bytes = std::mem::size_of_val(&wide[..]) as u32;
        let _ = RegSetKeyValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_NAME,
            REG_SZ.0,
            Some(wide.as_ptr().cast()),
            bytes,
        );
    }
}

fn draw(blob: [f32; 3]) -> HICON {
    unsafe {
        let size = GetSystemMetrics(SM_CXSMICON).clamp(16, 64);
        let mask = vec![0u8; ((size + 31) / 32 * 4 * size) as usize];
        let pixels = icon::draw(size as usize, blob);
        CreateIcon(None, size, size, 1, 32, mask.as_ptr(), pixels.as_ptr()).unwrap_or_default()
    }
}

fn copy(dst: &mut [u16], text: &str) {
    let room = dst.len() - 1;
    dst.fill(0);
    for (d, s) in dst[..room].iter_mut().zip(text.encode_utf16()) {
        *d = s;
    }
}
