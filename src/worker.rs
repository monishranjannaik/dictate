//! The engine runs in its own process, reached over stdin/stdout.
//!
//! That keeps the resident process tiny, and it means ending the engine gives
//! back every byte of RAM and VRAM. A GPU driver crash cannot take the hotkey
//! down either.
//!
//! Request:  u32 sample count, then that many f32 samples. Zero samples = ping.
//! Response: u8 (1 = ok), u32 byte length, UTF-8 text or error message.

use crate::engine::{Device, Engine};
use std::io::{self, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Pipes::PeekNamedPipe;
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, TerminateProcess, CREATE_NO_WINDOW, PROCESS_TERMINATE,
};

pub struct Worker {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    ready: bool,
    pub device: Device,
    /// Name of the GPU or CPU in use, once ready.
    pub device_name: String,
    /// Answers the engine still owes us.
    owed: usize,
}

impl Worker {
    pub fn spawn(language: &str, device: Device) -> Result<Self, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut cmd = Command::new(exe);
        cmd.args(["--engine", language, &format!("{device:?}")])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0);
        configure(&mut cmd, device);
        let mut child = cmd.spawn().map_err(|e| format!("cannot start the engine: {e}"))?;
        kill_with_parent(&child);
        let stdin = child.stdin.take().ok_or("engine has no stdin")?;
        let stdout = child.stdout.take().ok_or("engine has no stdout")?;
        let mut worker = Self {
            child,
            stdin,
            stdout,
            ready: false,
            device,
            device_name: String::new(),
            owed: 0,
        };
        worker.write(&[])?;
        Ok(worker)
    }

    /// Has the model finished loading? Never blocks. Fails if it cannot load.
    pub fn is_ready(&mut self) -> Result<bool, String> {
        if !self.ready && self.has_reply()? {
            self.wait_ready()?;
        }
        Ok(self.ready)
    }

    /// Like `wait_ready`, for an engine that may hang: some graphics drivers do.
    pub fn wait_ready_within(&mut self, limit: Duration) -> Result<(), String> {
        let started = Instant::now();
        while !self.is_ready()? {
            if started.elapsed() > limit {
                return Err("the engine did not start".to_owned());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    /// Is an answer waiting to be read? Fails if the engine is gone.
    pub fn has_reply(&self) -> Result<bool, String> {
        let mut waiting = 0;
        let pipe = HANDLE(self.stdout.as_raw_handle());
        unsafe { PeekNamedPipe(pipe, None, 0, None, Some(&mut waiting), None) }
            .map_err(|e| format!("engine stopped: {}", e.message()))?;
        Ok(waiting > 0)
    }

    /// Waits for the reply to the ping that `spawn` sent.
    pub fn wait_ready(&mut self) -> Result<(), String> {
        if !self.ready {
            self.device_name = self.read()?;
            self.ready = true;
        }
        Ok(())
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Asks for a transcript. Answers nobody collected, such as those of a
    /// cancelled dictation, are dropped first so they cannot be mistaken for it.
    pub fn send(&mut self, pcm: &[f32]) -> Result<(), String> {
        self.wait_ready()?;
        while self.owed > 0 {
            self.receive()?;
        }
        self.write(pcm)?;
        self.owed += 1;
        Ok(())
    }

    pub fn receive(&mut self) -> Result<String, String> {
        self.wait_ready()?;
        self.owed = self.owed.saturating_sub(1);
        self.read()
    }

    fn write(&mut self, pcm: &[f32]) -> Result<(), String> {
        let write = |w: &mut ChildStdin| -> io::Result<()> {
            w.write_all(&(pcm.len() as u32).to_le_bytes())?;
            w.write_all(as_bytes(pcm))
        };
        write(&mut self.stdin).map_err(|e| format!("engine stopped: {e}"))
    }

    fn read(&mut self) -> Result<String, String> {
        let mut read = || -> io::Result<(bool, String)> {
            let mut head = [0u8; 5];
            self.stdout.read_exact(&mut head)?;
            let mut body = vec![0u8; u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize];
            self.stdout.read_exact(&mut body)?;
            Ok((head[0] == 1, String::from_utf8_lossy(&body).into_owned()))
        };
        match read() {
            Ok((true, text)) => Ok(text),
            Ok((false, error)) => Err(error),
            Err(e) => Err(format!("engine stopped: {e}")),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Ends a stuck engine from another thread; its pending `receive` then fails.
pub fn kill(pid: u32) {
    unsafe {
        if let Ok(process) = OpenProcess(PROCESS_TERMINATE, false, pid) {
            let _ = TerminateProcess(process, 1);
            let _ = windows::Win32::Foundation::CloseHandle(process);
        }
    }
}

/// Body of the `--engine` process. Exits when the resident closes the pipe.
pub fn serve(language: &str, device: &str) -> ! {
    let device = [Device::Gpu, Device::Cpu].into_iter().find(|d| format!("{d:?}") == device);
    let mut engine = load(language, device.unwrap_or(Device::Auto));
    let (mut stdin, mut stdout) = (io::stdin().lock(), io::stdout().lock());
    while let Ok(pcm) = read_request(&mut stdin) {
        let reply = match &mut engine {
            Ok(e) if pcm.is_empty() => Ok(e.device.clone()),
            Ok(e) => e.transcribe(&pcm),
            Err(message) => Err(message.clone()),
        };
        let (ok, text) = match reply {
            Ok(t) => (1u8, t),
            Err(t) => (0u8, t),
        };
        let mut frame = vec![ok];
        frame.extend_from_slice(&(text.len() as u32).to_le_bytes());
        frame.extend_from_slice(text.as_bytes());
        let sent = stdout.write_all(&frame).and_then(|()| stdout.flush());
        if sent.is_err() || engine.is_err() {
            break;
        }
    }
    // Skip C++ static destructors: the OS reclaims the GPU context faster.
    unsafe {
        let _ = TerminateProcess(GetCurrentProcess(), 0);
    }
    std::process::exit(0)
}

/// Loads the model and runs it once, so the GPU pipelines already exist when
/// the first real audio arrives.
fn load(language: &str, device: Device) -> Result<Engine, String> {
    let dir = app_dir()?;
    let language = (language != "auto").then_some(language);
    let mut engine = Engine::load(&dir.join("engine"), &dir.join("model.gguf"), language, device)?;
    engine.transcribe(&vec![0.0; 16_000])?;
    Ok(engine)
}

pub fn app_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Ok(exe.parent().ok_or("no program folder")?.to_path_buf())
}

/// On the CPU, keeps the graphics driver out of the engine altogether. Otherwise
/// leaves out what is of no use here: overlay layers (OBS, Steam, Epic) together
/// with an old integrated-GPU driver can spin forever during Vulkan start-up.
fn configure(cmd: &mut Command, device: Device) {
    if device == Device::Cpu {
        cmd.env("TRANSCRIBE_BACKENDS", "cpu");
        return;
    }
    cmd.env("VK_LOADER_LAYERS_DISABLE", "~implicit~");
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    if Path::new(&root).join("System32\\nvcuda.dll").exists() {
        cmd.env("VK_LOADER_DRIVERS_SELECT", "*nv*");
    }
}

fn read_request(r: &mut impl Read) -> io::Result<Vec<f32>> {
    let mut head = [0u8; 4];
    r.read_exact(&mut head)?;
    let mut pcm = vec![0f32; u32::from_le_bytes(head) as usize];
    r.read_exact(as_bytes_mut(&mut pcm))?;
    Ok(pcm)
}

fn as_bytes(pcm: &[f32]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(pcm.as_ptr().cast(), std::mem::size_of_val(pcm)) }
}

fn as_bytes_mut(pcm: &mut [f32]) -> &mut [u8] {
    unsafe { std::slice::from_raw_parts_mut(pcm.as_mut_ptr().cast(), std::mem::size_of_val(pcm)) }
}

/// Even if the resident is killed outright, Windows ends the engine with it.
fn kill_with_parent(child: &Child) {
    use std::sync::OnceLock;
    static JOB: OnceLock<isize> = OnceLock::new();
    unsafe {
        let job = *JOB.get_or_init(|| {
            let Ok(job) = CreateJobObjectW(None, PCWSTR::null()) else { return 0 };
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = std::mem::size_of_val(&info) as u32;
            let _ = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&info).cast(),
                size,
            );
            job.0 as isize
        });
        if job != 0 {
            let _ = AssignProcessToJobObject(HANDLE(job as _), HANDLE(child.as_raw_handle()));
        }
    }
}
