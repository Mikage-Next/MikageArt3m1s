// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mikage contributors

use super::*;
use encoding_rs::SHIFT_JIS;
use std::io::Write;

fn int(value: u32) -> Vec<u8> {
    value.to_le_bytes().to_vec()
}

fn string(value: impl AsRef<[u8]>) -> Vec<u8> {
    let value = value.as_ref();
    [int(value.len() as u32), value.to_vec()].concat()
}

fn list(items: &[Vec<u8>]) -> Vec<u8> {
    [int(items.len() as u32), items.concat()].concat()
}

fn pairs(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let entries: Vec<_> = entries
        .iter()
        .map(|(key, value)| [string(key), string(value)].concat())
        .collect();
    list(&entries)
}

fn command(name: &str, attrs: &[(&str, &str)]) -> Vec<u8> {
    let attrs: Vec<(&str, &[u8])> = attrs.iter().map(|(k, v)| (*k, v.as_bytes())).collect();
    [int(1), string(name), pairs(&attrs)].concat()
}

fn layer(id: &str, commands: &[Vec<u8>]) -> Vec<u8> {
    [string(id), list(commands)].concat()
}

fn frame(return_line: u32, script: &str, line: u32) -> Vec<u8> {
    [
        int(0),
        int(return_line),
        string(script),
        int(line),
        int(0),
        command("", &[]),
    ]
    .concat()
}

fn compress(magic: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    zlib.write_all(payload).unwrap();
    [
        magic.to_vec(),
        int(1003),
        int(payload.len() as u32),
        zlib.finish().unwrap(),
    ]
    .concat()
}

/// The payload: root fields, then for a numbered save the variable bank.
fn payload(fields: &[(u32, Vec<u8>)], bank: Option<Vec<u8>>) -> Vec<u8> {
    let mut data = Vec::new();
    let mut root = Vec::new();
    for (id, value) in fields {
        root.push((*id, data.len() as u32));
        data.extend(value);
    }
    let mut objects = Vec::new();
    if let Some(bank) = bank {
        let start = data.len() as u32;
        root.push((30, start));
        data.extend(bank);
        objects.push((start, vec![(2, start)]));
    }
    objects.insert(0, (0, root));
    let directory = data.len() as u32;
    data.extend(int(objects.len() as u32));
    for (start, fields) in objects {
        data.extend(int(start));
        data.extend(int(fields.len() as u32));
        for (id, offset) in fields {
            data.extend([int(id), int(offset)].concat());
        }
    }
    data.extend(int(directory));
    data
}

fn object(reference: u32, kind: u32, body: &[u8]) -> Vec<u8> {
    [int(1), int(reference), int(kind), body.to_vec()].concat()
}

fn pluto_string(reference: u32, value: &[u8], word: usize) -> Vec<u8> {
    let length = (value.len() as u64).to_le_bytes();
    object(reference, 4, &[&length[..word], value].concat())
}

/// `entries` are keys and values in turn.
fn table(reference: u32, entries: &[Vec<u8>]) -> Vec<u8> {
    let nil = vec![0; 8];
    let body = [int(0), nil.clone(), entries.concat(), nil].concat();
    object(reference, 5, &body)
}

/// `{ name = "あ" (CP932), [1] = 2, again = <the same string> }`
fn sample_table(word: usize) -> Vec<u8> {
    table(
        1,
        &[
            pluto_string(2, b"name", word),
            pluto_string(3, &[0x82, 0xa0], word),
            object(4, 3, &1f64.to_le_bytes()),
            object(5, 3, &2f64.to_le_bytes()),
            pluto_string(6, b"again", word),
            [int(0), int(3)].concat(),
        ],
    )
}

fn numbered() -> Vec<u8> {
    let frames = list(&[
        frame(8, "inner.asb", 40),
        frame(3, "middle.asb", 20),
        frame(0, "outer.asb", 10),
    ]);
    let images = list(&[layer(
        "1.0",
        &[
            command("lyc", &[("id", "1.0"), ("file", "bg")]),
            command("lyprop", &[("id", "1.0"), ("alpha", "128")]),
            command("lyevent", &[("id", "1.0"), ("click", "f"), ("key", "k")]),
        ],
    )]);
    let texts = list(&[
        layer(
            "msg",
            &[
                command("font", &[("size", "30")]),
                command("print", &[("data", "one")]),
                command("rt", &[]),
                command("print", &[("data", "two")]),
            ],
        ),
        layer("empty", &[]),
    ]);
    let rect: Vec<u8> = [10.0f32, 20.0, 300.0, 100.0]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let rects = [int(1), string("msg"), int(1), int(0), rect].concat();
    let table = sample_table(8);
    payload(
        &[
            (4, frames),
            (11, string("msg")),
            (24, texts),
            (25, rects),
            (26, images),
            (29, command("splay", &[("file", "song"), ("loop", "1")])),
        ],
        Some(pairs(&[
            ("scr", &table),
            ("count", b"3"),
            ("s.savepath", b"x"),
        ])),
    )
}

