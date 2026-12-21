//! Dictate: hold Right Ctrl, speak, release, and the text appears at the cursor.
#![windows_subsystem = "windows"]

mod app;
mod audio;
mod bench;
mod card;
mod dictation;
mod engine;
mod icon;
mod paste;
mod preview;
mod runtime;
mod tray;
mod typing;
mod worker;

use std::path::PathBuf;

pub struct Options {
    /// ISO code such as "en", or "auto" to detect the language each time.
    pub language: String,
    pub device: engine::Device,
    /// With no dictation for this long, the engine exits and its memory is freed.
    pub unload_after_ms: u32,
    /// Test hook: use this recording in place of the microphone.
    pub wav: Option<PathBuf>,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |name: &str| {
        args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
    };
    let arg = |i: usize| args.get(i).map_or("", String::as_str);
    let has = |name: &str| args.iter().any(|a| a == name);
    let device = match (has("--cpu"), has("--gpu")) {
        (true, _) => engine::Device::Cpu,
        (_, true) => engine::Device::Gpu,
        _ => engine::Device::Auto,
    };
    let result = match args.first().map(String::as_str) {
        Some("--engine") => worker::serve(arg(1), arg(2)),
        Some("--bench") => bench::engine(&args[1..], device),
        Some("--mic") => bench::microphone(),
        Some("--replay") => bench::replay(&args[1..], device),
        _ => {
            let options = Options {
                language: value("--lang").unwrap_or_else(|| "en".to_owned()),
                device,
                unload_after_ms: value("--unload-after")
                    .and_then(|seconds| seconds.parse::<u32>().ok())
                    .map_or(5 * 60 * 1000, |seconds| seconds.clamp(1, 86_400) * 1000),
                wav: value("--wav").map(PathBuf::from),
            };
            app::run(Box::leak(Box::new(options))).map_err(|e| e.message())
        }
    };
    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
