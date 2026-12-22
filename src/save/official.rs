// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mikage contributors

//! Reads saves of the original Artemis engine (`BOWX` system, `BOWG` global,
//! `BOWS` numbered), ported from openArtemis. Nothing here writes them.
//!
//! A file is a 12-byte header and a zlib stream. The inflated data ends with a
//! directory of object offsets and field offsets; a field runs up to the next
//! field of the same object. Lua tables are native Pluto values and become the
//! JSON text that this engine's `pluto.unpersist` expects.

use std::collections::{BTreeMap, HashMap};

use asb_interpreter::{Value, VariableStore};
use encoding_rs::Encoding;
use flate2::{Decompress, FlushDecompress, Status};
use serde_json::{Map, Number, Value as Json, json};

use super::{CallFrameSnapshot, SaveData, openartemis};

const HEADER: usize = 12;
const MAX_INFLATED: usize = 64 << 20;
const MAX_ENTRIES: usize = 1 << 20;
const MAX_DEPTH: usize = 128;
/// Bounds a converted table, counting the copies that shared references expand
/// into: a value costs `VALUE_COST` plus the bytes of its text.
const MAX_PLUTO_SIZE: usize = 16 << 20;
const VALUE_COST: usize = 16;

type Result<T> = std::result::Result<T, String>;
type Attrs = BTreeMap<String, String>;

pub(crate) fn is_official_save(bytes: &[u8]) -> bool {
    bytes.len() >= HEADER && matches!(&bytes[..4], b"BOWX" | b"BOWG" | b"BOWS")
}

/// Decodes a system (`BOWX`) or global (`BOWG`) save; keys carry no `s.`/`g.`
/// prefix, and the writing machine's paths are left out.
pub(crate) fn decode_variables(
    bytes: &[u8],
    encoding: &'static Encoding,
) -> Result<HashMap<String, Value>> {
    let file = Container::open(bytes, encoding)?;
    let (field, own, other) = match &file.magic {
        b"BOWX" => (1, "s.", "g."),
        b"BOWG" => (2, "g.", "s."),
        _ => return Err(error("not a system or global save")),
    };
    Ok(file
        .root(field)?
        .string_map()?
        .into_iter()
        .filter_map(|(key, raw)| {
            if key.starts_with(other) || key.starts_with("t.") {
                return None;
            }
            let name = key.strip_prefix(own).unwrap_or(&key);
            (!is_host_path(name)).then(|| (name.to_owned(), infer(file.variable(raw))))
        })
        .collect())
}

/// The lines already read, by script, from a global (`BOWG`) save.
pub(crate) fn decode_read_lines(
    bytes: &[u8],
    encoding: &'static Encoding,
) -> Result<HashMap<String, Vec<usize>>> {
    let file = Container::open(bytes, encoding)?;
    if &file.magic != b"BOWG" {
        return Err(error("not a global save"));
    }
    let mut reader = file.root(1)?;
    let mut scripts = HashMap::new();
    let mut total = 0;
    for _ in 0..reader.count(MAX_ENTRIES)? {
        let script = reader.text()?;
        let count = reader.count(MAX_ENTRIES - total)?;
        total += count;
        let lines = (0..count)
            .map(|_| reader.u32().map(|line| line as usize))
            .collect::<Result<_>>()?;
        scripts.insert(script, lines);
    }
    reader.end()?;
    Ok(scripts)
}

