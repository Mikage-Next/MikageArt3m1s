// SPDX-License-Identifier: GPL-3.0-or-later
//! The mixer: a worker thread decodes and mixes into a ring that the Host pulls.
//! Commands are the core's media commands; their meaning follows the upstream
//! iOS host.

use crate::log;
use art3m1s_core::host_files::HostResources;
use art3m1s_media::ffmpeg::PcmDecoder;
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

pub const SAMPLE_RATE: u32 = PcmDecoder::RATE;
/// About 80 ms.
const RING_FRAMES: usize = SAMPLE_RATE as usize * 80 / 1000;
const CHUNK_FRAMES: usize = SAMPLE_RATE as usize / 100;
/// The ramp that replaces an abrupt stop or volume step.
const DECLICK: u32 = SAMPLE_RATE / 200;
const EXTENSIONS: [&str; 5] = ["ogg", "oga", "wav", "mp3", "m4a"];

#[derive(Debug, Clone, PartialEq, Eq)]
enum Key {
    Bgm,
    Se(String),
    Voice(String),
    Video(Option<String>),
}

impl Key {
    fn bus(&self) -> usize {
        match self {
            Self::Bgm => 1,
            Self::Se(_) => 2,
            Self::Voice(_) => 3,
            Self::Video(_) => 4,
        }
    }
}

const BUSES: [&str; 5] = ["master", "bgm", "se", "voice", "video"];

struct Play {
    token: u64,
    key: Key,
    paths: Vec<String>,
    loop_paths: Vec<String>,
    looped: bool,
    gain: f32,
    pan: f32,
    fade: u32,
}

enum Command {
    Play(Play),
    Stop(Key, u32),
    StopVideos,
    StopAll,
    Gain(Key, f32, u32),
    Pan(Key, f32, u32),
    Volume(usize, f32),
    Quit,
}

/// A value moving linearly, one step per frame.
#[derive(Clone, Copy)]
struct Ramp {
    value: f32,
    target: f32,
    step: f32,
    left: u32,
}

impl Ramp {
    fn new(value: f32) -> Self {
        Self {
            value,
            target: value,
            step: 0.0,
            left: 0,
        }
    }

    fn to(&mut self, target: f32, frames: u32) {
        self.target = target;
        self.left = frames;
        if frames == 0 {
            self.value = target;
        } else {
            self.step = (target - self.value) / frames as f32;
        }
    }

    fn tick(&mut self) -> f32 {
        let value = self.value;
        if self.left > 0 {
            self.left -= 1;
            self.value = if self.left == 0 {
                self.target
            } else {
                value + self.step
            };
        }
        value
    }
}

struct Voice {
    token: u64,
    key: Key,
    /// False once stopped: it only fades out and later commands pass it by.
    attached: bool,
    source: PcmDecoder,
    buffer: Vec<f32>,
    position: usize,
    looped: bool,
    loop_paths: Vec<String>,
    /// Whether the source gave samples since it was (re)started.
    produced: bool,
    started: bool,
    gain: Ramp,
    pan: Ramp,
    envelope: Ramp,
}

impl Voice {
    fn frame(&mut self, resources: &HostResources) -> Option<[f32; 2]> {
        while self.position + 1 >= self.buffer.len() {
            self.buffer.clear();
            self.position = 0;
            let more = self
                .source
                .read(&mut self.buffer)
                .inspect_err(|error| log::emit(log::WARN, &format!("audio decode: {error}")))
                .ok()?;
            if !self.buffer.is_empty() {
                self.produced = true;
            } else if !more && !self.restart(resources) {
                return None;
            }
        }
        let frame = [self.buffer[self.position], self.buffer[self.position + 1]];
        self.position += 2;
        Some(frame)
    }

    /// The end of a looped source: go to the loop part, or back to the start.
    fn restart(&mut self, resources: &HostResources) -> bool {
        if !self.looped {
            return false;
        }
        if !self.loop_paths.is_empty() {
            let paths = std::mem::take(&mut self.loop_paths);
            if let Some(source) = open(resources, &paths, true) {
                self.source = source;
                self.produced = false;
                return true;
            }
        }
        std::mem::take(&mut self.produced) && self.source.seek_start().is_ok()
    }

    fn stop(&mut self, fade: u32) {
        self.attached = false;
        self.envelope.to(0.0, fade.max(DECLICK));
    }

