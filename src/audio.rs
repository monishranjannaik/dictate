//! Microphone capture through WASAPI, opened only while dictating.

use crate::bench::read_wav;
use std::path::Path;
use std::time::Instant;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::{
    eCapture, eConsole, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

pub const RATE: usize = 16_000;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
/// Two seconds of slack, so a busy moment never drops audio.
const BUFFER_100NS: i64 = 20_000_000;

pub enum Source {
    Mic(Mic),
    /// Plays a WAV file in real time instead of the microphone, for testing.
    Wav { pcm: Vec<f32>, started: Instant, pos: usize },
}

impl Source {
    pub fn open(wav: Option<&Path>) -> Result<Self, String> {
        match wav {
            Some(path) => Ok(Self::Wav { pcm: read_wav(path)?, started: Instant::now(), pos: 0 }),
            None => Mic::open().map(Self::Mic).map_err(|e| {
                format!("Cannot open the microphone: {}", e.message())
            }),
        }
    }

    /// Waits briefly for new audio and appends whatever has arrived.
    pub fn read(&mut self, out: &mut Vec<f32>) -> Result<(), String> {
        match self {
            Self::Mic(mic) => {
                mic.read(out).map_err(|e| format!("The microphone stopped: {}", e.message()))
            }
            Self::Wav { pcm, started, pos } => {
                std::thread::sleep(std::time::Duration::from_millis(10));
                let now = (started.elapsed().as_secs_f64() * RATE as f64) as usize;
                let end = now.min(pcm.len());
                out.extend_from_slice(&pcm[*pos..end]);
                out.resize(out.len() + (now - (*pos).max(end)), 0.0);
                *pos = now.max(end);
                pcm.resize(pcm.len().max(*pos), 0.0);
                Ok(())
            }
        }
    }
}

pub struct Mic {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    ready: HANDLE,
    _com: Com,
}

/// Declared last in `Mic`, so COM outlives the interfaces above it.
struct Com;
impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

impl Mic {
    /// Windows resamples and downmixes to 16 kHz mono float for us.
    pub fn open() -> windows::core::Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            let com = Com;
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = devices.GetDefaultAudioEndpoint(eCapture, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
                nChannels: 1,
                nSamplesPerSec: RATE as u32,
                nAvgBytesPerSec: RATE as u32 * 4,
                nBlockAlign: 4,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER_100NS, 0, &format, None)?;
            let capture = client.GetService()?;
            let ready = CreateEventW(None, false, false, None)?;
            let mic = Self { client, capture, ready, _com: com };
            mic.client.SetEventHandle(mic.ready)?;
            mic.client.Start()?;
            Ok(mic)
        }
    }

    fn read(&self, out: &mut Vec<f32>) -> windows::core::Result<()> {
        unsafe {
            WaitForSingleObject(self.ready, 50);
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let n = frames as usize;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                    out.resize(out.len() + n, 0.0);
                } else {
                    out.extend_from_slice(std::slice::from_raw_parts(data.cast::<f32>(), n));
                }
                self.capture.ReleaseBuffer(frames)?;
            }
            Ok(())
        }
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
            let _ = CloseHandle(self.ready);
        }
    }
}

pub fn rms(pcm: &[f32]) -> f32 {
    if pcm.is_empty() {
        return 0.0;
    }
    (pcm.iter().map(|s| s * s).sum::<f32>() / pcm.len() as f32).sqrt()
}