/// Decodes a numbered save. The original keeps the commands that built each
/// layer, not the layers, so this is a best-effort rebuild: tweens and timed
/// waits in progress are lost.
pub(crate) fn decode_save(bytes: &[u8], encoding: &'static Encoding) -> Result<SaveData> {
    let file = Container::open(bytes, encoding)?;
    if &file.magic != b"BOWS" {
        return Err(error("not a numbered save"));
    }

    // Field 30 is the variable bank, an object of its own.
    let (bank, bank_end) = file.span(0, 30, file.directory_start)?;
    let mut variables = VariableStore::new();
    let (start, end) = file.span(bank, 2, bank_end)?;
    for (name, raw) in file.reader(start, end).string_map()? {
        let other_domain = ["g.", "s.", "t."].iter().any(|p| name.starts_with(p));
        if !name.is_empty() && !other_domain && !is_host_path(&name) {
            variables.set(&name, Value::String(file.variable(raw)));
        }
    }

    // Field 4 is the script stack, innermost first. Frames after one that does
    // not parse are dropped.
    let mut frames = Vec::new();
    if let Some(mut reader) = file.optional(4)? {
        for _ in 0..reader.u32()?.min(64) {
            match reader.frame() {
                Ok(frame) => frames.push(frame),
                Err(_) => break,
            }
        }
    }
    let (current_script, current_line) = match frames.first() {
        Some(frame) => (frame.script.clone(), frame.line),
        // Field 3, the system script's frame. Old versions stop after the line.
        None => match file.optional(3)? {
            Some(mut reader) => {
                let frame = reader.frame_head()?;
                (frame.script, frame.line)
            }
            None => Default::default(),
        },
    };
    if current_script.is_empty() {
        return Err(error("no script position to resume from"));
    }
    // A frame's return line is in its caller, the next frame. Ours is outermost
    // first.
    let call_stack = frames
        .windows(2)
        .rev()
        .filter(|pair| !pair[1].script.is_empty() && pair[0].return_line != 0)
        .map(|pair| CallFrameSnapshot {
            script: pair[1].script.clone(),
            return_line: pair[0].return_line,
        })
        .collect();

    let images = match file.optional(26)? {
        Some(mut reader) => reader.layers()?,
        None => Vec::new(),
    };
    let texts = match file.optional(24)? {
        Some(mut reader) => reader.layers()?,
        None => Vec::new(),
    };
    let message_layer = match file.optional(11)? {
        Some(mut reader) => reader.text()?,
        None => String::new(),
    };
    let rects = match file.optional(25)? {
        Some(reader) => text_rects(reader, &texts),
        None => HashMap::new(),
    };
    let bgm = match file.optional(29)? {
        Some(mut reader) => Some(reader.command()?),
        None => None,
    };

    Ok(SaveData {
        version: super::SAVE_FORMAT_VERSION,
        variables,
        current_script,
        current_line,
        call_stack,
        scene: (!images.is_empty()).then(|| openartemis::scene(&scene(&images))),
        audio: bgm
            .and_then(audio)
            .map(|source| openartemis::audio(&source)),
        waiting_for_input: None,
        message_text: (!texts.is_empty())
            .then(|| openartemis::message_text(&text_layers(&texts, &message_layer, &rects))),
        scene_holds_menu: true,
    })
}

fn error(message: &str) -> String {
    format!("original save: {message}")
}

/// Absolute paths of the machine that wrote the save.
fn is_host_path(name: &str) -> bool {
    matches!(name, "savepath" | "datapath")
}

/// The original keeps every value as text. Plain numbers become numbers, or
/// `"0"` would be true in a script condition.
fn infer(text: String) -> Value {
    let clean = !text.starts_with([' ', '\t', '\n', '\r', '+']);
    let leading_zero = text.len() > 1 && text.starts_with('0') && !text.starts_with("0.");
    if clean && text.contains(['.', 'e', 'E']) {
        if let Ok(value) = text.parse::<f64>()
            && value.is_finite()
            && !leading_zero
        {
            return Value::Float(value);
        }
    } else if clean
        && !leading_zero
        && let Ok(value) = text.parse()
    {
        return Value::Int(value);
    }
    Value::String(text)
}

struct Container {
    magic: [u8; 4],
    data: Vec<u8>,
    directory_start: usize,
    /// Object offset, then field id to field offset.
    objects: HashMap<usize, HashMap<u32, usize>>,
    encoding: &'static Encoding,
}