    fn silent(&self) -> bool {
        !self.attached && (!self.started || self.envelope.left == 0)
    }
}

fn open(resources: &HostResources, paths: &[String], warn: bool) -> Option<PcmDecoder> {
    let mut failure = None;
    for path in paths {
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        let extensions: &[&str] = if name.contains('.') { &[] } else { &EXTENSIONS };
        for candidate in std::iter::once(path.clone())
            .chain(extensions.iter().map(|ext| format!("{path}.{ext}")))
        {
            let Ok(source) = resources.open_media_source(&candidate) else {
                continue;
            };
            match PcmDecoder::open(source) {
                Ok(Some(decoder)) => return Some(decoder),
                // A movie without a soundtrack is not a fault.
                Ok(None) => return None,
                Err(error) => failure = Some(format!("{candidate}: {error}")),
            }
        }
    }
    if warn {
        let reason = failure.unwrap_or_else(|| format!("not found: {}", paths.join(", ")));
        log::emit(log::WARN, &format!("audio: {reason}"));
    }
    None
}

struct Mixer {
    resources: HostResources,
    voices: Vec<Voice>,
    buses: [Ramp; 5],
    /// Tokens of voices that ended by themselves or never started.
    finished: Vec<u64>,
}

impl Mixer {
    fn new(resources: HostResources) -> Self {
        Self {
            resources,
            voices: Vec::new(),
            buses: [Ramp::new(1.0); 5],
            finished: Vec::new(),
        }
    }

    fn attached(&mut self, key: &Key) -> impl Iterator<Item = &mut Voice> {
        self.voices
            .iter_mut()
            .filter(move |voice| voice.attached && voice.key == *key)
    }

    fn apply(&mut self, command: Command) {
        match command {
            Command::Play(play) => {
                let video = matches!(play.key, Key::Video(_));
                let Some(source) = open(&self.resources, &play.paths, true) else {
                    self.finished.push(play.token);
                    return;
                };
                let mut envelope = Ramp::new(1.0);
                if play.fade > 0 {
                    envelope = Ramp::new(0.0);
                    envelope.to(1.0, play.fade);
                }
                self.voices.push(Voice {
                    token: play.token,
                    key: play.key,
                    attached: true,
                    source,
                    buffer: Vec::new(),
                    position: 0,
                    looped: play.looped,
                    // A movie loops as a whole.
                    loop_paths: if video { Vec::new() } else { play.loop_paths },
                    produced: false,
                    started: false,
                    gain: Ramp::new(play.gain),
                    pan: Ramp::new(play.pan),
                    envelope,
                });
            }
            Command::Stop(key, fade) => self.attached(&key).for_each(|voice| voice.stop(fade)),
            Command::StopVideos => self
                .voices
                .iter_mut()
                .filter(|voice| matches!(voice.key, Key::Video(_)))
                .for_each(|voice| voice.stop(0)),
            Command::StopAll => self.voices.iter_mut().for_each(|voice| voice.stop(0)),
            Command::Gain(key, gain, frames) => self
                .attached(&key)
                .for_each(|voice| voice.gain.to(gain, frames.max(DECLICK))),
            Command::Pan(key, pan, frames) => self
                .attached(&key)
                .for_each(|voice| voice.pan.to(pan, frames.max(DECLICK))),
            Command::Volume(bus, value) => {
                let frames = if self.voices.is_empty() { 0 } else { DECLICK };
                self.buses[bus].to(value, frames);
            }
            Command::Quit => {}
        }
    }

    /// Overwrites `output` (interleaved stereo) with the next frames.
    fn mix(&mut self, output: &mut [f32]) {
        output.fill(0.0);
        let frames = output.len() / 2;
        let resources = &self.resources;
        let finished = &mut self.finished;
        let buses = self.buses;
        self.voices.retain_mut(|voice| {
            let mut master = buses[0];
            let mut bus = buses[voice.key.bus()];
            for frame in output.chunks_exact_mut(2) {
                if voice.silent() {
                    return false;
                }
                let Some([left, right]) = voice.frame(resources) else {
                    if voice.attached {
                        finished.push(voice.token);
                    }
                    return false;
                };
                voice.started = true;
                let volume = master.tick() * bus.tick() * voice.gain.tick() * voice.envelope.tick();
                let pan = voice.pan.tick();
                frame[0] += left * volume * (1.0 - pan).min(1.0);
                frame[1] += right * volume * (1.0 + pan).min(1.0);
            }
            !voice.silent()
        });
        for bus in &mut self.buses {
            for _ in 0..frames {
                bus.tick();
            }
        }
        for sample in output {
            *sample = sample.clamp(-1.0, 1.0);
        }
    }
}

