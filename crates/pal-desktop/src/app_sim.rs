//! 50 Hz simulation loop, replay/text-engine stepping, and software framebuffer presentation.

use crate::*;

/// Redraw interval for an unfocused, idle window (~10 fps).
const BACKGROUND_FRAME_INTERVAL: Duration = Duration::from_millis(100);

/// Foreground draw cap. The game logic ticks at 50 Hz, while `RenderKey` frame-skipping drops
/// unchanged ticks to ~0-1 fps when idle and ~10 fps during 10 Hz overworld walking. Defaulting
/// to 50 fps (dirty-present) eliminates the 15 fps / 10 Hz beat-frequency walking hitch (#72)
/// and removes 60-80 ms keypress-to-display latency. `REPAL_MAX_FPS` overrides (1..=50).
fn foreground_frame_interval() -> Duration {
    static INTERVAL: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *INTERVAL.get_or_init(|| {
        let fps = std::env::var("REPAL_MAX_FPS")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .unwrap_or(50)
            .clamp(1, 50);
        Duration::from_micros(1_000_000 / fps as u64)
    })
}

impl DesktopApp {
    pub(crate) fn step_simulation(&mut self) {
        if self.rt.is_none() {
            self.splash.tick = self.splash.tick.wrapping_add(1);
            return;
        }
        if let Some(audio) = self.audio.as_mut() {
            audio.poll_async_bgm();
        }
        self.poll_download_all();
        let now = Instant::now();
        let dt = (now - self.last_frame).min(TICK_DURATION * 8);
        self.last_frame = now;
        self.last_sim_step = now;

        if let Some(rng) = self.rng_play.as_mut() {
            let decay = (dt.as_millis() / 20).max(1) as u32;
            if let Some(rt) = self.rt.as_mut() {
                rt.decay_toast_presentation(decay);
            }
            if now >= rng.next_frame_at {
                if rng.frame >= rng.end {
                    self.finish_rng();
                } else {
                    rng.frame += 1;
                    rng.next_frame_at = now + rng.frame_interval;
                    if let Some(rt) = self.rt.as_mut() {
                        rt.world.active_rng = Some((rng.id, rng.frame));
                    }
                }
            }
            // Still service TextEngine commands (e.g. `look`, `next`/`close` to skip RNG) while
            // an RNG cutscene is playing so TCP/stdio clients never hang.
            let _ = self.step_text_engine();
            self.poll_channel_lifecycle();
            return;
        }

        self.tick_acc += dt;
        while self.tick_acc >= TICK_DURATION {
            self.tick_acc -= TICK_DURATION;
            if self.core_replay.is_some() {
                let replay_ticked = !self.replay_menu_open()
                    && !self.transition_active()
                    && self.core_replay.as_ref().is_some_and(|p| !p.paused && !p.finished);
                if !replay_ticked {
                    if let Some(rt) = self.rt.as_mut() {
                        rt.decay_toast_presentation(1);
                    }
                }
                // Pause deterministic playback while Replay Menu or full-screen transition banner is active
                // (never pause for in-game Dialog or BattleHud spawned by the replay itself!).
                if !self.replay_menu_open() && !self.transition_active() {
                    let speed = self.core_replay.as_ref().map(|p| p.speed).unwrap_or(1);
                    let mut sync_msg = None;
                    for _ in 0..speed {
                        if let (Some(player), Some(rt)) =
                            (self.core_replay.as_mut(), self.rt.as_mut())
                        {
                            player.step_one_tick(rt, &mut self.vfs);
                            if let Some(b) = player.pending_sync_banner.take() {
                                sync_msg = Some(b);
                            }
                        }
                        self.service_host_cmds();
                        if sync_msg.is_some() {
                            break;
                        }
                    }
                    if let Some(msg) = sync_msg {
                        self.show_transition_banner(msg, 1500);
                    }
                }
                // Still poll `channel_server` while a `.repal` replay is active so TCP/stdio
                // clients receive immediate read-only responses or a clean rejection (#196).
                self.poll_channel_during_replay();
                self.poll_channel_lifecycle();
                continue;
            }
            if self.is_game_paused() {
                // While paused, service incoming channel commands without advancing `ActiveTask` ticks
                // or `rt.tick`, and keep polling any in-flight chapter download (#53, #54).
                let _ = self.poll_pending_scene_load();
                self.poll_channel_while_paused();
                self.pending_interact = false;
                self.pending_click = None;
                self.poll_channel_lifecycle();
                continue;
            }
            let agent_input = self.step_text_engine();
            // Interim #228 arbitration: while a TextEngine agent task is running, ignore human
            // directional/interact/click inputs (Esc cancels and hands control back to the human).
            let input = if self.pending_scene_load.is_some() {
                // Loading overlay up (#18): the core is blocked on the host anyway; drop human input.
                self.pending_interact = false;
                self.pending_click = None;
                TickInput::IDLE
            } else if self.agent_task_active() {
                self.pending_interact = false;
                self.pending_click = None;
                agent_input
            } else {
                let can_step_this_tick = !self.ui_active()
                    && !self.core_busy()
                    && self
                        .rt
                        .as_ref()
                        .and_then(|rt| rt.game.as_ref())
                        .is_some_and(|g| g.move_cooldown() <= 1);
                if self.ui_active() || self.core_busy() {
                    self.pending_tap_dir = None;
                }
                let held = if agent_input.held_dir >= 0 {
                    agent_input.held_dir
                } else {
                    let h = self.held_direction();
                    if h >= 0 {
                        if can_step_this_tick {
                            self.pending_tap_dir = None;
                        }
                        h
                    } else if let Some(tap) = self.pending_tap_dir {
                        if can_step_this_tick {
                            self.pending_tap_dir = None;
                        }
                        tap as i8
                    } else {
                        -1
                    }
                };
                let steer = if held < 0 && self.pointer_drag && !self.ui_active() {
                    let (lx, ly) = self.phys_to_logical(self.pointer_phys.0, self.pointer_phys.1);
                    Some(self.logical_to_world(lx, ly))
                } else {
                    None
                };
                TickInput {
                    held_dir: held,
                    interact: std::mem::take(&mut self.pending_interact) || agent_input.interact,
                    click: self.pending_click.take().or(agent_input.click),
                    steer,
                }
            };
            if let Some(rt) = self.rt.as_mut() {
                rt.tick(input);
            }
            self.service_host_cmds();
            self.poll_channel_lifecycle();
        }
    }

