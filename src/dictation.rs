//! One dictation, on its own thread: record, transcribe, type.
//! The thread exists only while you speak, so an idle app has nothing running.
//!
//! The model reads a whole recording at once and is much faster than speech, so
//! live text comes from simply asking again as the recording grows: see `Live`.

use crate::audio::{rms, Source, RATE};
use crate::engine::Device;
use crate::worker::Worker;
use crate::{typing, Options};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const RECORD: u8 = 0;
const FINISH: u8 = 1;
const CANCEL: u8 = 2;

/// Wait this long before starting the engine, so Right Ctrl shortcuts don't.
const ENGINE_DELAY: Duration = Duration::from_millis(150);
/// Long dictation is transcribed in pieces while you are still talking, so the
/// wait after releasing the key does not grow with length. A piece is this long
/// at most, and at least. The CPU is slower, so it gets smaller ones.
const PIECE_GPU: (usize, usize) = (28 * RATE, 20 * RATE);
const PIECE_CPU: (usize, usize) = (14 * RATE, 9 * RATE);
const FRAME: usize = RATE / 20;
/// A pause is this many quiet frames in a row, each below `QUIET` of the peak.
const PAUSE: usize = 3;
const QUIET: f32 = 0.1;
/// Live text starts after this many frames of voice; from less, the model mostly
/// guesses wrong.
const FIRST_LOOK: usize = 14;
/// Between two looks in mid-speech the engine rests this long, or twice as long as
/// the last look took.
const LOOK_GAP: Duration = Duration::from_millis(200);
/// The first start of a new version compiles GPU programs, which takes seconds.
/// A graphics driver that needs longer than this is stuck.
const GPU_START: Duration = Duration::from_secs(40);
const MIN_LENGTH: usize = RATE / 4;
const MAX_TAIL: usize = RATE / 5;
const MAX_LENGTH: usize = 15 * 60 * RATE;
/// Frames below this are digital silence, not a quiet voice. The model ignores
/// ordinary background noise by itself but invents words for true silence.
const SILENCE: f32 = 0.0003;
/// Below this a microphone is muted or unplugged.
const DEAD_MIC: f32 = 0.0001;

static ENGINE: Mutex<Option<Worker>> = Mutex::new(None);
/// Process id of the running engine, readable without taking the lock.
pub static ENGINE_PID: AtomicU32 = AtomicU32::new(0);
/// Set if this PC turns out to have no usable GPU. The CPU does the work then.
static NO_GPU: AtomicBool = AtomicBool::new(false);
/// How loud the microphone is right now, as the bits of an f32.
static LOUDNESS: AtomicU32 = AtomicU32::new(0);

type Guard = MutexGuard<'static, Option<Worker>>;

#[derive(Clone)]
pub struct Control(Arc<AtomicU8>);

impl Control {
    pub fn finish(&self) {
        self.0.store(FINISH, SeqCst);
    }
    pub fn cancel(&self) {
        self.0.store(CANCEL, SeqCst);
    }
}

/// What a dictation tells the window thread. `Done` always comes last.
pub enum Event {
    /// Everything said so far, as best understood. Replaces the one before.
    Preview(String),
    Insert(String),
    /// The engine is loaded; this is the GPU or CPU it runs on.
    Ready(String),
    Done(Result<(), String>),
}

/// Starts recording at once. `tell` runs on the dictation thread.
pub fn start(options: &'static Options, tell: impl Fn(Event) + Send + 'static) -> Control {
    let control = Control(Arc::new(AtomicU8::new(RECORD)));
    let state = control.0.clone();
    std::thread::spawn(move || {
        let result = run(options, &state, &tell);
        tell(Event::Done(result));
    });
    control
}

pub fn loudness() -> f32 {
    f32::from_bits(LOUDNESS.load(Relaxed))
}