fn worker(
    mut mixer: Mixer,
    commands: Receiver<Command>,
    mut ring: rtrb::Producer<f32>,
    done: Sender<u64>,
) {
    let mut chunk = vec![0.0; CHUNK_FRAMES * 2];
    let mut pending = None;
    loop {
        for command in pending.take().into_iter().chain(commands.try_iter()) {
            if matches!(command, Command::Quit) {
                return;
            }
            mixer.apply(command);
        }
        let room = !mixer.voices.is_empty() && ring.slots() >= chunk.len();
        if room {
            mixer.mix(&mut chunk);
            for sample in &chunk {
                let _ = ring.push(*sample);
            }
        }
        for token in mixer.finished.drain(..) {
            let _ = done.send(token);
        }
        if room {
            continue;
        }
        pending = if mixer.voices.is_empty() {
            match commands.recv() {
                Ok(command) => Some(command),
                Err(_) => return,
            }
        } else {
            match commands.recv_timeout(Duration::from_millis(5)) {
                Ok(command) => Some(command),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        };
    }
}

/// `ArtemisAudio`: the reading end of the ring.
pub struct AudioOutput {
    ring: rtrb::Consumer<f32>,
    closed: Arc<AtomicBool>,
}

impl AudioOutput {
    /// Frames that [`Self::render`] would find now.
    pub fn buffered_frames(&self) -> usize {
        self.ring.slots() / 2
    }

    /// Fills `output` (interleaved stereo); never blocks or allocates.
    pub fn render(&mut self, output: &mut [f32]) {
        let count = if self.closed.load(Ordering::Relaxed) {
            0
        } else {
            self.ring.slots().min(output.len()) & !1
        };
        if let Ok(chunk) = self.ring.read_chunk(count) {
            let (first, second) = chunk.as_slices();
            output[..first.len()].copy_from_slice(first);
            output[first.len()..count].copy_from_slice(second);
            chunk.commit_all();
        }
        output[count..].fill(0.0);
    }
}

/// The session's end of the mixer. It keeps which voice is current for each id,
/// so a late completion of a replaced sound is not reported.
pub(crate) struct Audio {
    commands: Sender<Command>,
    done: Receiver<u64>,
    current: Vec<(Key, u64)>,
    token: u64,
    output: Option<AudioOutput>,
    closed: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Audio {
    pub fn new(resources: HostResources) -> Result<Self, String> {
        let (commands, receiver) = channel();
        let (sender, done) = channel();
        let (producer, consumer) = rtrb::RingBuffer::new(RING_FRAMES * 2);
        let closed = Arc::new(AtomicBool::new(false));
        let thread = std::thread::Builder::new()
            .name("artemis-audio".into())
            .spawn(move || worker(Mixer::new(resources), receiver, producer, sender))
            .map_err(|error| format!("audio thread: {error}"))?;
        Ok(Self {
            commands,
            done,
            current: Vec::new(),
            token: 0,
            output: Some(AudioOutput {
                ring: consumer,
                closed: Arc::clone(&closed),
            }),
            closed,
            thread: Some(thread),
        })
    }

    pub fn take_output(&mut self) -> Option<AudioOutput> {
        self.output.take()
    }

    fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    fn stop(&mut self, key: Key, fade: u32) {
        self.current.retain(|(current, _)| *current != key);
        self.send(Command::Stop(key, fade));
    }

    fn play(&mut self, key: Key, payload: &Value, fade: u32) {
        self.token += 1;
        self.current.retain(|(current, _)| *current != key);
        self.current.push((key.clone(), self.token));
        self.send(Command::Play(Play {
            token: self.token,
            key,
            paths: paths(payload, "resolved_file", "file"),
            loop_paths: paths(payload, "resolved_loop_file", "loop_file"),
            looped: payload["loop"].as_bool().unwrap_or(false),
            gain: gain(payload).unwrap_or(1.0),
            pan: pan(payload),
            fade,
        }));
    }

    /// The sound effect with this id, or else the voice.
    fn sound(&self, id: &str) -> Key {
        let se = Key::Se(id.to_string());
        if self.current.iter().any(|(key, _)| *key == se) {
            se
        } else {
            Key::Voice(id.to_string())
        }
    }

    /// One media command; false when it is not an audio command.
    pub fn command(&mut self, kind: &str, payload: &Value) -> bool {
        let id = payload["id"].as_str().unwrap_or_default().to_string();
        let frames = |field: &str| {
            let ms = payload[field].as_u64().unwrap_or(0);
            ms.saturating_mul(SAMPLE_RATE.into())
                .div_euclid(1000)
                .min(u32::MAX.into()) as u32
        };
        match kind {
            "audio_set_volume" => {
                let bus = BUSES
                    .iter()
                    .position(|name| payload["channel"].as_str() == Some(name));
                if let Some(bus) = bus {
                    let value = payload["value"].as_f64().unwrap_or(1.0) as f32;
                    self.send(Command::Volume(bus, value.clamp(0.0, 1.0)));
                }
            }
            "audio_bgm_play" => {
                self.stop(Key::Bgm, 0);
                self.play(Key::Bgm, payload, frames("fade_ms"));
            }
            "audio_bgm_crossfade" => {
                self.stop(Key::Bgm, frames("time_ms"));
                self.play(Key::Bgm, payload, frames("time_ms"));
            }
            "audio_bgm_stop" => self.stop(Key::Bgm, frames("fade_ms")),
            "audio_bgm_fade" => {
                if let Some(gain) = gain(payload) {
                    self.send(Command::Gain(Key::Bgm, gain, frames("time_ms")));
                }
            }
            "audio_bgm_pan" => {
                self.send(Command::Pan(Key::Bgm, pan(payload), frames("time_ms")));
            }
            "audio_se_play" | "audio_voice_play" => {
                let key = if kind == "audio_se_play" {
                    Key::Se(id)
                } else {
                    Key::Voice(id)
                };
                self.stop(key.clone(), 0);
                self.play(key, payload, frames("fade_ms"));
            }
            "audio_se_stop" => {
                self.stop(Key::Se(id.clone()), frames("fade_ms"));
                self.stop(Key::Voice(id), frames("fade_ms"));
            }
            "audio_se_fade" => {
                if let Some(gain) = gain(payload) {
                    let key = self.sound(&id);
                    self.send(Command::Gain(key, gain, frames("time_ms")));
                }
            }
            "audio_se_pan" => {
                let key = self.sound(&id);
                self.send(Command::Pan(key, pan(payload), frames("time_ms")));
            }
            "audio_stop_all" => {
                self.current.clear();
                self.send(Command::StopAll);
            }
            "video_audio_play" => {
                let key = Key::Video(payload["id"].as_str().map(String::from));
                self.stop(key.clone(), 0);
                self.play(key, payload, 0);
            }
            "video_audio_stop" => {
                self.stop(Key::Video(payload["id"].as_str().map(String::from)), 0);
            }
            "video_stop_all" => {
                self.current
                    .retain(|(key, _)| !matches!(key, Key::Video(_)));
                self.send(Command::StopVideos);
            }
            _ => return false,
        }
        true
    }

    /// Sounds that ended since the last call: None is the BGM.
    pub fn finished(&mut self) -> Vec<Option<String>> {
        let mut finished = Vec::new();
        while let Ok(token) = self.done.try_recv() {
            let Some(index) = self.current.iter().position(|(_, t)| *t == token) else {
                continue;
            };
            match self.current.remove(index).0 {
                Key::Bgm => finished.push(None),
                Key::Se(id) | Key::Voice(id) => finished.push(Some(id)),
                Key::Video(_) => {}
            }
        }
        finished
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Relaxed);
        self.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn paths(payload: &Value, resolved: &str, file: &str) -> Vec<String> {
    let mut paths: Vec<String> = [resolved, file]
        .iter()
        .filter_map(|field| payload[*field].as_str())
        .filter(|path| !path.is_empty())
        .map(|path| path.replace('\\', "/"))
        .collect();
    paths.dedup();
    paths
}

/// 0..1000; None when the command leaves it out.
fn gain(payload: &Value) -> Option<f32> {
    Some((payload["gain"].as_f64()? as f32 / 1000.0).clamp(0.0, 1.0))
}

/// -1000..1000.
fn pan(payload: &Value) -> f32 {
    (payload["pan"].as_f64().unwrap_or(0.0) as f32 / 1000.0).clamp(-1.0, 1.0)
}

#[cfg(test)]
mod tests;
