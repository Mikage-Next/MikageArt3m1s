// SPDX-License-Identifier: GPL-3.0-or-later
//! One running game: the core, the mixer, input and the Host's events.

use crate::audio::{Audio, AudioOutput};
use crate::log;
use art3m1s_core::ProjectConfig;
use art3m1s_core::backend::{BackendSelection, Extent2D, NativeSurface, NativeSurfaceKind};
use art3m1s_core::host::HostSession;
use art3m1s_core::host::events::{EVENT_KIND_LOG, EVENT_KIND_MEDIA, EVENT_KIND_UI};
use art3m1s_core::host_files::HostResources;
use art3m1s_core::runtime::CoreRuntime;
use serde_json::Value;
use std::collections::{HashSet, VecDeque};
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const COMMAND_AUTO: i32 = 1;
pub const COMMAND_SKIP: i32 = 2;
pub const COMMAND_QUICK_SAVE: i32 = 3;
pub const COMMAND_QUICK_LOAD: i32 = 4;
pub const COMMAND_BACKLOG: i32 = 5;
pub const COMMAND_SAVE: i32 = 6;
pub const COMMAND_LOAD: i32 = 7;

pub const CONTROL_AUTO: u32 = 1 << 0;
pub const CONTROL_SKIP: u32 = 1 << 1;
pub const CONTROL_CAN_AUTO: u32 = 1 << 8;
pub const CONTROL_CAN_SKIP: u32 = 1 << 9;
pub const CONTROL_CAN_QUICK_SAVE: u32 = 1 << 10;
pub const CONTROL_CAN_QUICK_LOAD: u32 = 1 << 11;
pub const CONTROL_CAN_BACKLOG: u32 = 1 << 12;
pub const CONTROL_CAN_SAVE: u32 = 1 << 13;
pub const CONTROL_CAN_LOAD: u32 = 1 << 14;

pub const TOUCH_DOWN: i32 = 0;
pub const TOUCH_MOVE: i32 = 1;
pub const TOUCH_UP: i32 = 2;

pub const EVENT_DIALOG: i32 = 1;
pub const EVENT_CAPTION: i32 = 2;
pub const EVENT_OPEN_URL: i32 = 3;
pub const EVENT_CLIPBOARD: i32 = 4;
pub const EVENT_VIBRATE: i32 = 5;

const VK_LBUTTON: u32 = 1;
const VK_RBUTTON: u32 = 2;
const VK_RETURN: u32 = 0x0D;

/// The game's own image button for a menu command: the story dock's names in
/// the common Artemis system scripts.
fn button_for(command: i32) -> Option<&'static str> {
    Some(match command {
        COMMAND_SKIP => "bt_skip",
        COMMAND_QUICK_SAVE => "bt_qsave",
        COMMAND_QUICK_LOAD => "bt_qload",
        COMMAND_BACKLOG => "bt_log",
        COMMAND_SAVE => "bt_save",
        COMMAND_LOAD => "bt_load",
        _ => return None,
    })
}

#[derive(Default)]
pub struct Config {
    pub game_dir: PathBuf,
    pub save_dir: PathBuf,
    /// The system.ini section; None picks android, ios or windows.
    pub platform: Option<String>,
    pub fonts: Vec<Arc<[u8]>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Running,
    Ended,
    Failed,
}