    /// Service incoming channel requests while deterministic `.repal` playback is active (#196):
    /// allow read-only inspection commands (`look`, `status`, `bag`, `shot`, `dump-state`, `help`,
    /// `quit`, `/state`, `/event <id>`) and immediately reject mutating commands without hanging.
    pub(crate) fn poll_channel_during_replay(&mut self) {
        use pal_headless::text_mode::{parse_command, Command};
        let Some(req) = self
            .channel_server
            .as_ref()
            .and_then(|srv| srv.rx.try_recv().ok())
        else {
            return;
        };
        let Some(mut engine) = self.text_engine.take() else {
            return;
        };
        let is_read_only = match parse_command(req.raw.trim()) {
            Ok(
                Command::Look
                | Command::Status
                | Command::Bag
                | Command::Help(_)
                | Command::Quit
                | Command::Shot { .. }
                | Command::DumpState(_)
                | Command::DebugState
                | Command::DebugEventInspect(_),
            ) => true,
            _ => false,
        };
        if is_read_only {
            match engine.submit_from(self, &req.raw, false, req.origin) {
                ExecOutcome::Done(reply) | ExecOutcome::Quit(reply) => {
                    let _ = req.reply_tx.send(reply);
                }
                ExecOutcome::Pending => {
                    engine.cancel_active_task();
                    let reply = engine.err_reply_public(
                        self,
                        &req.raw,
                        "cannot execute async command while replay is active",
                    );
                    let _ = req.reply_tx.send(reply);
                }
            }
        } else {
            let reply = engine.err_reply_public(
                self,
                &req.raw,
                "cannot execute mutating command while replay is active (stop replay first)",
            );
            let _ = req.reply_tx.send(reply);
        }
        self.text_engine = Some(engine);
    }