fn run(options: &Options, state: &AtomicU8, tell: &impl Fn(Event)) -> Result<(), String> {
    let mut source = Source::open(options.wav.as_deref())?;
    let started = Instant::now();
    let mut take = Take::new();
    let mut live = Live::default();
    let mut engine: Option<Guard> = None;
    let mut failures = 0;

    while state.load(SeqCst) == RECORD && take.pcm.len() < MAX_LENGTH {
        source.read(&mut take.pcm)?;
        take.measure();
        LOUDNESS.store(take.now(FRAME / 2).to_bits(), Relaxed);
        if engine.is_none() && started.elapsed() > ENGINE_DELAY {
            if let Ok(mut guard) = ENGINE.try_lock() {
                ensure(&mut guard, options)?;
                engine = Some(guard);
            }
        }
        let Some(guard) = &mut engine else { continue };
        let Some(worker) = guard.as_mut() else { continue };
        match live.advance(worker, &take) {
            Ok(Some(text)) => tell(Event::Preview(text)),
            Ok(None) => {}
            // The GPU may have been reset (sleep, driver update), or a game may
            // have taken its memory. Nothing is lost: the whole recording is
            // still here, so start over, and the second time on the CPU.
            Err(_) => {
                live = Live::default();
                failures += 1;
                match failures {
                    1 => drop(restart(guard, options, device(options))?),
                    2 => drop(restart(guard, options, Device::Cpu)?),
                    _ => stop(guard),
                }
            }
        }
    }
    LOUDNESS.store(0, Relaxed);

    if state.load(SeqCst) == CANCEL {
        return Ok(());
    }
    finish_last_word(&mut source, &mut take)?;
    drop(source);

    if take.pcm.len() < MIN_LENGTH || trim(&take.pcm).is_empty() {
        if take.pcm.len() > RATE && take.peak < DEAD_MIC {
            return Err("No sound is coming from your microphone. Is it muted?".to_owned());
        }
        return Ok(());
    }
    let mut engine = engine.unwrap_or_else(|| ENGINE.lock().unwrap());
    let first = ensure(&mut engine, options).and_then(|w| live.finish(w, &take));
    let mut again = |device| {
        let worker = restart(&mut engine, options, device)?;
        Live::default().finish(worker, &take)
    };
    let text = match first {
        Ok(text) => text,
        Err(_) => again(device(options)).or_else(|_| again(Device::Cpu))?,
    };
    // Still holding the engine lock here, so overlapping dictations stay in order.
    if !text.is_empty() {
        typing::wait_for_modifiers();
        tell(Event::Insert(text));
    }
    Ok(())
}

/// The recording so far, with the loudness of every whole 50 ms frame.
struct Take {
    pcm: Vec<f32>,
    levels: Vec<f32>,
    peak: f32,
}

impl Take {
    fn new() -> Self {
        Self { pcm: Vec::with_capacity(RATE * 30), levels: Vec::new(), peak: 0.0 }
    }

    fn measure(&mut self) {
        while let Some(frame) = self.pcm.get(self.levels.len() * FRAME..).and_then(|p| p.get(..FRAME)) {
            let level = rms(frame);
            self.levels.push(level);
            self.peak = self.peak.max(level);
        }
    }

    /// Loudness of the newest samples.
    fn now(&self, samples: usize) -> f32 {
        rms(&self.pcm[self.pcm.len().saturating_sub(samples)..])
    }

    fn is_quiet(&self, frames: &[f32]) -> bool {
        frames.iter().all(|level| *level < self.peak * QUIET)
    }

    fn spoke_since(&self, frame: usize) -> bool {
        self.levels.get(frame..).is_some_and(|new| !self.is_quiet(new))
    }

    fn voiced_since(&self, frame: usize) -> usize {
        self.levels.iter().skip(frame).filter(|level| **level >= self.peak * QUIET).count()
    }

    fn paused(&self) -> bool {
        let start = self.levels.len().checked_sub(PAUSE);
        start.is_some_and(|start| self.is_quiet(&self.levels[start..]))
    }

    /// Nothing more since the pause that ended at `frame`? Compared with the
    /// pause itself, so even a softly spoken last word counts.
    fn silent_since(&self, frame: usize) -> bool {
        let floor = self.levels[frame - PAUSE..frame].iter().copied().fold(0.0, f32::max);
        let limit = floor * 2.0 + SILENCE;
        let partial = rms(&self.pcm[self.levels.len() * FRAME..]);
        partial <= limit && self.levels[frame..].iter().all(|l| *l <= limit)
    }
}