/// What the game asks of the Host (`ArtemisEvent`).
#[derive(Debug, Default, Clone)]
pub struct Event {
    pub kind: i32,
    pub title: String,
    pub text: String,
    pub value: String,
    pub has_cancel: bool,
    pub has_text_field: bool,
    pub max_length: i32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Held {
    /// A virtual key; 1 and 2 are the mouse buttons.
    Key(u32),
    Touch(u32),
    Wheel,
}

#[derive(Clone, Copy)]
enum Input {
    Move(i32, i32),
    Button(u32, bool),
    Key(u32, bool),
    Touch(u32, i32, i32, i32),
    Wheel(i32),
}

struct Tap {
    button: &'static str,
    frame: u32,
    age: u32,
    pressed: bool,
}

pub struct Session {
    /// Taken only when the session is dropped.
    runtime: Option<CoreRuntime>,
    host: HostSession,
    audio: Audio,
    platform: String,
    queue: VecDeque<Input>,
    pointer: (i32, i32),
    held: HashSet<Held>,
    /// Presses that ended a movie, so their release is not the game's.
    swallowed: HashSet<Held>,
    tap: Option<Tap>,
    events: VecDeque<Event>,
    surface: bool,
    headless_pixels: Option<Vec<u8>>,
    ended: bool,
    poisoned: bool,
    present_error: String,
}

fn mount(game_dir: &Path) -> Result<HostResources, String> {
    let mut packs: Vec<(bool, PathBuf)> = std::fs::read_dir(game_dir)
        .map_err(|error| format!("{}: {error}", game_dir.display()))?
        .flatten()
        .map(|entry| entry.path())
        .filter_map(|path| {
            let name = path.file_name()?.to_str()?.to_ascii_lowercase();
            let volume = name
                .rsplit_once(".pfs.")
                .is_some_and(|(_, n)| n.len() == 3 && n.bytes().all(|byte| byte.is_ascii_digit()));
            (!name.starts_with("._") && (name.ends_with(".pfs") || volume) && path.is_file())
                .then_some((volume, path))
        })
        .collect();
    packs.sort_by_key(|(volume, path)| {
        let root = path
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("root.pfs"));
        (!root, *volume, path.clone())
    });
    let resources = HostResources::new();
    match packs.first() {
        Some((_, pack)) => resources.mount_pfs(pack, "Shift_JIS")?,
        None => resources.mount_directory(game_dir)?,
    }
    Ok(resources)
}

const PLATFORMS: [&str; 3] = ["android", "ios", "windows"];

/// Boot steps a section of system.ini gets to prove itself. A PC release may
/// keep the sections of the engine's template without the data behind them,
/// and its boot script then fails at once.
const TRIAL_STEPS: u32 = 12;

fn section(ini: &[u8], platform: &str) -> Result<ProjectConfig, String> {
    ProjectConfig::from_system_ini_bytes(ini, platform)
        .map_err(|error| format!("system.ini: {error}"))
}

/// The sections worth booting, best first.
fn candidates(ini: &[u8], wanted: Option<&str>) -> Vec<String> {
    if let Some(platform) = wanted {
        return vec![platform.to_ascii_lowercase()];
    }
    let found: Vec<String> = PLATFORMS
        .into_iter()
        .filter(|platform| section(ini, platform).is_ok())
        .map(String::from)
        .collect();
    if found.is_empty() {
        vec!["windows".into()]
    } else {
        found
    }
}

/// The folder of another section, when the saves are there and `own` has none.
fn existing_saves(save_dir: &Path, ini: &[u8], own: &str) -> Option<String> {
    let filled = |name: &str| {
        std::fs::read_dir(save_dir.join(name)).is_ok_and(|mut files| files.next().is_some())
    };
    if filled(own) {
        return None;
    }
    PLATFORMS
        .into_iter()
        .filter_map(|platform| section(ini, platform).ok())
        .map(|config| CoreRuntime::save_folder(config.savepath.as_deref()))
        .find(|name| name != own && filled(name))
}

impl Session {
    pub fn open(config: &Config) -> Result<Self, String> {
        let resources = mount(&config.game_dir)?;
        resources.set_save_dir(Some(&config.save_dir))?;
        let ini = resources.read_file("system.ini").map_err(|error| {
            format!(
                "no system.ini in {}, packed or loose ({error})",
                config.game_dir.display()
            )
        })?;
        let platforms = candidates(&ini, config.platform.as_deref());
        for platform in platforms.iter().take(platforms.len() - 1) {
            // No lifecycle notice on the way out: a failed boot must not save.
            let mut trial = match Self::boot(config, &resources, &ini, platform) {
                Ok(session) => session,
                Err(error) => {
                    log::emit(log::WARN, &format!("[{platform}] does not load: {error}"));
                    continue;
                }
            };
            if trial.passes_trial() {
                trial.skip_failed_lua();
                return Ok(trial);
            }
            log::emit(
                log::WARN,
                &format!("[{platform}] of system.ini does not boot, trying the next section"),
            );
            trial.discard();
        }
        let platform = &platforms[platforms.len() - 1];
        let mut session = Self::boot(config, &resources, &ini, platform)?;
        session.skip_failed_lua();
        Ok(session)
    }

    fn passes_trial(&mut self) -> bool {
        for _ in 0..TRIAL_STEPS {
            let status = self.step(1);
            let errors = self.core().map_or(1, |runtime| runtime.script_errors());
            if status != Status::Running || errors > 0 {
                return false;
            }
        }
        true
    }

    fn skip_failed_lua(&mut self) {
        if let Some(runtime) = self.core() {
            runtime.host_skip_failed_lua(true);
        }
    }