    /// Service incoming channel requests while gameplay is paused (#53, #54):
    /// `TextEngine::submit_from` enforces the strict 4-command whitelist (`resume`, `save`,
    /// `replay-export`, `think`) and rejects all other commands with `error_code: "paused"`.
    /// Never steps `ActiveTask` ticks or leaves an orphaned pending task deadlocking the channel.
    pub(crate) fn poll_channel_while_paused(&mut self) {
        let Some(req) = self
            .channel_server
            .as_ref()
            .and_then(|srv| srv.rx.try_recv().ok())
        else {
            return;
        };
        let Some(mut engine) = self.text_engine.take() else {
            return;
        };
        self.untrusted_cmd_active = req.origin.is_remote() && !engine.allow_unsafe_remote;
        match engine.submit_from(self, &req.raw, req.interactive_blank, req.origin) {
            ExecOutcome::Done(reply) | ExecOutcome::Quit(reply) => {
                self.untrusted_cmd_active = false;
                let _ = req.reply_tx.send(reply);
            }
            ExecOutcome::Pending => {
                // Defense-in-depth: paused submit must never leave a stuck ActiveTask.
                engine.cancel_active_task();
                self.untrusted_cmd_active = false;
                let reply = engine.err_reply_public(
                    self,
                    &req.raw,
                    "game is paused; only 'resume', 'save', 'replay-export', and 'think' are allowed while paused",
                );
                let _ = req.reply_tx.send(reply);
            }
        }
        self.text_engine = Some(engine);
    }

    /// Drive the shared `TextEngine` one 20 ms simulation tick (polling `ChannelServer` or
    /// `.cmd` `replay_queue` when idle, and advancing any active multi-tick task).
    pub(crate) fn step_text_engine(&mut self) -> TickInput {
        if self.rt.is_none() {
            return TickInput::IDLE;
        }
        let Some(mut engine) = self.text_engine.take() else {
            return TickInput::IDLE;
        };

        if !engine.has_active_task() {
            self.untrusted_cmd_active = false;
            let from_channel = self
                .channel_server
                .as_ref()
                .and_then(|srv| srv.rx.try_recv().ok())
                .map(|req| (req, false));
            let next_req = from_channel.or_else(|| {
                self.replay_queue.pop_front().map(|cmd| {
                    let (reply_tx, _rx) = std::sync::mpsc::channel();
                    (
                        IncomingCmd {
                            raw: cmd,
                            interactive_blank: false,
                            origin: ClientOrigin::Local,
                            reply_tx,
                        },
                        true,
                    )
                })
            });
            if let Some((req, is_untrusted_cmd)) = next_req {
                // Guard host-privileged UI actions for both `.cmd` replays (#231) and remote
                // TCP clients (`key`/`ui`/`click`, #236) unless `--allow-unsafe-remote` is set.
                self.untrusted_cmd_active =
                    is_untrusted_cmd || (req.origin.is_remote() && !engine.allow_unsafe_remote);
                match engine.submit_from(self, &req.raw, req.interactive_blank, req.origin) {
                    ExecOutcome::Done(reply) | ExecOutcome::Quit(reply) => {
                        self.untrusted_cmd_active = false;
                        let _ = req.reply_tx.send(reply);
                    }
                    ExecOutcome::Pending => {
                        self.pending_reply_tx = Some(req.reply_tx);
                    }
                }
            }
        }

        let input = if engine.has_active_task() {
            let (tick_in, done) = engine.step_tick(self);
            if let Some(reply) = done {
                self.untrusted_cmd_active = false;
                if let Some(tx) = self.pending_reply_tx.take() {
                    let _ = tx.send(reply);
                }
            }
            tick_in
        } else {
            self.untrusted_cmd_active = false;
            TickInput::IDLE
        };

        self.text_engine = Some(engine);
        input
    }

    /// Background render throttling: HD software rendering costs ~10 ms/frame, so an idle game in
    /// an unfocused window drew half a CPU core for nothing. The simulation always runs at 50 Hz;
    /// only drawing is reduced: capped at 15 fps (`REPAL_MAX_FPS`), ~10 fps when unfocused, none
    /// while hidden. Anything someone may be watching from another window keeps the foreground cap: replay playback, RNG cutscenes, an attached
    /// Text Mode / LAN agent server, or the boot splash.
    pub(crate) fn should_present_frame(&self) -> bool {
        // Redraws arrive at the 50 Hz tick; allow ~4 ms of jitter so the cap lands on tick boundaries
        // (e.g. 15 fps draws every 3rd-4th tick, 25 fps every 2nd).
        let due = |interval: Duration| self.last_present.elapsed() + Duration::from_millis(4) >= interval;
        let fg_interval = foreground_frame_interval();
        if self.window_focused && !self.window_occluded {
            return due(fg_interval);
        }
        let watched = self.rt.is_none()
            || self.core_replay.as_ref().is_some_and(|p| !p.paused && !p.finished)
            || self.rng_play.is_some()
            || self.channel_server.is_some();
        if watched {
            return due(fg_interval);
        }
        !self.window_occluded && due(BACKGROUND_FRAME_INTERVAL.max(fg_interval))
    }