/// The transcript of a recording that is still growing.
///
/// It is asked for again every few hundred milliseconds, and at once when the
/// speaker pauses. If nothing more is said after a pause, that answer already is
/// the final text, which hides most of the wait after the key is released.
#[derive(Default)]
struct Live {
    /// Samples before this are finished; their text is in `pieces`.
    settled: usize,
    pieces: Vec<String>,
    /// Text of the rest. It covers the recording up to frame `heard`.
    tail: String,
    heard: usize,
    /// `tail` was asked for during a pause.
    in_pause: bool,
    /// The question the engine is working on, and since when.
    asked: Option<(Ask, Instant)>,
    /// Do not ask before this, unless the speaker pauses.
    next_look: Option<Instant>,
}

enum Ask {
    Piece,
    Tail,
}

impl Live {
    /// Called after every bit of new audio. Never waits for the engine. Returns
    /// the text so far whenever there is something new to show.
    fn advance(&mut self, worker: &mut Worker, take: &Take) -> Result<Option<String>, String> {
        if !worker.is_ready()? || self.asked.is_some() && !worker.has_reply()? {
            return Ok(None); // still loading or still thinking
        }
        let news = self.answer(worker)?.then(|| {
            // The model ends every text like a sentence, even a cut-off one.
            let text = self.text();
            if self.in_pause { text } else { text.trim_end_matches('.').to_owned() }
        });
        let rest = &take.pcm[self.settled..];
        let (longest, shortest) = piece(worker);
        if rest.len() >= longest {
            let cut = quietest(&rest[..longest], shortest);
            self.ask(worker, trim(&rest[..cut]), Ask::Piece)?;
            self.settled += cut;
            self.heard = self.settled / FRAME;
            self.tail.clear();
            self.in_pause = false;
            self.next_look = None;
        } else {
            let more = take.spoke_since(self.heard);
            let pause = take.paused();
            let due = self.next_look.map_or(true, |t| Instant::now() >= t);
            let enough = || take.voiced_since(self.settled / FRAME) >= FIRST_LOOK;
            // Every pause gets one look of its own, even if the look before it
            // already caught the last word: only this one can be the final text.
            if pause && (more || !self.in_pause) || more && due && enough() {
                self.ask(worker, trim(rest), Ask::Tail)?;
                self.heard = take.levels.len();
                self.in_pause = pause;
            }
        }
        Ok(news)
    }

    fn ask(&mut self, worker: &mut Worker, pcm: &[f32], ask: Ask) -> Result<(), String> {
        if !pcm.is_empty() {
            worker.send(pcm)?;
            self.asked = Some((ask, Instant::now()));
        }
        Ok(())
    }

    /// Collects the answer to `asked`. Returns true if it is worth showing: a
    /// finished piece is followed at once by the text after it.
    fn answer(&mut self, worker: &mut Worker) -> Result<bool, String> {
        let Some((ask, since)) = self.asked.take() else { return Ok(false) };
        let text = worker.receive()?;
        match ask {
            Ask::Piece => self.pieces.push(text),
            Ask::Tail => {
                self.tail = text;
                self.next_look = Some(Instant::now() + LOOK_GAP.max(since.elapsed() * 2));
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The recording is complete: transcribe whatever has not been heard yet.
    fn finish(mut self, worker: &mut Worker, take: &Take) -> Result<String, String> {
        self.answer(worker)?;
        if self.in_pause && take.silent_since(self.heard) {
            return Ok(self.text());
        }
        self.tail.clear();
        let mut rest = &take.pcm[self.settled..];
        let (longest, shortest) = piece(worker);
        while !rest.is_empty() {
            let cut =
                if rest.len() >= longest { quietest(&rest[..longest], shortest) } else { rest.len() };
            self.ask(worker, trim(&rest[..cut]), Ask::Piece)?;
            self.answer(worker)?;
            rest = &rest[cut..];
        }
        Ok(self.text())
    }

    fn text(&self) -> String {
        let parts = self.pieces.iter().chain([&self.tail]).map(String::as_str);
        parts.filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ")
    }
}

fn device(options: &Options) -> Device {
    if NO_GPU.load(Relaxed) { Device::Cpu } else { options.device }
}

fn ensure<'a>(guard: &'a mut Guard, options: &Options) -> Result<&'a mut Worker, String> {
    if guard.is_none() {
        restart(guard, options, device(options))?;
    }
    guard.as_mut().ok_or_else(|| "engine is not running".to_owned())
}

fn restart<'a>(
    guard: &'a mut Guard,
    options: &Options,
    device: Device,
) -> Result<&'a mut Worker, String> {
    stop(guard);
    let worker = Worker::spawn(&options.language, device)?;
    ENGINE_PID.store(worker.pid(), SeqCst);
    Ok(guard.insert(worker))
}

