// SPDX-License-Identifier: GPL-3.0-or-later
//! E-mote characters: plays models with MikageMotion and turns its frame plans
//! into draw commands.
//!
//! A model is drawn as a group of its own, so its blend modes act on the model
//! only and a fading layer fades as one picture, as with the original's
//! character texture.

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::sync::Arc;

use art3m1s_render::draw::{BlendMode, ContentGroup, DrawMesh, LayerContent, NativeEmoteMaterial};
use art3m1s_render::{
    ALPHA_MASK_SHADER, BACKDROP_BLEND_SHADER, ClipRect, ColorFilter, DrawCommand, ShaderEffect,
    TextureId, TextureInfo,
};
use asb_interpreter::EmoteLayerCommand;
use glam::{Affine2, Vec2};
use mikage_motion::{
    Affine, AtlasStorage, BLUR_MODE, Clip, FramePlan, MOSAIC_MODE, Mesh, Model, Op, ParseOptions,
    PlayFlags, Player, Texture,
};

/// Longest time one call advances a model, in frames.
const MAX_STEP: f32 = 600.0;

/// An atlas of a model, taken out of it so that the pixels can be freed once
/// they are on the GPU.
pub(crate) struct EmoteAtlas {
    pub width: u32,
    pub height: u32,
    pub source: AtlasSource,
}

pub(crate) enum AtlasSource {
    Rgba(Vec<u8>),
    Bc3(Vec<u8>),
}

impl AtlasSource {
    pub(crate) fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Rgba(bytes) | Self::Bc3(bytes) => bytes,
        }
    }
}

impl EmoteAtlas {
    pub(crate) fn to_rgba(&self) -> Result<std::borrow::Cow<'_, [u8]>, String> {
        match &self.source {
            AtlasSource::Rgba(rgba) => Ok(rgba.into()),
            AtlasSource::Bc3(blocks) => mikage_motion::decode_bc3(self.width, self.height, blocks)
                .map(Into::into)
                .map_err(|error| error.to_string()),
        }
    }
}

pub(crate) struct ArtemisEmoteLayer {
    player: Player,
    size: [u32; 2],
    /// Model point which stays in place when the scale changes.
    origin: Vec2,
    /// Index of each atlas in the order `load` returned them.
    atlases: HashMap<*const Texture, usize>,
    /// The last problem reported, to say everything once.
    reported: String,
}

// SAFETY: the pointers are only compared, never followed.
unsafe impl Send for ArtemisEmoteLayer {}

/// Takes the pixels of every atlas of `model`. What stays behind is an atlas
/// halved down to one pixel, which is all a frame plan needs.
fn take_atlases(model: &mut Model, out: &mut Vec<EmoteAtlas>) {
    for archive in model.archives.iter_mut().filter_map(Arc::get_mut) {
        take_atlases(archive, out);
    }
    let textures = model.sources.values_mut().map(|atlas| &mut atlas.texture);
    for texture in textures.filter_map(Arc::get_mut) {
        let (width, height) = texture.stored_size();
        let rgba = std::mem::replace(&mut texture.rgba, vec![0; 4]);
        let blocks = std::mem::take(&mut texture.bc3);
        texture.halvings = 31;
        out.push(EmoteAtlas {
            width,
            height,
            source: if blocks.is_empty() {
                AtlasSource::Rgba(rgba)
            } else {
                AtlasSource::Bc3(blocks)
            },
        });
    }
}

fn atlas_index(model: &Model, out: &mut HashMap<*const Texture, usize>) {
    for archive in &model.archives {
        atlas_index(archive, out);
    }
    for atlas in model.sources.values() {
        let index = out.len();
        out.insert(Arc::as_ptr(&atlas.texture), index);
    }
}

impl ArtemisEmoteLayer {
    /// Loads a model from its file or files.
    pub(crate) fn load(
        files: &[&[u8]],
        width: u32,
        height: u32,
    ) -> Result<(Self, Vec<EmoteAtlas>), String> {
        let mut options = ParseOptions {
            accept_mdf: true,
            ..ParseOptions::default()
        };
        let model = match files {
            [file] => Model::load_with(
                file,
                &mut options,
                AtlasStorage::RetainBc3,
                Default::default(),
            ),
            _ => Model::compose(files, &mut options),
        };
        let mut model = model.map_err(|error| error.to_string())?;
        let mut sources = Vec::new();
        take_atlases(&mut model, &mut sources);
        let mut atlases = HashMap::new();
        atlas_index(&model, &mut atlases);
        if atlases.len() != sources.len() {
            return Err("an E-mote atlas is shared between sources".into());
        }
        let player = Player::new(Arc::new(model)).map_err(|error| error.to_string())?;
        let layer = Self {
            player,
            size: [width, height],
            origin: Vec2::ZERO,
            atlases,
            reported: String::new(),
        };
        Ok((layer, sources))
    }

