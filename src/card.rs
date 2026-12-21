//! Draws the preview card: a hairline waveform that streams away from a red
//! "now" needle, and words that arrive grey and blurred and set into solid black.
//!
//! Each word is drawn by Windows once, at four times its size, and kept as a
//! small mask. A frame of animation then only blends masks, which is cheap.

use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HANDLE, SIZE};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, GdiFlush,
    GetTextExtentPoint32W, GetTextMetricsW, SelectObject, SetBkMode, SetTextCharacterExtra,
    SetTextColor, TextOutW, ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, DEFAULT_CHARSET,
    DIB_RGB_COLORS, HBITMAP, HDC, HFONT, TEXTMETRICW, TRANSPARENT,
};

// Sizes are in pixels at 100 % display scaling.
const MAX_LINES: i32 = 2;
const TEXT_WIDTH: f32 = 184.0;
const TYPE_SIZE: f32 = 13.0;
const LINE_HEIGHT: f32 = 17.0;
const PAD_X: f32 = 11.0;
const PAD_Y: f32 = 7.0;
const RADIUS: f32 = 13.0;
/// Between the needle and the first letter.
const GAP: f32 = 9.0;
/// Room around the card for its shadow.
const MARGIN: f32 = 20.0;

const BARS: usize = 9;
const BAR_PITCH: f32 = 3.0;
const BAR_WIDTH: f32 = 1.4;
const BAR_TIME: f32 = 0.05;
const WAVE_HEIGHT: f32 = 15.0;
const WAVE_WIDTH: f32 = BARS as f32 * BAR_PITCH;
/// Bars fill the space between the background noise and the loudest recent sound,
/// both followed in decibels, so quiet and loud microphones look equally alive.
/// The two are kept at least `RANGE_DB` apart, and noise may wobble by `NOISE_DB`.
const RANGE_DB: f32 = 20.0;
const NOISE_DB: f32 = 5.0;
/// A word sets in this time, and words that arrive together follow each other.
const SETTLE: f32 = 0.7;
const SETTLE_STEPS: f32 = 10.0;
const STAGGER: f32 = 0.06;
const BLUR: f32 = 3.0;

const INK: [f32; 3] = [7.0, 7.0, 8.0];
const RED: [f32; 3] = [222.0, 38.0, 43.0];
/// Drawing text at this multiple keeps small letters evenly spaced and smooth.
const OVERSAMPLE: usize = 4;

pub struct Card {
    scale: f32,
    pen: Option<Pen>,
    words: Vec<Word>,
    lines: i32,
    text_width: f32,
    /// Size and scroll position ease towards what the text needs.
    size: Option<(f32, f32)>,
    scroll: f32,
    bars: [f32; BARS + 1],
    phase: f32,
    noise: f32,
    loudest: f32,
    last: Option<Instant>,
    canvas: Canvas,
    ink: Vec<f32>,
    /// The empty card and its shadow, for as long as the size stays the same.
    back: Vec<Back>,
    back_size: (f32, f32),
}

/// What a pixel shows besides the ink: how much of it is card, and the
/// finished colour of its shadow.
#[derive(Clone, Copy, Default)]
struct Back {
    card: f32,
    shadow: u32,
}

struct Word {
    text: String,
    /// The word without capitals and punctuation, to recognise it again.
    key: String,
    /// Belongs directly to the word before it, without a space.
    joined: bool,
    mask: Mask,
    width: f32,
    x: f32,
    line: i32,
    born: Instant,
    /// The mask blurred for one step of its animation.
    soft: Option<(u32, Mask)>,
}

/// Coverage of each pixel. The word starts `pad` pixels in from every side.
#[derive(Clone)]
struct Mask {
    width: usize,
    height: usize,
    pad: usize,
    cover: Vec<f32>,
}

impl Card {
    pub fn new(dpi: u32) -> Option<Self> {
        let scale = dpi as f32 / 96.0;
        let (width, height) = Self::largest(scale);
        let canvas = Canvas::new(width as usize, height as usize)?;
        Some(Self {
            scale,
            pen: None,
            words: Vec::new(),
            lines: 0,
            text_width: 0.0,
            size: None,
            scroll: 0.0,
            bars: [0.0; BARS + 1],
            phase: 0.0,
            noise: f32::MAX,
            loudest: f32::MIN,
            last: None,
            ink: vec![0.0; canvas.width * canvas.height],
            back: vec![Back::default(); canvas.width * canvas.height],
            back_size: (0.0, 0.0),
            canvas,
        })
    }

