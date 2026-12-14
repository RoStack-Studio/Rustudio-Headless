//! `rustudio --serve`: a windowless rustudio driven by JSON commands.
//!
//! A windowless JSON command server, driven by a client over stdin/stdout (see FORK.md / headless/PROTOCOL.md).
//! No winit, no eframe, no Studio panels: an [`Editor`] with a GPU device made
//! without a surface (lavapipe is fine), stepped by a fixed 1/60 s so game
//! time is exact on any CPU, and drawn only when a screenshot is asked for.
//! Then only the 3D viewport and the game's own GUI are drawn, into an
//! offscreen texture.
//!
//! One JSON object per line on stdin; one JSON reply per line on stdout.
//! Everything else rustudio prints goes to stderr.


/// Version of the JSON command protocol (headless/PROTOCOL.md). Bumped when a
/// command or reply field changes incompatibly.
pub const PROTOCOL_VERSION: u32 = 1;

use crate::app::{Editor, Harness, Level};
use rustudio_engine::runtime::{RunMode, Side};
use egui_wgpu::wgpu;
use serde_json::{json, Value as J};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[path = "save_guard.rs"]
mod save_guard;

const DT: f32 = 1.0 / 60.0;

pub fn serve() -> i32 {
    // Fewer malloc arenas: rustudio's worker threads otherwise each grow
    // their own, holding freed memory apart (~60 MB in a Play session).
    // SAFETY: mallopt before any other thread exists.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
    }
    // Screenshots must not depend on how fast this machine drew the frames
    // before them: automatic quality (crates/rustudio-render/src/quality.rs)
    // adapts to measured frame times, so a session pins it, at full quality
    // unless RUSTUDIO_AUTO_QUALITY_LEVEL (1-21) says otherwise.
    if std::env::var_os("RUSTUDIO_AUTO_QUALITY_LEVEL").is_none() {
        std::env::set_var("RUSTUDIO_AUTO_QUALITY_LEVEL", "21");
    }
    let mut out = protocol_stdout();
    save_guard::install();
    // Studio's built-in content (sky, material and terrain textures, default
    // character, fonts) on first run, as the desktop app downloads it, but
    // before the ready line so no picture or Play ever starts without it.
    // The Docker image bakes it in and sets RUSTUDIO_NO_STUDIO_FETCH.
    if rustudio_core::studio_content::installed().is_none() && std::env::var_os("RUSTUDIO_NO_STUDIO_FETCH").is_none() {
        if let Err(e) = rustudio_core::studio_content::install(&|m| eprintln!("studio content: {m}")) {
            eprintln!("studio content: {e} (continuing without it)");
        }
    }
    let t0 = Instant::now();
    let mut s = match Session::new() {
        Ok(s) => s,
        Err(e) => {
            let _ = writeln!(out, "{}", json!({"ok": false, "error": e}));
            return 1;
        }
    };
    let _ = writeln!(
        out,
        "{}",
        json!({
            "ok": true,
            "ready": true,
            "adapter": s.adapter,
            "studio_content": rustudio_core::studio_content::installed_version(),
            "rustudio": env!("CARGO_PKG_VERSION"),
            "protocol": PROTOCOL_VERSION,
            "ms": t0.elapsed().as_millis() as u64,
        })
    );
    let _ = out.flush();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let started = Instant::now();
        let (reply, quit) = match serde_json::from_str::<J>(&line) {
            Ok(cmd) => {
                let quit = cmd["cmd"] == "quit";
                let mut r = match s.handle(&cmd) {
                    Ok(v) => v,
                    Err(e) => json!({"ok": false, "error": e}),
                };
                if let Some(id) = cmd.get("id") {
                    r["id"] = id.clone();
                }
                r["ms"] = json!(started.elapsed().as_millis() as u64);
                (r, quit)
            }
            Err(e) => (json!({"ok": false, "error": format!("bad JSON: {e}")}), false),
        };
        let _ = writeln!(out, "{reply}");
        let _ = out.flush();
        // Hand memory freed by the command back to the OS while idle.
        // SAFETY: plain glibc call.
        unsafe {
            libc::malloc_trim(0);
        }
        if quit {
            break;
        }
    }
    0
}

/// Replies get the real stdout; fd 1 becomes stderr so stray prints can't
/// corrupt the protocol.
fn protocol_stdout() -> std::fs::File {
    use std::os::fd::FromRawFd;
    // SAFETY: dup/dup2 on the process's own standard descriptors.
    unsafe {
        let fd = libc::dup(1);
        libc::dup2(2, 1);
        std::fs::File::from_raw_fd(fd)
    }
}

