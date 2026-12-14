# `rustudio --serve` protocol

A windowless rustudio (src/headless.rs) for automation and CI. No display,
no Xvfb, no Studio panels: one process per session, driven by JSON lines.

```
VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json RUSTUDIO_NO_AUDIO=1 rustudio --serve
```

- stdin: one JSON command per line. stdout: one JSON reply per line, in order.
  Everything else rustudio prints goes to stderr.
- First line out: `{"ok":true,"ready":true,"adapter":null,"studio_content":"version-…","rustudio":"0.11.2","protocol":1}`
  (`adapter` is null until the GPU exists, see "No GPU until a picture" below)
  (`studio_content`: the Studio build whose built-in content is installed; null if none).
- Every reply has `ok` and `ms`; failures have `error`. Pass `"id"` to get it echoed back.
- Output lines are `{"level":"info|warning|error","text":…}`; a line from an engine
  stub (`… is a stub (it does nothing here)`) also has `"stub":true`: the client should
  treat what that test showed as unverified.
- Game time only moves on `step`, by exact 1/60 s ticks, as fast as the CPU allows
  (not real time). Nothing is drawn except on `screenshot`.

| Command | Fields | Reply |
|---|---|---|
| `ping` | | |
| `version` | | `rustudio` (version), `protocol` (this document's version, 1), `studio_content` (pinned Studio build or null) |
| `new` / `demo` | | `parts` |
| `open` | `path` (.rbxl/.rbxlx/.rbxm/.rbxmx/project) | `parts`, `lossless`; when false also `lossy` (what can't be kept) and `warning` |
| `save` | `path` (format from extension) | Play must be stopped. Written to a temporary file, read back, then renamed over. **Refused over a file opened lossy** |
| `luau` | `code`, `side`: `edit` (default when stopped) / `server` (default in Play) / `client` | `output` |
| `play` / `run` | | Play = F5 (player + character), Run = F8 (server only) |
| `step` | `seconds` (default 1) | `game_time`, `playing`, `output` |
| `stop` | | Play changes are discarded, as in Studio |
| `camera` | `pos`:[x,y,z] + `look_at`:[x,y,z], or `frame_all`:true | `pos`, `forward`, `focus` (what the camera orbits; set by frame_all). In Play the game's camera wins |
| `screenshot` | `path`, `width`=1280, `height`=720, `wait_assets`=15 s | 3D view + the game's GUI only |
| `output` | `since` (index) | `output`, `next` |
| `stats` | | `playing`, `game_time`, `parts`, `assets_busy`, `rss_mb`, `gpu` (adapter, null before the first screenshot) |
| `sync_export` | `dir`, `containers`? (default: the script services, not Workspace), `name`?, `place_id`?, `game_id`? | Writes the open place as a Rojo/Argon project folder: `project`, `scripts`, `models`, `folders`, `warnings` |
| `sync_attach` | `project` (absolute .project.json or folder), `on_attach`=`place` (`files`, `preview`), `two_way`=true, `code_only`=false, `syncback_props`=true (every property edit to its file) | Keeps the folder and the place in step (File Sync); never asks, never remembers, never deletes objects no file describes (keep unknowns). Reply = `sync_status` |
| `sync_flush` | `ms`=400 | Runs editor frames so changes on disk reach the place and place edits reach their files. Reply = `sync_status` |
| `sync_status` | `log_lines`=30 | `status`, `summary`, `attached`, `mappings`, `changes_applied`, `waiting_for_play_to_stop`, `error`, `log` |
| `sync_diff` | `source_diffs`, `diff_lines` | What "files win" would change now (nothing changed) |
| `sync_apply` | `skip` | Applies (or drops) a batch that waits |
| `sync_detach` | | |
| `quit` | | |

`edit` Luau runs on the place itself with the command bar's identity, so its changes
save. It runs in one edit-mode Luau state that lasts as long as the open place
(`RunService:IsEdit()` true): modules, connections and `shared` carry over between
calls, so a client can host its own plugin code this way. A chunk's
first return value (string, number, boolean) comes back as `result`. `server`/`client` Luau runs inside a `task.spawn` in the Play session, so it may
yield (`ComputeAsync`, `WaitForChild`, `task.wait`) and continues as `step` runs.

Try it: `headless/drive.py target/release/rustudio commands.jsonl`.

## File Sync (upstream's, src/file_sync)

`sync_export` + `sync_attach` turn the place's scripts into files: edits on disk
reach the place, and (two-way) edits in the place (Luau, the plugin's tools) are
written to their files. Changes happen on editor frames, which `--serve` only runs
inside commands: call `sync_flush` after writing files and before reading them.
During Play/Run disk changes wait and apply when it stops. `game.rbxl` beside the
project holds everything not exported; the opened place stays the source of truth.

## No GPU until a picture

A session starts as rustudio's `--no-render` editor: no GPU device, no renderer.
Edits, Luau, Run/Play and `step` need none. The first `screenshot` makes the
device (lavapipe: ~6 s once) and it stays for the session.
`RUSTUDIO_SERVE_GPU=eager` makes it at start instead. `{"cmd":"gpu_release"}` gives it back
(`{ok, released, rss_mb}`; ~3 s to make again on the next screenshot, same picture).
Demo place: 58 MB edit / 116 MB Play without a GPU, ~1 GB once it exists
(lavapipe's "GPU" memory is the container's RAM); ready in 0.5 s, was 2.7 s.

## Never losing a user's data (src/save_guard.rs)

Roblox adds property types and file chunks with Studio updates, and rbx-dom's
decoders skip what they don't know (with only a log line). So `open` checks every
file: it records what the decoder skipped or converted, and round-trips what was
loaded (encode, decode, compare: properties, children, references; float noise
under 1e-5 and NaN = NaN are equal). Anything missing makes the file **lossy**:

- `open` succeeds, with `"lossless": false` and the findings in `lossy`;
- `save` to the same path is refused, so the original is never overwritten;
- `save` to another path works and repeats the findings.

The client should tell the user, and not publish a lossy file over the live place.
Checked on Roblox's own 48 built-in models: all lossless except a signed
CoreScripts package (chunks `HASH`/`SIGN`, a new script-source type), which is
lossy for real.

## Pinned Studio build

`headless/studio-version` names the Studio build (`version-…`) whose built-in
content (default character, PlayerModule, sky, fonts) a release uses.
`headless/Dockerfile` installs exactly that build (`RUSTUDIO_STUDIO_VERSION`) and
sets `RUSTUDIO_NO_STUDIO_FETCH=1`, so containers never download anything else.
`scripts/studio-version.sh` reports whether Roblox has shipped a newer build (exit
10) and `--pin` moves the pin; a new pin ships only as a new, tested image.
The image also carries `api-dump.json` (`RUSTUDIO_API_DUMP`): rustudio reads it at
run time for Roblox's enums and reflection, and by default looks in the folder it
was compiled in, which doesn't exist in a container (Enum.ProjectionType etc.
went missing and the default camera script errored). So a release pins three
things together: rustudio's code, the API dump and the Studio content.

Without network a container still runs, but avatars (meshes, clothing) and other
assets come from Roblox's CDN, so the character is invisible offline.

Outside the image (no `RUSTUDIO_NO_STUDIO_FETCH`), `--serve` installs that
content itself on first run, before the ready line (about 30 s), as the
desktop app does; `RUSTUDIO_STUDIO_VERSION` picks the build.

## Screenshots

A `screenshot` draws until what the picture needs has landed (downloads,
texture decodes, material and terrain texture packs, the sky and light grid),
at most `wait_assets` seconds, so the first picture of a place is complete.
Quality is pinned at level 21 (full) so pictures don't depend on how fast the
machine is; `RUSTUDIO_AUTO_QUALITY_LEVEL=1…21` picks another level.

## `input` (headless fork)

`{"cmd":"input","steps":[{"key":"W","hold":1.5},{"key":"Space","at":0.5},{"click":[640,360]},{"type":"hi"},{"wheel":-2},{"move":[dx,dy]}]}`
while playing: keyboard and mouse input to the game, queued at game times (`at`, `hold` in seconds
from now) and played out by stepping (at most 30 s of game time, plus 0.2 s for the game to react).
Keys are egui names (`A`, `Space`, `Enter`, `ArrowUp`, `shift+w`); clicks are pixels in a
1280×720 screenshot. Answers `{ok, game_time, playing, output}`.

## `profile` (headless fork)

`{"cmd":"profile","seconds":5,"top":20,"spikes":5}` while playing: steps the game for `seconds` of
game time with upstream's profiler and Luau script profiler on, and answers
`{ok, report, game_time, playing, output}`; `report` is `rustudio-profile-report/1`
(`profiler::report::report_json`): frame-time percentiles, scopes (scripts by name, engine phases),
spikes.