    pub(crate) fn current_replay_bar_key(&self) -> Option<ReplayBarKey> {
        let p = self.core_replay.as_ref()?;
        Some(ReplayBarKey {
            paused: p.paused,
            finished: p.finished,
            speed: p.speed,
            seg_idx: p.seg_idx,
            abs_tick: p.current_abs_tick(),
            controls_visible: p.controls_visible(),
            menu_open: self.replay_menu_open(),
        })
    }

    /// A due frame may be skipped when the runtime reports identical render inputs, no host-drawn
    /// overlay is animating, and a real frame was drawn within the last second (safety net for any
    /// input not covered, and for window re-exposure).
    pub(crate) fn frame_skippable(&mut self) -> bool {
        if self.force_present
            || self.last_real_present.elapsed() >= Duration::from_secs(1)
            || self.transition_banner.is_some()
            || self.pending_scene_load.is_some()
            || self.rng_play.is_some()
        {
            return false;
        }
        if let Some(p) = self.core_replay.as_ref() {
            if !p.paused {
                return false;
            }
        }
        if self.current_replay_bar_key() != self.last_replay_bar_key {
            return false;
        }
        let Some(rt) = self.rt.as_mut() else { return false };
        // The click ripple ages in `render_and_present`, so it must keep drawing while active.
        if rt.world.click_ripple.is_some() {
            return false;
        }
        // Only redraw for `ai_thought` when its generation or 12 s dimmed state changed since last present.
        let thought_dimmed_now = self
            .last_thought_at
            .is_some_and(|since| since.elapsed() >= Duration::from_secs(12));
        if rt.ai_thought_gen != self.last_thought_gen
            || thought_dimmed_now != self.last_thought_dimmed
        {
            return false;
        }
        rt.frame_unchanged()
    }

    /// Print `REPAL_PERF=1` main-thread timings every 5 s (ms are per second of wall time).
    pub(crate) fn report_perf(&mut self) {
        let watched = format!(
            "focused={} occluded={} replay={} rng={} agent_server={}",
            self.window_focused,
            self.window_occluded,
            self.core_replay.as_ref().is_some_and(|p| !p.paused && !p.finished),
            self.rng_play.is_some(),
            self.channel_server.is_some()
        );
        let hd = self.rt.as_ref().is_some_and(|rt| rt.compositor.hd_mode);
        let presenter = self
            .presenter
            .as_ref()
            .map(|p| p.label().to_string())
            .unwrap_or_else(|| "none".to_string());
        let cache = self.rt.as_ref().map(|rt| {
            let c = &rt.compositor.cache;
            let fams: Vec<String> = c
                .texture_bytes_by_family()
                .into_iter()
                .take(6)
                .map(|(f, b)| format!("{f}={}", b / (1024 * 1024)))
                .collect();
            format!(
                "cache: uploads={} evictions={} re-decodes={} {}/{} MB [{}] | rss={} MB",
                c.stats_uploads,
                c.stats_evictions,
                c.stats_reuploads,
                c.total_texture_bytes() / (1024 * 1024),
                c.max_texture_bytes / (1024 * 1024),
                fams.join(" "),
                process_rss_mb().map_or_else(|| "?".to_string(), |m| m.to_string())
            )
        });
        let Some(p) = self.perf.as_mut() else { return };
        let secs = p.since.elapsed().as_secs_f64();
        if secs < 5.0 {
            return;
        }
        let ms = |d: Duration| d.as_secs_f64() * 1000.0 / secs;
        eprintln!(
            "[perf] hd={hd} presenter={presenter} redraws/s={:.1} presents/s={:.1} skipped/s={:.1} | busy ms/s: sim={:.1} render+blit={:.1} (blit+present={:.1}) about_to_wait={:.1} | {watched}",
            p.redraws as f64 / secs,
            p.presents as f64 / secs,
            p.skipped as f64 / secs,
            ms(p.sim),
            ms(p.render),
            ms(p.blit_present),
            ms(p.wait),
        );
        if let Some(c) = cache {
            eprintln!("[perf] {c} (lifetime)");
        }
        *p = crate::PerfStats::new();
    }