struct Session {
    ed: Box<Editor>,
    ctx: egui::Context,
    /// The GPU device, made on the first `screenshot` (or at start with
    /// RUSTUDIO_SERVE_GPU=eager). Until then the session is rustudio's
    /// `--no-render` editor: scripts, physics and Play with no device at all.
    rs: Option<egui_wgpu::RenderState>,
    adapter: Option<String>,
    /// Game seconds stepped since Play started.
    game_time: f64,
    /// The last render size (also the viewport rect for camera maths).
    size: [u32; 2],
    /// The edit session's Luau state (see `edit_luau`); reset with the place.
    edit: Option<(rustudio_engine::runtime::Runtime, Option<rustudio_engine::runtime::World>)>,
    /// The opened file and what rustudio couldn't keep of it (save_guard.rs):
    /// a lossy file is never saved over.
    source: Option<(PathBuf, Vec<String>)>,
}

impl Session {
    fn new() -> Result<Self, String> {
        let ctx = egui::Context::default();
        // The editor as rustudio builds it for its own windowless runs
        // (RustudioApp::new_in, rustudio 0.2.0); no update check in a session.
        std::env::set_var("RUSTUDIO_NO_UPDATE_CHECK", "1");
        let mut harness = headless_harness();
        harness.run.no_render = true; // until the GPU is made (ensure_gpu)
        let mut ed = crate::app::RustudioApp::new_in(&ctx, None, None, None, harness, false).ed;
        ed.game.fixed_dt = Some(DT);
        ed.show_grid = false;
        let mut s = Session { ed, ctx, rs: None, adapter: None, game_time: 0.0, size: [1280, 720], source: None, edit: None };
        if std::env::var("RUSTUDIO_SERVE_GPU").as_deref() == Ok("eager") {
            s.ensure_gpu()?;
        }
        s.frame(false, false);
        Ok(s)
    }

    /// Makes the GPU device and the renderer once, the first time a picture is
    /// needed (as Game::new does for a windowed editor).
    fn ensure_gpu(&mut self) -> Result<(), String> {
        if self.rs.is_some() {
            return Ok(());
        }
        let mut setup = egui_wgpu::WgpuSetupCreateNew::without_display_handle();
        let descriptor = setup.device_descriptor.clone();
        setup.device_descriptor = std::sync::Arc::new(move |adapter| {
            let mut d = descriptor(adapter);
            d.required_limits.max_sampled_textures_per_shader_stage = 24;
            // Tighter memory blocks: same resources and pixels, less slack
            // (with lavapipe "GPU" memory is the container's RAM).
            d.memory_hints = wgpu::MemoryHints::MemoryUsage;
            d
        });
        let config = egui_wgpu::WgpuConfiguration {
            wgpu_setup: egui_wgpu::WgpuSetup::CreateNew(setup),
            ..Default::default()
        };
        let instance = pollster::block_on(config.wgpu_setup.new_instance());
        let rs = pollster::block_on(egui_wgpu::RenderState::create(
            &config,
            &instance,
            None,
            egui_wgpu::RendererOptions::default(),
        ))
        .map_err(|e| format!("no GPU adapter (install mesa-vulkan-drivers for lavapipe): {e}"))?;
        let info = rs.adapter.get_info();
        self.adapter = Some(format!("{} ({:?})", info.name, info.backend));
        rustudio_render::gpu_health::watch(&rs.adapter, &rs.device);
        let caps = rustudio_render::gpu_caps::GpuCaps::of_adapter(&rs.adapter, &rs.device);
        // As Game::new does for a window: weak-GPU mode, the driver's pipeline
        // cache. (Automatic quality is private to Game; it starts at its default.)
        rustudio_core::rustudio_settings::set_weak_gpu(rustudio_render::gpu_caps::decide_lowend(&caps));
        rustudio_render::pipeline_cache::init(&rs.device, &rs.adapter.get_info(), rustudio_core::assets::cache_dir());
        self.ed.game.renderer = Some(Box::new(rustudio_render::render::Renderer::with_caps(&rs.device, &rs.queue, &caps)));
        self.ed.game.render_state = Some(rs.clone());
        self.ed.harness.run.no_render = false;
        self.ed.game.asset_gen += 1; // upload what's loaded so far
        self.rs = Some(rs);
        Ok(())
    }

    /// The opposite of ensure_gpu: drops the device, the renderer and every
    /// cache of renderer ids (they'd point at the old device's meshes), and
    /// returns the freed memory to the system. Nothing is lost: what's drawn
    /// is rebuilt from the place on the next picture.
    fn release_gpu(&mut self) -> bool {
        if self.rs.is_none() {
            return false;
        }
        let g = &mut self.ed.game;
        g.renderer = None;
        g.render_state = None;
        g.draw_cache = Default::default();
        g.vf_draw_cache = Default::default();
        g.lighting = Default::default();
        g.effects = Default::default();
        // Renderer slots live in these: start them over (decoded again from
        // the asset store's files) and rebuild the whole scene (doc_id 0).
        g.meshes = Default::default();
        g.textures = Default::default();
        g.scene.doc_id = 0;
        g.vf_scene.doc_id = 0;
        g.clothing_meshes.clear();
        g.wrap_meshes.clear();
        g.terrain_drawn = None;
        g.terrain_grass_built.clear();
        g.draws_asset_gen = 0;
        g.vf_draws_asset_gen = 0;
        g.asset_gen += 1;
        self.ed.harness.run.no_render = true;
        self.rs = None;
        self.adapter = None;
        // SAFETY: plain glibc call, no pointers; returns freed arenas to the OS.
        unsafe {
            libc::malloc_trim(0);
        }
        true
    }

