use asb_interpreter::EmoteLayerCommand;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use super::CoreRuntime;
use crate::artemis_emote::{ArtemisEmoteLayer, AtlasSource, EmoteAtlas};
use crate::host_files::HostResources;
use crate::render_pipeline::draw::{LayerContent, TextureId, TextureInfo, TextureProvider};

pub(super) type SharedEmoteState = Arc<Mutex<EmoteState>>;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct EmoteProfileStats {
    pub worker_eval_ns: u64,
    pub scene_clone_ns: u64,
    pub draw_build_ns: u64,
    pub mesh_build_ns: u64,
    pub worker_updates: u64,
    pub worker_input_frames: u64,
    pub worker_dropped_scenes: u64,
    pub sprites: u64,
    pub mesh_sprites: u64,
    pub mesh_vertices: u64,
}

pub(super) struct EmoteState {
    layers: BTreeMap<String, LayerSlots>,
    next_generation: u64,
}

impl Default for EmoteState {
    fn default() -> Self {
        Self {
            layers: BTreeMap::new(),
            next_generation: 0,
        }
    }
}

#[derive(Default)]
struct LayerSlots {
    active: Option<EmoteInstance>,
    pending: Option<EmoteInstance>,
    attach_to_scene: bool,
}

struct EmoteInstance {
    playback: ArtemisEmoteLayer,
    textures: Vec<EmoteTextureState>,
    resources: HostResources,
    #[cfg(any(
        target_os = "android",
        target_os = "ios",
        all(target_os = "macos", target_arch = "aarch64")
    ))]
    astc_encoder: Option<crate::platform::mobile_astc::AstcEncoder>,
}

struct EmoteTextureState {
    name: String,
    gpu: Option<(TextureId, TextureInfo)>,
    source: Option<EmoteAtlas>,
}

impl EmoteState {
    pub(super) fn profile_memory(&self) -> (usize, u64) {
        let mut instances = 0usize;
        let mut source_bytes = 0u64;
        for slots in self.layers.values() {
            for instance in [&slots.active, &slots.pending].into_iter().flatten() {
                instances += 1;
                source_bytes = source_bytes.saturating_add(instance.source_bytes());
            }
        }
        (instances, source_bytes)
    }

    /// 内置 E-Mote 不做耗时采样；保留接口供运行时 profiler 调用。
    pub(super) fn set_profile_enabled(&mut self, _enabled: bool) {}

    /// Eluna 后端移除后 E-Mote 不再产出细分耗时，快照字段保持为 0。
    pub(super) fn take_profile_stats(&self) -> EmoteProfileStats {
        EmoteProfileStats::default()
    }

    pub fn create_layer(
        &mut self,
        id: &str,
        files: Vec<(String, Vec<u8>)>,
        width: u32,
        height: u32,
        resources: HostResources,
    ) -> Result<bool, String> {
        self.next_generation = self.next_generation.wrapping_add(1);
        let generation = self.next_generation;
        let instance = EmoteInstance::new(generation, &files, width, height, resources)?;
        let slots = self.layers.entry(id.to_string()).or_default();
        slots.attach_to_scene = true;
        if slots.active.is_none() {
            slots.active = Some(instance);
            Ok(false)
        } else {
            slots.pending = Some(instance);
            Ok(true)
        }
    }

    pub fn get_layer(&mut self, id: &str, next: bool) -> Option<bool> {
        let slots = self.layers.get_mut(id)?;
        if next && slots.pending.is_some() {
            slots.active = slots.pending.take();
        }
        if slots.active.is_some() {
            Some(false)
        } else if slots.pending.is_some() {
            Some(true)
        } else {
            None
        }
    }

    pub fn command(
        &mut self,
        id: &str,
        next: bool,
        command: EmoteLayerCommand,
    ) -> Result<(), String> {
        let slots = self
            .layers
            .get_mut(id)
            .ok_or_else(|| format!("unknown E-Mote layer {id}"))?;
        let instance = if next {
            slots.pending.as_mut()
        } else {
            slots.active.as_mut()
        }
        .ok_or_else(|| {
            format!(
                "E-Mote layer {id} has no {} instance",
                if next { "pending" } else { "active" }
            )
        })?;

        instance.playback.command(command);
        Ok(())
    }