    pub(crate) fn render_and_present(&mut self) {
        let Some(win) = &self.window else {
            return;
        };
        if self.presenter.is_none() {
            return;
        }
        let sz = win.inner_size();
        if sz.width == 0 || sz.height == 0 {
            return;
        }

        if self.rt.is_none() {
            if let Some(presenter) = self.presenter.as_mut() {
                presenter.present_splash(sz.width, sz.height, &self.splash);
            }
            self.force_present = false;
            return;
        }

        let Some(rt) = self.rt.as_mut() else {
            return;
        };

        // Advance golden click-ripple animation (mouse click, agent goto, or replay Click)
        // Ripple lasts ~0.4 s of wall time regardless of the draw rate.
        let ripple_dt = self.ripple_clock.elapsed().as_secs_f32().min(0.25);
        self.ripple_clock = Instant::now();
        if let Some((rx, ry, age)) = rt.world.click_ripple {
            let next_age = age + ripple_dt * 2.5;
            if next_age >= 1.0 {
                rt.world.click_ripple = None;
            } else {
                rt.world.click_ripple = Some((rx, ry, next_age));
            }
        }

        // Render + synchronously fulfill any newly-requested disk assets (up to 6 passes so
        // 2-stage Track-B `meta.json -> .webp` & 1x fallback `gop_XXX_1x.webp` pop in without blank frames, #178/#189).
        // Keep `world.frame_count` advancing by exactly 1 per presented frame instead of up to 6× (#233).
        let base_frame_count = rt.world.frame_count;
        for _ in 0..6 {
            if rt.ui.dirty {
                rt.compositor.mark_ui_dirty();
                rt.ui.dirty = false;
            }
            rt.world.frame_count = base_frame_count;
            rt.render_frame();
            if !rt.compositor.cache.has_pending_requests() {
                break;
            }
            let _ = pump_render_assets_from_vfs(&mut self.vfs, &mut rt.compositor.cache);
            rt.compositor.mark_ui_dirty();
        }

        // Full-screen dim + centered CJK text banner for load / chapter jump transitions
        if let Some((ref text, started, dur)) = self.transition_banner {
            let elapsed = started.elapsed();
            if elapsed < dur {
                let frac = elapsed.as_secs_f32() / dur.as_secs_f32().max(0.001);
                let alpha = if frac < 0.18 {
                    (frac / 0.18 * 195.0) as u8
                } else if frac > 0.78 {
                    (((1.0 - frac) / 0.22).clamp(0.0, 1.0) * 195.0) as u8
                } else {
                    195u8
                };
                render_transition_banner(rt, text, alpha);
            } else {
                self.transition_banner = None;
            }
        }

        // Chapter package download overlay (#18), shown after a short delay so cached transitions
        // never flash; errors show immediately while the download auto-retries.
        if let Some(p) = &self.pending_scene_load {
            if p.error.is_some()
                || p.job.started.elapsed() >= crate::pack_download::LOADING_OVERLAY_DELAY
            {
                let view = crate::pack_download::loading_view_for(p, rt.ui.lang);
                crate::pack_download::render_loading_overlay(rt, &view);
            }
        }

        // Capture a lightweight 160x100 PNG thumbnail for the active replay segment once rendered
        // (structurally thought-free because `draw_ai_thought_overlay` runs only at present time).
        if !rt.is_in_title() && self.core_replay.is_none() {
            let needs_thumb = rt
                .game
                .as_ref()
                .map(|g| g.recorder.needs_latest_thumb())
                .unwrap_or(false);
            if needs_thumb {
                if let Some(png) = encode_fb_thumb_png(&rt.compositor.fb, 160, 100) {
                    if let Some(g) = rt.game.as_mut() {
                        g.recorder.set_latest_thumb(png);
                    }
                }
            }
        }

        // Wall-clock 12 s auto-dim for the HD AI thought subtitle bar (restores to 100% on new thought).
        if rt.ai_thought_gen != self.last_thought_gen {
            self.last_thought_gen = rt.ai_thought_gen;
            self.last_thought_at = rt.ui.ai_thought.as_ref().map(|_| Instant::now());
            rt.ui.ai_thought_dimmed = false;
        }
        let thought_dimmed = self
            .last_thought_at
            .is_some_and(|since| since.elapsed() >= Duration::from_secs(12));
        rt.ui.ai_thought_dimmed = thought_dimmed;
        self.last_thought_dimmed = thought_dimmed;

        // Present-time-only HD AI thought overlay: never mutates `rt.compositor.fb` so `golden`,
        // `bugreport`, `end_screenshot`, thumbnails, and default `shot` stay thought-free by construction.
        let use_present_fb = if rt.has_visible_ai_thought_overlay() {
            let w = rt.compositor.fb.width;
            let h = rt.compositor.fb.height;
            if self.present_fb.width != w || self.present_fb.height != h {
                self.present_fb.resize(w, h);
            }
            self.present_fb
                .pixels
                .copy_from_slice(&rt.compositor.fb.pixels);
            rt.draw_ai_thought_overlay_onto(&mut self.present_fb);
            true
        } else {
            false
        };

        let replay_key = self.current_replay_bar_key();
        let replay_bar = if replay_key.is_some_and(|k| !k.menu_open) {
            self.core_replay.as_ref()
        } else {
            None
        };
        let fb = if use_present_fb {
            &self.present_fb
        } else {
            &self.rt.as_ref().unwrap().compositor.fb
        };

        let blit_t0 = Instant::now();
        if let Some(presenter) = self.presenter.as_mut() {
            presenter.present_framebuffer(sz.width, sz.height, fb, replay_bar);
        }
        if let Some(p) = self.perf.as_mut() {
            p.blit_present += blit_t0.elapsed();
        }
        self.last_replay_bar_key = replay_key;
        self.force_present = false;
    }
}