    fn handle(&mut self, cmd: &J) -> Result<J, String> {
        let name = cmd["cmd"].as_str().ok_or("missing \"cmd\"")?;
        match name {
            "ping" | "quit" => Ok(json!({"ok": true})),
            "version" => Ok(json!({
                "ok": true,
                "rustudio": env!("CARGO_PKG_VERSION"),
                "protocol": PROTOCOL_VERSION,
                "studio_content": rustudio_core::studio_content::installed_version(),
            })),
            "new" => {
                self.stop();
                self.source = None;
                self.edit = None;
                self.ed.new_place();
                self.after_open()
            }
            "demo" => {
                self.stop();
                self.source = None;
                self.edit = None;
                self.ed.build_demo();
                self.after_open()
            }
            "open" => {
                self.stop();
                let path = PathBuf::from(cmd["path"].as_str().ok_or("open needs \"path\"")?);
                if !path.exists() {
                    return Err(format!("{} not found", path.display()));
                }
                let before = self.ed.game.log.len();
                self.edit = None;
                self.ed.open_path(path.clone());
                if let Some(e) = self.errors_since(before).first() {
                    return Err(e.clone());
                }
                let issues = save_guard::check(&path, &self.ed.game.doc);
                let canonical = path.canonicalize().unwrap_or(path);
                self.source = Some((canonical, issues.clone()));
                let mut r = self.after_open()?;
                r["lossless"] = json!(issues.is_empty());
                if !issues.is_empty() {
                    r["lossy"] = json!(issues);
                    r["warning"] = json!("rustudio can't keep everything in this file (probably saved by a newer Studio). It won't be saved over; save to another path.");
                }
                Ok(r)
            }
            "save" => {
                let path = PathBuf::from(cmd["path"].as_str().ok_or("save needs \"path\"")?);
                if self.ed.game.play.is_some() {
                    return Err("stop Play before saving (Play changes are discarded, as in Studio)".into());
                }
                self.save(&path)
            }
            "luau" => {
                let code = cmd["code"].as_str().ok_or("luau needs \"code\"")?;
                let playing = self.ed.game.play.is_some();
                let side = cmd["side"].as_str().unwrap_or(if playing { "server" } else { "edit" });
                let before = self.ed.game.log.len();
                let mut value = J::Null;
                let err = match side {
                    "edit" if playing => return Err("side \"edit\" needs Play stopped".into()),
                    "edit" => match self.edit_luau_value(code) {
                        Ok(v) => {
                            value = v;
                            None
                        }
                        Err(e) => Some(e),
                    },
                    "server" | "client" if !playing => return Err(format!("side \"{side}\" needs Play running")),
                    // In a task, so yielding calls (ComputeAsync, WaitForChild,
                    // task.wait) work; it resumes as `step` advances game time.
                    "server" => self.ed.game.run_luau(Side::Server, &spawned(code)),
                    "client" => self.ed.game.run_luau(Side::Client, &spawned(code)),
                    _ => return Err(format!("unknown side {side:?}: edit, server or client")),
                };
                self.frame(false, false);
                let mut r = json!({"ok": err.is_none(), "output": self.lines_since(before)});
                if !value.is_null() {
                    r["result"] = value;
                }
                if let Some(e) = err {
                    r["error"] = json!(e);
                }
                Ok(r)
            }
            "play" | "run" => {
                if self.ed.game.play.is_some() {
                    return Err("already playing".into());
                }
                let mode = if name == "run" { RunMode::Run } else { RunMode::Play };
                self.wait_loaded(Duration::from_secs(30));
                self.ed.start_play(mode);
                self.game_time = 0.0;
                if self.ed.game.play.is_none() {
                    return Err("Play didn't start (see output)".into());
                }
                Ok(json!({"ok": true}))
            }
            // Headless fork: real keyboard/mouse input to the playing game, queued at game times
            // (seconds after now) and played out by stepping: {steps:[{key,hold?,at?},
            // {click:[x,y]},{type},{move:[dx,dy]},{wheel}]}. Clicks are pixels in the screenshot.
            "input" => {
                use crate::app::HarnessAction as H;
                if self.ed.game.play.is_none() {
                    return Err("input needs Play running".into());
                }
                let steps = cmd["steps"].as_array().ok_or("input needs \"steps\": a list")?;
                let now = self.game_time as f32;
                let mut out = Vec::new();
                let mut until = now;
                for (i, st) in steps.iter().enumerate() {
                    let at = now + st["at"].as_f64().unwrap_or(0.0).max(0.0) as f32;
                    let bad = |what: &str| format!("nothing was sent: step {}: {what}", i + 1);
                    let pair = |v: &J| -> Option<(f32, f32)> {
                        let a = v.as_array()?;
                        Some((a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32))
                    };
                    if let Some(k) = st["key"].as_str() {
                        let (key, mods) = rustudio_player::run_harness::parse_harness_key(k)
                            .ok_or_else(|| bad(&format!("{k:?} isn't a key name (A, Space, Enter, ArrowUp, F1, shift+w…)")))?;
                        match st["hold"].as_f64() {
                            Some(h) if h > 0.0 => {
                                out.push((at, H::KeyState(key, mods, true)));
                                out.push((at + h as f32, H::KeyState(key, mods, false)));
                                until = until.max(at + h as f32);
                            }
                            _ => out.push((at, H::Key(key, mods))),
                        }
                    } else if let Some((x, y)) = st.get("click").and_then(pair) {
                        out.push((at, H::Click(x, y)));
                    } else if let Some(t) = st["type"].as_str() {
                        out.push((at, H::Text(t.to_string())));
                    } else if let Some(n) = st["wheel"].as_f64() {
                        out.push((at, H::Wheel(n as f32, None)));
                    } else if let Some((dx, dy)) = st.get("move").and_then(pair) {
                        out.push((at, H::MouseMotion(dx, dy)));
                    } else {
                        return Err(bad("each step needs key, click, type, wheel or move"));
                    }
                    until = until.max(at);
                }
                let before = self.ed.game.log.len();
                self.ed.harness.run.input.actions.extend(out);
                // Play it out (plus a moment for the game to react), at most 30 s of game time.
                let end = (until + 0.2).min(now + 30.0);
                while (self.game_time as f32) < end && self.ed.game.play.is_some() {
                    self.frame(true, false);
                    self.game_time += DT as f64;
                }
                Ok(json!({"ok": true, "game_time": self.game_time, "playing": self.ed.game.play.is_some(), "output": self.lines_since(before)}))
            }
            // Headless fork: profile the playing game for `seconds` of game time (frame phases,
            // spikes, and per-script Luau time): upstream's profiler report (report_json).
            "profile" => {
                if self.ed.game.play.is_none() {
                    return Err("profile needs Play running".into());
                }
                let secs = cmd["seconds"].as_f64().unwrap_or(5.0).clamp(0.5, 30.0);
                let top = cmd["top"].as_u64().unwrap_or(20).clamp(1, 100) as usize;
                let spikes = cmd["spikes"].as_u64().unwrap_or(5).clamp(0, 20) as usize;
                let prev_cfg = rustudio_core::profiler::config();
                let mut cfg = prev_cfg.clone();
                cfg.history_secs = cfg.history_secs.max(secs as f32 * 4.0 + 5.0);
                cfg.gpu_timing = false;
                rustudio_core::profiler::set_config(cfg);
                rustudio_core::profiler::enable();
                rustudio_core::profiler::resume();
                rustudio_core::profiler::clear();
                rustudio_engine::script_profiler::set_exact(false);
                rustudio_engine::script_profiler::start_recording(true);
                let before = self.ed.game.log.len();
                let n = (secs / DT as f64).round() as u64;
                for _ in 0..n {
                    self.frame(true, false);
                    // The display boundary also gathers every thread's records into the capture.
                    rustudio_core::profiler::frame(rustudio_core::profiler::FrameKind::Render);
                    self.game_time += DT as f64;
                    if self.ed.game.play.is_none() {
                        break;
                    }
                }
                rustudio_core::profiler::pause();
                let mut cap = rustudio_core::profiler::snapshot();
                let snap = rustudio_engine::script_profiler::snapshot();
                if !snap.scripts.is_empty() || snap.samples > 0 {
                    cap.extensions.insert("scripts".into(), snap.to_json());
                }
                rustudio_engine::script_profiler::stop_recording();
                rustudio_core::profiler::set_config(prev_cfg);
                let report = rustudio_core::profiler::report::report_json(&cap, top, spikes);
                Ok(json!({"ok": true, "report": report, "game_time": self.game_time, "playing": self.ed.game.play.is_some(), "output": self.lines_since(before)}))
            }
            "step" => {
                if self.ed.game.play.is_none() {
                    return Err("step needs Play running".into());
                }
                let secs = cmd["seconds"].as_f64().unwrap_or(1.0).clamp(0.0, 3600.0);
                let before = self.ed.game.log.len();
                let n = (secs / DT as f64).round() as u64;
                for _ in 0..n {
                    self.frame(true, false);
                    self.game_time += DT as f64;
                    if self.ed.game.play.is_none() {
                        break; // EndTest, Leave or an error stopped it
                    }
                }
                Ok(json!({
                    "ok": true,
                    "game_time": self.game_time,
                    "playing": self.ed.game.play.is_some(),
                    "output": self.lines_since(before),
                }))
            }
            "stop" => {
                self.stop();
                Ok(json!({"ok": true}))
            }
            "camera" => {
                let v3 = |k: &str| -> Option<glam::Vec3> {
                    let a = cmd[k].as_array()?;
                    Some(glam::Vec3::new(
                        a.first()?.as_f64()? as f32,
                        a.get(1)?.as_f64()? as f32,
                        a.get(2)?.as_f64()? as f32,
                    ))
                };
                if cmd["frame_all"].as_bool() == Some(true) {
                    self.ed.frame_all();
                } else {
                    let pos = v3("pos").ok_or("camera needs \"pos\": [x,y,z] (and \"look_at\") or \"frame_all\": true")?;
                    let at = v3("look_at").unwrap_or(pos + self.ed.game.cam.forward());
                    let d = (at - pos).normalize_or_zero();
                    self.ed.game.cam.pos = pos;
                    self.ed.game.cam.yaw = (-d.x).atan2(-d.z);
                    self.ed.game.cam.pitch = d.y.clamp(-1.0, 1.0).asin();
                    self.ed.game.cam.focus = at;
                }
                Ok(json!({"ok": true, "pos": self.ed.game.cam.pos.to_array(), "forward": self.ed.game.cam.forward().to_array(), "focus": self.ed.game.cam.focus.to_array()}))
            }
            "screenshot" => {
                let path = PathBuf::from(cmd["path"].as_str().ok_or("screenshot needs \"path\"")?);
                let w = cmd["width"].as_u64().unwrap_or(1280).clamp(16, 4096) as u32;
                let h = cmd["height"].as_u64().unwrap_or(720).clamp(16, 4096) as u32;
                self.size = [w, h];
                self.ensure_gpu()?;
                let limit = Duration::from_secs_f64(cmd["wait_assets"].as_f64().unwrap_or(15.0).clamp(0.0, 300.0));
                let t = Instant::now();
                self.wait_loaded(limit);
                let rgba = self.render(limit.saturating_sub(t.elapsed()))?;
                let img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                crate::app::save_png(&img, &path)?;
                Ok(json!({"ok": true, "path": path, "width": w, "height": h}))
            }
            "output" => {
                let since = cmd["since"].as_u64().unwrap_or(0) as usize;
                Ok(json!({"ok": true, "next": self.ed.game.log.len(), "output": self.lines_since(since)}))
            }
            // Gives the GPU device back (lavapipe's "GPU" memory is the
            // container's RAM, ~1 GB). The next screenshot makes it again (ensure_gpu).
            "gpu_release" => {
                let released = self.release_gpu();
                Ok(json!({"ok": true, "released": released, "rss_mb": rss_mb()}))
            }
            "stats" => Ok(json!({
                "ok": true,
                "playing": self.ed.game.play.is_some(),
                "game_time": self.game_time,
                "parts": self.ed.game.scene.parts.len(),
                "assets_busy": self.ed.game.assets.busy(),
                "rss_mb": rss_mb(),
                "gpu": self.adapter,
            })),
            // File Sync (upstream src/file_sync): a Rojo/Argon project folder kept
            // in step with the place, both ways. See PROTOCOL.md.
            "sync_export" => {
                let dir = PathBuf::from(cmd["dir"].as_str().ok_or("sync_export needs \"dir\"")?);
                let mut o = crate::project_export::ExportOptions::default();
                if let Some(c) = cmd["containers"].as_array() {
                    o.containers = c.iter().filter_map(|v| v.as_str().map(String::from)).collect();
                }
                if let Some(n) = cmd["name"].as_str() {
                    o.name = n.to_string();
                }
                o.place_id = cmd["place_id"].as_u64();
                o.game_id = cmd["game_id"].as_u64();
                let r = crate::project_export::export(&self.ed.game.doc, &dir, &o)?;
                Ok(json!({"ok": true, "project": r.project_file, "scripts": r.scripts, "models": r.models, "folders": r.folders, "warnings": r.warnings}))
            }
            "sync_attach" => {
                // Unattended: never wait for a person, never remember the pair.
                self.frame(false, false); // File Sync's settings load on its first tick
                let st = &mut self.ed.file_sync.settings;
                st.auto_attach = false;
                st.prompts = crate::file_sync::settings::Prompts::Never;
                st.ask_deletes = crate::file_sync::settings::AskDeletes::Never;
                st.two_way = cmd["two_way"].as_bool().unwrap_or(true);
                st.code_only = cmd["code_only"].as_bool().unwrap_or(false);
                // Every property edit to its file, not only Source/Name (objects are tracked too).
                st.syncback_props = cmd["syncback_props"].as_bool().unwrap_or(true);
                // Never delete place objects just because no file describes them.
                st.keep_unknowns = true;
                st.keep_unknowns_live = true;
                let mut a = cmd.clone();
                a["remember"] = json!(false);
                if a["on_attach"].is_null() {
                    a["on_attach"] = json!("place");
                }
                let mut out = self.ed.file_sync_mcp_attach(&a)?;
                self.sync_flush(cmd["ms"].as_u64().unwrap_or(300));
                out["ok"] = json!(true);
                Ok(out)
            }
            "sync_flush" => {
                self.sync_flush(cmd["ms"].as_u64().unwrap_or(400));
                let mut out = self.ed.file_sync_mcp_status(&json!({"log_lines": cmd["log_lines"].as_u64().unwrap_or(20)}));
                out["ok"] = json!(true);
                Ok(out)
            }
            "sync_status" => {
                let mut out = self.ed.file_sync_mcp_status(cmd);
                out["ok"] = json!(true);
                Ok(out)
            }
            "sync_diff" => {
                let mut out = self.ed.file_sync_mcp_diff(cmd)?;
                out["ok"] = json!(true);
                Ok(out)
            }
            "sync_apply" => {
                let mut out = self.ed.file_sync_mcp_apply(cmd)?;
                self.sync_flush(200);
                out["ok"] = json!(true);
                Ok(out)
            }
            "sync_detach" => {
                let mut out = self.ed.file_sync_mcp_detach(cmd)?;
                out["ok"] = json!(true);
                Ok(out)
            }
            _ => Err(format!(
                "unknown cmd {name:?}: ping, new, demo, open, save, luau, play, run, step, stop, camera, screenshot, output, stats, sync_export, sync_attach, sync_flush, sync_status, sync_diff, sync_apply, sync_detach, quit"
            )),
        }
    }