    /// Ends the session without telling the game.
    fn discard(mut self) {
        self.runtime = None;
    }

    fn boot(
        config: &Config,
        resources: &HostResources,
        ini: &[u8],
        platform: &str,
    ) -> Result<Self, String> {
        let project = section(ini, platform)?;
        let own = CoreRuntime::save_folder(project.savepath.as_deref());
        let saves = existing_saves(&config.save_dir, ini, &own);
        let audio = Audio::new(resources.clone())?;
        let mut runtime = CoreRuntime::create_isolated(
            project.stage_width,
            project.stage_height,
            BackendSelection::PlatformDefault,
            resources.clone(),
        )?;
        let host = runtime
            .host_session()
            .ok_or("the runtime has no session")?
            .clone();
        host.set_debug(log::enabled(log::DEBUG));
        host.set_fallback_fonts(config.fonts.clone());
        runtime.set_runtime_media_enabled(true);
        if let Some(name) = saves {
            log::emit(log::INFO, &format!("using the saves in {name}/"));
            runtime.host_set_savepath(name);
        }
        let loaded = runtime.load_project_bytes(ini, platform);
        let mut session = Self {
            runtime: Some(runtime),
            host,
            audio,
            platform: platform.to_string(),
            queue: VecDeque::new(),
            pointer: (0, 0),
            held: HashSet::new(),
            swallowed: HashSet::new(),
            tap: None,
            events: VecDeque::new(),
            surface: false,
            headless_pixels: None,
            ended: false,
            poisoned: false,
            present_error: String::new(),
        };
        session.pump();
        loaded?;
        Ok(session)
    }

    /// The core, unless a panic left it unusable.
    fn core(&mut self) -> Option<&mut CoreRuntime> {
        if self.poisoned {
            None
        } else {
            self.runtime.as_mut()
        }
    }

    /// After a panic: nothing calls into the core any more.
    pub fn poison(&mut self) {
        self.poisoned = true;
    }

    pub fn platform(&self) -> &str {
        &self.platform
    }

    pub fn screen_size(&self) -> (u32, u32) {
        self.runtime.as_ref().map_or((0, 0), |runtime| {
            (runtime.stage_width(), runtime.stage_height())
        })
    }

    /// `metal_layer` is a CAMetalLayer that outlives the session or the next
    /// [`Self::detach_surface`].
    pub fn set_surface(
        &mut self,
        metal_layer: *mut c_void,
        width: u32,
        height: u32,
    ) -> Result<(), String> {
        let runtime = self.core().ok_or("the session failed")?;
        let result = runtime.set_native_surface(NativeSurface {
            kind: NativeSurfaceKind::AppleMetalLayer,
            handle: metal_layer,
            extent: Extent2D::new(width, height),
        });
        self.surface = result.is_ok();
        self.pump();
        result
    }

    pub fn detach_surface(&mut self) {
        if let Some(runtime) = self.core() {
            runtime.clear_native_surface();
        }
        self.surface = false;
    }

    /// Without a surface, draw every step anyway, as a device would.
    pub fn set_headless_render(&mut self, enabled: bool) {
        let (width, height) = self.screen_size();
        self.headless_pixels = enabled.then(|| vec![0; width as usize * height as usize * 4]);
    }

    pub fn step(&mut self, dt_ms: u32) -> Status {
        if self.poisoned {
            return Status::Failed;
        }
        if self.ended {
            return Status::Ended;
        }
        if self.tap.is_some() {
            self.apply_tap();
        } else {
            self.apply_input();
        }
        let surface = self.surface;
        let Some(runtime) = self.runtime.as_mut() else {
            return Status::Failed;
        };
        let dt = u64::from(dt_ms);
        if surface {
            match runtime.advance_and_present(dt) {
                Ok(_) => self.present_error.clear(),
                Err(error) => {
                    // Once per distinct error, not sixty times a second.
                    if error != self.present_error {
                        log::emit(log::ERROR, &format!("present: {error}"));
                        self.present_error = error;
                    }
                }
            }
        } else if let Some(pixels) = self.headless_pixels.as_mut() {
            runtime.advance_and_render_into(dt, pixels);
        } else {
            runtime.advance_without_render(dt);
        }
        self.pump();
        let finished = self.audio.finished();
        if let Some(runtime) = self.runtime.as_mut() {
            for id in finished {
                runtime.notify_sound_finished(id.as_deref());
            }
            self.ended = runtime.is_exit_requested();
        }
        if self.ended {
            Status::Ended
        } else {
            Status::Running
        }
    }

