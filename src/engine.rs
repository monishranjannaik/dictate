//! Minimal runtime binding to transcribe.cpp v0.6.0 (`engine\transcribe.dll`).
//!
//! The DLL is loaded by hand so the resident process never maps it: only the
//! short-lived engine process pays for the GPU driver.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::Path;
use windows::core::{s, HSTRING, PCSTR};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_WITH_ALTERED_SEARCH_PATH,
};

const BACKEND_CPU: c_int = 1;
const BACKEND_VULKAN: c_int = 3;
const STYLE_CLEAN: c_int = 2;
const DEVICE_TYPE_CPU: c_int = 0;
const DEVICE_TYPE_GPU: c_int = 1;
const DEVICE_TYPE_IGPU: c_int = 2;
const OK: c_int = 0;
/// Partial text is still readable for these two.
const ERR_OUTPUT_TRUNCATED: c_int = 18;
const ERR_OUTPUT_REPETITION: c_int = 19;

/// What the engine should run on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Device {
    /// A dedicated GPU. An integrated one does not count: it is hardly faster
    /// than the CPU, and old drivers for them crash.
    Auto,
    /// Any GPU, even an integrated one.
    Gpu,
    Cpu,
}

#[repr(C)]
struct LoadParams {
    struct_size: u64,
    backend: c_int,
    device: *mut c_void,
    no_mmap: bool,
    metadata_only: bool,
}

#[repr(C)]
struct RunParams {
    struct_size: u64,
    task: c_int,
    timestamps: c_int,
    pnc: c_int,
    itn: c_int,
    diarize: c_int,
    language: *const c_char,
    target_language: *const c_char,
    keep_special_tags: bool,
    family: *const c_void,
    spec_k_drafts: i32,
    vocabulary: *const *const c_char,
    n_vocabulary: i32,
    prompt: *const c_char,
    prefix: *const c_char,
    transcript_style: c_int,
}

#[repr(C)]
struct DeviceInfo {
    struct_size: u64,
    name: *const c_char,
    description: *const c_char,
    kind: *const c_char,
    device_id: *const c_char,
    memory_total: u64,
    memory_free: u64,
    device_type: c_int,
    device_uuid: *const c_char,
}

type LogFn = unsafe extern "C" fn(c_int, *const c_char, *mut c_void);

