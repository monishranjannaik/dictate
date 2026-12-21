//! The engine needs Microsoft's Visual C++ runtime. Most PCs have it, not all.

use std::path::Path;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW, VS_FIXEDFILEINFO,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDYES, MB_ICONINFORMATION, MB_SETFOREGROUND, MB_YESNO, SW_SHOWNORMAL,
};

const FILES: [&str; 3] = ["msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll"];
/// 14.40. Programs built since then, such as the engine, crash with an older one.
const OLDEST: u32 = 14 << 16 | 40;
const DOWNLOAD: PCWSTR = w!("https://aka.ms/vs/17/release/vc_redist.x64.exe");

/// Is a recent enough runtime installed, or lying next to the engine?
pub fn present(engine_dir: &Path) -> bool {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let system = Path::new(&root).join("System32");
    let good = |dir: &Path, file| version(&dir.join(file)).is_some_and(|v| v >= OLDEST);
    FILES.iter().all(|file| good(engine_dir, file) || good(&system, file))
}

/// Explains what is missing and opens Microsoft's download if the user agrees.
pub fn offer() {
    let text = w!(
        "Dictate needs Microsoft's Visual C++ runtime, which is missing or too old on this PC.\n\n\
         Download it from Microsoft now (about 25 MB)? Install it, then start Dictate again."
    );
    unsafe {
        let style = MB_YESNO | MB_ICONINFORMATION | MB_SETFOREGROUND;
        if MessageBoxW(None, text, w!("Dictate"), style) == IDYES {
            ShellExecuteW(None, w!("open"), DOWNLOAD, None, None, SW_SHOWNORMAL);
        }
    }
}

/// Major and minor file version, packed the way Windows does it.
fn version(file: &Path) -> Option<u32> {
    let file = HSTRING::from(file.as_os_str());
    unsafe {
        let size = GetFileVersionInfoSizeW(&file, None);
        if size == 0 {
            return None;
        }
        let mut block = vec![0u8; size as usize];
        GetFileVersionInfoW(&file, 0, size, block.as_mut_ptr().cast()).ok()?;
        let (mut info, mut length) = (std::ptr::null_mut(), 0);
        let found = VerQueryValueW(block.as_ptr().cast(), w!("\\"), &mut info, &mut length);
        if !found.as_bool() || (length as usize) < std::mem::size_of::<VS_FIXEDFILEINFO>() {
            return None;
        }
        Some(info.cast::<VS_FIXEDFILEINFO>().read_unaligned().dwFileVersionMS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_versions_and_notices_missing_files() {
        let root = std::env::var_os("SystemRoot").unwrap();
        let kernel = version(&Path::new(&root).join("System32\\kernel32.dll"));
        assert!(kernel.is_some_and(|v| v >> 16 >= 6), "{kernel:?}");
        assert_eq!(version(Path::new("no such file.dll")), None);
    }
}