    /// Empties the session's event queue, which drops old entries when full.
    fn pump(&mut self) {
        let mut buffer = Vec::new();
        loop {
            let size = self.host.events().queued_bytes();
            if size == 0 {
                break;
            }
            buffer.resize(size, 0);
            let (written, count) = self.host.events().poll_events(&mut buffer);
            if count == 0 {
                break;
            }
            let mut rest = &buffer[..written];
            while rest.len() >= 24 {
                let word = |at: usize| u32::from_le_bytes(rest[at..at + 4].try_into().unwrap());
                let (kind, length, level) = (word(4), word(16) as usize, word(20));
                let (payload, next) = rest[24..].split_at(length.min(rest.len() - 24));
                rest = next;
                self.route(kind, level, payload);
            }
        }
    }

    fn route(&mut self, kind: u32, level: u32, payload: &[u8]) {
        if kind == EVENT_KIND_LOG {
            let level = match level as u8 {
                b'E' => log::ERROR,
                b'W' => log::WARN,
                b'I' => log::INFO,
                _ => log::DEBUG,
            };
            log::emit(level, &String::from_utf8_lossy(payload));
            return;
        }
        let Ok(envelope) = serde_json::from_slice::<Value>(payload) else {
            return;
        };
        let name = envelope["kind"].as_str().unwrap_or_default();
        let data = &envelope["payload"];
        if kind == EVENT_KIND_MEDIA {
            self.media(name, data);
        } else if kind == EVENT_KIND_UI {
            self.ui(name, data);
        }
    }

    fn media(&mut self, kind: &str, data: &Value) {
        if kind == "video_play" {
            // The core plays movies itself; this one it could not open.
            log::emit(log::WARN, &format!("movie skipped: {}", data["file"]));
            if let Some(runtime) = self.core() {
                runtime.notify_video_finished(data["id"].as_str());
            }
        } else if !self.audio.command(kind, data) {
            log::emit(log::DEBUG, &format!("media command ignored: {kind}"));
        }
    }

    fn ui(&mut self, kind: &str, data: &Value) {
        let text = |field: &str| data[field].as_str().unwrap_or_default().to_string();
        let number =
            |field: &str| data[field].as_i64().unwrap_or(0).clamp(0, i32::MAX.into()) as i32;
        let event = match kind {
            "dialog_show" => Event {
                kind: EVENT_DIALOG,
                title: text("title"),
                text: text("message"),
                value: text("initialText"),
                has_cancel: data["hasCancel"].as_bool().unwrap_or(false),
                has_text_field: data["textfield"].as_bool().unwrap_or(false),
                max_length: number("textfieldSize"),
            },
            "caption" => Event {
                kind: EVENT_CAPTION,
                text: text("data"),
                ..Default::default()
            },
            "openbrowser" => Event {
                kind: EVENT_OPEN_URL,
                text: text("url"),
                ..Default::default()
            },
            "write_clipboard" => Event {
                kind: EVENT_CLIPBOARD,
                text: text("string"),
                ..Default::default()
            },
            "vibrate" => Event {
                kind: EVENT_VIBRATE,
                max_length: number("time"),
                ..Default::default()
            },
            // Games get no network.
            "http_request" => {
                if let Some(runtime) = self.core() {
                    runtime.submit_http_result(0, &[]);
                }
                return;
            }
            "purchase" => {
                if let (Some(runtime), Some(name)) = (self.core(), data["varname"].as_str()) {
                    runtime.set_string_variable(name, "-1");
                }
                return;
            }
            _ => {
                log::emit(log::DEBUG, &format!("host request ignored: {kind}"));
                return;
            }
        };
        self.events.push_back(event);
    }

    pub fn next_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    pub fn answer_dialog(&mut self, accepted: bool, text: &str) {
        if let Some(runtime) = self.core() {
            runtime.submit_dialog_response(accepted, Some(text));
        }
    }

    pub fn pointer_move(&mut self, x: i32, y: i32) {
        self.queue.push_back(Input::Move(x, y));
    }

    /// Button 1 (left) or 2 (right).
    pub fn pointer_button(&mut self, button: u32, down: bool) {
        self.queue.push_back(Input::Button(button, down));
    }

    pub fn touch(&mut self, id: u32, phase: i32, x: i32, y: i32) {
        self.queue.push_back(Input::Touch(id, phase, x, y));
    }

    pub fn wheel(&mut self, notches: i32) {
        if notches != 0 {
            self.queue.push_back(Input::Wheel(notches));
        }
    }