impl Container {
    fn open(bytes: &[u8], encoding: &'static Encoding) -> Result<Self> {
        if !is_official_save(bytes) {
            return Err(error("wrong file header"));
        }
        let mut header = Reader {
            rest: &bytes[4..HEADER],
            encoding,
        };
        if !(1000..2000).contains(&header.u32()?) {
            return Err(error("unknown version"));
        }
        let data = inflate(&bytes[HEADER..], header.u32()? as usize)?;

        let footer = data
            .len()
            .checked_sub(4)
            .ok_or_else(|| error("too short"))?;
        let directory_start =
            u32::from_le_bytes(data[footer..].try_into().expect("four bytes")) as usize;
        let mut reader = Reader {
            rest: data
                .get(directory_start..footer)
                .ok_or_else(|| error("the directory is outside the file"))?,
            encoding,
        };
        let mut objects = HashMap::new();
        let mut total = 0;
        for _ in 0..reader.count(1 << 16)? {
            let start = reader.u32()? as usize;
            let count = reader.count(MAX_ENTRIES - total)?;
            total += count;
            let fields: &mut HashMap<u32, usize> = objects.entry(start).or_default();
            for _ in 0..count {
                let id = reader.u32()?;
                let offset = reader.u32()? as usize;
                if offset >= directory_start || fields.insert(id, offset).is_some() {
                    return Err(error("bad directory entry"));
                }
            }
        }
        reader.end()?;
        Ok(Self {
            magic: bytes[..4].try_into().expect("four bytes"),
            data,
            directory_start,
            objects,
            encoding,
        })
    }

    /// The byte range of a field, which ends before `limit`.
    fn span(&self, object: usize, field: u32, limit: usize) -> Result<(usize, usize)> {
        let fields = self
            .objects
            .get(&object)
            .ok_or_else(|| error("an object is missing"))?;
        let start = *fields
            .get(&field)
            .filter(|start| **start <= limit)
            .ok_or_else(|| error(&format!("field {field} is missing")))?;
        let end = fields
            .values()
            .copied()
            .filter(|offset| *offset > start)
            .fold(limit, usize::min);
        Ok((start, end))
    }

    fn reader(&self, start: usize, end: usize) -> Reader<'_> {
        Reader {
            rest: &self.data[start..end],
            encoding: self.encoding,
        }
    }

    fn root(&self, field: u32) -> Result<Reader<'_>> {
        let (start, end) = self.span(0, field, self.directory_start)?;
        Ok(self.reader(start, end))
    }

    fn optional(&self, field: u32) -> Result<Option<Reader<'_>>> {
        let present = self
            .objects
            .get(&0)
            .is_some_and(|fields| fields.contains_key(&field));
        present.then(|| self.root(field)).transpose()
    }

    /// A variable's value: a Pluto table as JSON text, anything else as text.
    fn variable(&self, raw: &[u8]) -> String {
        pluto(raw, self.encoding, 0).unwrap_or_else(|| decode_text(raw, self.encoding))
    }
}

fn inflate(compressed: &[u8], size: usize) -> Result<Vec<u8>> {
    if size > MAX_INFLATED {
        return Err(error("too large"));
    }
    // One spare byte shows a stream longer than it says.
    let mut data = vec![0; size + 1];
    let mut zlib = Decompress::new(true);
    let status = zlib
        .decompress(compressed, &mut data, FlushDecompress::Finish)
        .map_err(|e| error(&e.to_string()))?;
    if status != Status::StreamEnd
        || zlib.total_out() != size as u64
        || zlib.total_in() != compressed.len() as u64
    {
        return Err(error("damaged compressed data"));
    }
    data.truncate(size);
    Ok(data)
}

/// UTF-8 when valid, else the project's charset.
fn decode_text(bytes: &[u8], encoding: &'static Encoding) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => encoding.decode_without_bom_handling(bytes).0.into_owned(),
    }
}

struct Command {
    name: String,
    attrs: Attrs,
}

struct Layer {
    id: String,
    commands: Vec<Command>,
}

struct Frame {
    return_line: usize,
    script: String,
    line: usize,
}

struct Reader<'a> {
    rest: &'a [u8],
    encoding: &'static Encoding,
}

