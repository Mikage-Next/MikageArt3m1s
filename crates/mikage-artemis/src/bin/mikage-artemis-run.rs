// SPDX-License-Identifier: GPL-3.0-or-later
//! Headless runner: boots a game, plays an input script, writes pictures and
//! sound.

use mikage_artemis::log;
use mikage_artemis::session::{Config, Session, Status, TOUCH_DOWN, TOUCH_UP};
use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const USAGE: &str = "usage: mikage-artemis-run --game DIR --save DIR [--platform P] [--steps N] \
[--dt MS] [--input SCRIPT] [--shot STEP:FILE.png]... [--wav FILE] [--font FILE]... [--verbose]
SCRIPT lines: STEP click X Y | rclick X Y | key VK | wheel N | command N | touch X Y";

unsafe extern "C" fn print_log(level: i32, message: *const c_char, _context: *mut c_void) {
    // SAFETY: a C string for the duration of the call.
    let message = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    eprintln!("[{level}] {message}");
}

#[derive(Default)]
struct Options {
    config: Config,
    steps: u32,
    dt: u32,
    script: Vec<(u32, Vec<String>)>,
    shots: Vec<(u32, PathBuf)>,
    wav: Option<PathBuf>,
    verbose: bool,
}

fn parse() -> Result<Options, String> {
    let mut options = Options {
        steps: 120,
        dt: 16,
        ..Default::default()
    };
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        if flag == "--verbose" {
            options.verbose = true;
            continue;
        }
        let value = args.next().ok_or_else(|| format!("{flag} needs a value"))?;
        let number = |text: &str| {
            text.parse::<u32>()
                .map_err(|_| format!("not a number: {text}"))
        };
        match flag.as_str() {
            "--game" => options.config.game_dir = value.into(),
            "--save" => options.config.save_dir = value.into(),
            "--platform" => options.config.platform = Some(value),
            "--steps" => options.steps = number(&value)?,
            "--dt" => options.dt = number(&value)?,
            "--wav" => options.wav = Some(value.into()),
            "--font" => {
                let bytes = std::fs::read(&value).map_err(|e| format!("{value}: {e}"))?;
                options.config.fonts.push(bytes.into());
            }
            "--shot" => {
                let (step, file) = value.split_once(':').ok_or("--shot takes STEP:FILE.png")?;
                options.shots.push((number(step)?, file.into()));
            }
            "--input" => {
                let text = std::fs::read_to_string(&value).map_err(|e| format!("{value}: {e}"))?;
                for line in text.lines() {
                    let line = line.split('#').next().unwrap_or_default();
                    let mut words = line.split_whitespace().map(String::from);
                    if let Some(step) = words.next() {
                        options.script.push((number(&step)?, words.collect()));
                    }
                }
            }
            _ => return Err(format!("unknown option {flag}")),
        }
    }
    if options.config.game_dir.as_os_str().is_empty()
        || options.config.save_dir.as_os_str().is_empty()
    {
        return Err("--game and --save are required".into());
    }
    Ok(options)
}

fn send(session: &mut Session, words: &[String]) -> Result<(), String> {
    let number = |index: usize| {
        words
            .get(index)
            .and_then(|w| w.parse::<i32>().ok())
            .ok_or_else(|| format!("bad script line: {}", words.join(" ")))
    };
    match words.first().map(String::as_str) {
        Some(kind @ ("click" | "rclick")) => {
            let button = if kind == "click" { 1 } else { 2 };
            session.pointer_move(number(1)?, number(2)?);
            session.pointer_button(button, true);
            session.pointer_button(button, false);
        }
        Some("key") => {
            let vk = number(1)? as u32;
            session.key(vk, true);
            session.key(vk, false);
        }
        Some("wheel") => session.wheel(number(1)?),
        Some("command") => {
            let command = number(1)?;
            let done = session.run_command(command);
            println!("command {command}: {done}");
        }
        Some("touch") => {
            let (x, y) = (number(1)?, number(2)?);
            session.pointer_move(x, y);
            session.pointer_button(1, true);
            session.touch(0, TOUCH_DOWN, x, y);
            session.pointer_button(1, false);
            session.touch(0, TOUCH_UP, x, y);
        }
        _ => return Err(format!("bad script line: {}", words.join(" "))),
    }
    Ok(())
}

fn write_png(path: &Path, width: u32, height: u32, pixels: &[u8]) -> Result<(), String> {
    image::save_buffer(path, pixels, width, height, image::ExtendedColorType::Rgba8)
        .map_err(|error| format!("{}: {error}", path.display()))
}

fn write_wav(path: &Path, rate: u32, samples: &[f32]) -> std::io::Result<()> {
    let data = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data as usize);
    out.extend(b"RIFF");
    out.extend((36 + data).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(rate.to_le_bytes());
    out.extend((rate * 4).to_le_bytes());
    out.extend(4u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(data.to_le_bytes());
    for sample in samples {
        out.extend(((sample.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    std::fs::write(path, out)
}

fn run() -> Result<(), String> {
    let options = parse().map_err(|error| format!("{error}\n{USAGE}"))?;
    let level = if options.verbose {
        log::DEBUG
    } else {
        log::INFO
    };
    log::set(Some(print_log), std::ptr::null_mut(), level);
    let mut session = Session::open(&options.config)?;
    session.set_headless_render(true);
    let (width, height) = session.screen_size();
    println!("booted {} {width}x{height}", session.platform());
    let mut audio = session.audio().ok_or("no audio")?;
    let mut sound = Vec::new();
    let rate = mikage_artemis::audio::SAMPLE_RATE;
    for step in 0..options.steps {
        for (at, words) in &options.script {
            if *at == step {
                send(&mut session, words)?;
            }
        }
        let status = session.step(options.dt);
        while let Some(event) = session.next_event() {
            println!("step {step}: {event:?}");
            if event.kind == mikage_artemis::session::EVENT_DIALOG {
                session.answer_dialog(true, &event.value);
            }
        }
        // Give the mixer the time a device would.
        let frames = (u64::from(options.dt) * u64::from(rate) / 1000) as usize;
        let deadline = Instant::now() + Duration::from_millis(3);
        while audio.buffered_frames() < frames && Instant::now() < deadline {
            std::thread::sleep(Duration::from_micros(200));
        }
        let start = sound.len();
        sound.resize(start + frames * 2, 0.0);
        audio.render(&mut sound[start..]);
        for (at, path) in &options.shots {
            if *at == step {
                let mut pixels = vec![0; width as usize * height as usize * 4];
                if session.capture(&mut pixels) != pixels.len() {
                    return Err("capture failed".into());
                }
                write_png(path, width, height, &pixels)?;
            }
        }
        if status != Status::Running {
            println!("step {step}: {status:?}");
            break;
        }
    }
    if let Some(path) = &options.wav {
        write_wav(path, rate, &sound).map_err(|error| format!("{}: {error}", path.display()))?;
    }
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
