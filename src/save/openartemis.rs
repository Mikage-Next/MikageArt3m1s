// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mikage contributors

//! Reads saves written by openArtemis (`OASB` files), which Mikage used before.
//!
//! An `OASB` file is a header followed by one tagged value. Lua tables stored
//! in script variables are complete `OASB` documents of their own; here they
//! become the JSON text that this engine's `pluto.unpersist` expects.

use std::collections::HashMap;

use asb_interpreter::{Value, VariableStore};
use serde_json::{Map, Number, Value as Json};

use super::{
    AudioChannelSnapshot, AudioSnapshot, CallFrameSnapshot, MessageLayerTextSnapshot,
    MessageTextSnapshot, SaveData,
};
use crate::compositor::{Scene, scene::LayerEventHandler};
use crate::text::BacklogTag;

const MAGIC: &[u8; 4] = b"OASB";
const FORMAT_VERSION: u32 = 1;
const MAX_DEPTH: usize = 128;

pub(crate) fn is_openartemis_save(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

/// Decodes `saveg.dat` or `system.dat`; keys carry no `g.`/`s.` prefix.
pub(crate) fn decode_variables(bytes: &[u8]) -> Result<HashMap<String, Value>, String> {
    let mut document = document(bytes, 0)?;
    Ok(variables(object(&mut document)?))
}

/// Decodes a numbered save.
pub(crate) fn decode_save(bytes: &[u8]) -> Result<SaveData, String> {
    let mut document = document(bytes, 0)?;
    let root = object(&mut document)?;

    let mut store = VariableStore::new();
    if let Some(Json::Object(local)) = root.get_mut("local_variables") {
        for (name, value) in variables(local) {
            store.set(&name, value);
        }
    }
    let call_stack = items(root, "call_stack")
        .iter()
        .map(|frame| {
            Ok(CallFrameSnapshot {
                script: text(frame, "script"),
                return_line: line(frame, "return_line")?,
            })
        })
        .collect::<Result<_, String>>()?;

    Ok(SaveData {
        version: super::SAVE_FORMAT_VERSION,
        variables: store,
        current_script: text(&document, "current_script"),
        current_line: line(&document, "current_line")?,
        call_stack,
        scene: document.get("scene").map(scene),
        audio: document.get("audio").map(audio),
        waiting_for_input: None,
        message_text: document.get("text").map(message_text),
        scene_holds_menu: true,
    })
}

fn variables(map: &mut Map<String, Json>) -> HashMap<String, Value> {
    std::mem::take(map)
        .into_iter()
        .map(|(name, value)| {
            let value = match value {
                Json::Null => Value::Null,
                Json::Bool(value) => Value::Bool(value),
                Json::Number(value) => match value.as_i64() {
                    Some(value) => Value::Int(value),
                    None => Value::Float(value.as_f64().unwrap_or_default()),
                },
                Json::String(value) => Value::String(value),
                table => Value::String(table.to_string()),
            };
            (name, value)
        })
        .collect()
}

pub(super) fn scene(source: &Json) -> Scene {
    let mut scene = Scene::new();
    scene.set_root_props(&strings(source.get("root_props")));
    for layer in items(source, "layers") {
        let id = text(layer, "id");
        let mut props = strings(layer.get("props"));
        props.remove("id");
        scene.create(&id, props.remove("file").filter(|file| !file.is_empty()));
        if let Some([a, r, g, b]) = props
            .get("color")
            .and_then(|color| crate::compositor::props::parse_hex_color(color))
        {
            scene.set_solid_color(&id, Some([r, g, b, a]));
        }
        // Shaders also use `mask`, but there it names a layer, not an image.
        if props.get("shader").is_none_or(|shader| shader.is_empty())
            && let Some(mask) = props.get("mask").filter(|mask| !mask.is_empty())
        {
            scene.set_mask(&id, Some(mask.clone()));
        }
        scene.set_props(&id, &props);
        if let Some(node) = scene.get_mut(&id) {
            for handler in items(layer, "handlers") {
                node.event_handlers.insert(
                    text(handler, "type"),
                    LayerEventHandler {
                        enabled: flag(handler, "enabled", true),
                        handler: non_empty(handler, "handler"),
                        file: non_empty(handler, "file"),
                        label: non_empty(handler, "label"),
                        call: flag(handler, "call", false),
                        penetration: flag(handler, "penetration", false),
                        params: strings(handler.get("params")),
                        filter_params: strings(handler.get("filter_params")),
                    },
                );
            }
        }
    }
    scene
}

pub(super) fn audio(source: &Json) -> AudioSnapshot {
    let channel = |value: &Json| AudioChannelSnapshot {
        id: text(value, "id"),
        file: text(value, "file"),
        loop_play: flag(value, "loop_play", false),
        gain: integer(value, "gain", 1000) as i32,
        pan: integer(value, "pan", 0) as i32,
        skippable: flag(value, "skippable", false),
    };
    AudioSnapshot {
        bgm: source
            .get("bgm")
            .filter(|value| value.is_object())
            .map(channel),
        se: items(source, "se").iter().map(channel).collect(),
        voice: items(source, "voice").iter().map(channel).collect(),
    }
}

pub(super) fn message_text(source: &Json) -> MessageTextSnapshot {
    let mut snapshot = MessageTextSnapshot::default();
    for layer in items(source, "text_layers") {
        let id = text(layer, "id");
        if flag(layer, "active", false) {
            snapshot.active_layer = Some(id.clone());
        }
        let page_font = strings(layer.get("font"));
        let mut tags = Vec::new();
        for (index, part) in text(layer, "text").split('\n').enumerate() {
            if index > 0 {
                tags.push(BacklogTag::LineBreak);
            }
            if !part.is_empty() {
                tags.push(BacklogTag::Text(part.to_owned()));
            }
        }
        if !page_font.is_empty() || !tags.is_empty() {
            snapshot.layers.push(MessageLayerTextSnapshot {
                id,
                page_font,
                tags,
            });
        }
    }
    snapshot
}

fn object(value: &mut Json) -> Result<&mut Map<String, Json>, String> {
    value
        .as_object_mut()
        .ok_or_else(|| "openArtemis save: the document is not a table".into())
}

fn items<'a>(value: &'a (impl Lookup + ?Sized), key: &str) -> &'a [Json] {
    value
        .lookup(key)
        .and_then(Json::as_array)
        .map_or(&[], Vec::as_slice)
}