    /// The most room it can ever take, including the shadow.
    pub fn largest(scale: f32) -> (i32, i32) {
        let width = 2.0 * (MARGIN + PAD_X) + WAVE_WIDTH + GAP + TEXT_WIDTH;
        let height = 2.0 * (MARGIN + PAD_Y) + MAX_LINES as f32 * LINE_HEIGHT;
        ((width * scale).ceil() as i32 + 1, (height * scale).ceil() as i32 + 1)
    }

    pub fn margin(scale: f32) -> i32 {
        (MARGIN * scale).round() as i32
    }

    pub fn dc(&self) -> HDC {
        self.canvas.dc
    }

    pub fn set_text(&mut self, text: &str, now: Instant) {
        // The display face has no Arabic, Chinese, Japanese or Korean.
        let latin = text.chars().all(|c| c < '\u{530}' || ('\u{1e00}'..'\u{2c00}').contains(&c));
        if self.pen.as_ref().map_or(true, |pen| pen.latin != latin) {
            self.pen = Pen::new(self.scale, latin);
            self.words.clear();
        }
        let Some(pen) = &self.pen else { return };
        let mut old = std::mem::take(&mut self.words);
        let tokens = split(text);
        let keys: Vec<String> = tokens.iter().map(|(word, _)| key(word)).collect();
        let pairs = matches(&old.iter().map(|w| w.key.as_str()).collect::<Vec<_>>(), &keys);

        let mut fresh = 0.0;
        for ((token, joined), (key, pair)) in tokens.into_iter().zip(keys.into_iter().zip(pairs)) {
            // A word that was already there keeps its age, so only new or
            // corrected words arrive blurred.
            let born = pair.map_or_else(
                || {
                    fresh += STAGGER;
                    now + Duration::from_secs_f32((fresh - STAGGER).min(0.3))
                },
                |i| old[i].born,
            );
            let same = pair.filter(|i| old[*i].text == token);
            let (mask, width, soft) = match same {
                Some(i) => {
                    let word = &mut old[i];
                    let empty = Mask { width: 0, height: 0, pad: 0, cover: Vec::new() };
                    (std::mem::replace(&mut word.mask, empty), word.width, word.soft.take())
                }
                None => {
                    let (mask, width) = pen.write(&token);
                    (mask, width, None)
                }
            };
            self.words.push(Word { text: token, key, joined, mask, width, x: 0.0, line: 0, born, soft });
        }
        self.arrange();
    }

    /// Breaks the words into lines.
    fn arrange(&mut self) {
        let Some(pen) = &self.pen else { return };
        let limit = TEXT_WIDTH * self.scale;
        let (mut x, mut line, mut widest) = (0.0f32, 0, 0.0f32);
        for word in &mut self.words {
            let space = if word.joined || x == 0.0 { 0.0 } else { pen.space };
            if x > 0.0 && x + space + word.width > limit {
                (x, line) = (0.0, line + 1);
            } else {
                x += space;
            }
            (word.x, word.line) = (x, line);
            x += word.width;
            widest = widest.max(x);
        }
        self.lines = if self.words.is_empty() { 0 } else { line + 1 };
        // Past the first line the width stays put, or it would twitch.
        self.text_width = if line > 0 { limit } else { widest.min(limit) };
        if self.words.iter().any(|word| word.text.chars().any(is_right_to_left)) {
            for word in &mut self.words {
                word.x = self.text_width - word.x - word.width;
            }
        }
    }

