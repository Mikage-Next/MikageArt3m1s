// SPDX-License-Identifier: GPL-3.0-or-later
//! The C interface for app hosts: `include/mikage_artemis.h`.
//!
//! A session is a [`session::Session`]. Every entry point catches panics and
//! reports them as errors; all but `artemis_audio_render` belong on the thread
//! that opened the session.
#![allow(clippy::missing_safety_doc)]

pub mod audio;
pub mod log;
pub mod session;

use crate::audio::{AudioOutput, SAMPLE_RATE};
use crate::session::{Config, Session, Status, TOUCH_DOWN, TOUCH_MOVE, TOUCH_UP};
use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// `ARTEMIS_ABI_VERSION`.
pub const ABI_VERSION: u32 = 1;

/// `ArtemisConfig`.
#[repr(C)]
pub struct ArtemisConfig {
    pub struct_size: u32,
    pub game_dir: *const c_char,
    pub save_dir: *const c_char,
    pub platform: *const c_char,
}

/// `ArtemisEvent`.
#[repr(C)]
pub struct ArtemisEvent {
    pub struct_size: u32,
    pub kind: i32,
    pub title: *const c_char,
    pub text: *const c_char,
    pub value: *const c_char,
    pub has_cancel: i32,
    pub has_text_field: i32,
    pub max_length: i32,
}

/// `ArtemisSession`.
pub struct ArtemisSession {
    session: Session,
    platform: CString,
    /// The strings of the last event handed out.
    event: [CString; 3],
}

/// `ArtemisAudio`.
pub struct ArtemisAudio(AudioOutput);

thread_local! {
    static LAST_ERROR: RefCell<CString> = RefCell::new(CString::default());
}
static FONTS: Mutex<Vec<Arc<[u8]>>> = Mutex::new(Vec::new());

fn c_string(text: &str) -> CString {
    CString::new(text.replace('\0', " ")).unwrap_or_default()
}

fn set_error(message: &str) {
    log::emit(log::ERROR, message);
    LAST_ERROR.with(|error| *error.borrow_mut() = c_string(message));
}

fn clear_error() {
    LAST_ERROR.with(|error| *error.borrow_mut() = CString::default());
}