    /// Saves atomically (a temporary file, checked, then renamed over), and
    /// never over a file opened lossy.
    fn save(&mut self, path: &std::path::Path) -> Result<J, String> {
        rustudio_core::doc::Document::kind_for(path).ok_or("save as .rbxl, .rbxlx, .rbxm or .rbxmx")?;
        let target = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let mut r = json!({"ok": true, "path": path});
        if let Some((source, issues)) = &self.source {
            if !issues.is_empty() {
                if *source == target {
                    return Err(format!(
                        "refusing to save over {}: rustudio couldn't read all of it, so this would delete data ({}). Save to another path.",
                        path.display(),
                        issues.iter().take(3).cloned().collect::<Vec<_>>().join("; ")
                    ));
                }
                r["lossy"] = json!(issues);
            }
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let tmp = path.with_file_name(format!(".{name}.rustudio-saving.{}", path.extension().and_then(|e| e.to_str()).unwrap_or("rbxl")));
        let written = self.ed.game.doc.save_to(&tmp).and_then(|_| {
            let bytes = std::fs::read(&tmp).map_err(|e| e.to_string())?;
            rustudio_core::doc::Document::decode(&bytes).map(|_| ()).map_err(|e| format!("the written file doesn't read back: {e}"))
        });
        if let Err(e) = written.and_then(|_| std::fs::rename(&tmp, path).map_err(|e| e.to_string())) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        self.ed.game.doc.path = Some(path.to_path_buf());
        self.ed.game.doc.title = name;
        Ok(r)
    }

    fn after_open(&mut self) -> Result<J, String> {
        // The CoreScripts patch, decoded in the background now so the first Play doesn't.
        if let Some(p) = rustudio_core::core_scripts::patch_path() {
            std::thread::spawn(move || {
                let _ = rustudio_core::core_scripts::warm(&p);
            });
        }
        self.frame(false, false);
        self.ed.frame_all();
        Ok(json!({"ok": true, "parts": self.ed.game.scene.parts.len()}))
    }

    fn stop(&mut self) {
        if self.ed.game.play.is_some() {
            self.ed.stop_play();
            self.frame(false, false);
        }
        self.game_time = 0.0;
    }

    /// Luau on the edit DataModel (the command bar): changes persist and save.
    /// The edit session's Luau state lives as long as the open place, so what
    /// one call sets up (required modules, connections, tables in `shared`)
    /// is there for the next: a plugin loaded once keeps working. Each call
    /// enters with the document and leaves with it, as Play's sides do.
    fn edit_luau(&mut self, code: &str) -> Option<String> {
        self.edit_luau_value(code).err()
    }

    /// `edit_luau`, with the chunk's first return value (strings, numbers,
    /// booleans; anything else as nil) for callers that want data back.
    fn edit_luau_value(&mut self, code: &str) -> Result<J, String> {
        use rustudio_engine::runtime::{Runtime, World};
        let doc = std::mem::replace(&mut self.ed.game.doc, rustudio_core::doc::Document::empty());
        let fresh = self.edit.is_none();
        if fresh {
            match Runtime::new() {
                Ok(rt) => self.edit = Some((rt, None)),
                Err(e) => {
                    self.ed.game.doc = doc;
                    return Err(e);
                }
            }
        }
        let (rt, world) = self.edit.as_mut().expect("edit runtime");
        let w = match world.take() {
            Some(mut w) => {
                w.doc = Some(doc);
                w
            }
            // The edit DataModel as a Studio plugin sees it (upstream's
            // RunMode::Edit: IsEdit() true, IsRunning() false).
            None => World::new(doc, RunMode::Edit),
        };
        rt.enter(w);
        let bound = if fresh { rt.bind_globals() } else { Ok(()) };
        let result = bound
            .and_then(|_| {
                rustudio_engine::runtime::security::with_main_identity(&rt.lua, rustudio_engine::runtime::security::COMMAND, || {
                    let env = rustudio_engine::globals_parity::harness_env(&rt.lua)?;
                    rt.lua.load(code).set_name("=command").set_environment(env).call::<mlua::Value>(())
                })
            })
            .map(|v| match v {
                mlua::Value::String(s) => json!(s.to_string_lossy()),
                mlua::Value::Number(n) => json!(n),
                mlua::Value::Integer(n) => json!(n),
                mlua::Value::Boolean(b) => json!(b),
                _ => J::Null,
            })
            .map_err(|e| rustudio_engine::runtime::describe_error(&e));
        rt.step(0.0);
        let mut w = rt.leave();
        self.ed.game.doc = w.doc.take().expect("edit document returned");
        let output = std::mem::take(&mut w.output);
        *world = Some(w);
        for (level, text) in output {
            self.ed.push_log(level, text);
        }
        if let Err(e) = &result {
            self.ed.error(e.clone());
        }
        result
    }

    /// One editor frame: asset polling, (a fixed Play step,) scene sync, and
    /// the viewport only when `draw` (its result goes to an offscreen target).
    fn frame(&mut self, step: bool, draw: bool) -> egui::FullOutput {
        let [w, h] = self.size;
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w as f32, h as f32))),
            predicted_dt: DT,
            ..Default::default()
        };
        // Headless fork: queued `input` actions, by game time, while playing.
        if step && self.ed.game.play.is_some() && !self.ed.harness.run.input.actions.is_empty() {
            let view = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w as f32, h as f32));
            let locked = self.ed.game.lock_center_held();
            let now = Some(self.game_time as f32);
            let mut input = std::mem::take(&mut self.ed.harness.run.input);
            let k = self.ed.game.device.as_ref().map_or(1.0, |v| v.k);
            input.inject(view, k, locked, now, &mut raw, |_, _| {});
            self.ed.harness.run.input = input;
        }
        // Held keys (W held for 2 s) are tracked from the raw events, as the window does.
        if self.ed.game.play.is_some() {
            self.ed.game.phys.ingest(&raw);
        }
        let ctx = self.ctx.clone();
        let ed = &mut self.ed;
        ctx.run_ui(raw, |ui| {
            ed.game.frame_no += 1;
            // Upstream's per-frame asset pump (downloads, worker decodes and mesh
            // parses, material packs, wraps): the editor calls the same.
            ed.game.poll_assets();
            if step && ed.game.play.is_some() {
                // Headless fork: keys this frame (from `input`) go to the game, as the window's do.
                ed.game_keys(ui.ctx());
                ed.play_tick(ui.ctx(), DT);
            }
            ed.project_tick();
            ed.file_sync_tick();
            ed.game.scene.sync(&mut ed.game.doc);
            if draw {
                ed.viewport_ui(ui);
            }
        })
    }

    /// Waits (real time, no game time) for downloads, the sky and the light
    /// grid, so a screenshot or Play start sees the finished place.
    fn wait_loaded(&mut self, limit: Duration) {
        let t = Instant::now();
        while t.elapsed() < limit && (self.ed.game.assets.busy() || self.ed.place_loading()) {
            self.frame(false, false);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Runs editor frames (no game time) for `ms` of real time, so File Sync's
    /// watcher debounce passes: files changed on disk reach the place, and
    /// place edits are written to their files (two-way).
    fn sync_flush(&mut self, ms: u64) {
        let until = Instant::now() + Duration::from_millis(ms.min(10_000));
        loop {
            self.frame(false, false);
            if Instant::now() >= until {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    /// Draws the 3D viewport + the game's GUI at `self.size` and reads it back.
    fn render(&mut self, limit: Duration) -> Result<Vec<u8>, String> {
        // Draw until what the picture needs has landed, as upstream's own
        // screenshot (src/mcp/exec.rs mcp_poll_shot) waits for: downloads,
        // texture decodes, draw-cache work, the sky and light grid, and the
        // material packs, then a frame that draws them (bounded by `limit`).
        let t = Instant::now();
        let mut full = self.frame(false, true);
        let mut quiet = 0;
        while t.elapsed() < limit {
            let g = &self.ed.game;
            let ready = !self.ed.place_loading()
                && g.draw_cache.waiting.is_empty()
                && rustudio_core::assets::content_queue_size() == 0
                && !g.assets.busy()
                && !g.textures.decoding()
                && !g.lighting.sky_pending()
                && !g.lighting.lightgrid_pending()
                && rustudio_render::matpack::pending() == 0
                && !(g.terrain_drawn.is_some() && g.terrain_params_dirty);
            quiet = if ready { quiet + 1 } else { 0 };
            if quiet >= 3 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
            full = self.frame(false, true);
        }
        let [w, h] = self.size;
        let rs = self.rs.as_ref().ok_or("no GPU")?;
        let prims = self.ctx.tessellate(std::mem::take(&mut full.shapes), 1.0);
        let screen = egui_wgpu::ScreenDescriptor { size_in_pixels: [w, h], pixels_per_point: 1.0 };
        let tex = rs.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("headless shot"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: rs.target_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let mut enc = rs.device.create_command_encoder(&Default::default());
        {
            let mut renderer = rs.renderer.write();
            for (id, deltas) in &full.textures_delta.set {
                for delta in deltas {
                    renderer.update_texture(&rs.device, &rs.queue, *id, delta);
                }
            }
            let extra = renderer.update_buffers(&rs.device, &rs.queue, &mut enc, &prims, &screen);
            {
                let pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("headless egui"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                renderer.render(&mut pass.forget_lifetime(), &prims, &screen);
            }
            rs.queue.submit(extra.into_iter().chain([enc.finish()]));
            for id in &full.textures_delta.free {
                renderer.free_texture(id);
            }
        }
        read_texture(rs, &tex, w, h)
    }

    fn lines_since(&self, from: usize) -> Vec<J> {
        self.ed.game.log[from.min(self.ed.game.log.len())..]
            .iter()
            .map(|l| {
                let level = match l.level {
                    Level::Info | Level::System => "info",
                    Level::Warn => "warning",
                    Level::Error => "error",
                };
                let mut v = json!({"level": level, "text": l.text});
                if l.text.contains(" is a stub") {
                    v["stub"] = json!(true);
                }
                v
            })
            .collect()
    }

    fn errors_since(&self, from: usize) -> Vec<String> {
        self.ed.game.log[from.min(self.ed.game.log.len())..]
            .iter()
            .filter(|l| l.level == Level::Error)
            .map(|l| l.text.clone())
            .collect()
    }
}

fn read_texture(rs: &egui_wgpu::RenderState, tex: &wgpu::Texture, w: u32, h: u32) -> Result<Vec<u8>, String> {
    let row = (w * 4).div_ceil(256) * 256;
    let buf = rs.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("headless readback"),
        size: (row * h) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = rs.device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) },
        },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    rs.queue.submit([enc.finish()]);
    let slice = buf.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    rs.device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| e.to_string())?;
    rx.recv().map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
    let data = slice.get_mapped_range().map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        let o = (y * row) as usize;
        out.extend_from_slice(&data[o..o + (w * 4) as usize]);
    }
    Ok(out)
}

/// `code` as a task, its errors reported to Output like a script's.
fn spawned(code: &str) -> String {
    format!("task.spawn(function(...)\n{code}\nend)")
}

fn rss_mb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmRSS:"))
                .and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
        })
        .map(|kb| kb / 1024)
        .unwrap_or(0)
}