    /// Draws the next frame and returns how much of the canvas it uses.
    pub fn draw(&mut self, now: Instant, loudness: f32) -> SIZE {
        let elapsed = self.last.map_or(0.0, |last| (now - last).as_secs_f32().min(0.1));
        self.last = Some(now);
        let s = self.scale;
        let ease = 1.0 - (-elapsed / 0.05).exp();

        let text = if self.words.is_empty() { 0.0 } else { GAP * s + self.text_width };
        let rows = self.lines.clamp(1, MAX_LINES) as f32;
        let target = ((2.0 * PAD_X + WAVE_WIDTH) * s + text, (2.0 * PAD_Y + rows * LINE_HEIGHT) * s);
        let (mut width, mut height) = self.size.unwrap_or(target);
        let approach = |from: f32, to: f32| {
            if (to - from).abs() < 0.3 { to } else { from + (to - from) * ease }
        };
        width = approach(width, target.0);
        height = approach(height, target.1);
        self.size = Some((width, height));
        self.scroll += ((self.lines - MAX_LINES).max(0) as f32 - self.scroll) * ease;

        let margin = MARGIN * s;
        let columns = ((width + 2.0 * margin).ceil() as usize).min(self.canvas.width);
        let rows = ((height + 2.0 * margin).ceil() as usize).min(self.canvas.height);

        self.listen(loudness, elapsed);
        self.ink.fill(0.0);
        self.draw_wave(margin + PAD_X * s, margin + height / 2.0);
        self.draw_words(now, margin + (PAD_X + WAVE_WIDTH + GAP) * s, margin + PAD_Y * s);
        if self.back_size != (width, height) {
            self.back_size = (width, height);
            self.draw_back(columns, rows, margin, width, height);
        }
        // On a pixel boundary the thin needle stays sharp.
        let needle = (margin + (PAD_X + WAVE_WIDTH) * s).floor() + 0.5 * (1.4 * s).round().max(1.0);
        self.finish((margin, width, height), (needle, margin + height / 2.0));
        SIZE { cx: columns as i32, cy: rows as i32 }
    }

    /// Moves the waveform along. The newest bar follows the voice directly.
    fn listen(&mut self, loudness: f32, elapsed: f32) {
        let mut height = 0.0;
        if loudness > 0.0 {
            let level = (20.0 * loudness.log10()).max(-75.0);
            self.noise = level.min(self.noise + 3.0 * elapsed);
            self.loudest = level.max(self.loudest - 12.0 * elapsed).max(self.noise + RANGE_DB);
            let above = level - self.noise - NOISE_DB;
            height = (above / (self.loudest - self.noise - NOISE_DB)).clamp(0.0, 1.0);
        }
        self.bars[0] = self.bars[0].max(height);
        self.phase += elapsed / BAR_TIME;
        while self.phase >= 1.0 {
            self.phase -= 1.0;
            self.bars.rotate_right(1);
            self.bars[0] = height;
        }
    }

    fn draw_wave(&mut self, left: f32, middle: f32) {
        let s = self.scale;
        let half = BAR_WIDTH * s / 2.0;
        for (i, level) in self.bars.iter().enumerate() {
            let age = i as f32 + self.phase;
            let x = left + (WAVE_WIDTH - 1.0 - age * BAR_PITCH) * s;
            // Emerges at the needle, fades towards the past.
            let strength = age.min(1.0) * (1.0 - age / BARS as f32).clamp(0.0, 1.0).powf(0.7);
            let reach = (WAVE_HEIGHT / 2.0 * s * level * age.min(1.0) - half).max(0.0);
            let (top, bottom) = (middle - reach - half - 1.0, middle + reach + half + 1.0);
            for y in top.max(0.0) as usize..=(bottom as usize).min(self.canvas.height - 1) {
                for px in (x - half - 1.0).max(0.0) as usize..=(x + half + 1.0) as usize {
                    let (dx, dy) = (px as f32 + 0.5 - x, y as f32 + 0.5 - middle);
                    let outside = dx.hypot(dy - dy.clamp(-reach, reach)) - half;
                    let ink = &mut self.ink[y * self.canvas.width + px];
                    *ink = ink.max(cover(outside) * strength);
                }
            }
        }
    }

    fn draw_words(&mut self, now: Instant, left: f32, top: f32) {
        let s = self.scale;
        for word in &mut self.words {
            // Lines leaving at the top fade out while the text scrolls.
            let row = word.line as f32 - self.scroll;
            let visible = (1.0 + row * 1.6).clamp(0.0, 1.0);
            if visible == 0.0 || now < word.born {
                continue;
            }
            let age = ((now - word.born).as_secs_f32() / SETTLE).min(1.0);
            let step = (age * SETTLE_STEPS) as u32;
            let mask = if age >= 1.0 {
                word.soft = None;
                &word.mask
            } else {
                if word.soft.as_ref().map_or(true, |(at, _)| *at != step) {
                    let left = 1.0 - step as f32 / SETTLE_STEPS;
                    word.soft = Some((step, word.mask.blurred(BLUR * s * left)));
                }
                &word.soft.as_ref().unwrap().1
            };
            let strength = visible * (0.25 + 0.75 * age);
            let x = (left + word.x).round() as i32 - mask.pad as i32;
            let y = (top + row * LINE_HEIGHT * s).round() as i32 - mask.pad as i32;
            let (width, height) = (self.canvas.width as i32, self.canvas.height as i32);
            for (dy, line) in mask.cover.chunks(mask.width.max(1)).enumerate() {
                let py = y + dy as i32;
                if !(0..height).contains(&py) {
                    continue;
                }
                for (dx, value) in line.iter().enumerate() {
                    let px = x + dx as i32;
                    if (0..width).contains(&px) {
                        let ink = &mut self.ink[(py * width + px) as usize];
                        *ink = 1.0 - (1.0 - *ink) * (1.0 - value * strength);
                    }
                }
            }
        }
    }