trait Lookup {
    fn lookup(&self, key: &str) -> Option<&Json>;
}

impl Lookup for Json {
    fn lookup(&self, key: &str) -> Option<&Json> {
        self.get(key)
    }
}

impl Lookup for Map<String, Json> {
    fn lookup(&self, key: &str) -> Option<&Json> {
        self.get(key)
    }
}

fn text(value: &Json, key: &str) -> String {
    value
        .get(key)
        .and_then(Json::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn non_empty(value: &Json, key: &str) -> Option<String> {
    Some(text(value, key)).filter(|text| !text.is_empty())
}

fn integer(value: &Json, key: &str, default: i64) -> i64 {
    value.get(key).and_then(Json::as_i64).unwrap_or(default)
}

fn flag(value: &Json, key: &str, default: bool) -> bool {
    value.get(key).and_then(Json::as_bool).unwrap_or(default)
}

fn line(value: &Json, key: &str) -> Result<usize, String> {
    usize::try_from(integer(value, key, 0))
        .map_err(|_| format!("openArtemis save: {key} is negative"))
}

fn strings(value: Option<&Json>) -> HashMap<String, String> {
    value
        .and_then(Json::as_object)
        .into_iter()
        .flatten()
        .map(|(key, value)| {
            let value = match value {
                Json::String(value) => value.clone(),
                other => other.to_string(),
            };
            (key.clone(), value)
        })
        .collect()
}

fn document(bytes: &[u8], depth: usize) -> Result<Json, String> {
    let rest = bytes
        .strip_prefix(MAGIC)
        .ok_or("openArtemis save: wrong file header")?;
    let mut reader = Reader { rest };
    let version = u32::from_le_bytes(reader.take()?);
    if version > FORMAT_VERSION {
        return Err(format!("openArtemis save: unknown version {version}"));
    }
    let value = reader.value(depth)?;
    if !reader.rest.is_empty() {
        return Err("openArtemis save: unexpected data at the end".into());
    }
    Ok(value)
}

struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    fn bytes(&mut self, count: usize) -> Result<&'a [u8], String> {
        let (head, rest) = self
            .rest
            .split_at_checked(count)
            .ok_or("openArtemis save: the file is cut short")?;
        self.rest = rest;
        Ok(head)
    }

    fn take<const N: usize>(&mut self) -> Result<[u8; N], String> {
        Ok(self.bytes(N)?.try_into().expect("length checked"))
    }

    /// Reads a 1, 2 or 4 byte length.
    fn length(&mut self, width: usize) -> Result<usize, String> {
        let mut value = [0; 4];
        value[..width].copy_from_slice(self.bytes(width)?);
        Ok(u32::from_le_bytes(value) as usize)
    }

    fn string(&mut self, length: usize, depth: usize) -> Result<Json, String> {
        let bytes = self.bytes(length)?;
        if is_openartemis_save(bytes) {
            // Kept as a string: scripts unpersist it themselves.
            return Ok(Json::String(document(bytes, depth + 1)?.to_string()));
        }
        Ok(Json::String(String::from_utf8_lossy(bytes).into_owned()))
    }

    fn array(&mut self, count: usize, depth: usize) -> Result<Json, String> {
        (0..count)
            .map(|_| self.value(depth + 1))
            .collect::<Result<_, _>>()
            .map(Json::Array)
    }

    fn map(&mut self, count: usize, depth: usize) -> Result<Json, String> {
        let mut map = Map::new();
        for _ in 0..count {
            let key = match self.value(depth + 1)? {
                Json::String(key) => key,
                key => key.to_string(),
            };
            map.insert(key, self.value(depth + 1)?);
        }
        Ok(Json::Object(map))
    }

    fn value(&mut self, depth: usize) -> Result<Json, String> {
        if depth > MAX_DEPTH {
            return Err("openArtemis save: tables are nested too deeply".into());
        }
        let [tag] = self.take()?;
        Ok(match tag {
            0x00..=0x7f => tag.into(),
            0x80..=0x8f => self.map(usize::from(tag & 0x0f), depth)?,
            0x90..=0x9f => self.array(usize::from(tag & 0x0f), depth)?,
            0xa0..=0xbf => self.string(usize::from(tag & 0x1f), depth)?,
            0xc0 => Json::Null,
            0xc2 => true.into(),
            0xc3 => false.into(),
            0xc4..=0xc6 | 0xc7..=0xc9 => {
                let width = 1 << ((tag - 0xc4) % 3);
                let length = self.length(width)?;
                self.string(length, depth)?
            }
            0xca => float(f32::from_le_bytes(self.take()?).into()),
            0xcb => float(f64::from_le_bytes(self.take()?)),
            0xcc => u8::from_le_bytes(self.take()?).into(),
            0xcd => u16::from_le_bytes(self.take()?).into(),
            0xce => u32::from_le_bytes(self.take()?).into(),
            0xcf => u64::from_le_bytes(self.take()?).into(),
            0xd0 => i8::from_le_bytes(self.take()?).into(),
            0xd1 => i16::from_le_bytes(self.take()?).into(),
            0xd2 => i32::from_le_bytes(self.take()?).into(),
            0xd3 => i64::from_le_bytes(self.take()?).into(),
            0xda | 0xdb => {
                let count = self.length(if tag == 0xda { 2 } else { 4 })?;
                self.map(count, depth)?
            }
            0xdc | 0xdd => {
                let count = self.length(if tag == 0xdc { 2 } else { 4 })?;
                self.array(count, depth)?
            }
            0xe0..=0xff => i8::from_le_bytes([tag]).into(),
            _ => return Err(format!("openArtemis save: unknown value type {tag:#04x}")),
        })
    }
}

