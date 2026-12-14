# Headless spike — 2026-11-09

Can stock rustudio (upstream 10111af, unmodified) edit, Play and screenshot
with no GPU and no real display? **Yes.**

Setup: Ubuntu 24.04 container, Mesa 25.2 lavapipe (`VK_ICD_FILENAMES=…/lvp_icd.json`),
Xvfb `:99`, `RUSTUDIO_HEADLESS_CHILD=1` (skip the gamescope re-exec), `RUSTUDIO_NO_AUDIO=1`.
Not run under gVisor yet.

| Run | Wall time | Peak RSS | Result |
|---|---|---|---|
| `--demo --screenshot` (4 CPUs) | 22 s | 638 MB | screenshot OK, 8 fps |
| `--demo --play --seconds 30 --luau server edit.luau@2 --shots 5,25` (1 CPU, `taskset`) | 28 s | 809 MB | Luau edit applied, character spawned, Output captured, 3 fps |

Build: `cargo build --release` 287 s on 4 CPUs, 71 MB binary. Extra apt packages:
`libasound2-dev libudev-dev pkg-config libxkbcommon-dev libxkbcommon-x11-0 libwayland-dev libssl-dev mesa-vulkan-drivers`.
Studio content: 3 s, ~100 MB in `~/.local/share/rustudio`.

## Findings

1. **Game time is tied to frame rate.** At 3 fps on 1 CPU, a shot taken 25 s in showed
   "Playing 2.1 s". A "run Play for 30 s" job only simulates a few seconds. The fork needs a
   fixed-timestep mode for headless runs (step physics + scripts by 1/60 s per tick, render only
   when a screenshot is due) so game time is exact and independent of CPU speed.
2. **Memory is tight for 1 GiB.** 809 MB peak in Play on a tiny place. Real games will
   exceed 1 GiB, so Studio pods need ~2 GiB, or the fork must skip the editor UI / render at lower
   resolution.
3. **It renders the full editor UI.** Screenshots include Studio chrome; `--shots` also writes a
   `.view.png` with the 3D viewport only, which is what users should see.
4. **Needs a display today** (winit/eframe panics without X: it crashed until `libxkbcommon-x11`
   was installed and Xvfb ran). A true headless mode (wgpu offscreen surface, no winit) removes Xvfb.
5. **Avatar assets download from Roblox's CDN during Play**; containers need that network access.
6. The `PathfindingService:CreatePath()` call printed no stub warning; check whether stub
   warnings only fire on the method that does nothing (ComputeAsync).

## Next

- Test inside a gVisor sandbox (1 vCPU / 1 GiB, then 2 GiB).
- Fork work, in order: fixed-timestep headless mode → long-running JSON command server
  (`open`, `luau`, `play`, `step`, `screenshot`, `output`, `save`) → drop winit/Xvfb.

# Round 2: `--serve` (no window, fixed step)

Same container, **1 CPU** (`taskset -c 0`), **no DISPLAY, no Xvfb**, lavapipe.

| Step | Time |
|---|---|
| process start → ready (GPU device, no window) | 0.9 s |
| open demo place | <0.01 s |
| edit Luau (insert a part) | 0.17 s |
| first screenshot 960×540 (shader compile, material/sky upload) | 1.7 s |
| later screenshots | 0.27 s |
| start Play (server + client + avatar) | 0.55 s |
| **step 30 s of game time** | **3.1 s** (~10× faster than real time; round 1 was ~10× slower) |
| whole session (edit, shot, save, Play 30 s, shot) | **8 s** (round 1: 28 s and no exact game time) |

Memory: 215 MB idle with a place open → 512 MB after the first screenshot →
~775 MB in Play. `RUSTUDIO_MATPACKS=0` and `LP_NUM_THREADS=1` changed nothing measurable.
PathfindingService now works (path Status Success): upstream has implemented it.

Next to make it smaller/faster: profile the first screenshot (+300 MB, 1.5 s: likely
llvmpipe shader JIT and full-size textures; try a lower texture budget and Mesa's shader
cache), skip the client side for `run`, smaller sky faces in headless mode.

# Round 3: memory, with no quality changes

Rule: nothing that changes a pixel or a game result. Every 3D setting (2048² shadow
maps, 1024² sky, 4× MSAA, light grid, SSAO, material packs) is untouched; the
edit-mode screenshot is pixel-identical before and after.

Measured with `headless/drive.py` (`#mem` lines print RSS by mapping), heaptrack
(`cargo build --profile profiling`) and a temporary allocation log in wgpu.

| Change | Where | Saves |
|---|---|---|
| Free each animation asset's decoded Model once it's parsed into the clip table (it was kept, parentless, for the whole session: every Keyframe and Pose instance, both sides) | `src/library.luau` `load_sequence` (upstream file; a general fix, worth sending upstream) | ~100 MB in Play |
| wgpu `MemoryHints::MemoryUsage`: tighter GPU memory blocks (with lavapipe GPU memory is RAM) | `src/headless.rs` | ~60 MB (245 → 185 MB) |
| glibc `M_ARENA_MAX=2` + `malloc_trim` after each command | `src/headless.rs` | ~40 MB |
| `VK_ICD_FILENAMES=…/lvp_icd.json` (don't load every vendor's Vulkan driver) | environment | ~8 MB |

Result, same demo session on 1 CPU:

| | Before | After |
|---|---|---|
| Place open | 215 MB | 215 MB |
| In Play, after a screenshot | 766 MB | **569 MB** |
| Peak (during Play start) | 776 MB | 690 MB |

What's left, in Play: ~185 MB GPU resources (see the list below), ~225 MB heap
(of which ~160 MB is lavapipe's own: mostly the ~30 render pipelines the renderer
compiles up front), ~56 MB LLVM, ~35 MB the binary.

GPU resources at 960×540 (all quality settings, kept): sun shadow map 16 MB, light
shadow depth 16 MB + moments 32 MB, sky 32 MB (+ 8 MB previous sky), light grid
8 + 16 MB, water normals 8.5 MB, MSAA colour 16 MB + depth 8 MB, HDR/copies ~10 MB.

Ideas that also keep quality, not done yet:
- Create render pipelines on first use instead of all ~30 up front (less lavapipe
  memory and a faster first screenshot for places that don't use water/terrain/etc.).
  Large change to upstream `render.rs`, so better proposed upstream.
- Drop the previous sky texture as soon as the new one is uploaded (8 MB).
- Shadow "moments" texture only when a shadow-casting local light exists (32 MB).

Found on the way: Play screenshots of the same session differ run to run around the
character (its animation phase), so something in Play still depends on real time
(likely when the avatar/animation downloads finish). To fix for reproducible tests.

# After merging upstream 11e0c30 (native animation, sun shadow cascades, faster runtime)

Same demo session, 1 CPU: stepping 25 s of game time 2.5 s → **1.2 s**; screenshots
1.4–1.7 s → 2.7–3.1 s and Play RSS 569 → 668 MB (peak 862 MB), from upstream's
Studio-style 4-cascade sun shadow atlas (GPU memory 185 → 268 MB). That's a fidelity
gain, so it stays. Save guard: unchanged (47/48 of Roblox's models lossless).