/// Resident set size of this process in MiB (Linux `/proc/self/statm`); `None` elsewhere.
fn process_rss_mb() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages * 4096 / (1024 * 1024))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pal_core::game::replay_rec::{ReplayAnchor, ReplayBundle, ReplaySegment, ENGINE_VERSION};

    fn test_app_with_runtime() -> DesktopApp {
        let mut cfg = cli::CliConfig {
            assets_root: PathBuf::from("."),
            assets_arg: None,
            packs_dir_arg: None,
            assets_url_arg: None,
            user_dir: std::env::temp_dir(),
            saves_dir: std::env::temp_dir(),
            assets_cache_dir: std::env::temp_dir(),
            config_path: std::env::temp_dir().join("repal_test_nonexistent_cfg.json"),
            hd_mode_override: Some(true),
            lang_override: None,
            fullscreen_override: Some(false),
            initial_save: None,
            initial_scene: None,
            initial_replay: None,
            new_game: false,
            debug_mode: false,
            listen_addr: None,
            listen_port: 0,
            text_stdio: false,
            json_mode: false,
            fog: false,
            obs_mode: pal_headless::text_mode::ObsMode::Debug,
            minimap_mode: pal_headless::text_mode::MinimapMode::Off,
            pace_ms: 40,
            out_dir: std::env::temp_dir(),
            batch_cmds: None,
            script_file: None,
            keep_going: false,
            record_file: None,
        };
        let mut rt = PalRuntime::new(true);
        rt.init_game();
        rt.ui.dirty = false;
        rt.render_frame();
        cfg.assets_root = PathBuf::from(".");
        DesktopApp {
            cfg,
            vfs: OverlayVfs::from_loose_dir(PathBuf::from(".")),
            pack_fetcher: None,
            pending_scene_load: None,
            download_all_job: None,
            rt: Some(rt),
            audio: None,
            saves: SaveStore::new(std::env::temp_dir()),
            bootstrap_rx: None,
            splash: SplashState::default(),
            window: None,
            presenter: None,
            force_present: false,
            next_frame_at: Instant::now(),
            keys_down: HashSet::new(),
            dir_key_order: [0; 4],
            dir_key_seq: 0,
            pending_tap_dir: None,
            alt_used_combo: false,
            pending_interact: false,
            pending_click: None,
            pointer_drag: false,
            pointer_phys: (0.0, 0.0),
            last_frame: Instant::now(),
            last_sim_step: Instant::now(),
            window_focused: true,
            window_occluded: false,
            last_present: Instant::now(),
            ripple_clock: Instant::now(),
            last_real_present: Instant::now(),
            perf: None,
            tick_acc: Duration::ZERO,
            rng_play: None,
            fullscreen: false,
            shot_counter: 0,
            return_title_armed: None,
            channel_server: None,
            text_engine: None,
            pending_reply_tx: None,
            replay_queue: VecDeque::new(),
            untrusted_cmd_active: false,
            core_replay: None,
            transition_banner: None,
            present_fb: pal_render::framebuffer::Framebuffer::new(1, 1),
            last_thought_gen: 0,
            last_thought_at: None,
            last_thought_dimmed: false,
            last_replay_bar_key: None,
            file_picker_rx: None,
            bug_report_rx: None,
            update_rx: None,
            pending_update: None,
            live_replay_path: None,
            live_replay_last_flush: Instant::now(),
            live_replay_flushed_events: 0,
            live_replay_flushed_segments: 0,
            live_replay_in_flight: Arc::new(AtomicBool::new(false)),
            should_exit: false,
            exit_code: 0,
        }
    }

    #[test]
    fn frame_skippable_allows_static_ai_thought_until_gen_or_dim_changes() {
        let mut app = test_app_with_runtime();
        assert!(app.frame_skippable());

        // Setting a new AI thought bumps `ai_thought_gen` -> must redraw once.
        app.rt.as_mut().unwrap().set_ai_thought(Some("寻找灵儿".into()));
        assert!(!app.frame_skippable());

        // Simulate presenting the new thought.
        let gen = app.rt.as_ref().unwrap().ai_thought_gen;
        app.last_thought_gen = gen;
        app.last_thought_at = Some(Instant::now());
        app.last_thought_dimmed = false;
        assert!(app.frame_skippable(), "static subtitle should not block frame skipping");

        // After 12 s wall-clock auto-dim threshold -> must redraw once to dim.
        app.last_thought_at = Some(Instant::now() - Duration::from_secs(13));
        assert!(!app.frame_skippable());

        // After presenting the dimmed state -> skippable again.
        app.last_thought_dimmed = true;
        assert!(app.frame_skippable());

        // Clearing the thought bumps `ai_thought_gen` -> must redraw once.
        app.rt.as_mut().unwrap().set_ai_thought(None);
        assert!(!app.frame_skippable());
    }

    #[test]
    fn frame_skippable_allows_paused_replay_when_bar_unchanged() {
        let mut app = test_app_with_runtime();
        let bundle = ReplayBundle {
            engine_version: ENGINE_VERSION.into(),
            total_ticks: 100,
            segments: vec![ReplaySegment {
                index: 0,
                start_tick: 0,
                duration_ticks: 100,
                scene_id: 1,
                label: "Test".into(),
                anchor: ReplayAnchor::NewGame { seed: 1 },
                events: vec![],
                annotations: vec![],
                thumb_png: None,
            }],
            end_screenshot_png: None,
            state_json: None,
            note: None,
            tainted_by_debug: false,
            debug_mode: false,
        };
        let mut player = CoreReplayPlayer::from_bundle("t.repal".into(), bundle).unwrap();
        player.paused = false;
        app.core_replay = Some(player);

        // Active (unpaused) replay never skips.
        assert!(!app.frame_skippable());

        // Pausing requires one redraw so the bar updates its play/pause icon.
        app.core_replay.as_mut().unwrap().paused = true;
        assert!(!app.frame_skippable());

        // Once the paused bar key is presented, idle paused replay frames can skip.
        app.last_replay_bar_key = app.current_replay_bar_key();
        assert!(app.frame_skippable());

        // Changing replay speed while paused forces a redraw for the speed pill.
        app.core_replay.as_mut().unwrap().speed_up();
        assert!(!app.frame_skippable());
        app.last_replay_bar_key = app.current_replay_bar_key();
        assert!(app.frame_skippable());
    }
}
