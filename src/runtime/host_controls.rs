// SPDX-License-Identifier: GPL-3.0-or-later
//! What an app host needs beyond the C interface of this crate: an isolated
//! session, the state of the game's controls and its own menu buttons.

use super::CoreRuntime;
use crate::backend::BackendSelection;
use crate::compositor::Layer;
use crate::compositor::build::resolved_props;
use crate::host_files::HostResources;
use glam::{Affine2, Vec2};

impl CoreRuntime {
    /// Like [`CoreRuntime::create`], with its own event queue and only the
    /// given resources.
    pub fn create_isolated(
        width: u32,
        height: u32,
        backend: BackendSelection,
        resources: HostResources,
    ) -> Result<Self, String> {
        let gpu = crate::backend::create_backend(backend, width, height)?;
        Self::with_host_backend(width, height, resources, gpu)
    }

    /// The save folder a SAVEPATH of system.ini stands for.
    pub fn save_folder(savepath: Option<&str>) -> String {
        crate::save::sanitize_savepath(savepath)
    }

    /// The folder below the save directory; call before loading the project.
    pub fn host_set_savepath(&mut self, savepath: String) {
        self.savepath_override = Some(savepath);
    }

    pub fn script_errors(&self) -> u32 {
        self.script_errors
    }

    pub fn host_skip_failed_lua(&mut self, enabled: bool) {
        self.skip_failed_lua = enabled;
    }

    pub fn automode_allowed(&self) -> bool {
        self.control.automode_allowed
    }

    pub fn automode_active(&self) -> bool {
        self.control.automode_active()
    }

    pub fn skip_allowed(&self) -> bool {
        self.control.skip_allowed
    }

    /// Skip switched on by command, not the held skip key.
    pub fn skip_enabled(&self) -> bool {
        self.control.command_skip_effective()
    }

    pub fn host_set_automode(&mut self, enabled: bool) {
        let _host_scope = self.host.enter();
        self.set_automode_mode(enabled);
    }

    pub fn host_set_skip(&mut self, enabled: bool) {
        let _host_scope = self.host.enter();
        self.set_skip_mode(enabled);
    }

    /// Whether the game registered a way into its backlog.
    pub fn has_backlog_handler(&self) -> bool {
        self.compositor.get_input_handler("backlogin", "").is_some()
    }

    pub fn host_open_backlog(&mut self) {
        let _host_scope = self.host.enter();
        self.apply_exec_command("backlog", None);
    }

    /// Some(skippable) while a fullscreen video plays.
    pub fn fullscreen_video(&self) -> Option<bool> {
        self.video
            .video_state()
            .fullscreen_video
            .as_ref()
            .map(|video| video.skippable)
    }

    /// Whether a layer shows an image with this file stem.
    pub fn has_button(&self, image: &str) -> bool {
        self.compositor
            .scene()
            .all_layers()
            .any(|layer| shows_image(layer, image))
    }

    /// The centre of the game's own button, found by its image's file stem, and
    /// whether the pointer there reaches it. Shown copies win over hidden ones.
    pub fn button_center(&mut self, image: &str) -> Option<(i32, i32, bool)> {
        let _host_scope = self.host.enter();
        let (found, world) = self.find_button(image)?;
        self.gpu.begin_access();
        let result = self.button_center_of(&found, world);
        self.gpu.end_access();
        result
    }

    fn find_button(&self, image: &str) -> Option<(String, Affine2)> {
        let scene = self.compositor.scene();
        let now = self.compositor.clock_ms();
        let root = scene.root_props().local_transform();
        let mut pending: Vec<(String, Affine2)> = scene
            .roots()
            .into_iter()
            .rev()
            .map(|id| (id, root))
            .collect();
        let mut hidden = None;
        // Draw order: a layer before its children.
        while let Some((id, parent)) = pending.pop() {
            let Some(layer) = scene.get(&id) else {
                continue;
            };
            let world = parent * resolved_props(layer, now).local_transform();
            pending.extend(
                scene
                    .children(&id)
                    .into_iter()
                    .rev()
                    .map(|child| (child, world)),
            );
            if !shows_image(layer, image) {
                continue;
            }
            if scene.is_effectively_visible(&id) {
                return Some((id, world));
            }
            hidden.get_or_insert((id, world));
        }
        hidden
    }

    fn button_center_of(&mut self, id: &str, world: Affine2) -> Option<(i32, i32, bool)> {
        let layer = self.compositor.scene().get(id)?;
        let props = resolved_props(layer, self.compositor.clock_ms());
        // The hit test's size precedence: box, clip, texture.
        let (width, height) = match (props.width, props.height, props.clip_rect()) {
            (Some(width), Some(height), _) => (width, height),
            (_, _, Some(clip)) => (clip[2], clip[3]),
            _ => {
                let scale = self.compositor.stage_scale();
                let (_, info) = self.gpu.resolve(layer.file.as_deref()?)?;
                (info.width as f32 / scale, info.height as f32 / scale)
            }
        };
        if width <= 0.0 || height <= 0.0 {
            return None;
        }
        let centre = world.transform_point2(Vec2::new(width / 2.0, height / 2.0));
        let (x, y) = (centre.x as i32, centre.y as i32);
        let reachable = self
            .compositor
            .hit_test_all(x as f32, y as f32, &mut *self.gpu)
            .first()
            .is_some_and(|top| {
                id == top
                    || id
                        .strip_prefix(top.as_str())
                        .is_some_and(|rest| rest.starts_with('.'))
            });
        Some((x, y, reachable))
    }

    /// The current picture at stage size, without advancing the game. With
    /// `redraw` (no surface to present to) the scene is drawn first.
    pub fn capture_stage(&mut self, pixels: &mut [u8], redraw: bool) -> usize {
        let _host_scope = self.host.enter();
        if pixels.len() < self.pixel_buffer_size() {
            return 0;
        }
        self.gpu.begin_access();
        if redraw {
            self.render_current_frame(&mut crate::profiler::FrameProfile::default());
            self.frame_visual_dirty = false;
        }
        let written = self.read_current_frame_into(pixels);
        self.gpu.end_access();
        written
    }
}

fn shows_image(layer: &Layer, image: &str) -> bool {
    layer.file.as_deref().is_some_and(|file| {
        let name = file.rsplit(['/', '\\', ':']).next().unwrap_or(file);
        let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
        stem.eq_ignore_ascii_case(image)
    })
}