    fn report(&mut self, problem: String) {
        if self.reported != problem {
            crate::core_warn!("[E-Mote] {problem}");
            self.reported = problem;
        }
    }

    pub(crate) fn command(&mut self, command: EmoteLayerCommand) {
        let player = &mut self.player;
        let result = match command {
            EmoteLayerCommand::SetScale {
                scale,
                origin_x,
                origin_y,
            } => {
                self.origin = Vec2::new(origin_x, origin_y);
                player.set_scale(scale, 0.0, 0.0)
            }
            // The original's driver has no use for z either.
            EmoteLayerCommand::SetCoord { x, y, z: _, angle } => player
                .set_coord(x, y, 0.0, 0.0)
                .and_then(|()| player.set_rot(angle.to_radians(), 0.0, 0.0)),
            EmoteLayerCommand::SetVariable {
                label,
                value,
                frames,
                easing,
            } => player.set_variable(&label, value, frames, easing as i32 as f32),
            EmoteLayerCommand::PlayTimeline { label, flags } => player.play_timeline(
                &label,
                PlayFlags {
                    parallel: flags & 1 != 0,
                    differential: flags & 2 != 0,
                    skip_instant: flags & 4 != 0,
                },
            ),
            EmoteLayerCommand::FadeInTimeline {
                label,
                frames,
                easing,
            } => player.fade_in_timeline(&label, frames, easing as i32 as f32),
            EmoteLayerCommand::FadeOutTimeline {
                label,
                frames,
                easing,
            } => player.fade_out_timeline(&label, frames, easing as i32 as f32),
            EmoteLayerCommand::StopTimeline { label } => {
                player.stop_timeline(&label);
                Ok(())
            }
            EmoteLayerCommand::Pass => player.pass(),
            EmoteLayerCommand::Step => player.step(),
            EmoteLayerCommand::Skip => player.skip(),
        };
        if let Err(error) = result {
            self.report(format!("command failed: {error}"));
        }
    }

    /// Advances by `frames` of 1/60 s. True if the picture changed.
    pub(crate) fn advance(&mut self, frames: f32) -> bool {
        match self.player.progress(frames.clamp(0.0, MAX_STEP)) {
            Ok(()) => self.player.is_modified(),
            Err(error) => {
                self.report(format!("playback failed: {error}"));
                false
            }
        }
    }

    /// The picture as it is now. `textures` holds the atlases in the order
    /// `load` returned them; parts without one are left out.
    pub(crate) fn content(
        &mut self,
        textures: &[Option<(TextureId, TextureInfo)>],
    ) -> Result<LayerContent, String> {
        let [width, height] = self.size;
        // Commands since the last step only show after an evaluation.
        let plan = self
            .player
            .progress(0.0)
            .and_then(|()| self.player.frame_plan(width, height))
            .map_err(|error| error.to_string())?;
        // The viewport puts the model's zero point where the origin belongs.
        let view = plan.viewport;
        let scale = self.player.scale();
        let rotation = Affine2::from_angle(self.player.rot());
        let shift = rotation.transform_vector2(self.origin * scale);
        let builder = Builder {
            plan: &plan,
            view: Affine2::from_translation(-shift) * affine(&view),
            shift,
            clip_bounds: [0.0, 0.0, width as f32, height as f32],
            textures: plan
                .atlases
                .iter()
                .map(|atlas| {
                    let index = self.atlases.get(&Arc::as_ptr(atlas))?;
                    *textures.get(*index)?
                })
                .collect(),
            members: members(&plan),
            content: LayerContent::default(),
        };
        let (content, problem) = builder.build();
        if let Some(problem) = problem {
            self.report(problem);
        }
        Ok(content)
    }
}

fn affine(a: &Affine) -> Affine2 {
    Affine2::from_cols_array(&[a.a, a.b, a.c, a.d, a.tx, a.ty].map(|v| v as f32))
}

/// The meshes drawn into each mask.
fn members(plan: &FramePlan) -> Vec<Vec<u32>> {
    let mut members = vec![Vec::new(); plan.mask_count as usize];
    for op in &plan.ops {
        if let Op::DrawMask { mask, mesh } = *op {
            members[mask as usize].push(mesh);
        }
    }
    members
}

/// How a mesh gets into the picture.
#[derive(Clone, Copy, PartialEq)]
enum Blend {
    /// The blend unit, inside or (when masked) at the end of a group.
    Fixed {
        direct: BlendMode,
        group: f32,
        premultiply: bool,
    },
    /// One of the blends which read the picture below.
    Backdrop(u32),
}

const NORMAL: Blend = Blend::Fixed {
    direct: BlendMode::Alpha,
    group: 0.0,
    premultiply: false,
};