    /// Draws the empty card with its shadow.
    fn draw_back(&mut self, columns: usize, rows: usize, margin: f32, width: f32, height: f32) {
        let s = self.scale;
        let (cx, cy) = (margin + width / 2.0, margin + height / 2.0);
        let radius = (RADIUS * s).min(height / 2.0);
        let edge = |x: f32, y: f32| {
            let qx = (x - cx).abs() - width / 2.0 + radius;
            let qy = (y - cy).abs() - height / 2.0 + radius;
            let (ox, oy) = (qx.max(0.0), qy.max(0.0));
            (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - radius
        };
        let shade = |distance: f32, softness: f32| {
            let far = distance.max(0.0) / (softness * s);
            (-far * far).exp()
        };
        let pixels = self.canvas.pixels();
        for y in 0..rows {
            for x in 0..columns {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let card = cover(edge(px, py));
                let mut back = Back { card, shadow: 0 };
                if card < 1.0 {
                    let shadow = 0.13 * shade(edge(px, py - 5.0 * s), 8.5)
                        + 0.11 * shade(edge(px, py - s), 1.8);
                    let part = (1.0 - card) * shadow;
                    let alpha = ((card + part) * 255.0) as u32;
                    back.shadow = alpha << 24 | pack([24.0 * part, 20.0 * part, 40.0 * part]);
                }
                let at = y * self.canvas.width + x;
                self.back[at] = back;
                pixels[at] = back.shadow;
            }
        }
    }

    /// Puts ink and needle on the card, as premultiplied pixels.
    fn finish(&mut self, card: (f32, f32, f32), needle: (f32, f32)) {
        let s = self.scale;
        let (margin, width, height) = card;
        let reach = WAVE_HEIGHT / 2.0 * s;
        let thin = (1.4 * s).round().max(1.0) / 2.0;
        let stride = self.canvas.width;
        let pixels = self.canvas.pixels();
        let span = |length: f32, most: usize| margin as usize..((margin + length).ceil() as usize).min(most);
        for y in span(height, self.canvas.height) {
            for x in span(width, stride) {
                let at = y * stride + x;
                let back = self.back[at];
                if back.card == 0.0 {
                    continue;
                }
                let ink = self.ink[at];
                let mut color = INK.map(|c| 255.0 + (c - 255.0) * ink);
                let dx = x as f32 + 0.5 - needle.0;
                if dx.abs() < 3.0 * s {
                    // A needle with a round head, as on a dial.
                    let dy = y as f32 + 0.5 - needle.1;
                    let line = (dx.abs() - thin).max(dy.abs() - reach);
                    let head = (dx * dx + (dy + reach) * (dy + reach)).sqrt() - 1.8 * s;
                    let red = cover(line.min(head));
                    color = std::array::from_fn(|c| color[c] + (RED[c] - color[c]) * red);
                }
                pixels[at] = if back.card == 1.0 {
                    0xff00_0000 | pack(color)
                } else {
                    back.shadow + pack(color.map(|c| c * back.card))
                };
            }
        }
    }
}

fn pack(color: [f32; 3]) -> u32 {
    (color[0] as u32) << 16 | (color[1] as u32) << 8 | color[2] as u32
}
impl Mask {
    fn blurred(&self, sigma: f32) -> Mask {
        let grow = (sigma * 2.5).ceil() as usize;
        let kernel: Vec<f32> = (0..=grow).map(|i| (-0.5 * (i as f32 / sigma).powi(2)).exp()).collect();
        let total = kernel[0] + 2.0 * kernel[1..].iter().sum::<f32>();
        let (width, height) = (self.width + 2 * grow, self.height + 2 * grow);
        let mut across = vec![0.0; width * self.height];
        for y in 0..self.height {
            for x in 0..self.width {
                let value = self.cover[y * self.width + x] / total;
                if value > 0.0 {
                    for dx in 0..=2 * grow {
                        across[y * width + x + dx] += value * kernel[dx.abs_diff(grow)];
                    }
                }
            }
        }
        let mut cover = vec![0.0; width * height];
        for y in 0..self.height {
            for dy in 0..=2 * grow {
                let weight = kernel[dy.abs_diff(grow)] / total;
                for x in 0..width {
                    cover[(y + dy) * width + x] += across[y * width + x] * weight;
                }
            }
        }
        Mask { width, height, pad: self.pad + grow, cover }
    }
}

/// Writes words with Windows' own text drawing.
struct Pen {
    canvas: Canvas,
    font: HFONT,
    latin: bool,
    space: f32,
    top: i32,
}

impl Pen {
    fn new(scale: f32, latin: bool) -> Option<Self> {
        let big = scale * OVERSAMPLE as f32;
        let width = ((TEXT_WIDTH + 4.0) * scale).ceil() as usize * OVERSAMPLE;
        let height = (LINE_HEIGHT * scale).round() as usize * OVERSAMPLE;
        let canvas = Canvas::new(width, height)?;
        let (face, weight): (PCWSTR, i32) = if latin { (FACE, WEIGHT) } else { (w!("Segoe UI"), 700) };
        unsafe {
            let font = CreateFontW(
                -(TYPE_SIZE * big).round() as i32,
                0, 0, 0, weight, 0, 0, 0,
                DEFAULT_CHARSET.0.into(),
                0, 0,
                ANTIALIASED_QUALITY.0.into(),
                0,
                face,
            );
            SelectObject(canvas.dc, font);
            SetBkMode(canvas.dc, TRANSPARENT);
            SetTextColor(canvas.dc, COLORREF(0x00ff_ffff));
            if latin {
                SetTextCharacterExtra(canvas.dc, (TRACKING * TYPE_SIZE * big).round() as i32);
            }
            let mut metrics = TEXTMETRICW::default();
            let _ = GetTextMetricsW(canvas.dc, &mut metrics);
            let top = (height as i32 - metrics.tmHeight) / 2;
            let mut pen = Self { canvas, font, latin, space: 0.0, top };
            pen.space = pen.measure(&[0x20]) * 1.15;
            Some(pen)
        }
    }

