# Mikage fork notes

Upstream: `Alphaly2K/art3m1s-core` `main`. Our branch: `mikage`. Forked at `c3f8ef7`.

## Removed from upstream

- `crates/engines`, `src/ffi/engines`, `src/ffi/support`, `crates/art3m1s-native-render`: adapters for other engines and the renderer they share.
- `crates/artemis-{metal,media,shader}-host`: desktop hosts for the v2 interface.
- `tools`, the `*host*` scripts, `.github`, `.idea`: Flutter/C#/D3D bindings, desktop smoke tests, probes, CI.
- `crates/art3m1s-emote` and the `emote` module of `crates/art3m1s-render`: E-mote is played by MikageMotion.
- `GOAL.md` and docs about the removed parts.

Kept on purpose: the Vulkan backend (headless runs on Linux), the GL backend (opt-in, wired into the C interface), and `crates/artemis-core` (the v2 core build).

## Changed files

- `Cargo.toml`: dependencies and features of the removed crates are gone. Default features are `metal-backend` and `vulkan-backend`; upstream defaulted to GL and got the native backends through `art3m1s-native-render`.
- `build.rs`, `src/lib.rs`, `src/ffi/mod.rs`, `src/host/logging.rs`: references to other engines removed.
- Movie soundtracks: `video_audio_play` carries the movie's resource path (`file`) at once and `video_audio_stop` ends it; the Host decodes. Upstream decoded to a temporary WAV first (`decode_audio_to_wav`, removed; `PcmDecoder` streams).
- `src/host/files.rs`: loose files and saves are found whatever their case.
- `src/runtime/script.rs`: a finished `[video]` on a script line is stepped over; it played again before. A failed Lua block can be stepped over (`host_skip_failed_lua`, as in the original engine); it ran again every frame before.
- `crates/asb-interpreter/src/interpreter.rs`: a game that jumps away from the wait of a loaded save drops it; the first click was lost before.
- `crates/art3m1s-render`: Metal and Vulkan draw a layer whose mask is missing, as GL does.
- E-mote: a model is drawn as one group (`LayerContent` in `crates/art3m1s-render/src/draw.rs`), so its blend modes stay inside it and it fades as one picture. Masks are nested `alpha-mask` groups instead of stencil bits, several model files can be loaded together, and `backdrop-blend` does the blends 256 to 267 on Metal and Vulkan. GL draws those as normal parts; mosaic and blur parts (268, 269) are left out.
- `group-composite` keeps light added over transparent parts.
- `src/runtime/project.rs`: the host can name the save folder (`host_set_savepath`).

## Added

- `crates/mikage-artemis` (GPL-3.0-or-later): the C interface the app uses, with its own mixer and a headless runner (`mikage-artemis-run`). It makes the root package a Cargo workspace.
- `src/runtime/host_controls.rs`, `src/text/glyph/fallback.rs` (GPL-3.0-or-later): what that host needs from the core: the game's controls and menu buttons, and fallback fonts.
- `src/artemis_emote.rs` (GPL-3.0-or-later, rewritten): plays models with [MikageMotion](https://github.com/Mikage-Next/MikageMotion), a Cargo git dependency pinned by `rev` in both core manifests, and turns its frame plans into draw commands.
- `src/save/openartemis.rs` (GPL-3.0-or-later): reads saves from openArtemis, the engine Mikage used before. `src/runtime/save_io.rs` calls it for numbered saves, `saveg.dat` and `system.dat`, and keeps the old file as `<name>.openartemis` before replacing it.
- `src/save/official.rs` (GPL-3.0-or-later): reads the original engine's `BOWX`, `BOWG` and `BOWS` saves (ported from openArtemis); nothing writes them. `src/runtime/save_io.rs` uses it like the above and keeps the old file as `<name>.official`. Read history is imported only while there is no `aread.dat`. Adds `flate2` to the `legacy` feature.

## Upstream syncs

Merge `upstream/main` into `mikage`. For modify/delete conflicts in the paths above, `git rm` them again, and check for new files there: they merge without a conflict.