fn headless_harness() -> Harness {
    use rustudio_player::run_harness::{HarnessInput, RunHarness};
    Harness {
        run: RunHarness {
            input: HarnessInput::default(),
            shot_after: None,
            // Upstream 0.5.2: headless runs hide Roblox's CoreGui (menus) unless asked: cleaner screenshots.
            show_core_gui: false,
            show_core_gui_explicit: false,
            log_out: None,
            started: Instant::now(),
            screenshot: None,
            screenshot_requested: false,
            start_play: false,
            bench: None,
            profile: None,
            camera: None,
            shots: Vec::new(),
            shot_next: 0,
            shot_lines: Vec::new(),
            from_play: false,
            play_started: None,
            play_game_time: None,
            frame_ms: Vec::new(),
            last_frame: None,
            no_ui: true,
            no_render: false,
            end_after: None,
            fail_on_error: false,
            result: None,
            end_value: None,
            run_frames: Vec::new(),
            run_last: None,
            run_playing: false,
            finished: false,
            held: 0.0,
        },
        selftest: None,
        ui_shots: None,
        open_roblox: None,
        team_create: None,
        roblox_picker: None,
        roblox_settings: false,
        ui_due: Vec::new(),
        overlays: false,
        // Installed/local plugins never load in a session (a client that wants
        // a plugin loads it itself through `luau` edit calls).
        plugin_files: Vec::new(),
        installed_plugins: Vec::new(),
        plugin_dirs: Vec::new(),
        no_plugins: true,
        plugins_started: false,
        // Upstream 0.7+: add-ons and the Device Simulator stay off in a session.
        addon_dirs: Vec::new(),
        with_addons: false,
        no_addons: true,
        device: None,
        start_play_multi: None,
    }
}
