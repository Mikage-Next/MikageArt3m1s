# Mikage fork notes

Upstream: `Alphaly2K/art3m1s-core` `main`. Our branch: `mikage`. Forked at `c3f8ef7`.

## Removed from upstream

- `crates/engines`, `src/ffi/engines`, `src/ffi/support`, `crates/art3m1s-native-render`: adapters for other engines and the renderer they share.
- `crates/artemis-{metal,media,shader}-host`: desktop hosts for the v2 interface.
- `tools`, the `*host*` scripts, `.github`, `.idea`: Flutter/C#/D3D bindings, desktop smoke tests, probes, CI.
- `GOAL.md` and docs about the removed parts.

Kept on purpose: the Vulkan backend (headless runs on Linux), the GL backend (opt-in, wired into the C interface), and `crates/artemis-core` (the v2 core build).

## Changed files

- `Cargo.toml`: dependencies and features of the removed crates are gone. Default features are `metal-backend` and `vulkan-backend`; upstream defaulted to GL and got the native backends through `art3m1s-native-render`.
- `build.rs`, `src/lib.rs`, `src/ffi/mod.rs`, `src/host/logging.rs`: references to other engines removed.

## Added

- `src/save/openartemis.rs` (GPL-3.0-or-later): reads saves from openArtemis, the engine Mikage used before. `src/runtime/save_io.rs` calls it for numbered saves, `saveg.dat` and `system.dat`, and keeps the old file as `<name>.openartemis` before replacing it.

## Upstream syncs

Merge `upstream/main` into `mikage`. For modify/delete conflicts in the paths above, `git rm` them again, and check for new files there: they merge without a conflict.