impl<'a> Reader<'a> {
    fn bytes(&mut self, count: usize) -> Result<&'a [u8]> {
        let (head, rest) = self
            .rest
            .split_at_checked(count)
            .ok_or_else(|| error("the data is cut short"))?;
        self.rest = rest;
        Ok(head)
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(
            self.bytes(4)?.try_into().expect("four bytes"),
        ))
    }

    fn count(&mut self, limit: usize) -> Result<usize> {
        let count = self.u32()? as usize;
        if count > limit {
            return Err(error("too many entries"));
        }
        Ok(count)
    }

    fn string(&mut self) -> Result<&'a [u8]> {
        let length = self.u32()? as usize;
        self.bytes(length)
    }

    fn text(&mut self) -> Result<String> {
        Ok(decode_text(self.string()?, self.encoding))
    }

    fn end(&self) -> Result<()> {
        if self.rest.is_empty() {
            Ok(())
        } else {
            Err(error("unexpected data after a field"))
        }
    }

    /// A whole field of name and value pairs; values stay raw.
    fn string_map(&mut self) -> Result<Vec<(String, &'a [u8])>> {
        let map = (0..self.count(MAX_ENTRIES)?)
            .map(|_| Ok((self.text()?, self.string()?)))
            .collect::<Result<_>>()?;
        self.end()?;
        Ok(map)
    }

    /// Source line, tag name, attributes.
    fn command(&mut self) -> Result<Command> {
        self.u32()?;
        let name = self.text()?;
        let attrs = (0..self.count(4096)?)
            .map(|_| Ok((self.text()?, self.text()?)))
            .collect::<Result<_>>()?;
        Ok(Command { name, attrs })
    }

    /// A whole field of layer ids and their commands.
    fn layers(&mut self) -> Result<Vec<Layer>> {
        let mut layers = Vec::new();
        let mut total = 0;
        for _ in 0..self.count(MAX_ENTRIES)? {
            let id = self.text()?;
            let count = self.count(MAX_ENTRIES - total)?;
            total += count;
            let commands = (0..count).map(|_| self.command()).collect::<Result<_>>()?;
            layers.push(Layer { id, commands });
        }
        self.end()?;
        Ok(layers)
    }

    fn frame_head(&mut self) -> Result<Frame> {
        self.u32()?; // index
        Ok(Frame {
            return_line: self.u32()? as usize,
            script: self.text()?,
            line: self.u32()? as usize,
        })
    }

    /// A frame with its pending commands and the one that was running.
    fn frame(&mut self) -> Result<Frame> {
        let frame = self.frame_head()?;
        for _ in 0..self.count(4096)? {
            self.command()?;
        }
        self.command()?;
        Ok(frame)
    }
}

/// The message boxes (field 25): after each layer id, a group count, a group
/// type, then left, top, width and height. The rest of a group varies between
/// versions, so the next layer is found by its id.
fn text_rects(reader: Reader<'_>, layers: &[Layer]) -> HashMap<String, [f32; 4]> {
    let mut rects = HashMap::new();
    let mut rest = reader.rest;
    // Bounds the search for ids that are not there.
    for layer in layers.iter().take(1024) {
        let id = reader.encoding.encode(&layer.id).0;
        if id.is_empty() || id.len() > 200 {
            continue;
        }
        let needle = [&(id.len() as u32).to_le_bytes()[..], &id].concat();
        let Some(at) = rest.windows(needle.len()).position(|w| w == needle) else {
            continue;
        };
        rest = &rest[at + needle.len()..];
        let mut group = Reader {
            rest,
            encoding: reader.encoding,
        };
        let mut read = || -> Result<[f32; 4]> {
            if !(1..=64).contains(&group.u32()?) {
                return Err(error("no layout group"));
            }
            group.u32()?; // group type
            let mut rect = [0.0; 4];
            for value in &mut rect {
                *value = f32::from_bits(group.u32()?);
            }
            Ok(rect)
        };
        if let Ok(rect) = read()
            && rect.iter().all(|v| v.abs() < 100_000.0)
            && rect[2] >= 0.0
            && rect[3] >= 0.0
            && (rect[2] > 0.0 || rect[3] > 0.0)
        {
            rects.insert(layer.id.clone(), rect);
        }
    }
    rects
}

/// The image layers in the shape `openartemis::scene` reads.
fn scene(layers: &[Layer]) -> Json {
    let layers: Vec<Json> = layers
        .iter()
        .filter(|layer| !layer.id.is_empty())
        .map(|layer| {
            let mut props = Map::new();
            let mut handlers = Vec::new();
            for command in &layer.commands {
                match command.name.as_str() {
                    "lyc" | "lyprop" => {
                        for (name, value) in &command.attrs {
                            props.insert(name.clone(), value.as_str().into());
                        }
                    }
                    "lyevent" => lyevent(&layer.id, &command.attrs, &mut handlers),
                    _ => {}
                }
            }
            json!({"id": layer.id, "props": props, "handlers": handlers})
        })
        .collect();
    json!({ "layers": layers })
}