fn float(value: f64) -> Json {
    Number::from_f64(value).map_or(Json::Null, Json::Number)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string(value: &str) -> Vec<u8> {
        let mut out = vec![0xc4, value.len() as u8];
        out.extend(value.as_bytes());
        out
    }

    fn map(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut out = vec![0x80 | entries.len() as u8];
        for (key, value) in entries {
            out.extend(string(key));
            out.extend(value);
        }
        out
    }

    fn file(payload: Vec<u8>) -> Vec<u8> {
        [b"OASB\x01\0\0\0".to_vec(), payload].concat()
    }

    fn raw(value: Vec<u8>) -> Vec<u8> {
        [
            vec![0xc5],
            (value.len() as u16).to_le_bytes().to_vec(),
            value,
        ]
        .concat()
    }

    #[test]
    fn converts_a_numbered_save() {
        // `scr = { [1] = "a", block = 300 }`
        let mut table = vec![0x82, 0x01];
        table.extend(string("a"));
        table.extend(string("block"));
        table.extend([0xcd, 0x2c, 0x01]);
        let frame = map(&[("script", string("first.iet")), ("return_line", vec![24])]);
        let handler = map(&[
            ("type", string("click")),
            ("handler", string("calllua")),
            ("file", string("")),
            ("params", map(&[("function", string("f"))])),
        ]);
        let layer = map(&[
            ("id", string("1.0")),
            (
                "props",
                map(&[("file", string("bg")), ("alpha", string("128"))]),
            ),
            ("handlers", [vec![0x91], handler].concat()),
        ]);
        let text = map(&[
            ("id", string("msg")),
            ("active", vec![0xc2]),
            ("text", string("one\ntwo")),
        ]);
        let bytes = file(map(&[
            ("local_variables", map(&[("scr", raw(file(table)))])),
            ("current_script", string("save.asb")),
            ("current_line", vec![4]),
            ("call_stack", [vec![0x91], frame].concat()),
            ("scene", map(&[("layers", [vec![0x91], layer].concat())])),
            ("text", map(&[("text_layers", [vec![0x91], text].concat())])),
        ]));

        let save = decode_save(&bytes).unwrap();
        assert_eq!(
            (save.current_script.as_str(), save.current_line),
            ("save.asb", 4)
        );
        assert_eq!(save.call_stack[0].return_line, 24);
        let scr = save.variables.get("scr").unwrap().as_string();
        assert_eq!(
            serde_json::from_str::<Json>(&scr).unwrap(),
            serde_json::json!({"1": "a", "block": 300})
        );
        let scene = save.scene.unwrap();
        let layer = scene.get("1.0").unwrap();
        assert_eq!(
            (layer.file.as_deref(), layer.props.alpha),
            (Some("bg"), Some(128))
        );
        let click = &layer.event_handlers["click"];
        assert!(click.enabled && click.file.is_none());
        assert_eq!(click.params["function"], "f");
        let text = save.message_text.unwrap();
        assert_eq!(text.active_layer.as_deref(), Some("msg"));
        assert_eq!(text.layers[0].tags.len(), 3);
    }

    #[test]
    fn rejects_damaged_files() {
        let good = file(map(&[("bgmvol", vec![0xcd, 0xf4, 0x01])]));
        assert_eq!(decode_variables(&good).unwrap()["bgmvol"], Value::Int(500));
        for end in 4..good.len() {
            assert!(decode_variables(&good[..end]).is_err());
        }
        assert!(decode_variables(&[good, vec![0]].concat()).is_err());
        assert!(decode_variables(&file(vec![0x91; 100_000])).is_err());
    }
}
