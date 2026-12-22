// SPDX-License-Identifier: GPL-3.0-or-later
//! The Host's log callback.

use std::ffi::{CString, c_char, c_void};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering};

/// `artemis_log_callback`.
pub type Callback = unsafe extern "C" fn(i32, *const c_char, *mut c_void);

pub const ERROR: i32 = 1;
pub const WARN: i32 = 2;
pub const INFO: i32 = 3;
pub const DEBUG: i32 = 4;

#[derive(Clone, Copy)]
struct Sink {
    callback: Callback,
    context: *mut c_void,
}

// SAFETY: the header says the callback can come from any thread.
unsafe impl Send for Sink {}

static SINK: Mutex<Option<Sink>> = Mutex::new(None);
static MAX_LEVEL: AtomicI32 = AtomicI32::new(0);

pub fn set(callback: Option<Callback>, context: *mut c_void, max_level: i32) {
    *SINK.lock().unwrap_or_else(|e| e.into_inner()) =
        callback.map(|callback| Sink { callback, context });
    let level = if callback.is_some() { max_level } else { 0 };
    MAX_LEVEL.store(level, Ordering::Relaxed);
}

pub(crate) fn enabled(level: i32) -> bool {
    level <= MAX_LEVEL.load(Ordering::Relaxed)
}

pub fn emit(level: i32, message: &str) {
    if !enabled(level) {
        return;
    }
    let Some(sink) = *SINK.lock().unwrap_or_else(|e| e.into_inner()) else {
        return;
    };
    if let Ok(message) = CString::new(message.replace('\0', " ")) {
        // SAFETY: the callback and context were given together.
        unsafe { (sink.callback)(level, message.as_ptr(), sink.context) };
    }
}