/// Turns a saved `[lyevent]` into handler rows, as running the tag would.
fn lyevent(id: &str, attrs: &Attrs, rows: &mut Vec<Json>) {
    const KNOWN: [&str; 8] = [
        "id",
        "type",
        "mode",
        "file",
        "label",
        "call",
        "handler",
        "penetration",
    ];
    // Without a type, each of these attributes names a Lua function.
    const BY_ATTRIBUTE: [(&str, &str); 6] = [
        ("click", "click"),
        ("over", "rollover"),
        ("out", "rollout"),
        ("dragin", "dragin"),
        ("drag", "drag"),
        ("dragout", "dragout"),
    ];
    let get = |name: &str| attrs.get(name).map_or("", String::as_str);
    let (mode, kind) = (get("mode"), get("type"));
    if mode == "reset" {
        rows.retain(|row| !kind.is_empty() && row["type"] != kind);
        return;
    }
    let on = |name: &str| get(name).parse::<i64>().is_ok_and(|v| v != 0);
    let extra: Attrs = attrs
        .iter()
        .filter(|(name, _)| !KNOWN.contains(&name.as_str()))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let row = |kind: &str, function: Option<&str>| {
        let mut params = extra.clone();
        let mut handler = get("handler");
        if let Some(function) = function {
            params.insert("function".into(), function.into());
            if handler.is_empty() {
                handler = "calllua";
            }
        }
        let mut filter = extra.clone();
        let fields = [
            ("id", id),
            ("type", kind),
            ("mode", mode),
            ("file", get("file")),
            ("label", get("label")),
            ("handler", get("handler")),
            ("call", if on("call") { "1" } else { "" }),
            ("penetration", if on("penetration") { "1" } else { "" }),
        ];
        for (name, value) in fields {
            if !value.is_empty() {
                filter.insert(name.into(), value.into());
            }
        }
        json!({
            "type": kind,
            "enabled": mode != "disable",
            "handler": handler,
            "file": get("file"),
            "label": get("label"),
            "call": on("call"),
            "penetration": on("penetration"),
            "params": params,
            "filter_params": filter,
        })
    };
    if !kind.is_empty() {
        rows.push(row(kind, None));
        return;
    }
    for (attribute, kind) in BY_ATTRIBUTE {
        if let Some(function) = attrs.get(attribute) {
            rows.push(row(kind, Some(function)));
        }
    }
}

/// The message layers in the shape `openartemis::message_text` reads.
fn text_layers(layers: &[Layer], active: &str, rects: &HashMap<String, [f32; 4]>) -> Json {
    let layers: Vec<Json> = layers
        .iter()
        .filter(|layer| !layer.id.is_empty())
        .filter_map(|layer| {
            let mut text = String::new();
            let mut font = Attrs::new();
            for command in &layer.commands {
                match command.name.as_str() {
                    "print" => text.extend(command.attrs.get("data").map(String::as_str)),
                    "rt" => text.push('\n'),
                    "font" => font.extend(command.attrs.clone()),
                    _ => {}
                }
            }
            font.remove("id");
            let is_active = layer.id == active;
            // Most layers are empty name and ruby boxes.
            if text.is_empty() && !is_active {
                return None;
            }
            if let Some(rect) = rects.get(&layer.id) {
                for (name, value) in ["left", "top", "width", "height"].iter().zip(rect) {
                    font.insert((*name).into(), value.to_string());
                }
            }
            Some(json!({"id": layer.id, "active": is_active, "text": text, "font": font}))
        })
        .collect();
    json!({ "text_layers": layers })
}

/// The music command (field 29) in the shape `openartemis::audio` reads.
fn audio(command: Command) -> Option<Json> {
    let get = |name: &str| command.attrs.get(name).map_or("", String::as_str);
    let number = |name: &str, default: i64| get(name).parse().unwrap_or(default);
    (command.name == "splay" && !get("file").is_empty()).then(|| {
        json!({"bgm": {
            "id": "bgm",
            "file": get("file"),
            "loop_play": !matches!(get("loop"), "" | "0"),
            "gain": number("gain", 1000),
            "pan": number("pan", 0),
        }})
    })
}

