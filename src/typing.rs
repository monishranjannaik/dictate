//! Puts text at the cursor: short text as keystrokes, longer text as a paste.

use crate::paste::Loan;
use std::cell::RefCell;
use std::time::Duration;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

/// Marks our own keystrokes so the hotkey listener can ignore them.
pub const TAG: usize = 0x4449_4354;
/// Applications take 2-3 ms per typed character, so longer text is pasted.
const PASTE_FROM: usize = 40;

thread_local! {
    /// Kept apart from all other state and only borrowed for an instant: the
    /// target can ask for the text while `SendInput` is still running.
    static LOAN: RefCell<Option<Loan>> = const { RefCell::new(None) };
}

/// Lives on the window thread, which owns the clipboard while it is on loan.
pub struct Typist {
    hwnd: HWND,
    last_window: isize,
    /// The user has pressed a key since the last insertion.
    pub moved_on: bool,
}

impl Typist {
    pub fn new(hwnd: HWND) -> Self {
        Self { hwnd, last_window: 0, moved_on: true }
    }

    /// Returns true if the text went out on a new clipboard loan, which
    /// `settle` must end later.
    pub fn insert(&mut self, mut text: String) -> bool {
        // Carrying on right after the previous dictation: separate the sentences.
        let window = unsafe { GetForegroundWindow() }.0 as isize;
        let same_place = std::mem::replace(&mut self.last_window, window) == window;
        let moved_on = std::mem::replace(&mut self.moved_on, false);
        if same_place && !moved_on {
            text.insert(0, ' ');
        }
        let on_loan = LOAN.with_borrow(Option::is_some);
        if text.len() < PASTE_FROM || on_loan {
            type_keys(&text);
            return false;
        }
        match Loan::start(self.hwnd, text) {
            Ok(loan) => {
                LOAN.set(Some(loan));
                let (ctrl, v) = (VK_CONTROL, VK_V);
                let up = KEYEVENTF_KEYUP;
                let down = KEYBD_EVENT_FLAGS(0);
                send(&[key(ctrl, 0, down), key(v, 0, down), key(v, 0, up), key(ctrl, 0, up)]);
                true
            }
            Err(text) => {
                type_keys(&text);
                false
            }
        }
    }
}

/// The target is reading the clipboard.
pub fn render(format: u32) {
    LOAN.with_borrow_mut(|loan| {
        if let Some(loan) = loan {
            loan.render(format);
        }
    });
}

/// Returns the clipboard to the user. If nothing ever read the text, the target
/// does not paste with Ctrl+V, so type it after all.
pub fn settle(hwnd: HWND) {
    if let Some(mut loan) = LOAN.take() {
        let untaken = (!loan.taken).then(|| std::mem::take(&mut loan.text));
        loan.end(hwnd);
        if let Some(text) = untaken {
            type_keys(&text);
        }
    }
}
/// Anything sent while Ctrl, Alt or Win is down would become a shortcut.
pub fn wait_for_modifiers() {
    let down = |k: &VIRTUAL_KEY| unsafe { GetAsyncKeyState(k.0 as i32) } < 0;
    while [VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN].iter().any(down) {
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn type_keys(text: &str) {
    let none = VIRTUAL_KEY(0);
    let inputs: Vec<INPUT> = text
        .encode_utf16()
        .flat_map(|unit| {
            [key(none, unit, KEYEVENTF_UNICODE), key(none, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP)]
        })
        .collect();
    send(&inputs);
}

fn send(inputs: &[INPUT]) {
    unsafe {
        SendInput(inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn key(vk: VIRTUAL_KEY, unit: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, wScan: unit, dwFlags: flags, time: 0, dwExtraInfo: TAG },
        },
    }
}
