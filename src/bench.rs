//! Diagnostics: `--bench clip.wav...` times the engine exactly as dictation
//! uses it, and `--mic` times the microphone without keeping any audio. Add `--cpu`
//! at the end to leave the GPU out.

use crate::audio::{rms, Source, RATE};
use crate::dictation::{self, Event};
use crate::engine::Device;
use crate::worker::Worker;
use std::path::Path;
use std::time::{Duration, Instant};

const RUNS: usize = 9;

pub fn engine(files: &[String], device: Device) -> Result<(), String> {
    let t = Instant::now();
    let mut worker = Worker::spawn("en", device)?;
    worker.wait_ready()?;
    println!("device: {}\ncold start to ready: {:.0} ms", worker.device_name, ms(t));

    for file in files.iter().filter(|file| !file.starts_with("--")) {
        let pcm = read_wav(Path::new(file))?;
        let mut times = Vec::new();
        let mut text = String::new();
        // Every real dictation has a new length, so never repeat one here.
        for i in 0..RUNS {
            let t = Instant::now();
            worker.send(&pcm[..pcm.len() - i * pcm.len() / 20])?;
            let reply = worker.receive()?;
            times.push(ms(t));
            if i == 0 {
                text = reply;
            }
        }
        let first = times[0];
        times.sort_by(f64::total_cmp);
        println!(
            "{:.1} s audio: first {first:.0} ms, median {:.0} ms, worst {:.0} ms\n  {text:?}",
            pcm.len() as f64 / RATE as f64,
            times[RUNS / 2],
            times[RUNS - 1],
        );
    }
    Ok(())
}

pub fn microphone() -> Result<(), String> {
    for _ in 0..5 {
        let t = Instant::now();
        let mut source = Source::open(None)?;
        let opened = ms(t);
        let mut pcm = Vec::new();
        while pcm.is_empty() {
            source.read(&mut pcm)?;
        }
        let first = ms(t);
        while t.elapsed() < Duration::from_millis(600) {
            source.read(&mut pcm)?;
        }
        println!(
            "open {opened:.0} ms, first audio {first:.0} ms, {:.0} ms captured in {:.0} ms, level {:.5}",
            pcm.len() as f64 * 1000.0 / RATE as f64,
            ms(t),
            rms(&pcm),
        );
    }
    Ok(())
}

/// `--replay clip.wav [seconds]`: a dictation from a recording, let go after that
/// many seconds. Shows when each preview and the final text arrive.
pub fn replay(args: &[String], device: Device) -> Result<(), String> {
    let wav = args.first().ok_or("which recording?")?;
    let length = read_wav(Path::new(wav))?.len() as f64 / RATE as f64;
    let seconds = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(length + 0.3);
    let wav = Some(wav.into());
    let options = crate::Options { language: "en".into(), device, unload_after_ms: 0, wav };
    let options: &'static crate::Options = Box::leak(Box::new(options));

    let (tell, events) = std::sync::mpsc::channel();
    let loaded = tell.clone();
    dictation::preload(options, move |event| drop(loaded.send((Instant::now(), event))));
    match events.recv() {
        Ok((_, Event::Ready(name))) => println!("device: {name}"),
        Ok((_, Event::Done(result))) => return result,
        _ => {}
    }
    let _ = events.recv();

    let start = Instant::now();
    let control = dictation::start(options, move |event| drop(tell.send((Instant::now(), event))));
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs_f64(seconds));
        control.finish();
    });
    for (at, event) in events {
        let at = (at - start).as_secs_f64();
        match event {
            Event::Preview(text) => println!("{at:7.3} s  {text}"),
            Event::Insert(text) => {
                println!("{at:7.3} s  final, {:.0} ms after release\n  {text}", (at - seconds) * 1000.0);
            }
            Event::Ready(_) => {}
            Event::Done(result) => return result,
        }
    }
    Ok(())
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

/// 16 kHz mono, 16-bit PCM or 32-bit float.
pub fn read_wav(path: &Path) -> Result<Vec<f32>, String> {
    let b = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err("not a WAV file".into());
    }
    let (mut pos, mut bits) = (12, 0);
    while pos + 8 <= b.len() {
        let size = u32_at(pos + 4) as usize;
        let body = pos + 8;
        match &b[pos..pos + 4] {
            b"fmt " if body + 16 <= b.len() => {
                if u16_at(body + 2) != 1 || u32_at(body + 4) != RATE as u32 {
                    return Err("need 16 kHz mono audio".into());
                }
                bits = u16_at(body + 14);
            }
            b"data" => {
                let data = &b[body..(body + size).min(b.len())];
                return match bits {
                    16 => Ok(data
                        .chunks_exact(2)
                        .map(|c| f32::from(i16::from_le_bytes([c[0], c[1]])) / 32768.0)
                        .collect()),
                    32 => Ok(data
                        .chunks_exact(4)
                        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                        .collect()),
                    _ => Err("need 16-bit or float audio".into()),
                };
            }
            _ => {}
        }
        pos = body + size + (size & 1);
    }
    Err("no audio data in file".into())
}