    fn measure(&self, units: &[u16]) -> f32 {
        let mut size = SIZE::default();
        unsafe {
            let _ = GetTextExtentPoint32W(self.canvas.dc, units, &mut size);
        }
        size.cx as f32 / OVERSAMPLE as f32
    }

    fn write(&self, word: &str) -> (Mask, f32) {
        const PAD: usize = 1;
        let units: Vec<u16> = word.encode_utf16().collect();
        let advance = self.measure(&units);
        self.canvas.pixels().fill(0);
        unsafe {
            let _ = TextOutW(self.canvas.dc, (PAD * OVERSAMPLE) as i32, self.top, &units);
        }
        let pixels = self.canvas.pixels();
        let columns = (advance.ceil() as usize + 2 * PAD).min(self.canvas.width / OVERSAMPLE);
        let rows = self.canvas.height / OVERSAMPLE;
        // One empty row above and below keeps `pad` the same on every side.
        let (width, height) = (columns, rows + 2 * PAD);
        let mut cover = vec![0.0; width * height];
        for y in 0..rows * OVERSAMPLE {
            for x in 0..columns * OVERSAMPLE {
                let value = (pixels[y * self.canvas.width + x] >> 8 & 0xff) as f32;
                cover[(y / OVERSAMPLE + PAD) * width + x / OVERSAMPLE] += value;
            }
        }
        // Black on white looks thinner than it is; lift the edges a little.
        let full = 255.0 * (OVERSAMPLE * OVERSAMPLE) as f32;
        cover.iter_mut().for_each(|c| *c = (*c / full).powf(0.8));
        (Mask { width, height, pad: PAD, cover }, advance)
    }
}

impl Drop for Pen {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(std::mem::take(&mut self.canvas.dc));
            let _ = DeleteObject(self.font);
        }
    }
}

