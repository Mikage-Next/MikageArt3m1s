// SPDX-License-Identifier: GPL-3.0-or-later
//! A made-up game run through the session. The tests that need a Vulkan device
//! are ignored by default.

use mikage_artemis::audio::AudioOutput;
use mikage_artemis::session::*;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const INI: &str = "[WINDOWS]\nWIDTH=320\nHEIGHT=240\nBOOT=boot.iet\nCHARSET=UTF-8\n";

const SCRIPT: &str = r#"*top
[lyc id="1" color="ff0000" width="320" height="240"]
[lyc id="2" file="ui/bt_qsave"]
[lyprop id="2" left="100" top="50"]
[lyevent id="2" type="click" file="boot.iet" label="on_save" call="1"]
[splay file="bgm_a"]
[setonsoundfinish id="s1" file="boot.iet" label="se_done" call="1"]
[seplay id="s1" file="se"]
[video file="missing.mp4"]
[caption data="ready"]
[@]
[caption data="one"]
[@]
[caption data="two"]
[stop]

*on_save
[caption data="saved"]
[return]

*se_done
[caption data="se_done"]
[return]
"#;

fn wav(samples: impl ExactSizeIterator<Item = i16>) -> Vec<u8> {
    let data = samples.len() as u32 * 4;
    let mut out = Vec::new();
    out.extend(b"RIFF");
    out.extend((36 + data).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(48_000u32.to_le_bytes());
    out.extend(192_000u32.to_le_bytes());
    out.extend(4u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(data.to_le_bytes());
    for sample in samples {
        out.extend(sample.to_le_bytes());
        out.extend(sample.to_le_bytes());
    }
    out
}

struct Game(PathBuf);

impl Game {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("mikage-game-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("ui")).unwrap();
        std::fs::write(dir.join("system.ini"), INI).unwrap();
        std::fs::write(dir.join("boot.iet"), SCRIPT).unwrap();
        std::fs::write(dir.join("bgm_a.wav"), wav((0..3000).map(|i| 100 + i))).unwrap();
        std::fs::write(dir.join("bgm_b.wav"), wav((0..2000).map(|i| -100 - i))).unwrap();
        std::fs::write(dir.join("se.wav"), wav((0..4800).map(|_| 0))).unwrap();
        image::save_buffer(
            dir.join("ui/bt_qsave.png"),
            &[0, 0, 255, 255].repeat(40 * 20),
            40,
            20,
            image::ExtendedColorType::Rgba8,
        )
        .unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Game {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Run {
    session: Session,
    audio: AudioOutput,
    sound: Vec<f32>,
    captions: Vec<String>,
}

impl Run {
    fn open(game: &Game) -> Self {
        let mut session = Session::open(&Config {
            game_dir: game.path().into(),
            save_dir: game.path().join("save"),
            ..Default::default()
        })
        .unwrap();
        session.set_headless_render(true);
        let audio = session.audio().unwrap();
        assert!(session.audio().is_none());
        Self {
            session,
            audio,
            sound: Vec::new(),
            captions: Vec::new(),
        }
    }

    fn step(&mut self, count: usize) {
        for _ in 0..count {
            assert_eq!(self.session.step(16), Status::Running);
            while let Some(event) = self.session.next_event() {
                if event.kind == EVENT_CAPTION {
                    self.captions.push(event.text);
                }
            }
            let deadline = Instant::now() + Duration::from_millis(20);
            while self.audio.buffered_frames() < 768 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            let mut block = vec![0.0; self.audio.buffered_frames().min(768) * 2];
            self.audio.render(&mut block);
            self.sound.extend(block);
        }
    }

    fn saw(&self, caption: &str) -> usize {
        self.captions.iter().filter(|c| *c == caption).count()
    }

    fn pixel(&mut self, x: usize, y: usize) -> [u8; 4] {
        let mut pixels = vec![0; 320 * 240 * 4];
        assert_eq!(self.session.capture(&mut pixels), pixels.len());
        pixels[(y * 320 + x) * 4..][..4].try_into().unwrap()
    }

    /// Press and release between two steps.
    fn click(&mut self, x: i32, y: i32) {
        self.session.pointer_move(x, y);
        self.session.pointer_button(1, true);
        self.session.pointer_button(1, false);
    }
}

#[test]
#[ignore = "needs a Vulkan device"]
fn a_game_boots_draws_sounds_and_takes_input() {
    let game = Game::new("play");
    let mut run = Run::open(&game);
    assert_eq!(run.session.platform(), "windows");
    assert_eq!(run.session.screen_size(), (320, 240));

    run.step(40);
    assert_eq!(run.saw("ready"), 1);
    assert_eq!(
        run.saw("se_done"),
        1,
        "the finished effect fired its handler"
    );
    assert_eq!(run.pixel(10, 10), [255, 0, 0, 255]);
    assert_eq!(run.pixel(120, 60), [0, 0, 255, 255]);

    // The intro once, then the loop part over and over, without a gap.
    let expected = (0..3000)
        .map(|i| 100 + i)
        .chain((0..).map(|i| -100 - i % 2000))
        .map(|v: i32| v as f32 / 32768.0);
    assert!(run.sound.len() > 2 * 10_000);
    for (i, (frame, want)) in run.sound.chunks_exact(2).zip(expected).enumerate() {
        assert!(
            (frame[0] - want).abs() < 1e-4,
            "frame {i}: {} != {want}",
            frame[0]
        );
    }

    run.click(10, 200);
    run.step(10);
    assert_eq!((run.saw("one"), run.saw("two")), (1, 0));

    let controls = run.session.controls();
    assert_ne!(controls & CONTROL_CAN_QUICK_SAVE, 0);
    assert_ne!(controls & CONTROL_CAN_AUTO, 0);
    assert_ne!(controls & CONTROL_CAN_SKIP, 0);
    assert_eq!(
        controls & (CONTROL_CAN_QUICK_LOAD | CONTROL_CAN_BACKLOG | CONTROL_AUTO),
        0
    );
    assert!(!run.session.run_command(COMMAND_QUICK_LOAD));
    assert!(!run.session.run_command(COMMAND_BACKLOG));
    assert!(run.session.run_command(COMMAND_QUICK_SAVE));
    run.step(20);
    assert_eq!(run.saw("saved"), 1);
    assert_eq!(run.saw("two"), 0, "the tap went to the button only");

    assert!(run.session.run_command(COMMAND_AUTO));
    assert_ne!(run.session.controls() & CONTROL_AUTO, 0);
    assert!(run.session.run_command(COMMAND_AUTO));
    assert_eq!(run.session.controls() & CONTROL_AUTO, 0);

    // Two quick clicks: the second is not lost.
    run.click(10, 200);
    run.click(10, 200);
    run.step(10);
    assert_eq!(run.saw("two"), 1);

    run.session.set_focused(false);
    run.session.set_focused(true);
    run.step(2);

    let Run {
        session, mut audio, ..
    } = run;
    drop(session);
    let mut block = [1.0; 512];
    audio.render(&mut block);
    assert_eq!(block, [0.0; 512]);
}

#[test]
#[ignore = "needs a Vulkan device"]
fn the_c_interface_opens_and_closes() {
    use mikage_artemis::*;
    use std::ffi::{CStr, CString};

    let game = Game::new("ffi");
    let game_dir = CString::new(game.path().to_str().unwrap()).unwrap();
    let save_dir = CString::new(game.path().join("save").to_str().unwrap()).unwrap();
    let config = ArtemisConfig {
        struct_size: std::mem::size_of::<ArtemisConfig>() as u32,
        game_dir: game_dir.as_ptr(),
        save_dir: save_dir.as_ptr(),
        platform: std::ptr::null(),
    };
    // SAFETY: the calls follow the header.
    unsafe {
        let session = artemis_open(&config);
        assert!(
            !session.is_null(),
            "{:?}",
            CStr::from_ptr(artemis_last_error())
        );
        assert_eq!(CStr::from_ptr(artemis_platform(session)), c"windows");
        let audio = artemis_audio(session);
        for _ in 0..4 {
            assert_eq!(artemis_step(session, 16), 0);
        }
        let mut event: ArtemisEvent = std::mem::zeroed();
        event.struct_size = std::mem::size_of::<ArtemisEvent>() as u32;
        assert_eq!(artemis_next_event(session, &mut event), 1);
        assert_eq!(CStr::from_ptr(event.text), c"ready");
        // Without a surface nothing is drawn until the picture is asked for.
        let mut pixels = vec![0u8; 320 * 240 * 4];
        let written = artemis_capture(session, pixels.as_mut_ptr(), pixels.len() as u64);
        assert_eq!(written, pixels.len() as u64);
        assert_eq!(pixels[..4], [255, 0, 0, 255]);
        artemis_close(session);
        let mut sound = [1.0f32; 64];
        artemis_audio_render(audio, sound.as_mut_ptr(), 32);
        assert_eq!(sound, [0.0; 64]);
        artemis_audio_release(audio);
    }
}

#[test]
fn a_folder_without_system_ini_is_refused() {
    let dir = std::env::temp_dir().join(format!("mikage-game-empty-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let error = Session::open(&Config {
        game_dir: dir.clone(),
        save_dir: dir.join("save"),
        ..Default::default()
    })
    .err()
    .unwrap();
    assert!(error.contains("system.ini"), "{error}");
    let _ = std::fs::remove_dir_all(dir);
}