    pub fn advance(&mut self, delta_ms: u64) -> bool {
        let frames = delta_ms as f32 * 60.0 / 1000.0;
        let mut changed = false;
        for slots in self.layers.values_mut() {
            for instance in [&mut slots.active, &mut slots.pending]
                .into_iter()
                .flatten()
            {
                changed |= instance.playback.advance(frames);
            }
        }
        changed
    }

    pub fn take_scene_attachments(&mut self) -> Vec<String> {
        self.layers
            .iter_mut()
            .filter_map(|(id, slots)| {
                std::mem::take(&mut slots.attach_to_scene).then(|| id.clone())
            })
            .collect()
    }

    pub fn retain_scene_layers(&mut self, scene_ids: &HashSet<String>) {
        self.layers.retain(|id, _| scene_ids.contains(id));
    }

    pub fn clear(&mut self) -> usize {
        let count = self.layers.len();
        self.layers.clear();
        count
    }

    pub fn build_commands(
        &mut self,
        provider: &mut dyn TextureProvider,
    ) -> (HashMap<String, LayerContent>, HashSet<String>) {
        let mut commands = HashMap::new();
        let mut retained = HashSet::new();
        for (layer_id, slots) in &mut self.layers {
            let Some(instance) = slots.pending.as_mut().or(slots.active.as_mut()) else {
                continue;
            };
            match instance.build_commands(provider, &mut retained) {
                Ok(draws) if !draws.commands.is_empty() => {
                    commands.insert(layer_id.clone(), draws);
                }
                Ok(_) => {}
                Err(error) => {
                    crate::core_debug!("[E-Mote] layer {layer_id} render failed: {error}");
                }
            }
        }
        (commands, retained)
    }
}

impl EmoteInstance {
    fn new(
        generation: u64,
        files: &[(String, Vec<u8>)],
        width: u32,
        height: u32,
        resources: HostResources,
    ) -> Result<Self, String> {
        let bytes = files
            .iter()
            .map(|(_, bytes)| &bytes[..])
            .collect::<Vec<_>>();
        let (playback, atlases) =
            ArtemisEmoteLayer::load(&bytes, width, height).map_err(|error| {
                let paths = files.iter().map(|(path, _)| &path[..]).collect::<Vec<_>>();
                format!("failed to load E-Mote model {}: {error}", paths.join(", "))
            })?;
        let textures = atlases
            .into_iter()
            .enumerate()
            .map(|(index, atlas)| EmoteTextureState {
                name: format!(":emote/{generation}/{index}"),
                gpu: None,
                source: Some(atlas),
            })
            .collect();
        Ok(Self {
            playback,
            textures,
            resources,
            #[cfg(any(
                target_os = "android",
                target_os = "ios",
                all(target_os = "macos", target_arch = "aarch64")
            ))]
            astc_encoder: None,
        })
    }

    fn source_bytes(&self) -> u64 {
        self.textures
            .iter()
            .filter_map(|texture| texture.source.as_ref())
            .map(|atlas| atlas.source.as_bytes().len() as u64)
            .sum()
    }
}

