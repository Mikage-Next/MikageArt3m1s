// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use serde_json::json;

/// A 48 kHz stereo 16-bit WAV of `frames` frames starting at `first`.
fn wav(first: i16, frames: i16) -> Vec<u8> {
    let data = frames as u32 * 4;
    let mut out = Vec::new();
    out.extend(b"RIFF");
    out.extend((36 + data).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(SAMPLE_RATE.to_le_bytes());
    out.extend((SAMPLE_RATE * 4).to_le_bytes());
    out.extend(4u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(data.to_le_bytes());
    for i in 0..frames {
        out.extend((first + i).to_le_bytes());
        out.extend((-(first + i)).to_le_bytes());
    }
    out
}

fn left(first: i16, frames: i16) -> impl Iterator<Item = f32> {
    (first..first + frames).map(|v| f32::from(v) / 32768.0)
}

fn resources(name: &str) -> (std::path::PathBuf, HostResources) {
    let dir = std::env::temp_dir().join(format!("mikage-mixer-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("intro_a.wav"), wav(1000, 1000)).unwrap();
    std::fs::write(dir.join("intro_b.wav"), wav(5000, 700)).unwrap();
    std::fs::write(dir.join("flat.wav"), wav(16000, 4000)).unwrap();
    let resources = HostResources::new();
    resources.mount_directory(&dir).unwrap();
    (dir, resources)
}

fn play(token: u64, key: Key, path: &str) -> Play {
    Play {
        token,
        key,
        paths: vec![path.into()],
        loop_paths: Vec::new(),
        looped: false,
        gain: 1.0,
        pan: 0.0,
        fade: 0,
    }
}

fn mix(mixer: &mut Mixer, frames: usize) -> Vec<f32> {
    let mut out = vec![0.0; frames * 2];
    // Block edges must not show.
    for block in out.chunks_mut(2 * 317) {
        mixer.mix(block);
    }
    out
}

fn assert_close(got: &[f32], want: impl Iterator<Item = f32>) {
    let want: Vec<f32> = want.collect();
    assert_eq!(got.len() / 2, want.len());
    for (i, (frame, want)) in got.chunks_exact(2).zip(want).enumerate() {
        assert!(
            (frame[0] - want).abs() < 1e-4,
            "frame {i}: {} != {want}",
            frame[0]
        );
    }
}

#[test]
fn an_ab_loop_has_no_gap() {
    let (dir, resources) = resources("loop");
    let mut mixer = Mixer::new(resources);
    mixer.apply(Command::Play(Play {
        loop_paths: vec!["intro_b".into()],
        looped: true,
        ..play(1, Key::Bgm, "intro_a")
    }));
    let out = mix(&mut mixer, 3000);
    assert_close(
        &out,
        left(1000, 1000)
            .chain(left(5000, 700))
            .chain(left(5000, 700))
            .chain(left(5000, 600)),
    );
    assert!(mixer.finished.is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn ends_fades_and_stops() {
    let (dir, resources) = resources("fade");
    let mut mixer = Mixer::new(resources);
    mixer.apply(Command::Play(play(1, Key::Se("a".into()), "intro_b")));
    mixer.apply(Command::Play(play(2, Key::Se("missing".into()), "no_such")));
    assert_eq!(mixer.finished, [2]);
    let out = mix(&mut mixer, 800);
    assert_close(&out, left(5000, 700).chain(std::iter::repeat_n(0.0, 100)));
    assert_eq!(mixer.finished, [2, 1]);
    assert!(mixer.voices.is_empty());

    // Fade in over 1000 frames, then a stop with the de-click ramp.
    mixer.apply(Command::Play(Play {
        fade: 1000,
        ..play(3, Key::Bgm, "flat")
    }));
    let out = mix(&mut mixer, 1000);
    assert_close(
        &out,
        left(16000, 1000)
            .enumerate()
            .map(|(i, v)| v * i as f32 / 1000.0),
    );
    mixer.apply(Command::Stop(Key::Bgm, 0));
    let n = DECLICK as i16;
    let out = mix(&mut mixer, 400);
    assert_close(
        &out,
        left(17000, n)
            .enumerate()
            .map(|(i, v)| v * (1.0 - i as f32 / f32::from(n)))
            .chain(std::iter::repeat_n(0.0, 400 - n as usize)),
    );
    assert!(mixer.voices.is_empty());
    assert_eq!(mixer.finished, [2, 1], "a stopped voice is not reported");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn only_the_current_sound_of_an_id_is_reported() {
    let (dir, resources) = resources("current");
    let mut audio = Audio::new(resources).unwrap();
    let mut output = audio.take_output().unwrap();
    let se = |file: &str| json!({"id": "1", "file": file, "gain": 500, "pan": -1000});
    audio.command("audio_se_play", &se("intro_b"));
    audio.command("audio_se_play", &se("intro_a"));
    let mut heard = Vec::new();
    let mut finished = Vec::new();
    let mut block = [0.0; 200];
    for _ in 0..2000 {
        if output.buffered_frames() >= 100 {
            output.render(&mut block);
            heard.extend_from_slice(&block);
        } else {
            std::thread::sleep(Duration::from_millis(1));
        }
        finished.extend(audio.finished());
        if !finished.is_empty() {
            break;
        }
    }
    assert_eq!(finished, [Some("1".to_string())]);
    // The end is reported when it is mixed, ahead of the pull.
    while output.buffered_frames() > 0 {
        output.render(&mut block);
        heard.extend_from_slice(&block);
    }
    // Full left pan at half gain: the right channel is silent.
    assert!(heard.chunks_exact(2).all(|frame| frame[1] == 0.0));
    assert!(heard.iter().any(|&sample| sample > 0.0));
    drop(audio);
    output.render(&mut block);
    assert_eq!(block, [0.0; 200]);
    let _ = std::fs::remove_dir_all(dir);
}