    pub fn key(&mut self, vk: u32, down: bool) {
        self.queue.push_back(Input::Key(vk, down));
    }

    /// The core only sees the edges of one frame, so each step takes at most one
    /// press or release of the same button, key or finger, and nothing moves
    /// after it. The rest waits for the next step.
    fn apply_input(&mut self) {
        let Some(runtime) = self.runtime.as_mut().filter(|_| !self.poisoned) else {
            return;
        };
        let mut changed = HashSet::new();
        let mut movie_ended = false;
        while let Some(&input) = self.queue.front() {
            let (slot, down) = match input {
                Input::Move(x, y) => {
                    if !changed.is_empty() && (x, y) != self.pointer {
                        break;
                    }
                    self.pointer = (x, y);
                    runtime.feed_mouse(x, y);
                    self.queue.pop_front();
                    continue;
                }
                Input::Button(key, down) | Input::Key(key, down) => (Held::Key(key), down),
                Input::Touch(id, TOUCH_MOVE, x, y) => {
                    if changed.contains(&Held::Touch(id)) {
                        break;
                    }
                    if !self.swallowed.contains(&Held::Touch(id)) {
                        runtime.feed_touch(id, TOUCH_MOVE as u8, x, y);
                    }
                    self.queue.pop_front();
                    continue;
                }
                Input::Touch(id, phase, ..) => (Held::Touch(id), phase == TOUCH_DOWN),
                Input::Wheel(_) => (Held::Wheel, true),
            };
            if !changed.insert(slot) {
                break;
            }
            self.queue.pop_front();
            if !down && self.swallowed.remove(&slot) {
                continue;
            }
            let skippable = runtime.fullscreen_video() == Some(true);
            if down {
                match slot {
                    Held::Key(VK_LBUTTON | VK_RETURN) if skippable => {
                        runtime.notify_video_finished(None);
                        movie_ended = true;
                        self.swallowed.insert(slot);
                        continue;
                    }
                    Held::Touch(_) if skippable || movie_ended => {
                        self.swallowed.insert(slot);
                        continue;
                    }
                    _ => {}
                }
            }
            match input {
                Input::Button(button, down) => runtime.feed_mouse_button(button, down),
                Input::Key(vk, true) => runtime.feed_key_down(vk),
                Input::Key(vk, false) => runtime.feed_key_up(vk),
                Input::Touch(id, phase, x, y) => runtime.feed_touch(id, phase as u8, x, y),
                Input::Wheel(notches) => runtime.feed_wheel(f64::from(notches)),
                Input::Move(..) => {}
            }
            if slot != Held::Wheel {
                if down {
                    self.held.insert(slot);
                } else {
                    self.held.remove(&slot);
                }
            }
        }
    }

    /// A tap as a finger makes it: the pointer rests on the button for a few
    /// frames (rollover, which button scripts key on), then presses and
    /// releases. The button is found again each frame and the press waits until
    /// nothing covers it; a tap that can't reach it in a second is dropped.
    fn apply_tap(&mut self) {
        const HOVER_FRAMES: u32 = 8;
        const GIVE_UP_FRAMES: u32 = 60;
        let Some(mut tap) = self.tap.take() else {
            return;
        };
        let Some(runtime) = self.core() else {
            return;
        };
        tap.age += 1;
        let target = runtime
            .button_center(tap.button)
            .filter(|_| tap.age <= GIVE_UP_FRAMES);
        let Some((x, y, reachable)) = target else {
            if tap.pressed {
                runtime.feed_mouse_button(VK_LBUTTON, false);
            } else {
                log::emit(log::WARN, &format!("tap on {} dropped", tap.button));
            }
            return;
        };
        runtime.feed_mouse(x, y);
        if !tap.pressed && !reachable && tap.frame <= HOVER_FRAMES {
            tap.frame = 0;
        } else {
            let frame = tap.frame;
            tap.frame += 1;
            if frame == HOVER_FRAMES {
                runtime.feed_mouse_button(VK_LBUTTON, true);
                tap.pressed = true;
            } else if frame >= HOVER_FRAMES + 2 {
                runtime.feed_mouse_button(VK_LBUTTON, false);
                return;
            }
        }
        self.pointer = (x, y);
        self.tap = Some(tap);
    }

    fn tap_button(&mut self, button: &'static str) -> bool {
        let found = self
            .core()
            .is_some_and(|runtime| runtime.button_center(button).is_some());
        if found {
            self.release_tap();
            self.tap = Some(Tap {
                button,
                frame: 0,
                age: 0,
                pressed: false,
            });
        }
        found
    }