fn stop(guard: &mut Guard) {
    ENGINE_PID.store(0, SeqCst);
    **guard = None;
}

/// The first time a new version meets longer audio, the graphics driver spends
/// seconds compiling more of the model, then remembers it. Get that over with at
/// start-up, not in the middle of a sentence. Later it takes a third of a second.
/// The CPU needs none of this.
fn warm_up(worker: &mut Worker) -> Result<String, String> {
    if worker.device == Device::Cpu {
        worker.wait_ready()?;
    } else {
        worker.wait_ready_within(GPU_START)?;
        for seconds in [4, 10, 25] {
            worker.send(&vec![0.0; seconds * RATE])?;
            worker.receive()?;
        }
    }
    Ok(worker.device_name.clone())
}

/// Loads the engine ahead of time, finds out whether the GPU can be used, and
/// reports a broken install straight away.
pub fn preload(options: &'static Options, tell: impl Fn(Event) + Send + 'static) {
    std::thread::spawn(move || {
        let mut guard = ENGINE.lock().unwrap();
        let result = ensure(&mut guard, options).and_then(warm_up).or_else(|_| {
            NO_GPU.store(true, Relaxed);
            restart(&mut guard, options, Device::Cpu).and_then(warm_up)
        });
        if result.is_err() {
            stop(&mut guard);
        }
        drop(guard);
        tell(Event::Done(result.map(|device| tell(Event::Ready(device)))));
    });
}

/// Ends the engine and frees its memory, unless a dictation is using it.
pub fn unload() {
    if let Ok(mut guard) = ENGINE.try_lock() {
        stop(&mut guard);
    }
}

/// People let go of the key on their last syllable. Keep listening until it
/// fades, or not at all if it is already quiet.
fn finish_last_word(source: &mut Source, take: &mut Take) -> Result<(), String> {
    source.read(&mut take.pcm)?;
    take.measure();
    let limit = take.pcm.len() + MAX_TAIL;
    while take.pcm.len() < limit && take.now(FRAME) > take.peak * QUIET {
        source.read(&mut take.pcm)?;
        take.measure();
    }
    Ok(())
}

fn piece(worker: &Worker) -> (usize, usize) {
    if worker.device == Device::Cpu { PIECE_CPU } else { PIECE_GPU }
}

/// Where to split: the quietest 100 ms after `shortest`.
fn quietest(pcm: &[f32], shortest: usize) -> usize {
    let window = 2 * FRAME;
    (shortest..pcm.len() - window)
        .step_by(FRAME / 5)
        .map(|i| (i + window / 2, rms(&pcm[i..i + window])))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map_or(pcm.len(), |(i, _)| i)
}

/// Drops silence at both ends, keeping 300 ms around the voice. Returns nothing
/// at all for a key click or an empty recording.
fn trim(pcm: &[f32]) -> &[f32] {
    const MARGIN: usize = 6;
    let loud: Vec<usize> = pcm
        .chunks(FRAME)
        .enumerate()
        .filter(|(_, frame)| rms(frame) > SILENCE)
        .map(|(i, _)| i)
        .collect();
    let (Some(first), Some(last)) = (loud.first(), loud.last()) else { return &[] };
    if loud.len() < 3 {
        return &[];
    }
    let start = first.saturating_sub(MARGIN) * FRAME;
    let end = ((last + 1 + MARGIN) * FRAME).min(pcm.len());
    &pcm[start..end]
}