fn blend(mode: u32) -> Option<Blend> {
    let fixed = |direct, group, premultiply| {
        Some(Blend::Fixed {
            direct,
            group,
            premultiply,
        })
    };
    match mode {
        0 => Some(NORMAL),
        1 => fixed(BlendMode::NativeAdd, 4.0, false),
        2 => fixed(BlendMode::NativeReverseSubtract, 5.0, false),
        3 => fixed(BlendMode::NativeMultiply, 6.0, true),
        4 => fixed(BlendMode::NativeScreen, 7.0, true),
        MOSAIC_MODE | BLUR_MODE => None,
        256.. => Some(Blend::Backdrop(mode - 256)),
        _ => None,
    }
}

struct Builder<'a> {
    plan: &'a FramePlan,
    /// Model space to layer space.
    view: Affine2,
    /// From the viewport's canvas pixels to layer space, subtracted.
    shift: Vec2,
    clip_bounds: [f32; 4],
    textures: Vec<Option<(TextureId, TextureInfo)>>,
    members: Vec<Vec<u32>>,
    content: LayerContent,
}

impl Builder<'_> {
    fn build(mut self) -> (LayerContent, Option<String>) {
        let mut problem = None;
        // Neighbours behind the same masks share the masked group.
        let mut run: Option<(usize, Vec<Clip>)> = None;
        for op in &self.plan.ops {
            let Op::DrawColor { mesh } = *op else {
                continue;
            };
            let mesh = &self.plan.meshes[mesh as usize];
            let Some(blend) = blend(mesh.blend_mode) else {
                problem = Some(format!("blend mode {} is not drawn", mesh.blend_mode));
                continue;
            };
            let clips = self.clips(mesh, &mut problem);
            let isolated = !clips.is_empty() || matches!(blend, Blend::Backdrop(_));
            let (direct, premultiply) = match blend {
                Blend::Fixed {
                    direct,
                    premultiply,
                    ..
                } if !isolated => (direct, premultiply),
                _ => (BlendMode::Alpha, false),
            };
            let Some(command) = self.command(mesh, direct, premultiply) else {
                continue;
            };
            let joins = !clips.is_empty()
                && blend == NORMAL
                && run.as_ref().is_some_and(|(_, open)| *open == clips);
            if !joins {
                self.close(run.take());
            }
            let index = self.content.commands.len();
            self.content.commands.push(command);
            if joins || !isolated {
                continue;
            }
            if blend == NORMAL {
                run = Some((index, clips));
            } else {
                self.group(index..index + 1, &clips, blend);
            }
        }
        self.close(run);
        (self.content, problem)
    }

    fn close(&mut self, run: Option<(usize, Vec<Clip>)>) {
        if let Some((start, clips)) = run {
            self.group(start..self.content.commands.len(), &clips, NORMAL);
        }
    }

    /// Masks some commands and blends the result.
    fn group(&mut self, commands: Range<usize>, clips: &[Clip], blend: Blend) {
        for (index, clip) in clips.iter().enumerate() {
            let start = self.content.mask_commands.len();
            for member in self.members[clip.mask as usize].clone() {
                let mesh = &self.plan.meshes[member as usize];
                if let Some(mut mask) = self.command(mesh, BlendMode::Alpha, false) {
                    // A mask covers a pixel or it doesn't, from an alpha of
                    // 0.003 on, however transparent it is.
                    if let Some(material) = &mut mask.native_emote {
                        material.wipe = [1000.0, -3.0, 1.0];
                    }
                    self.content.mask_commands.push(mask);
                }
            }
            let mut uniforms = BTreeMap::from([(
                "invertMask".to_owned(),
                vec![f32::from(u8::from(clip.outside))],
            )]);
            if let Blend::Fixed { group, .. } = blend
                && index + 1 == clips.len()
            {
                uniforms.insert("blendMode".to_owned(), vec![group]);
            }
            self.content.groups.push(ContentGroup {
                commands: commands.clone(),
                masks: Some(start..self.content.mask_commands.len()),
                effect: effect(ALPHA_MASK_SHADER, uniforms),
            });
        }
        if let Blend::Backdrop(mode) = blend {
            let uniforms = BTreeMap::from([("mode".to_owned(), vec![mode as f32])]);
            self.content.groups.push(ContentGroup {
                commands,
                masks: None,
                effect: effect(BACKDROP_BLEND_SHADER, uniforms),
            });
        }
    }

    /// The masks of a mesh and the ones they are limited by themselves.
    fn clips(&self, mesh: &Mesh, problem: &mut Option<String>) -> Vec<Clip> {
        let mut clips: Vec<Clip> = Vec::new();
        for &clip in &mesh.clips {
            if !clips.contains(&clip) {
                clips.push(clip);
            }
        }
        let mut next = 0;
        while next < clips.len() {
            let clip = clips[next];
            next += 1;
            let mut inner = self.members[clip.mask as usize]
                .iter()
                .map(|&member| &self.plan.meshes[member as usize].clips);
            let Some(first) = inner.next() else { continue };
            let same = inner.all(|other| other == first);
            if first.is_empty() && same {
                continue;
            }
            // A mask cut out by another one is the area of both, as long as
            // that holds for all of it.
            if same && !clip.outside {
                for &nested in first {
                    if !clips.contains(&nested) {
                        clips.push(nested);
                    }
                }
            } else {
                *problem = Some("a mask inside a mask is only drawn roughly".into());
            }
        }
        clips
    }

    fn command(&self, mesh: &Mesh, blend: BlendMode, premultiply: bool) -> Option<DrawCommand> {
        let (texture, size) = self.textures[mesh.atlas as usize]?;
        if mesh.width == 0 || mesh.height == 0 {
            return None;
        }
        // Icons keep the coordinates of the atlas in the file.
        let full = &self.plan.atlases[mesh.atlas as usize];
        let (full_width, full_height) = (full.width as f32, full.height as f32);
        let pixels = Vec2::new(mesh.width as f32, mesh.height as f32);
        let uv_offset = [mesh.left as f32 / full_width, mesh.top as f32 / full_height];
        let uv_scale = [pixels.x / full_width, pixels.y / full_height];

        let bent = mesh.patch.is_some() || !mesh.chain.is_empty();
        let (transform, geometry) = if bent {
            let transform = Affine2::from_translation(-self.shift);
            (transform, Some(self.triangles(mesh)))
        } else {
            let bounds = &mesh.bounds;
            let scale = Vec2::new(bounds.width as f32, bounds.height as f32) / pixels;
            let origin = Vec2::new(bounds.origin_x as f32, bounds.origin_y as f32);
            let offset = Vec2::new(mesh.offset[0] as f32, mesh.offset[1] as f32);
            let transform = self.view
                * Affine2::from_translation(offset)
                * affine(&mesh.transform)
                * Affine2::from_translation(-origin)
                * Affine2::from_scale(scale);
            (transform, None)
        };

        let opacity = mesh.opacity as f32;
        let corner_colors = mesh.corner_colors.unwrap_or([u32::MAX; 4]).map(|corner| {
            let mut color = [0.0; 4];
            for (i, channel) in color.iter_mut().enumerate() {
                let byte = (corner >> (24 - 8 * i as u32)) & 255;
                *channel = byte as f32 / 255.0 * mesh.gain[i] as f32;
            }
            color[3] *= opacity;
            color
        });
        Some(DrawCommand {
            texture,
            size,
            transform,
            opacity: 1.0,
            blend,
            color: ColorFilter::default(),
            clip: ClipRect {
                uv_offset,
                uv_scale,
                quad_size: pixels.to_array(),
            },
            clip_bounds: Some(self.clip_bounds),
            shader: None,
            mesh: geometry,
            native_emote: Some(NativeEmoteMaterial {
                corner_colors,
                uv_rect: [
                    uv_offset[0],
                    uv_offset[1],
                    uv_offset[0] + uv_scale[0],
                    uv_offset[1] + uv_scale[1],
                ],
                // The shader premultiplies the colours for mode 3.
                blend_mode: if premultiply { 3 } else { 0 },
                clip_rect: [-1.0e30, -1.0e30, 1.0e30, 1.0e30],
                wipe: [0.0; 3],
            }),
        })
    }

    /// A bent sprite as a triangle list in canvas pixels.
    fn triangles(&self, mesh: &Mesh) -> DrawMesh {
        let points = self.plan.tessellate(mesh);
        let columns = mesh.grid.x as usize + 1;
        let vertex = |index: usize| {
            let p = &points[index];
            [p.x as f32, p.y as f32, p.u as f32, p.v as f32]
        };
        let mut vertices = Vec::with_capacity((mesh.grid.x * mesh.grid.y) as usize * 6);
        for row in 0..mesh.grid.y as usize {
            for column in 0..mesh.grid.x as usize {
                let top = row * columns + column;
                let bottom = top + columns;
                // Cells are split from top right to bottom left.
                for index in [top, top + 1, bottom, top + 1, bottom + 1, bottom] {
                    vertices.push(vertex(index));
                }
            }
        }
        DrawMesh {
            vertices: vertices.into(),
        }
    }
}

fn effect(name: &str, uniforms: BTreeMap<String, Vec<f32>>) -> ShaderEffect {
    ShaderEffect {
        name: name.to_owned(),
        uniforms,
        mask_texture: None,
        user_texture: None,
    }
}