/// Converts a Pluto table to JSON text; `None` if `raw` is not one. String
/// lengths are a native `size_t`, so both widths are tried.
fn pluto(raw: &[u8], encoding: &'static Encoding, depth: usize) -> Option<String> {
    // An object header: 1, a reference number, then the type (5 is a table).
    if depth > 8 || raw.len() < 12 || raw[..4] != [1, 0, 0, 0] || raw[8..12] != [5, 0, 0, 0] {
        return None;
    }
    [8, 4].into_iter().find_map(|word| {
        let mut reader = Pluto {
            reader: Reader {
                rest: raw,
                encoding,
            },
            word,
            size: 0,
            references: HashMap::new(),
            nesting: depth,
        };
        let (value, _) = reader.value(0).ok()?;
        reader.reader.end().ok()?;
        Some(value.to_string())
    })
}

struct Pluto<'a> {
    reader: Reader<'a>,
    word: usize,
    size: usize,
    /// Each object with its size; `None` while a table is being read.
    references: HashMap<u32, Option<(Json, usize)>>,
    /// Tables stored as strings inside tables.
    nesting: usize,
}

impl Pluto<'_> {
    fn add(&mut self, size: usize) -> Result<()> {
        self.size = self.size.saturating_add(size);
        if self.size > MAX_PLUTO_SIZE {
            return Err(error("a table is too large"));
        }
        Ok(())
    }

    /// Returns the value and whether it is nil.
    fn value(&mut self, depth: usize) -> Result<(Json, bool)> {
        if depth > MAX_DEPTH {
            return Err(error("tables are nested too deeply"));
        }
        self.add(VALUE_COST)?;
        let first = self.reader.u32()?;
        let reference = self.reader.u32()?;
        match (first, reference) {
            (0, 0) => return Ok((Json::Null, true)),
            (0, _) => {
                let (value, size) = match self.references.get(&reference) {
                    Some(Some((value, size))) => (value, *size),
                    // A table that holds itself has no JSON form.
                    Some(None) => return Ok((Json::Null, false)),
                    None => return Err(error("dangling table reference")),
                };
                let value = value.clone();
                self.add(size)?;
                return Ok((value, false));
            }
            (1, 1..) if !self.references.contains_key(&reference) => {}
            _ => return Err(error("bad Pluto object")),
        }
        let before = self.size;
        let value = match self.reader.u32()? {
            1 => Json::Bool(self.reader.u32()? != 0),
            3 => {
                let bytes = self.reader.bytes(8)?.try_into().expect("eight bytes");
                number(f64::from_le_bytes(bytes))
            }
            4 => {
                let mut length = [0; 8];
                length[..self.word].copy_from_slice(self.reader.bytes(self.word)?);
                let length = usize::try_from(u64::from_le_bytes(length))
                    .map_err(|_| error("bad string length"))?;
                let bytes = self.reader.bytes(length)?;
                let encoding = self.reader.encoding;
                self.add(length)?;
                Json::String(
                    pluto(bytes, encoding, self.nesting + 1)
                        .unwrap_or_else(|| decode_text(bytes, encoding)),
                )
            }
            5 => {
                if self.reader.u32()? != 0 {
                    return Err(error("tables with persist hooks are not supported"));
                }
                self.value(depth + 1)?; // metatable
                self.references.insert(reference, None);
                let mut map = Map::new();
                loop {
                    let (key, nil) = self.value(depth + 1)?;
                    if nil {
                        break;
                    }
                    let (value, _) = self.value(depth + 1)?;
                    match key {
                        Json::String(key) => map.insert(key, value),
                        Json::Number(_) | Json::Bool(_) => map.insert(key.to_string(), value),
                        _ => None,
                    };
                }
                Json::Object(map)
            }
            kind => return Err(error(&format!("unsupported Pluto type {kind}"))),
        };
        let size = self.size - before + VALUE_COST;
        self.references
            .insert(reference, Some((value.clone(), size)));
        Ok((value, false))
    }
}

/// Lua has only doubles; whole ones are written as integers.
fn number(value: f64) -> Json {
    if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        Json::from(value as i64)
    } else {
        Number::from_f64(value).map_or(Json::Null, Json::Number)
    }
}

#[cfg(test)]
mod tests;
