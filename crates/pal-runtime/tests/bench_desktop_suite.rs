#![cfg(all(unix, feature = "disk"))]
//! Standardized side-by-side performance benchmark suite (B1-B5) for RePal Linux desktop.
//!
//! Run with:
//!   PAL_BENCH_OUT=.tmp/bench/before/metrics.json \
//!   cargo test --offline --release -p pal-runtime --features disk \
//!     --test bench_desktop_suite -- --ignored --nocapture

use pal_core::game::{HostCmd, HostReply};
use pal_runtime::crypto::{aes256_gcm_decrypt, aes256_gcm_encrypt, crc32_ieee, sha256};
use pal_runtime::disk::{
    boot_runtime_from_dir, load_scene_assets_from_dir, pump_render_assets_from_vfs,
};
use pal_runtime::pack_vfs::OverlayVfs;
use pal_runtime::repal_archive::read_repal_file;
use pal_runtime::replay_player::{ReplayPlayer, ReplayStepOutcome};
use pal_runtime::PalRuntime;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn process_rss_mb() -> u64 {
    let Ok(statm) = std::fs::read_to_string("/proc/self/statm") else {
        return 0;
    };
    let pages: u64 = statm
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (pages * 4096) / (1024 * 1024)
}

fn service_host(rt: &mut PalRuntime, assets_root: &Path) {
    loop {
        rt.route_cmds();
        let Some(cmd) = rt.out_cmds.pop_front() else {
            break;
        };
        match cmd {
            HostCmd::LoadScene { map_id, .. } => {
                if let Some(g) = rt.game.as_mut() {
                    load_scene_assets_from_dir(assets_root, g, map_id);
                }
                rt.reply(HostReply::SceneLoaded);
            }
            HostCmd::LoadChapter(_) | HostCmd::PlayRng { .. } => rt.reply(HostReply::Done),
            _ => {}
        }
    }
}

