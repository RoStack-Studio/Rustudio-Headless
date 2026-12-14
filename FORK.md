# Rustudio-Headless

A fork of [rippelz/rustudio](https://github.com/rippelz/rustudio) that runs
headless (no window, no GPU until needed) and is driven over a JSON command
interface. We patch on top of upstream and keep pulling its updates.

## Branches

| Branch | What |
|---|---|
| `upstream` | Exact mirror of `rippelz/rustudio` `main`. Never commit to it. |
| `main` | `upstream` + our patches. What we build and ship. |
| feature branches | Branched from `main`, merged back into `main`. |

## Pulling upstream updates

```
scripts/sync-upstream.sh      # updates `upstream`, then merges it into `main`
```

It fast-forwards `upstream` to rippelz's `main`, pushes it, and merges it into
`main` (a merge, not a rebase, so `main`'s history never gets rewritten).
Fix any conflicts, run `cargo build --release && cargo test`, then push `main`.

## Keeping merges painless

Upstream is active, so every line we change in their files is a future conflict.

- Put our code in **new files** (`src/headless/`, a new crate under `crates/`)
  rather than editing theirs. Hook in with the smallest possible change in
  upstream files (one `mod` line, one match arm in `main.rs`).
- Gate behaviour behind our own flags/env vars (`--serve`, `RUSTUDIO_HEADLESS*`)
  so upstream defaults stay untouched.
- Generic fixes (engine gaps, bugs): send them
  upstream as PRs, so they stop being our patch.
- Log every patch to an upstream file in the table below.

## Our code

- `src/headless.rs`: `rustudio --serve`, the windowless JSON command server ([headless/PROTOCOL.md](headless/PROTOCOL.md)).
- `src/save_guard.rs`: refuses to save over files rustudio couldn't read completely.
- `headless/`: protocol doc, `drive.py` test driver, spike results, `Dockerfile`, `studio-version` (the pinned Studio build).
- `scripts/studio-version.sh`: is Roblox's Studio newer than our pin?

## Our changes to upstream files

| File | Why |
|---|---|
| `.github/workflows/ci.yml` | The fork runs only the Linux check/tests on GitHub; macOS, Windows and release packaging only in `rippelz/rustudio` (macOS minutes bill at 10×, Windows 2×; the fork ships the Linux image) |
| `src/lib.rs` | `pub mod headless;` (Linux only: `--serve` uses glibc malloc tuning and Unix fds) and the `--serve` early exit in `run()`, right after `crash::install()` (0.3: `main.rs` only calls `run()`) |
| `crates/rustudio-core/src/studio_content.rs` | `RUSTUDIO_STUDIO_VERSION` installs a pinned build; `installed_version()` |
| `src/file_sync/mod.rs` | `file_sync_write_back` re-reads the project tree after writing files, so a new instance's file is matched and later edits reach it (send upstream) |
| `crates/rustudio-core/src/core_scripts.rs` | `warm(path)`: decodes the CoreScripts patch into its cache ahead of time (headless sessions do it after opening, so the first Play doesn't) |
| `crates/rustudio-render/src/matpack.rs` | `pending()`: how many material/terrain packs are still loading, so a `--serve` screenshot waits for them (send upstream) |
| `vendor/luau0-src/luau/CodeGen/src/lcodegen.cpp` | `luau_codegen_supported()` caches `isSupported()` (mlua asks on every call; it was ~6% of starting Play) |

## License

MIT OR Apache-2.0, same as upstream (`LICENSE-MIT`, `LICENSE-APACHE`). Keep
upstream's copyright notices.

## Sync log

- **2026-11-16: rustudio 0.2.0** (rippelz `b323418`, 29 commits after `11e0c30`). Two patches dropped,
  upstream now has them: `src/app.rs` (headless.rs builds the editor with upstream's windowless
  `RustudioApp::new_in`, update check off via `RUSTUDIO_NO_UPDATE_CHECK`) and `src/runtime.rs`
  (`World::new(doc, RunMode::Edit)` replaces our `World.edit`). `headless_harness()` fills 0.2.0's new
  Harness fields (`no_plugins: true`: installed/local plugins never load in a session). Verified: release
  build, `cargo test -- headless save_guard`, a plugin-tool smoke test (save,
  screenshot), headless play/step/stop with a server script's output.
- **2026-11-20: rustudio 0.3.3-alpha.3** (rippelz `89507b6`, 35 commits after `b323418`). Upstream split
  into workspace crates (`crates/rustudio-{core,engine,player,render,physics,net,account,profiler-ui}`):
  `main.rs` is now a stub that calls `rustudio::run()` (src/lib.rs), so the `--serve` hook moved to
  `lib.rs`; `studio_content.rs` and `library.luau` moved into crates (patches carried over; the pin
  now uses upstream's `studio_version()` check). `Cargo.toml`'s `log` patch dropped (upstream depends
  on it). headless.rs: crate paths (`rustudio_engine::runtime`, `rustudio_core::doc`, …), the editor's
  play state is `ed.game.*`, and `Harness` wraps 0.3's `RunHarness`. Protocol unchanged. Verified:
  release build, `cargo test --lib -- save_guard headless`, a plugin-tool smoke test (
  tools, save, screenshot), drive.py: edit Luau, save/open lossless, Run + server Luau, Play +
  screenshot. Demo place RSS without rendering: 357 MB edit, 414 MB Play (0.2.0: ~570 MB Play).
- **2026-11-20: GPU on demand** (ours, headless.rs): sessions start without a GPU (upstream's
  `--no-render` editor: `Game::new(None)`, `run.no_render`) and `ensure_gpu()` makes the device and
  renderer on the first screenshot. Demo: 58/116 MB edit/Play (was 357/414). Verified: plugin-tool smoke test,
  drive.py screenshots in edit and Play after a no-GPU Play.
- **2026-11-20: File Sync in `--serve`** (ours, headless.rs): `frame()` runs `file_sync_tick()`; commands
  `sync_export/attach/flush/status/diff/apply/detach` reuse upstream's MCP agent functions
  (src/file_sync/agent.rs) with unattended settings (no prompts, nothing remembered). Verified: both
  directions, new/deleted files, edits during Run applied after stop.
- **2026-11-22: CI minutes.** `ci.yml` as above. `headless-image.yml` builds the binary on the runner with
  rust-cache (ubuntu-24.04, toolchain 1.97.0, like the image) and the Dockerfile copies it
  (`--build-arg BIN_FROM=prebuilt`, `dist/rustudio`); a plain `docker build` still compiles inside.
  Checked: the prebuilt image builds in ~35 s and answers ping/demo/luau/stats.
- **2026-11-26: rippelz 0.6.0** (`7c2ce14`, 37 commits from 0.3.3-alpha.3: 0.3.3–0.3.4, 0.4.0, 0.5.0–0.5.2,
  0.6.0). Also brought `claude/ecstatic-goodall-rixntn` (0.3.3-alpha.3 merge, `--no-render`, File Sync in
  `--serve`, CI) onto `main`, which it had never reached. One conflict: `library.luau` `load_sequence`
  (upstream hoisted `n`/`temporary` for its "Failed to load animation" warning; our `decoded` cleanup kept).
  For sessions: faster place open and lower idle CPU (0.3.4), CoreGui hidden in headless runs (cleaner
  screenshots, 0.5.2), GPU errors logged instead of crashing and low-VRAM OOM handling (0.4.0/0.6.0),
  chunked publish over 7 MiB (Studio's path, not ours), Play parity fixes (teleports, R6, StarterGui, sky).
- **2026-11-28: lighter sessions** (ours). `gpu_release` (headless.rs): drops the software GPU, its
  renderer and every cache of renderer ids (meshes, textures, draw caches, lighting, `scene.doc_id = 0` for
  a full rebuild), then `malloc_trim`; the next screenshot makes it again. Demo place: 855 → 230 MB, the
  picture after recreating is pixel-identical. Play starts faster: CoreScripts decoded in the background
  after opening (`core_scripts::warm`) and `luau_codegen_supported()` cached: first Play 2.1 → 1.3 s,
  later ones 1.15 → 0.85 s (no sandbox, 4 cores). Verified: `cargo test --lib -- headless save_guard`,
  `rustudio-core` `core_scripts` tests, a plugin-tool smoke test (all tools, save, screenshot).
- **2026-12-14: rippelz 0.11.2** (`bf65533`, 698 commits after 0.6.0). `library.luau` patch dropped:
  upstream's `load_sequence` now frees the decoded model itself. headless.rs: `Editor` and `Renderer`
  are boxed, `HarnessInput::inject` takes the device scale, `Harness` gained add-on and Device
  Simulator fields (all off in a session). Added the `version` command (protocol 1) and
  `headless/smoke.py`, run by `headless-image.yml` on pull requests. Verified: release build,
  `cargo test --lib -- headless save_guard`, smoke.py, and demo / screenshot / gpu_release /
  sync_export / play / step / input / profile with lavapipe.
- **2026-12-14: complete first screenshots** (ours, headless.rs). Textures, terrain, sky and lights were
  missing or wrong in `--serve` pictures: (1) the hand-copied per-frame asset pump missed 0.7+'s
  worker-thread mesh parses (now calls upstream's `Game::poll_assets`); (2) a screenshot drew one
  frame and read it back before material packs, the sky, the light grid and terrain textures landed
  (now draws until they have, as upstream's MCP screenshot waits, bounded by `wait_assets`);
  (3) automatic quality adapted to lavapipe's frame times, so pictures changed from one shot to
  the next (pinned at 21, `RUSTUDIO_AUTO_QUALITY_LEVEL` overrides); (4) outside the image Studio's
  content was never downloaded (`--serve` exits before the app's background install), so no sky,
  material textures or default character (now installed before the ready line). Also: pipeline cache
  as `Game::new`. Verified against `rustudio --headless --screenshot` on the fidelity corpus
  (atmos, materials2 pixel-matching at the same camera) and a terrain/water/brick/wood/PointLight
  place, first shot vs later shots.