#[test]
fn converts_a_numbered_save() {
    let save = decode_save(&compress(b"BOWS", &numbered()), SHIFT_JIS).unwrap();
    assert_eq!(
        (save.current_script.as_str(), save.current_line),
        ("inner.asb", 40)
    );
    let stack: Vec<_> = save
        .call_stack
        .iter()
        .map(|f| (f.script.as_str(), f.return_line))
        .collect();
    assert_eq!(stack, [("outer.asb", 3), ("middle.asb", 8)]);
    assert!(save.scene_holds_menu);
    assert_eq!(
        save.variables.get("count"),
        Some(&Value::String("3".into()))
    );
    let scr = save.variables.get("scr").unwrap().as_string();
    assert_eq!(
        serde_json::from_str::<Json>(&scr).unwrap(),
        json!({"name": "あ", "1": 2, "again": "あ"})
    );
    let scene = save.scene.unwrap();
    let layer = scene.get("1.0").unwrap();
    assert_eq!(
        (layer.file.as_deref(), layer.props.alpha),
        (Some("bg"), Some(128))
    );
    let click = &layer.event_handlers["click"];
    assert_eq!(click.handler.as_deref(), Some("calllua"));
    assert_eq!(click.params["function"], "f");
    assert_eq!(click.params["key"], "k");
    let text = save.message_text.unwrap();
    assert_eq!(text.active_layer.as_deref(), Some("msg"));
    assert_eq!(text.layers.len(), 1);
    assert_eq!(text.layers[0].tags.len(), 3);
    assert_eq!(text.layers[0].page_font["width"], "300");
    assert_eq!(save.audio.unwrap().bgm.unwrap().file, "song");
}

#[test]
fn converts_system_and_global_saves() {
    let config = sample_table(4);
    let system = payload(
        &[(
            1,
            pairs(&[("s.bgmvol", b"500"), ("s.savepath", b"x"), ("s.id", b"007")]),
        )],
        None,
    );
    let values = decode_variables(&compress(b"BOWX", &system), SHIFT_JIS).unwrap();
    assert_eq!(values.len(), 2);
    assert_eq!(values["bgmvol"], Value::Int(500));
    assert_eq!(values["id"], Value::String("007".into()));

    let lines = list(&[[string("a.asb"), list(&[int(7), int(2)])].concat()]);
    let global = payload(&[(1, lines), (2, pairs(&[("g.config", &config)]))], None);
    let global = compress(b"BOWG", &global);
    let values = decode_variables(&global, SHIFT_JIS).unwrap();
    assert!(values["config"].as_string().contains("\"name\":\"あ\""));
    assert_eq!(
        decode_read_lines(&global, SHIFT_JIS).unwrap()["a.asb"],
        [7, 2]
    );
}

#[test]
fn survives_cycles_and_shared_tables() {
    let cycle = table(1, &[pluto_string(2, b"me", 8), [int(0), int(1)].concat()]);
    assert_eq!(pluto(&cycle, SHIFT_JIS, 0).unwrap(), r#"{"me":null}"#);
    // Each table holds the previous one twice, doubling the output every time.
    let number = |n: u32| object(100 + n, 3, &f64::from(n).to_le_bytes());
    let mut inner = table(1, &[number(1), number(2)]);
    for level in 2..40 {
        let again = [int(0), int(level - 1)].concat();
        inner = table(
            level,
            &[number(level * 2), inner, number(level * 2 + 1), again],
        );
    }
    assert_eq!(pluto(&inner, SHIFT_JIS, 0), None);
}

#[test]
fn survives_damaged_files() {
    let good = numbered();
    let file = compress(b"BOWS", &good);
    for end in 0..file.len() {
        assert!(decode_save(&file[..end], SHIFT_JIS).is_err());
    }
    assert!(decode_save(&[file.clone(), vec![0]].concat(), SHIFT_JIS).is_err());
    for at in 0..file.len() {
        let mut bad = file.clone();
        bad[at] ^= 0xff;
        let _ = decode_save(&bad, SHIFT_JIS);
    }
    // The same damage inside the compressed data reaches the parsers.
    for at in 0..good.len() {
        for flip in [0x01, 0x80, 0xff] {
            let mut bad = good.clone();
            bad[at] ^= flip;
            let _ = decode_save(&compress(b"BOWS", &bad), SHIFT_JIS);
        }
        let _ = decode_save(&compress(b"BOWS", &good[..at]), SHIFT_JIS);
    }
}