impl EmoteInstance {
    fn build_commands(
        &mut self,
        provider: &mut dyn TextureProvider,
        retained: &mut HashSet<String>,
    ) -> Result<LayerContent, String> {
        let mut released = 0;
        for index in 0..self.textures.len() {
            retained.insert(self.textures[index].name.clone());
            if self.textures[index].gpu.is_some() {
                continue;
            }
            let Some(atlas) = self.textures[index].source.take() else {
                return Err(format!("E-Mote atlas {index} was evicted from the GPU"));
            };
            let name = self.textures[index].name.clone();
            let gpu = self.upload(provider, &name, &atlas);
            // Pixels which are on the GPU are not needed any more.
            if matches!(gpu, Ok(Some(_))) {
                released += atlas.source.as_bytes().len();
            } else {
                self.textures[index].source = Some(atlas);
            }
            self.textures[index].gpu = gpu?;
        }
        if released != 0 {
            #[cfg(any(
                target_os = "android",
                target_os = "ios",
                all(target_os = "macos", target_arch = "aarch64")
            ))]
            {
                self.astc_encoder = None;
            }
            crate::core_info!(
                "[E-Mote] released {:.1} MiB texture source after GPU upload",
                released as f64 / (1024.0 * 1024.0)
            );
        }
        let textures = self.textures.iter().map(|t| t.gpu).collect::<Vec<_>>();
        self.playback.content(&textures)
    }

    fn upload(
        &mut self,
        provider: &mut dyn TextureProvider,
        name: &str,
        atlas: &EmoteAtlas,
    ) -> Result<Option<(TextureId, TextureInfo)>, String> {
        let (width, height) = (atlas.width, atlas.height);
        if let AtlasSource::Bc3(blocks) = &atlas.source
            && let Some(gpu) = provider.upload_dxt5_render_only(name, width, height, blocks)
        {
            return Ok(Some(gpu));
        }
        #[cfg(any(
            target_os = "android",
            target_os = "ios",
            all(target_os = "macos", target_arch = "aarch64")
        ))]
        if provider.supports_astc_4x4()
            && let Some(gpu) = self.upload_astc(provider, name, atlas)?
        {
            return Ok(Some(gpu));
        }
        Ok(provider.upload_rgba_render_only(name, width, height, &atlas.to_rgba()?))
    }

    /// Uploads the atlas as ASTC, from the cache of earlier runs if possible.
    #[cfg(any(
        target_os = "android",
        target_os = "ios",
        all(target_os = "macos", target_arch = "aarch64")
    ))]
    fn upload_astc(
        &mut self,
        provider: &mut dyn TextureProvider,
        name: &str,
        atlas: &EmoteAtlas,
    ) -> Result<Option<(TextureId, TextureInfo)>, String> {
        let (width, height) = (atlas.width, atlas.height);
        let cache_path = astc_cache_path(atlas.source.as_bytes(), width, height);
        if let Ok(cached) = self.resources.read_file(&cache_path)
            && crate::platform::mobile_astc::astc_4x4_len(width, height) == Some(cached.len())
            && let Some(gpu) = provider.upload_astc_4x4_render_only(name, width, height, &cached)
        {
            return Ok(Some(gpu));
        }
        if self.astc_encoder.is_none() {
            match crate::platform::mobile_astc::AstcEncoder::new() {
                Ok(encoder) => self.astc_encoder = Some(encoder),
                Err(error) => {
                    crate::core_warn!("[E-Mote] ASTC encoder unavailable: {error}");
                }
            }
        }
        let Some(encoder) = self.astc_encoder.as_mut() else {
            return Ok(None);
        };
        let astc = match encoder.encode_rgba8(width, height, &atlas.to_rgba()?) {
            Ok(astc) => astc,
            Err(error) => {
                crate::core_warn!("[E-Mote] ASTC encode failed for {name}: {error}");
                return Ok(None);
            }
        };
        if let Err(error) = self.resources.write(&cache_path, &astc) {
            crate::core_debug!("[E-Mote] ASTC cache write failed {cache_path}: {error}");
        }
        Ok(provider.upload_astc_4x4_render_only(name, width, height, &astc))
    }
}

#[cfg(any(
    target_os = "android",
    target_os = "ios",
    all(target_os = "macos", target_arch = "aarch64")
))]
fn astc_cache_path(compressed: &[u8], width: u32, height: u32) -> String {
    let hash = compressed
        .iter()
        .fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x1000_0000_01b3)
        });
    format!("cache/emote/astc4x4/{hash:016x}-{width}x{height}.bin")
}

impl CoreRuntime {
    pub(super) fn clear_emote_state(&mut self, reason: &str) {
        let layers = self.emote.lock().unwrap().clear();
        self.gpu.begin_access();
        let textures = self.gpu.evict_texture_prefix(":emote/");
        self.gpu.end_access();
        if layers != 0 || textures != 0 {
            crate::core_info!(
                "[E-Mote] cleared {layers} layer(s) and {textures} GPU texture(s): {reason}"
            );
        }
        self.last_submitted_frame = None;
    }

    pub(super) fn sync_emote_scene(&mut self) {
        let attachments = self.emote.lock().unwrap().take_scene_attachments();
        for id in attachments {
            self.compositor.ensure_layer(&id);
        }
        let scene_ids = self
            .compositor
            .scene()
            .iter_ids()
            .into_iter()
            .collect::<HashSet<_>>();
        self.emote.lock().unwrap().retain_scene_layers(&scene_ids);
    }

    pub(super) fn build_emote_commands(
        &mut self,
    ) -> (HashMap<String, LayerContent>, HashSet<String>) {
        self.emote.lock().unwrap().build_commands(&mut *self.gpu)
    }
}