const FACE: PCWSTR = w!("Segoe UI Variable Display");
const WEIGHT: i32 = 700;
/// Letters sit slightly closer than usual, as a share of the type size.
const TRACKING: f32 = -0.012;

/// A 32-bit bitmap that Windows and we can both draw on.
struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    bits: *mut u32,
    width: usize,
    height: usize,
}

impl Canvas {
    fn new(width: usize, height: usize) -> Option<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32), // top row first
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let dc = CreateCompatibleDC(None);
            let mut bits = std::ptr::null_mut();
            match CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, HANDLE::default(), 0) {
                Ok(bitmap) if !bits.is_null() => {
                    SelectObject(dc, bitmap);
                    Some(Self { dc, bitmap, bits: bits.cast(), width, height })
                }
                _ => {
                    let _ = DeleteDC(dc);
                    None
                }
            }
        }
    }

    #[allow(clippy::mut_from_ref)] // the memory belongs to the bitmap, not to us
    fn pixels(&self) -> &mut [u32] {
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, self.width * self.height)
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.dc);
            let _ = DeleteObject(self.bitmap);
        }
    }
}

/// How much of a pixel lies inside an edge this far away.
fn cover(distance: f32) -> f32 {
    (0.5 - distance).clamp(0.0, 1.0)
}

/// Words, and whether each one is joined to the word before it. Chinese and
/// Japanese have no spaces, so there every character may start a new line.
fn split(text: &str) -> Vec<(String, bool)> {
    const LONGEST: usize = 18;
    let mut out: Vec<(String, bool)> = Vec::new();
    for token in text.split_whitespace() {
        let (mut joined, mut length) = (false, 0);
        for c in token.chars() {
            let wide = ('\u{2e80}'..'\u{a000}').contains(&c) || ('\u{f900}'..'\u{fb00}').contains(&c);
            if length == 0 || length == LONGEST || wide {
                out.push((String::new(), joined));
                (joined, length) = (true, 0);
            }
            out.last_mut().unwrap().0.push(c);
            length += 1;
        }
    }
    out
}

fn key(word: &str) -> String {
    let plain: String = word.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect();
    if plain.is_empty() { word.to_owned() } else { plain }
}

