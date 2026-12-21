//! The resident part: one thread asleep in `GetMessage` until a key event.

use crate::dictation::{self, Control, Event, ENGINE_PID};
use crate::preview::Preview;
use crate::tray::{self, Tray, WM_TRAY};
use crate::typing::{self, Typist, TAG};
use crate::{runtime, worker, Options};
use std::cell::RefCell;
use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{
    GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_ESCAPE, VK_RCONTROL};
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RAWKEYBOARD, RIDEV_INPUTSINK, RID_INPUT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, KillTimer, PostMessageW,
    PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetTimer, MSG, PBT_APMSUSPEND,
    RI_KEY_BREAK, RI_KEY_E0, RI_KEY_E1, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_DESTROY,
    WM_INPUT, WM_POWERBROADCAST, WM_RBUTTONUP, WM_RENDERFORMAT, WM_TIMER, WNDCLASSW,
};

/// Carries a boxed `Event` and the number of the dictation it belongs to.
const WM_EVENT: u32 = WM_APP + 2;

/// A stuck engine is ended after this; the first run ever compiles shaders.
const WATCHDOG_MS: u32 = 60 * 1000;
/// While the key is held, check that its release was not missed.
const RELEASE_CHECK_MS: u32 = 250;
const TIMER_IDLE: usize = 1;
const TIMER_WATCHDOG: usize = 2;
const TIMER_RELEASE: usize = 3;
const TIMER_CLIPBOARD: usize = 4;
const TIMER_PREVIEW: usize = 5;
/// After the target has read the pasted text, and if it never does.
const PASTE_DONE_MS: u32 = 500;
const PASTE_FAILED_MS: u32 = 1000;

const TAP: Duration = Duration::from_millis(250);
const DOUBLE_TAP_GAP: Duration = Duration::from_millis(350);

enum Mode {
    Idle,
    /// Key is down. `second` marks the second press of a double tap.
    Held { control: Control, since: Instant, second: bool },
    /// Hands-free: listening until the next press.
    Locked { control: Control },
}

struct App {
    hwnd: HWND,
    options: &'static Options,
    tray: Tray,
    typist: Typist,
    preview: Preview,
    /// Number of the latest dictation, the only one the preview may show.
    turn: usize,
    mode: Mode,
    key_down: bool,
    last_tap: Option<Instant>,
    busy: u32,
    taskbar_created: u32,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

pub fn run(options: &'static Options) -> windows::core::Result<()> {
    unsafe {
        let _single = CreateMutexW(None, false, w!("Local\\Dictate.SingleInstance"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return Ok(());
        }
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        if worker::app_dir().is_ok_and(|dir| !runtime::present(&dir.join("engine"))) {
            runtime::offer();
            return Ok(());
        }
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: GetModuleHandleW(None)?.into(),
            lpszClassName: w!("DictateHidden"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class.lpszClassName,
            w!("Dictate"),
            WINDOW_STYLE(0),
            0, 0, 0, 0,
            None, None, class.hInstance, None,
        )?;
        // Raw input only observes keys. Unlike a keyboard hook, it never sits
        // between the keyboard and other programs, so it cannot slow typing.
        let keyboard = RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: 6,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        };
        RegisterRawInputDevices(&[keyboard], std::mem::size_of::<RAWINPUTDEVICE>() as u32)?;

        let mut app = App {
            hwnd,
            options,
            tray: Tray::new(hwnd),
            typist: Typist::new(hwnd),
            preview: Preview::new(hwnd, TIMER_PREVIEW),
            turn: 0,
            mode: Mode::Idle,
            key_down: false,
            last_tap: None,
            busy: 0,
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
        };
        app.begin_work();
        dictation::preload(options, teller(hwnd, 0));
        APP.set(Some(app));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            DispatchMessageW(&msg);
        }
        APP.set(None);
        Ok(())
    }
}

/// Hands events to the window thread. They must be posted, not sent: a sent
/// message can arrive in the middle of other work, while `App` is borrowed.
fn teller(hwnd: HWND, turn: usize) -> impl Fn(Event) + Send + 'static {
    let hwnd = hwnd.0 as isize;
    move |event| {
        let event = Box::into_raw(Box::new(event)) as isize;
        unsafe {
            let _ = PostMessageW(HWND(hwnd as _), WM_EVENT, WPARAM(turn), LPARAM(event));
        }
    }
}

impl App {
    fn on_key(&mut self, key: &RAWKEYBOARD) {
        if key.ExtraInformation as usize == TAG {
            return;
        }
        let flags = u32::from(key.Flags);
        let pressed = flags & RI_KEY_BREAK == 0;
        let hotkey = key.VKey == VK_CONTROL.0 && flags & (RI_KEY_E0 | RI_KEY_E1) == RI_KEY_E0;
        match (hotkey, pressed) {
            (true, true) if !self.key_down => self.press(),
            (true, false) if self.key_down => self.release(),
            (false, true) => self.other_key(key.VKey),
            _ => {} // auto-repeat, or another key going up
        }
    }

    fn press(&mut self) {
        self.key_down = true;
        if let Mode::Locked { control } = &self.mode {
            control.finish();
            self.watch();
            self.set_mode(Mode::Idle);
            return;
        }
        let second = self.last_tap.take().is_some_and(|t| t.elapsed() < DOUBLE_TAP_GAP);
        self.begin_work();
        self.turn += 1;
        self.preview.start();
        let control = dictation::start(self.options, teller(self.hwnd, self.turn));
        self.set_mode(Mode::Held { control, since: Instant::now(), second });
        unsafe { SetTimer(self.hwnd, TIMER_RELEASE, RELEASE_CHECK_MS, None) };
    }