    fn release_tap(&mut self) {
        if self.tap.take().is_some_and(|tap| tap.pressed)
            && let Some(runtime) = self.core()
        {
            runtime.feed_mouse_button(VK_LBUTTON, false);
        }
    }

    /// Runs one of the game menu's commands; false when the game has no way to
    /// do it now.
    pub fn run_command(&mut self, command: i32) -> bool {
        if self.ended {
            return false;
        }
        let Some(runtime) = self.core() else {
            return false;
        };
        if command == COMMAND_AUTO {
            let allowed = runtime.automode_allowed();
            if allowed {
                runtime.host_set_automode(!runtime.automode_active());
            }
            return allowed;
        }
        if command == COMMAND_SKIP && runtime.skip_enabled() {
            runtime.host_set_skip(false);
            return true;
        }
        // The game's own button, so its script applies its rules (a skip that
        // refuses unread text) and opens its own screens.
        if button_for(command).is_some_and(|button| self.tap_button(button)) {
            return true;
        }
        let Some(runtime) = self.core() else {
            return false;
        };
        match command {
            COMMAND_SKIP if runtime.skip_allowed() => runtime.host_set_skip(true),
            COMMAND_BACKLOG if runtime.has_backlog_handler() => runtime.host_open_backlog(),
            _ => return false,
        }
        true
    }

    pub fn controls(&mut self) -> u32 {
        if self.ended {
            return 0;
        }
        let Some(runtime) = self.core() else {
            return 0;
        };
        let mut controls = 0;
        let mut set = |bit: u32, on: bool| {
            if on {
                controls |= bit;
            }
        };
        set(CONTROL_AUTO, runtime.automode_active());
        set(CONTROL_SKIP, runtime.skip_enabled());
        set(CONTROL_CAN_AUTO, runtime.automode_allowed());
        set(CONTROL_CAN_SKIP, runtime.skip_allowed());
        set(CONTROL_CAN_QUICK_SAVE, runtime.has_button("bt_qsave"));
        set(CONTROL_CAN_QUICK_LOAD, runtime.has_button("bt_qload"));
        set(
            CONTROL_CAN_BACKLOG,
            runtime.has_backlog_handler() || runtime.has_button("bt_log"),
        );
        set(CONTROL_CAN_SAVE, runtime.has_button("bt_save"));
        set(CONTROL_CAN_LOAD, runtime.has_button("bt_load"));
        controls
    }

    pub fn set_focused(&mut self, focused: bool) {
        if !focused {
            self.queue.clear();
            self.swallowed.clear();
            self.release_tap();
        }
        let (x, y) = self.pointer;
        let held = if focused {
            HashSet::new()
        } else {
            std::mem::take(&mut self.held)
        };
        let Some(runtime) = self.core() else {
            return;
        };
        for slot in held {
            match slot {
                Held::Key(key @ (VK_LBUTTON | VK_RBUTTON)) => {
                    runtime.feed_mouse_button(key, false);
                    runtime.feed_key_up(key);
                }
                Held::Key(key) => runtime.feed_key_up(key),
                Held::Touch(id) => runtime.feed_touch(id, TOUCH_UP as u8, x, y),
                Held::Wheel => {}
            }
        }
        runtime.notify_lifecycle(if focused { 2 } else { 1 });
        self.pump();
    }

    /// The picture at the game's resolution, top-down opaque RGBA8. Returns the
    /// bytes written, 0 when `pixels` is too small.
    pub fn capture(&mut self, pixels: &mut [u8]) -> usize {
        let redraw = !self.surface && self.headless_pixels.is_none();
        let Some(runtime) = self.core() else {
            return 0;
        };
        let written = runtime.capture_stage(pixels, redraw);
        for pixel in pixels[..written].chunks_exact_mut(4) {
            pixel[3] = 255;
        }
        written
    }

    /// The reading end of the mixer, once.
    pub fn audio(&mut self) -> Option<AudioOutput> {
        self.audio.take_output()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.poisoned {
            let closed = catch_unwind(AssertUnwindSafe(|| {
                if let Some(runtime) = self.runtime.as_mut() {
                    runtime.notify_lifecycle(0);
                }
                self.pump();
            }));
            self.poisoned = closed.is_err();
        }
        if self.poisoned {
            // Dropping would call into a core that a panic left half-changed.
            std::mem::forget(self.runtime.take());
        }
    }
}