/// For every new word, the old word it continues, if any. The start is usually
/// unchanged; after that, the longest common run of words decides.
fn matches(old: &[&str], new: &[String]) -> Vec<Option<usize>> {
    const MOST: usize = 120;
    let same = old.iter().zip(new).take_while(|(a, b)| **a == b.as_str()).count();
    let mut pairs: Vec<Option<usize>> = (0..new.len()).map(|i| (i < same).then_some(i)).collect();
    let (rest_old, rest_new) = (&old[same..], &new[same..]);
    if rest_old.len() > MOST || rest_new.len() > MOST {
        return pairs;
    }
    let columns = rest_new.len() + 1;
    let mut best = vec![0u8; (rest_old.len() + 1) * columns];
    for i in (0..rest_old.len()).rev() {
        for j in (0..rest_new.len()).rev() {
            best[i * columns + j] = if rest_old[i] == rest_new[j] {
                best[(i + 1) * columns + j + 1] + 1
            } else {
                best[(i + 1) * columns + j].max(best[i * columns + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < rest_old.len() && j < rest_new.len() {
        if rest_old[i] == rest_new[j] {
            pairs[same + j] = Some(same + i);
            (i, j) = (i + 1, j + 1);
        } else if best[(i + 1) * columns + j] >= best[i * columns + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    pairs
}

fn is_right_to_left(c: char) -> bool {
    ('\u{590}'..'\u{900}').contains(&c) || ('\u{fb1d}'..'\u{ff00}').contains(&c)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(old: &str, new: &str) -> Vec<Option<usize>> {
        let old: Vec<String> = split(old).iter().map(|(w, _)| key(w)).collect();
        let new: Vec<String> = split(new).iter().map(|(w, _)| key(w)).collect();
        matches(&old.iter().map(String::as_str).collect::<Vec<_>>(), &new)
    }

    #[test]
    fn only_new_and_corrected_words_are_new() {
        assert_eq!(pair("Send it.", "Send it now"), [Some(0), Some(1), None]);
        assert_eq!(pair("send there now", "Send their now, please"), [Some(0), None, Some(2), None]);
        assert_eq!(pair("", "one"), [None]);
        assert_eq!(pair("one two", ""), []);
    }

    /// The tallest bar while hearing noise at one level and a voice at another.
    fn tallest(noise_db: f32, voice_db: Option<f32>) -> f32 {
        let mut card = Card::new(96).unwrap();
        let mut tallest = 0.0f32;
        for tick in 0..192 {
            let wobble = 1.5 * (tick as f32 * 1.7).sin();
            let speaking = tick > 20 && tick % 12 < 8;
            let db = voice_db.filter(|_| speaking).unwrap_or(noise_db) + wobble;
            card.listen(10f32.powf(db / 20.0), 1.0 / 64.0);
            tallest = tallest.max(card.bars[0]);
        }
        tallest
    }

    #[test]
    fn bars_follow_any_voice_but_not_noise() {
        for noise in [-100.0, -70.0, -55.0, -40.0] {
            assert_eq!(tallest(noise, None), 0.0, "noise {noise}");
            for above in [20.0, 35.0] {
                assert!(tallest(noise.max(-75.0), Some(noise.max(-75.0) + above)) > 0.85, "{noise} {above}");
            }
        }
    }

    #[test]
    fn long_and_unspaced_words_can_wrap() {
        assert_eq!(split("a bc"), [("a".into(), false), ("bc".into(), false)]);
        assert_eq!(split("\u{4f60}\u{597d}"), [("\u{4f60}".into(), false), ("\u{597d}".into(), true)]);
        assert_eq!(split(&"x".repeat(40)).len(), 3);
    }

    /// `cargo test -- --ignored` with PICTURES set to a folder: film strips of
    /// the card on a light and a dark background.
    #[test]
    #[ignore = "writes pictures to look at"]
    fn pictures() {
        let folder = std::env::var("PICTURES").expect("PICTURES");
        let script = [
            (0.0, ""),
            (0.7, "I just"),
            (1.0, "I just say what"),
            (1.4, "I just say what I mean"),
            (1.9, "I just say what I mean and it"),
            (2.4, "I just say what I mean and it right"),
            (3.0, "I just say what I mean and it writes itself down"),
            (3.6, "I just say what I mean and it writes itself down for me."),
        ];
        for (dpi, dark) in [(96, false), (96, true), (144, false), (192, false)] {
            let mut card = Card::new(dpi).unwrap();
            let (width, height) = (card.canvas.width, card.canvas.height);
            let start = Instant::now();
            let (mut shown, mut film) = (0, Vec::new());
            let mut frames = 0;
            let mut spent = Duration::ZERO;
            for tick in 0..300 {
                let t = tick as f32 / 64.0;
                let now = start + Duration::from_secs_f32(t);
                while shown < script.len() && script[shown].0 <= t {
                    card.set_text(script[shown].1, now);
                    shown += 1;
                }
                let voice = (t * 9.0).sin().abs() * (t * 2.3).cos().abs() * 0.08 + 0.0005;
                let begun = Instant::now();
                let size = card.draw(now, voice);
                spent += begun.elapsed();
                frames += 1;
                if tick % 18 == 5 {
                    let back = if dark { 32.0 } else { 236.0 };
                    let pixels = card.canvas.pixels();
                    for y in 0..height {
                        for x in 0..width {
                            let used = x < size.cx as usize && y < size.cy as usize;
                            let p = if used { pixels[y * width + x] } else { 0 };
                            let rest = 1.0 - (p >> 24) as f32 / 255.0;
                            for shift in [0, 8, 16] {
                                film.push(((p >> shift & 0xff) as f32 + back * rest).min(255.0) as u8);
                            }
                            film.push(255);
                        }
                    }
                }
            }
            let rows = film.len() / 4 / width;
            let name = format!("{folder}\\film_{dpi}_{}.bmp", if dark { "dark" } else { "light" });
            let mut file = b"BM".to_vec();
            for value in [54 + film.len() as u32, 0, 54, 40, width as u32, (rows as i32).wrapping_neg() as u32,
                0x0020_0001, 0, film.len() as u32, 0, 0, 0, 0] {
                file.extend_from_slice(&value.to_le_bytes());
            }
            file.extend_from_slice(&film);
            std::fs::write(&name, file).unwrap();
            println!("{name}: {:.3} ms per frame", spent.as_secs_f64() * 1000.0 / frames as f64);
        }
    }
}