    fn release(&mut self) {
        self.key_down = false;
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_RELEASE);
        }
        match std::mem::replace(&mut self.mode, Mode::Idle) {
            Mode::Held { control, since, second } if since.elapsed() < TAP => {
                if second {
                    self.mode = Mode::Locked { control };
                    return;
                }
                control.cancel();
                self.close_preview();
                self.last_tap = Some(Instant::now());
            }
            Mode::Held { control, .. } => {
                control.finish();
                self.watch();
            }
            other => self.mode = other,
        }
        self.set_mode(Mode::Idle);
    }

    /// Right Ctrl plus another key is a shortcut, not a dictation.
    fn other_key(&mut self, vkey: u16) {
        self.typist.moved_on = true;
        self.last_tap = None;
        match &self.mode {
            Mode::Held { control, .. } => control.cancel(),
            Mode::Locked { control } if vkey == VK_ESCAPE.0 => control.cancel(),
            _ => return,
        }
        self.close_preview();
        self.set_mode(Mode::Idle);
    }

    fn close_preview(&mut self) {
        self.turn += 1; // ignore what is still on its way
        self.preview.close();
    }

    fn set_mode(&mut self, mode: Mode) {
        self.tray.set_listening(!matches!(mode, Mode::Idle));
        self.mode = mode;
    }

    fn begin_work(&mut self) {
        self.busy += 1;
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_IDLE);
        }
    }

    fn watch(&self) {
        unsafe { SetTimer(self.hwnd, TIMER_WATCHDOG, WATCHDOG_MS, None) };
    }

    /// Returns true if text was pasted and the clipboard must be put back.
    fn on_event(&mut self, turn: usize, event: Event) -> bool {
        match event {
            Event::Preview(text) if turn == self.turn => self.preview.set_text(text),
            Event::Preview(_) => {}
            Event::Insert(text) => {
                if turn == self.turn {
                    self.close_preview();
                }
                return self.typist.insert(text);
            }
            Event::Ready(device) => self.tray.set_device(&device),
            Event::Done(result) => self.on_done(turn, result.err()),
        }
        false
    }

    fn on_done(&mut self, turn: usize, error: Option<String>) {
        if turn == self.turn {
            self.close_preview();
        }
        self.busy = self.busy.saturating_sub(1);
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_WATCHDOG);
        }
        if let Some(message) = error {
            self.tray.warn(&message);
        }
        if self.busy == 0 {
            // A lost microphone or the length limit ends a recording by itself.
            self.set_mode(Mode::Idle);
            unsafe {
                SetTimer(self.hwnd, TIMER_IDLE, self.options.unload_after_ms, None);
            }
        }
    }

    fn on_timer(&mut self, id: usize) {
        match id {
            TIMER_RELEASE => {
                // The key-up can go to a UAC prompt or the lock screen instead.
                let down = unsafe { GetAsyncKeyState(VK_RCONTROL.0 as i32) } < 0;
                if self.key_down && !down {
                    self.release();
                }
            }
            TIMER_CLIPBOARD => {
                unsafe {
                    let _ = KillTimer(self.hwnd, id);
                }
                typing::settle(self.hwnd);
            }
            TIMER_PREVIEW => self.preview.tick(),
            TIMER_IDLE | TIMER_WATCHDOG => {
                unsafe {
                    let _ = KillTimer(self.hwnd, id);
                }
                if id == TIMER_IDLE {
                    dictation::unload();
                } else {
                    worker::kill(ENGINE_PID.load(SeqCst));
                }
            }
            _ => {}
        }
    }
}

fn with_app(f: impl FnOnce(&mut App)) {
    APP.with(|cell| {
        if let Ok(mut app) = cell.try_borrow_mut() {
            if let Some(app) = app.as_mut() {
                f(app);
            }
        }
    });
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_INPUT => {
            let mut input = RAWINPUT::default();
            let mut size = std::mem::size_of::<RAWINPUT>() as u32;
            let header = std::mem::size_of::<RAWINPUTHEADER>() as u32;
            let into = std::ptr::from_mut(&mut input).cast();
            let read = GetRawInputData(HRAWINPUT(lp.0 as _), RID_INPUT, Some(into), &mut size, header);
            if read != u32::MAX && read > 0 {
                with_app(|app| app.on_key(&input.data.keyboard));
            }
        }
        WM_EVENT => {
            let event = *Box::from_raw(lp.0 as *mut Event);
            with_app(|app| {
                if app.on_event(wp.0, event) {
                    SetTimer(hwnd, TIMER_CLIPBOARD, PASTE_FAILED_MS, None);
                }
            });
        }
        WM_RENDERFORMAT => {
            typing::render(wp.0 as u32);
            SetTimer(hwnd, TIMER_CLIPBOARD, PASTE_DONE_MS, None);
        }
        WM_TIMER => with_app(|app| app.on_timer(wp.0)),
        WM_TRAY if lp.0 as u32 == WM_RBUTTONUP => {
            if tray::menu(hwnd) {
                typing::settle(hwnd);
                PostQuitMessage(0);
            }
        }
        // A GPU context rarely survives sleep; the next dictation reloads it.
        WM_POWERBROADCAST if wp.0 as u32 == PBT_APMSUSPEND => dictation::unload(),
        WM_DESTROY => PostQuitMessage(0),
        _ => with_app(|app| {
            if msg == app.taskbar_created {
                app.tray.add();
            }
        }),
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}