macro_rules! api {
    ($($field:ident : $sym:literal => fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        struct Api { $($field: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)* }
        impl Api {
            unsafe fn load(lib: HMODULE) -> Result<Self, String> {
                Ok(Self { $($field: std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    unsafe extern "C" fn($($arg),*) $(-> $ret)?,
                >(sym(lib, s!($sym))?),)* })
            }
        }
    };
}

api! {
    log_set: "transcribe_log_set" => fn(Option<LogFn>, *mut c_void);
    init_backends: "transcribe_init_backends" => fn(*const c_char) -> c_int;
    device_count: "transcribe_device_count" => fn() -> c_int;
    device_get: "transcribe_device_get" => fn(c_int) -> *mut c_void;
    device_info_init: "transcribe_device_info_init" => fn(*mut DeviceInfo);
    device_get_info: "transcribe_device_get_info" => fn(*mut c_void, *mut DeviceInfo) -> c_int;
    load_params_init: "transcribe_model_load_params_init" => fn(*mut LoadParams);
    model_load: "transcribe_model_load_file" => fn(*const c_char, *const LoadParams, *mut *mut c_void) -> c_int;
    session_init: "transcribe_session_init" => fn(*mut c_void, *const c_void, *mut *mut c_void) -> c_int;
    run_params_init: "transcribe_run_params_init" => fn(*mut RunParams);
    run: "transcribe_run" => fn(*mut c_void, *const f32, c_int, *const RunParams) -> c_int;
    full_text: "transcribe_full_text" => fn(*const c_void) -> *const c_char;
    status_string: "transcribe_status_string" => fn(c_int) -> *const c_char;
}

unsafe fn sym(lib: HMODULE, name: PCSTR) -> Result<unsafe extern "system" fn() -> isize, String> {
    GetProcAddress(lib, name).ok_or_else(|| format!("engine is missing {}", name.display()))
}

unsafe fn text(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

/// A loaded model. Owned by the engine process for its whole life,
/// so nothing is freed by hand: process exit returns all of it.
pub struct Engine {
    api: Api,
    session: *mut c_void,
    language: Option<CString>,
    /// Name of the GPU or CPU in use.
    pub device: String,
}

impl Engine {
    /// `language` is an ISO code such as "en"; `None` lets the model detect it.
    pub fn load(
        engine_dir: &Path,
        model: &Path,
        language: Option<&str>,
        device: Device,
    ) -> Result<Self, String> {
        unsafe {
            let dll = HSTRING::from(engine_dir.join("transcribe.dll").as_os_str());
            let lib = LoadLibraryExW(&dll, None, LOAD_WITH_ALTERED_SEARCH_PATH)
                .map_err(|e| format!("cannot load {dll}: {e}"))?;
            let api = Api::load(lib)?;
            (api.log_set)(None, std::ptr::null_mut());

            let dir = cstring(engine_dir)?;
            api.check("start the engine", (api.init_backends)(dir.as_ptr()))?;
            let (kinds, backend): (&[c_int], c_int) = match device {
                Device::Auto => (&[DEVICE_TYPE_GPU], BACKEND_VULKAN),
                Device::Gpu => (&[DEVICE_TYPE_GPU, DEVICE_TYPE_IGPU], BACKEND_VULKAN),
                Device::Cpu => (&[DEVICE_TYPE_CPU], BACKEND_CPU),
            };
            let (handle, device) = api.pick(kinds)?;

            let mut lp: LoadParams = std::mem::zeroed();
            (api.load_params_init)(&mut lp);
            lp.backend = backend;
            lp.device = handle;
            let path = cstring(model)?;
            let mut model_ptr = std::ptr::null_mut();
            api.check("load the model", (api.model_load)(path.as_ptr(), &lp, &mut model_ptr))?;

            let mut session = std::ptr::null_mut();
            let st = (api.session_init)(model_ptr, std::ptr::null(), &mut session);
            api.check("open a session", st)?;

            let language = language.map(|l| CString::new(l).unwrap_or_default());
            Ok(Self { api, session, language, device })
        }
    }

    /// 16 kHz mono samples in, clean punctuated text out.
    pub fn transcribe(&mut self, pcm: &[f32]) -> Result<String, String> {
        unsafe {
            let mut rp: RunParams = std::mem::zeroed();
            (self.api.run_params_init)(&mut rp);
            rp.timestamps = 0;
            rp.transcript_style = STYLE_CLEAN;
            rp.language = self.language.as_ref().map_or(std::ptr::null(), |l| l.as_ptr());
            let st = (self.api.run)(self.session, pcm.as_ptr(), pcm.len() as c_int, &rp);
            if st != ERR_OUTPUT_TRUNCATED && st != ERR_OUTPUT_REPETITION {
                self.api.check("transcribe", st)?;
            }
            Ok(text((self.api.full_text)(self.session)).trim().to_owned())
        }
    }
}

impl Api {
    unsafe fn check(&self, what: &str, status: c_int) -> Result<(), String> {
        if status == OK {
            return Ok(());
        }
        Err(format!("could not {what}: {}", text((self.status_string)(status))))
    }

    /// The first device of the most wanted kind there is.
    unsafe fn pick(&self, kinds: &[c_int]) -> Result<(*mut c_void, String), String> {
        let mut best: Option<(usize, *mut c_void, String)> = None;
        for i in 0..(self.device_count)() {
            let handle = (self.device_get)(i);
            if handle.is_null() {
                continue;
            }
            let mut info: DeviceInfo = std::mem::zeroed();
            (self.device_info_init)(&mut info);
            if (self.device_get_info)(handle, &mut info) != OK {
                continue;
            }
            let Some(rank) = kinds.iter().position(|kind| *kind == info.device_type) else { continue };
            if best.as_ref().map_or(true, |(other, ..)| rank < *other) {
                best = Some((rank, handle, text(info.description).trim().to_owned()));
            }
        }
        best.map(|(_, handle, name)| (handle, name)).ok_or_else(|| "no suitable GPU found".to_owned())
    }
}

fn cstring(p: &Path) -> Result<CString, String> {
    let utf8 = p.to_str().ok_or("path is not valid Unicode")?;
    CString::new(utf8).map_err(|_| "path contains a NUL".to_owned())
}