/// Runs `f`, turning a panic into an error and None.
fn guard<T>(f: impl FnOnce() -> T) -> Option<T> {
    catch_unwind(AssertUnwindSafe(f))
        .map_err(|panic| {
            let message = panic
                .downcast_ref::<&str>()
                .map(|text| text.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown".into());
            set_error(&format!("panic: {message}"));
        })
        .ok()
}

/// A call on a session: `fallback` for NULL or a panic, which poisons it.
unsafe fn with<T>(
    session: *mut ArtemisSession,
    fallback: T,
    f: impl FnOnce(&mut ArtemisSession) -> T,
) -> T {
    // SAFETY: NULL or a live session of artemis_open, used by one thread.
    let Some(session) = (unsafe { session.as_mut() }) else {
        return fallback;
    };
    guard(|| f(session)).unwrap_or_else(|| {
        session.session.poison();
        fallback
    })
}

/// A borrowed C string; None for NULL or empty.
unsafe fn string(pointer: *const c_char) -> Option<String> {
    if pointer.is_null() {
        return None;
    }
    // SAFETY: the caller passes a NUL-terminated string.
    let text = unsafe { CStr::from_ptr(pointer) }
        .to_string_lossy()
        .into_owned();
    (!text.is_empty()).then_some(text)
}

#[unsafe(no_mangle)]
pub extern "C" fn artemis_abi_version() -> u32 {
    ABI_VERSION
}

#[unsafe(no_mangle)]
pub extern "C" fn artemis_last_error() -> *const c_char {
    LAST_ERROR.with(|error| error.borrow().as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn artemis_set_log_callback(
    callback: Option<log::Callback>,
    context: *mut c_void,
    max_level: i32,
) {
    guard(|| log::set(callback, context, max_level));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn artemis_register_font(path: *const c_char) -> i32 {
    guard(|| {
        clear_error();
        // SAFETY: a C string from the host.
        let Some(path) = (unsafe { string(path) }) else {
            set_error("no font path");
            return 0;
        };
        let font = std::fs::read(&path)
            .map_err(|error| error.to_string())
            .and_then(|bytes| {
                ab_glyph::FontRef::try_from_slice(&bytes).map_err(|error| error.to_string())?;
                Ok(bytes)
            });
        match font {
            Ok(bytes) => {
                FONTS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(bytes.into());
                1
            }
            Err(error) => {
                set_error(&format!("{path}: {error}"));
                0
            }
        }
    })
    .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn artemis_clear_fonts() {
    guard(|| FONTS.lock().unwrap_or_else(|e| e.into_inner()).clear());
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn artemis_open(config: *const ArtemisConfig) -> *mut ArtemisSession {
    guard(|| {
        clear_error();
        // SAFETY: NULL or a config whose first field is its size.
        let config = unsafe { config.as_ref() }
            .filter(|c| c.struct_size as usize >= std::mem::size_of::<ArtemisConfig>());
        let Some(config) = config else {
            set_error("no config, or one of the wrong size");
            return std::ptr::null_mut();
        };
        // SAFETY: C strings from the host.
        let (game_dir, save_dir, platform) = unsafe {
            (
                string(config.game_dir),
                string(config.save_dir),
                string(config.platform),
            )
        };
        let (Some(game_dir), Some(save_dir)) = (game_dir, save_dir) else {
            set_error("no game or save folder");
            return std::ptr::null_mut();
        };
        let config = Config {
            game_dir: PathBuf::from(game_dir),
            save_dir: PathBuf::from(save_dir),
            platform,
            fonts: FONTS.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        };
        match Session::open(&config) {
            Ok(session) => Box::into_raw(Box::new(ArtemisSession {
                platform: c_string(session.platform()),
                session,
                event: Default::default(),
            })),
            Err(error) => {
                set_error(&error);
                std::ptr::null_mut()
            }
        }
    })
    .unwrap_or(std::ptr::null_mut())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn artemis_platform(session: *const ArtemisSession) -> *const c_char {
    // SAFETY: NULL or a live session.
    unsafe { session.as_ref() }.map_or(c"".as_ptr(), |s| s.platform.as_ptr())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn artemis_screen_size(
    session: *const ArtemisSession,
    width: *mut u32,
    height: *mut u32,
) {
    // SAFETY: NULL or a live session.
    let size = unsafe { session.as_ref() }
        .and_then(|s| guard(|| s.session.screen_size()))
        .unwrap_or((0, 0));
    // SAFETY: NULL or places for the results.
    unsafe {
        if let Some(width) = width.as_mut() {
            *width = size.0;
        }
        if let Some(height) = height.as_mut() {
            *height = size.1;
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn artemis_set_surface(
    session: *mut ArtemisSession,
    metal_layer: *mut c_void,
    width_px: u32,
    height_px: u32,
) -> i32 {
    // SAFETY: see `with`.
    unsafe {
        with(session, -1, |s| {
            clear_error();
            if metal_layer.is_null() || width_px == 0 || height_px == 0 {
                set_error("no layer");
                return -1;
            }
            match s.session.set_surface(metal_layer, width_px, height_px) {
                Ok(()) => 0,
                Err(error) => {
                    set_error(&error);
                    -1
                }
            }
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn artemis_detach_surface(session: *mut ArtemisSession) {
    // SAFETY: see `with`.
    unsafe { with(session, (), |s| s.session.detach_surface()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn artemis_step(session: *mut ArtemisSession, dt_ms: u32) -> i32 {
    const RUNNING: i32 = 0;
    const ENDED: i32 = 1;
    const FAILED: i32 = 2;
    // SAFETY: see `with`.
    unsafe {
        with(session, FAILED, |s| match s.session.step(dt_ms) {
            Status::Running => RUNNING,
            Status::Ended => ENDED,
            Status::Failed => FAILED,
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn artemis_pointer(session: *mut ArtemisSession, phase: i32, x: f32, y: f32) {
    // SAFETY: see `with`.
    unsafe {
        with(session, (), |s| {
            // ARTEMIS_POINTER_*: move, left down/up, right down/up.
            let button = match phase {
                0 => None,
                1 => Some((1, true)),
                2 => Some((1, false)),
                3 => Some((2, true)),
                4 => Some((2, false)),
                _ => return,
            };
            s.session.pointer_move(x.floor() as i32, y.floor() as i32);
            if let Some((button, down)) = button {
                s.session.pointer_button(button, down);
            }
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn artemis_touch(
    session: *mut ArtemisSession,
    id: u32,
    phase: i32,
    x: f32,
    y: f32,
) {
    // SAFETY: see `with`.
    unsafe {
        with(session, (), |s| {
            if matches!(phase, TOUCH_DOWN | TOUCH_MOVE | TOUCH_UP) {
                s.session
                    .touch(id, phase, x.floor() as i32, y.floor() as i32);
            }
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn artemis_wheel(session: *mut ArtemisSession, notches: i32) {
    // SAFETY: see `with`.
    unsafe { with(session, (), |s| s.session.wheel(notches)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn artemis_key(session: *mut ArtemisSession, vk: i32, down: i32) {
    // SAFETY: see `with`.
    unsafe {
        with(session, (), |s| {
            if let Ok(vk) = u32::try_from(vk) {
                s.session.key(vk, down != 0);
            }
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn artemis_set_focused(session: *mut ArtemisSession, focused: i32) {
    // SAFETY: see `with`.
    unsafe { with(session, (), |s| s.session.set_focused(focused != 0)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn artemis_run_command(session: *mut ArtemisSession, command: i32) -> i32 {
    // SAFETY: see `with`.
    unsafe { with(session, 0, |s| i32::from(s.session.run_command(command))) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn artemis_controls(session: *mut ArtemisSession) -> u32 {
    // SAFETY: see `with`.
    unsafe { with(session, 0, |s| s.session.controls()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn artemis_next_event(
    session: *mut ArtemisSession,
    event: *mut ArtemisEvent,
) -> i32 {
    // SAFETY: see `with`; `event` is NULL or writable and starts with its size.
    unsafe {
        let Some(out) = event.as_mut() else {
            return 0;
        };
        if (out.struct_size as usize) < std::mem::size_of::<ArtemisEvent>() {
            return 0;
        }
        with(session, 0, |s| {
            let Some(next) = s.session.next_event() else {
                return 0;
            };
            s.event = [&next.title, &next.text, &next.value].map(|text| c_string(text));
            out.kind = next.kind;
            out.title = s.event[0].as_ptr();
            out.text = s.event[1].as_ptr();
            out.value = s.event[2].as_ptr();
            out.has_cancel = i32::from(next.has_cancel);
            out.has_text_field = i32::from(next.has_text_field);
            out.max_length = next.max_length;
            1
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn artemis_answer_dialog(
    session: *mut ArtemisSession,
    accepted: i32,
    text: *const c_char,
) {
    // SAFETY: see `with`; `text` is NULL or a C string.
    unsafe {
        let text = string(text).unwrap_or_default();
        with(session, (), |s| {
            s.session.answer_dialog(accepted != 0, &text)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn artemis_capture(
    session: *mut ArtemisSession,
    pixels: *mut u8,
    capacity: u64,
) -> u64 {
    // SAFETY: see `with`.
    unsafe {
        with(session, 0, |s| {
            let (width, height) = s.session.screen_size();
            let needed = u64::from(width) * u64::from(height) * 4;
            if pixels.is_null() || needed == 0 || capacity < needed {
                return 0;
            }
            // SAFETY: the host gives `capacity` writable bytes.
            let pixels = std::slice::from_raw_parts_mut(pixels, needed as usize);
            s.session.capture(pixels) as u64
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn artemis_audio(session: *mut ArtemisSession) -> *mut ArtemisAudio {
    // SAFETY: see `with`.
    unsafe {
        with(session, std::ptr::null_mut(), |s| match s.session.audio() {
            Some(output) => Box::into_raw(Box::new(ArtemisAudio(output))),
            None => {
                set_error("the session's sound is already taken");
                std::ptr::null_mut()
            }
        })
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn artemis_audio_sample_rate() -> u32 {
    SAMPLE_RATE
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn artemis_audio_render(
    audio: *mut ArtemisAudio,
    out: *mut f32,
    frames: u32,
) {
    if out.is_null() {
        return;
    }
    // SAFETY: the host gives `frames` stereo frames, and one thread at a time.
    let out = unsafe { std::slice::from_raw_parts_mut(out, frames as usize * 2) };
    // SAFETY: NULL or from artemis_audio.
    match unsafe { audio.as_mut() } {
        // No allocation on this thread, so no error message either.
        Some(audio) => {
            if catch_unwind(AssertUnwindSafe(|| audio.0.render(out))).is_err() {
                out.fill(0.0);
            }
        }
        None => out.fill(0.0),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn artemis_audio_release(audio: *mut ArtemisAudio) {
    if !audio.is_null() {
        // SAFETY: from artemis_audio, released once.
        guard(|| drop(unsafe { Box::from_raw(audio) }));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn artemis_close(session: *mut ArtemisSession) {
    if !session.is_null() {
        // SAFETY: from artemis_open, closed once.
        guard(|| drop(unsafe { Box::from_raw(session) }));
    }
}