fn draw_frame(rt: &mut PalRuntime, vfs: &mut OverlayVfs) {
    let base_fc = rt.world.frame_count;
    for _ in 0..6 {
        if rt.ui.dirty {
            rt.compositor.mark_ui_dirty();
            rt.ui.dirty = false;
        }
        rt.world.frame_count = base_fc;
        rt.render_frame();
        if !rt.compositor.cache.has_pending_requests() {
            break;
        }
        pump_render_assets_from_vfs(vfs, &mut rt.compositor.cache);
        rt.compositor.mark_ui_dirty();
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn bench_replay(
    root: &Path,
    assets: &Path,
    replay_rel: &str,
    max_ticks: usize,
    cache_mb: usize,
) -> serde_json::Value {
    let mut rt = boot_runtime_from_dir(assets, true).expect("boot");
    rt.set_in_title(false);
    rt.compositor.cache.max_texture_bytes = cache_mb * 1024 * 1024;
    let mut vfs = OverlayVfs::from_loose_dir(assets.to_path_buf());
    let mut player =
        ReplayPlayer::new(read_repal_file(&root.join(replay_rel)).expect("replay"))
            .expect("player");
    assert!(player.load_segment(0, &mut rt));
    service_host(&mut rt, assets);

    let mut frame_ms: Vec<f64> = Vec::with_capacity(max_ticks);
    let mut sim_ms_total = 0.0f64;
    let mut battle_ticks = 0usize;
    let mut battle_drawn = 0usize;
    let mut battle_ui_dirty_ticks = 0usize;
    let mut drawn = 0usize;
    let mut skipped = 0usize;

    let wall_t0 = Instant::now();
    for _tick in 0..max_ticks {
        let s0 = Instant::now();
        let out = player.step_one_tick(&mut rt, |_, _| {}, |rt, _| service_host(rt, assets));
        service_host(&mut rt, assets);
        sim_ms_total += s0.elapsed().as_secs_f64() * 1000.0;

        let in_battle = rt.world.battle.active;
        if in_battle {
            battle_ticks += 1;
            if rt.compositor.ui_dirty {
                battle_ui_dirty_ticks += 1;
            }
        }

        match out {
            ReplayStepOutcome::SegmentCompleted { next_idx } => {
                player.load_segment(next_idx, &mut rt);
                service_host(&mut rt, assets);
            }
            ReplayStepOutcome::Finished => break,
            ReplayStepOutcome::Stepped => {}
        }

        // Desktop 50 Hz dirty-present cadence (matches REPAL_MAX_FPS=50 default)
        if rt.frame_unchanged() {
            skipped += 1;
        } else {
            let f0 = Instant::now();
            draw_frame(&mut rt, &mut vfs);
            frame_ms.push(f0.elapsed().as_secs_f64() * 1000.0);
            drawn += 1;
            if in_battle {
                battle_drawn += 1;
            }
        }
    }
    let wall_ms = wall_t0.elapsed().as_secs_f64() * 1000.0;
    frame_ms.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let avg_frame_ms = if frame_ms.is_empty() {
        0.0
    } else {
        frame_ms.iter().sum::<f64>() / frame_ms.len() as f64
    };
    let c = &rt.compositor.cache;
    serde_json::json!({
        "replay": replay_rel,
        "wall_ms": (wall_ms * 10.0).round() / 10.0,
        "sim_ms": (sim_ms_total * 10.0).round() / 10.0,
        "drawn": drawn,
        "skipped": skipped,
        "avg_frame_ms": (avg_frame_ms * 1000.0).round() / 1000.0,
        "p50_frame_ms": (percentile(&frame_ms, 0.50) * 1000.0).round() / 1000.0,
        "p95_frame_ms": (percentile(&frame_ms, 0.95) * 1000.0).round() / 1000.0,
        "p99_frame_ms": (percentile(&frame_ms, 0.99) * 1000.0).round() / 1000.0,
        "battle_ticks": battle_ticks,
        "battle_drawn": battle_drawn,
        "battle_ui_dirty_ticks": battle_ui_dirty_ticks,
        "cache_uploads": c.stats_uploads,
        "cache_evictions": c.stats_evictions,
        "cache_reuploads": c.stats_reuploads,
        "resident_mb": c.total_texture_bytes() / (1024 * 1024),
        "budget_mb": c.max_texture_bytes / (1024 * 1024),
        "rss_mb": process_rss_mb(),
    })
}

fn bench_heavy_map_sweep(
    assets: &Path,
    scene_id: u16,
    map_id: u16,
    cache_mb: usize,
) -> serde_json::Value {
    let mut rt = boot_runtime_from_dir(assets, true).expect("boot");
    rt.new_game(0x1995);
    service_host(&mut rt, assets);
    rt.set_in_title(false);
    rt.compositor.cache.max_texture_bytes = cache_mb * 1024 * 1024;
    let mut vfs = OverlayVfs::from_loose_dir(assets.to_path_buf());

    if let Some(g) = rt.game.as_mut() {
        g.world.scene_id = scene_id;
        load_scene_assets_from_dir(assets, g, map_id);
        g.world.party[0].x = 400;
        g.world.party[0].y = 400;
        g.project_render_state(&mut rt.state);
    }
    rt.world.map_id_override = Some(map_id);

    // Cold load + camera sweep across 48 positions covering the full 2048x2048 map
    let mut positions = Vec::new();
    for gy in (200..=1700).step_by(250) {
        for gx in (200..=1700).step_by(250) {
            positions.push((gx as i32, gy as i32));
        }
    }

    let cold_t0 = Instant::now();
    for &(px, py) in &positions {
        if let Some(p) = rt.state.party.first_mut() {
            p.x = px;
            p.y = py;
            p.dir = (((px + py) as usize / 250) % 4) as u8;
            p.frame = (p.frame + 1) % 3;
        }
        rt.world.cam_override = Some((px - 160, py - 100));
        draw_frame(&mut rt, &mut vfs);
    }
    let cold_sweep_ms = cold_t0.elapsed().as_secs_f64() * 1000.0;

    // Warm sweep (measures steady-state render + any 320 MB LRU thrashing!)
    let uploads_before = rt.compositor.cache.stats_uploads;
    let evictions_before = rt.compositor.cache.stats_evictions;
    let reuploads_before = rt.compositor.cache.stats_reuploads;

    let mut warm_ms = Vec::with_capacity(positions.len());
    for &(px, py) in &positions {
        if let Some(p) = rt.state.party.first_mut() {
            p.x = px;
            p.y = py;
            p.frame = (p.frame + 1) % 3;
        }
        rt.world.cam_override = Some((px - 160, py - 100));
        let f0 = Instant::now();
        draw_frame(&mut rt, &mut vfs);
        warm_ms.push(f0.elapsed().as_secs_f64() * 1000.0);
    }
    warm_ms.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let avg_warm = warm_ms.iter().sum::<f64>() / warm_ms.len().max(1) as f64;
    let c = &rt.compositor.cache;
    let gop_4x_loaded = c.has_texture(&format!("graphics/gop/gop_{map_id:03}_4x.webp"));

    serde_json::json!({
        "scene_id": scene_id,
        "map_id": map_id,
        "frames": positions.len(),
        "cold_sweep_ms": (cold_sweep_ms * 10.0).round() / 10.0,
        "warm_avg_ms": (avg_warm * 1000.0).round() / 1000.0,
        "warm_p50_ms": (percentile(&warm_ms, 0.50) * 1000.0).round() / 1000.0,
        "warm_p95_ms": (percentile(&warm_ms, 0.95) * 1000.0).round() / 1000.0,
        "gop_4x_loaded": gop_4x_loaded,
        "warm_uploads": c.stats_uploads - uploads_before,
        "warm_evictions": c.stats_evictions - evictions_before,
        "warm_reuploads": c.stats_reuploads - reuploads_before,
        "total_evictions": c.stats_evictions,
        "total_reuploads": c.stats_reuploads,
        "resident_mb": c.total_texture_bytes() / (1024 * 1024),
        "budget_mb": cache_mb,
        "rss_mb": process_rss_mb(),
    })
}

fn bench_crypto_and_webp(assets: &Path) -> serde_json::Value {
    let payload_len = 8 * 1024 * 1024usize; // 8 MiB
    let payload: Vec<u8> = (0..payload_len).map(|i| (i.wrapping_mul(31) & 0xFF) as u8).collect();
    let key = [0x42u8; 32];
    let nonce = [0x11u8; 12];
    let aad = b"bench-entry";

    let t0 = Instant::now();
    let crc = crc32_ieee(&payload);
    let crc_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t0 = Instant::now();
    let digest = sha256(&payload);
    let sha_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let ct = aes256_gcm_encrypt(&key, &nonce, aad, &payload);
    let t0 = Instant::now();
    let pt = aes256_gcm_decrypt(&key, &nonce, aad, &ct).expect("decrypt");
    let gcm_dec_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(pt.len(), payload.len());
    std::hint::black_box((crc, digest));

    // WebP decode benchmark on 4 real map_001 chunks via OverlayVfs + pump_render_assets_from_vfs
    let mut vfs = OverlayVfs::from_loose_dir(assets.to_path_buf());
    let mut cache = pal_render::cache::AssetCache::new(512 * 1024 * 1024);
    let keys = [
        "graphics/maps_hd/map_001/isl1_r0_c0_4x.webp",
        "graphics/maps_hd/map_001/isl1_r0_c1_4x.webp",
        "graphics/maps_hd/map_001/isl1_r1_c0_4x.webp",
        "graphics/maps_hd/map_001/isl1_r1_c1_4x.webp",
    ];
    for k in keys {
        let _ = cache.get_or_request_texture(k);
    }
    let t0 = Instant::now();
    let decoded = pump_render_assets_from_vfs(&mut vfs, &mut cache);
    let webp_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let mb = payload_len as f64 / (1024.0 * 1024.0);
    serde_json::json!({
        "payload_mb": mb,
        "crc32_ms": (crc_ms * 100.0).round() / 100.0,
        "crc32_mb_s": ((mb / (crc_ms / 1000.0)) * 10.0).round() / 10.0,
        "sha256_ms": (sha_ms * 100.0).round() / 100.0,
        "sha256_mb_s": ((mb / (sha_ms / 1000.0)) * 10.0).round() / 10.0,
        "aes256_gcm_decrypt_ms": (gcm_dec_ms * 100.0).round() / 100.0,
        "aes256_gcm_decrypt_mb_s": ((mb / (gcm_dec_ms / 1000.0)) * 10.0).round() / 10.0,
        "webp_chunks_decoded": decoded,
        "webp_4_chunks_ms": (webp_ms * 10.0).round() / 10.0,
        "webp_per_chunk_ms": ((webp_ms / decoded.max(1) as f64) * 10.0).round() / 10.0,
    })
}

fn bench_software_present_scaling() -> serde_json::Value {
    let sw = 1280usize;
    let sh = 800usize;
    let fb: Vec<u8> = (0..sw * sh * 4).map(|i| (i & 0xFF) as u8).collect();
    let mut results = serde_json::Map::new();
    for (label, dw, dh) in [
        ("1280x800_1x", 1280usize, 800usize),
        ("1920x1080_fhd", 1920, 1080),
        ("2560x1600_hidpi2x", 2560, 1600),
        ("3840x2160_4k", 3840, 2160),
    ] {
        let mut buf = vec![0u32; dw * dh];
        let target_aspect = 16.0 / 10.0;
        let win_aspect = dw as f64 / dh as f64;
        let (vx, vy, vw, vh) = if win_aspect > target_aspect {
            let vw = ((dh as f64) * target_aspect).round() as usize;
            ((dw - vw) / 2, 0, vw.min(dw), dh)
        } else {
            let vh = ((dw as f64) / target_aspect).round() as usize;
            (0, (dh - vh) / 2, dw, vh.min(dh))
        };
        let sx_lut: Vec<usize> = (0..vw).map(|x| ((x * sw) / vw) * 4).collect();
        let iters = 30usize;
        let t0 = Instant::now();
        for _ in 0..iters {
            if vw == sw && vh == sh {
                for y in 0..vh {
                    let src = &fb[y * sw * 4..(y + 1) * sw * 4];
                    let dst = &mut buf[(vy + y) * dw + vx..(vy + y) * dw + vx + vw];
                    for (px, out) in src.chunks_exact(4).zip(dst.iter_mut()) {
                        *out = ((px[0] as u32) << 16) | ((px[1] as u32) << 8) | (px[2] as u32);
                    }
                }
            } else {
                for y in 0..vh {
                    let sy = (y * sh) / vh;
                    let src = &fb[sy * sw * 4..(sy + 1) * sw * 4];
                    let dst = &mut buf[(vy + y) * dw + vx..(vy + y) * dw + vx + vw];
                    for (&si, out) in sx_lut.iter().zip(dst.iter_mut()) {
                        *out = ((src[si] as u32) << 16)
                            | ((src[si + 1] as u32) << 8)
                            | (src[si + 2] as u32);
                    }
                }
            }
            std::hint::black_box(&buf);
        }
        let per_frame_ms = (t0.elapsed().as_secs_f64() * 1000.0) / iters as f64;
        results.insert(
            label.to_string(),
            serde_json::json!({
                "cpu_scale_convert_ms": (per_frame_ms * 1000.0).round() / 1000.0,
                "buffer_mb": ((dw * dh * 4) as f64 / (1024.0 * 1024.0) * 10.0).round() / 10.0,
            }),
        );
    }
    serde_json::Value::Object(results)
}

#[test]
#[ignore]
fn run_bench_desktop_suite() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let assets = root.join("site/assets");
    let out_path = std::env::var("PAL_BENCH_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| root.join(".tmp/bench/metrics.json"));

    eprintln!("[bench] Running B1: Pilot Opening Village Replay...");
    let b1 = bench_replay(
        &root,
        &assets,
        "site/replays/v0.3.8/01_ch1_yuhang_opening.repal.gz",
        3890,
        320,
    );
    eprintln!("[bench] B1: {b1}");

    eprintln!("[bench] Running B2: Ch1 Miao Leader Battle Replay (11159 ticks)...");
    let b2_battle = bench_replay(
        &root,
        &assets,
        "site/replays/v0.3.8/03_ch1_miao_guards_win_to_miao_leader.repal.gz",
        11159,
        320,
    );
    eprintln!("[bench] B2 battle: {b2_battle}");

    eprintln!("[bench] Running B2b: Ch2 Suzhou Heavy Replay (6000 ticks)...");
    let b2 = bench_replay(
        &root,
        &assets,
        "site/replays/v0.3.8/06_ch2_suzhou_full_to_hidden_dragon_cave.repal.gz",
        6000,
        320,
    );
    eprintln!("[bench] B2b suzhou: {b2}");

    eprintln!("[bench] Running B3: Heavy Map Sweeps (map_001, map_002, map_057 @ 320 MB)...");
    let b3_map1 = bench_heavy_map_sweep(&assets, 4, 1, 320);
    let b3_map2 = bench_heavy_map_sweep(&assets, 5, 2, 320);
    let b3_map57 = bench_heavy_map_sweep(&assets, 65, 57, 320);
    eprintln!("[bench] B3 map_001: {b3_map1}");
    eprintln!("[bench] B3 map_002: {b3_map2}");
    eprintln!("[bench] B3 map_057: {b3_map57}");

    eprintln!("[bench] Running B4: Software Present CPU Scaling...");
    let b4 = bench_software_present_scaling();
    eprintln!("[bench] B4: {b4}");

    eprintln!("[bench] Running B5: Crypto & WebP Microbenchmarks...");
    let b5 = bench_crypto_and_webp(&assets);
    eprintln!("[bench] B5: {b5}");

    let report = serde_json::json!({
        "b1_opening_village": b1,
        "b2_ch1_battle": b2_battle,
        "b2b_ch2_suzhou": b2,
        "b3_map_sweeps": {
            "map_001": b3_map1,
            "map_002": b3_map2,
            "map_057": b3_map57,
        },
        "b4_software_present_cpu": b4,
        "b5_crypto_and_webp": b5,
    });
    if let Some(p) = out_path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    std::fs::write(&out_path, serde_json::to_string_pretty(&report).unwrap()).unwrap();
    eprintln!("[bench] Wrote report to {}", out_path.display());
}
