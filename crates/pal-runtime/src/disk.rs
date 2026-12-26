//! Local filesystem asset & YAML data loader shared by `pal-headless` and `pal-desktop`.

use crate::PalRuntime;
use pal_core::game::data::GameData;
use pal_core::game::Game;
use pal_render::cache::{AssetCache, AssetKind};
use pal_render::PalCompositor;
use std::fs;
use std::path::{Path, PathBuf};

/// Locate the `assets/` directory from an explicit CLI path, `./site/assets`, `./assets`, or
/// relative to the running executable.
pub fn resolve_assets_dir(explicit: Option<&str>) -> PathBuf {
    if let Some(p) = explicit {
        return PathBuf::from(p);
    }
    for candidate in ["site/assets", "assets"] {
        let p = PathBuf::from(candidate);
        if p.join("data/scenes.yaml").is_file() {
            return p;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for rel in ["assets", "site/assets", "../assets", "../site/assets"] {
                let p = dir.join(rel);
                if p.join("data/scenes.yaml").is_file() {
                    return p;
                }
            }
        }
    }
    PathBuf::from("site/assets")
}

const OS_CJK_FONT_PATHS: &[&str] = &[
    "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
];

const OS_LATIN_FONT_PATHS: &[&str] = &[
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
];

fn load_os_fallback_fonts(
    compositor: &mut PalCompositor,
    need_primary: bool,
    need_fallback: bool,
) {
    if need_primary {
        for p in OS_CJK_FONT_PATHS {
            if let Ok(bytes) = fs::read(p) {
                if compositor.fonts.load_primary_ttf(&bytes) {
                    break;
                }
            }
        }
    }
    if need_fallback {
        for p in OS_LATIN_FONT_PATHS {
            if let Ok(bytes) = fs::read(p) {
                if compositor.fonts.load_fallback_ttf(&bytes) {
                    break;
                }
            }
        }
    }
}

/// Load bundled CJK/Latin TTF fonts and `WOR16.ASC` bitmap fallback from `assets_root` (or OS paths).
pub fn load_fonts_from_dir(assets_root: &Path, compositor: &mut PalCompositor) {
    let mut loaded_primary = false;
    for p in [
        assets_root.join("fonts/pal-cjk.ttf"),
        assets_root.join("fonts/NotoSansTC-Regular.ttf"),
    ] {
        if let Ok(bytes) = fs::read(p) {
            if compositor.fonts.load_primary_ttf(&bytes) {
                loaded_primary = true;
                break;
            }
        }
    }
    let mut loaded_fallback = false;
    if let Ok(bytes) = fs::read(assets_root.join("fonts/pal-latin.ttf")) {
        loaded_fallback = compositor.fonts.load_fallback_ttf(&bytes);
    }
    load_os_fallback_fonts(compositor, !loaded_primary, !loaded_fallback);
    let wor16_candidates = [
        assets_root.join("fonts/WOR16.ASC"),
        PathBuf::from("raw_data/WOR16.ASC"),
    ];
    for p in &wor16_candidates {
        if let Ok(asc) = fs::read(p) {
            compositor.fonts.load_wor16_asc(asc);
            break;
        }
    }
}

/// Load all 7 static YAML tables from `<assets_root>/data/*.yaml`.
pub fn load_game_data_from_dir(assets_root: &Path) -> Result<GameData, String> {
    let mut data = GameData::default();
    for table in ["scenes", "events", "roles", "items", "magic", "enemies", "shops"] {
        let path = assets_root.join(format!("data/{table}.yaml"));
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        let val: serde_json::Value = serde_yaml::from_str(&text)
            .map_err(|e| format!("parse {}: {e}", path.display()))?;
        data.load_table(table, &val);
    }
    let poisons_path = assets_root.join("data/poisons.yaml");
    if poisons_path.is_file() {
        let text = fs::read_to_string(&poisons_path)
            .map_err(|e| format!("read {}: {e}", poisons_path.display()))?;
        let val: serde_json::Value = serde_yaml::from_str(&text)
            .map_err(|e| format!("parse {}: {e}", poisons_path.display()))?;
        data.load_table("poisons", &val);
    }
    // Load optional decoupled English translation overlays (`data/i18n/en/*.json`).
    let i18n_dir = assets_root.join("data/i18n/en");
    if let Ok(entries) = fs::read_dir(&i18n_dir) {
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
            .collect();
        paths.sort();
        for p in paths {
            if let Ok(text) = fs::read_to_string(&p) {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) {
                    data.load_i18n_en(&val);
                }
            }
        }
    }
    // Load optional visual-only sprite descriptions for `--obs fair` mode (#278).
    // Priority: `data/sprite_visuals.{yaml,json}` inside `assets_root` (shipped with releases),
    // then dev-checkout fallback `tools/mgo_catalog.yaml` (strictly reading ONLY `visual*` &
    // `visual_kind`, never `name` or `speaker_hints`).
    for (rel, is_json, overwrite) in [
        ("data/sprite_visuals.yaml", false, true),
        ("data/sprite_visuals.json", true, true),
    ] {
        let p = assets_root.join(rel);
        if let Ok(text) = fs::read_to_string(&p) {
            let parsed = if is_json {
                serde_json::from_str::<serde_json::Value>(&text).ok()
            } else {
                serde_yaml::from_str::<serde_json::Value>(&text).ok()
            };
            if let Some(val) = parsed {
                data.load_sprite_visuals(&val, overwrite);
            }
        }
    }
    let mut catalog_candidates = vec![PathBuf::from("tools/mgo_catalog.yaml")];
    if let Some(parent2) = assets_root.parent().and_then(Path::parent) {
        catalog_candidates.insert(0, parent2.join("tools/mgo_catalog.yaml"));
    }
    for p in catalog_candidates {
        if let Ok(text) = fs::read_to_string(&p) {
            if let Ok(val) = serde_yaml::from_str::<serde_json::Value>(&text) {
                data.load_sprite_visuals(&val, false);
                break;
            }
        }
    }
    Ok(data)
}

/// Load all 11 YAML script chapters (`scripts_00.yaml`..`scripts_10.yaml`) into `game`.
pub fn load_all_chapters_from_dir(assets_root: &Path, game: &mut Game) -> Result<(), String> {
    for ch in 0..=10u32 {
        let path = assets_root.join(format!("data/scripts/scripts_{ch:02}.yaml"));
        if !path.is_file() {
            continue;
        }
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        let val: serde_json::Value = serde_yaml::from_str(&text)
            .map_err(|e| format!("parse {}: {e}", path.display()))?;
        game.load_chapter(ch, &val)
            .map_err(|e| format!("load chapter {ch}: {e}"))?;
    }
    Ok(())
}

/// Boot a `PalRuntime` directly from local disk: fonts + all 7 YAML tables + all 11 script chapters.
pub fn boot_runtime_from_dir(assets_root: &Path, hd_mode: bool) -> Result<PalRuntime, String> {
    let mut rt = PalRuntime::new(hd_mode);
    load_fonts_from_dir(assets_root, &mut rt.compositor);
    rt.data = load_game_data_from_dir(assets_root)?;
    rt.init_game();
    if let Some(g) = rt.game.as_mut() {
        load_all_chapters_from_dir(assets_root, g)?;
    }
    Ok(rt)
}

/// Decode a WebP (via SIMD-accelerated `libwebp`) or PNG/fallback image into tightly-packed RGBA8.
fn decode_image_rgba(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        if let Some(wimg) = webp::Decoder::new(bytes).decode() {
            let w = wimg.width();
            let h = wimg.height();
            let px = (w as usize).saturating_mul(h as usize);
            if w > 0 && h > 0 {
                if wimg.is_alpha() && wimg.len() == px.saturating_mul(4) {
                    return Some((w, h, wimg.to_vec()));
                }
                if !wimg.is_alpha() && wimg.len() == px.saturating_mul(3) {
                    let mut rgba = Vec::with_capacity(px.saturating_mul(4));
                    for rgb in wimg.chunks_exact(3) {
                        rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
                    }
                    return Some((w, h, rgba));
                }
            }
        }
    }
    let rgba = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (w, h) = rgba.dimensions();
    Some((w, h, rgba.into_raw()))
}

/// Decode a batch of texture byte buffers into RGBA8, parallelizing across up to 4 worker threads
/// when >= 2 textures are queued while preserving the original request order.
fn decode_texture_batch(
    jobs: Vec<(String, Vec<u8>)>,
) -> Vec<(String, Option<(u32, u32, Vec<u8>)>)> {
    let n = jobs.len();
    if n < 2 {
        return jobs
            .into_iter()
            .map(|(key, bytes)| {
                let decoded = decode_image_rgba(&bytes);
                (key, decoded)
            })
            .collect();
    }
    let workers = n.min(4);
    let chunk_size = (n + workers - 1) / workers;
    let mut results: Vec<Option<(u32, u32, Vec<u8>)>> = (0..n).map(|_| None).collect();
    std::thread::scope(|s| {
        for (job_chunk, res_chunk) in jobs.chunks(chunk_size).zip(results.chunks_mut(chunk_size)) {
            s.spawn(move || {
                for ((_, bytes), slot) in job_chunk.iter().zip(res_chunk.iter_mut()) {
                    *slot = decode_image_rgba(bytes);
                }
            });
        }
    });
    jobs.into_iter()
        .map(|(key, _)| key)
        .zip(results)
        .collect()
}

/// Compute per-map GOP visual flags from `gop_XXX.json` + `gop_XXX_1x.webp` bytes:
/// - `frame0_is_void`: true when GOP tile #0 is pure black / fully transparent (interior exterior void).
/// - `opaque_frames[i]`: true when tile `i` has `>= 90%` (`>= 230/256` px) opaque diamond coverage,
///   distinguishing genuine overhead roofs/canopies from partial railings, door lintels, and foliage (#234).
fn compute_gop_visual_flags_from_bytes(
    meta_text: &str,
    img_bytes: &[u8],
) -> Option<pal_core::isometric::GopVisualFlags> {
    let meta_val: serde_json::Value = serde_json::from_str(meta_text).ok()?;
    let frames = meta_val["frames"].as_array()?;
    let meta_w = meta_val["w"].as_u64().unwrap_or(0) as u32;
    let (tex_w, tex_h, rgba) = decode_image_rgba(img_bytes)?;
    if rgba.len() < (tex_w as usize).saturating_mul(tex_h as usize).saturating_mul(4) {
        return None;
    }
    let tex_scale = if meta_w > 0 && tex_w >= meta_w * 2 {
        (tex_w / meta_w).max(1)
    } else {
        1
    };
    let opaque_threshold = 230 * tex_scale * tex_scale;
    let mut frame0_is_void = false;
    let mut opaque_frames = Vec::with_capacity(frames.len());

    for (idx, f) in frames.iter().enumerate() {
        let fx = f.get(0).and_then(|v| v.as_i64()).unwrap_or(0).max(0) as u32 * tex_scale;
        let fy = f.get(1).and_then(|v| v.as_i64()).unwrap_or(0).max(0) as u32 * tex_scale;
        let fw = f.get(2).and_then(|v| v.as_i64()).unwrap_or(0).max(0) as u32 * tex_scale;
        let fh = f.get(3).and_then(|v| v.as_i64()).unwrap_or(0).max(0) as u32 * tex_scale;
        if fw == 0 || fh == 0 || fx >= tex_w || fy >= tex_h {
            if idx == 0 {
                frame0_is_void = true;
            }
            opaque_frames.push(false);
            continue;
        }
        let x_end = (fx + fw).min(tex_w);
        let y_end = (fy + fh).min(tex_h);
        let mut opaque_px = 0u32;
        let mut non_black_px = 0u32;
        for y in fy..y_end {
            let row_off = (y as usize) * (tex_w as usize) * 4;
            for x in fx..x_end {
                let off = row_off + (x as usize) * 4;
                if rgba[off + 3] > 0 {
                    opaque_px += 1;
                    if rgba[off] > 4 || rgba[off + 1] > 4 || rgba[off + 2] > 4 {
                        non_black_px += 1;
                    }
                }
            }
        }
        if idx == 0 {
            frame0_is_void = non_black_px == 0;
        }
        opaque_frames.push(opaque_px >= opaque_threshold);
    }

    Some(pal_core::isometric::GopVisualFlags {
        frame0_is_void,
        opaque_frames,
    })
}

fn compute_gop_visual_flags(
    assets_root: &Path,
    map_id: u16,
) -> Option<pal_core::isometric::GopVisualFlags> {
    let meta_path = assets_root.join(format!("graphics/gop/gop_{map_id:03}.json"));
    let tex_path = assets_root.join(format!("graphics/gop/gop_{map_id:03}_1x.webp"));
    let meta_text = fs::read_to_string(meta_path).ok()?;
    let img_bytes = fs::read(tex_path).ok()?;
    compute_gop_visual_flags_from_bytes(&meta_text, &img_bytes)
}

/// Upload a scene's 64 KiB collision map (`maps/map_XXX.bin`) and all active `mgo_XXX.json`
/// sprite frame counts into `game` (fulfilling the `HostCmd::LoadScene` contract).
pub fn load_scene_assets_from_dir(assets_root: &Path, game: &mut Game, map_id: u16) {
    if map_id > 0 {
        let path = assets_root.join(format!("maps/map_{map_id:03}.bin"));
        if let Ok(bytes) = fs::read(&path) {
            if !game.gop_visual_flags.contains_key(&map_id) {
                if let Some(flags) = compute_gop_visual_flags(assets_root, map_id) {
                    game.gop_visual_flags.insert(map_id, flags);
                }
            }
            if let Some(flags) = game.gop_visual_flags.get(&map_id).cloned() {
                let _ = game.set_map_collision_with_visuals(
                    &bytes,
                    flags.frame0_is_void,
                    &flags.opaque_frames,
                );
            } else {
                let _ = game.set_map_collision(&bytes);
            }
        }
    }
    let ids: Vec<u16> = game
        .world
        .current_event_ids()
        .into_iter()
        .filter_map(|id| game.world.event(id).map(|e| e.sprite_id))
        .filter(|&s| s > 0)
        .collect();
    for sid in ids {
        if game.sprite_frame_dims.contains_key(&sid) {
            continue;
        }
        let p = assets_root.join(format!("graphics/mgo/mgo_{sid:03}.json"));
        if let Ok(text) = fs::read_to_string(p) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                let dims = parse_logical_frame_dims(&v);
                if !dims.is_empty() {
                    game.set_sprite_frame_dims(sid, dims);
                }
            }
        }
    }
}

/// Extract 1x logical `(w, h)` per frame from an atlas JSON, honoring `"trim": [[ox, oy, ow, oh], ...]`
/// when transparent margins were stripped during packing.
fn parse_logical_frame_dims(v: &serde_json::Value) -> Vec<(i32, i32)> {
    let Some(arr) = v["frames"].as_array() else {
        return Vec::new();
    };
    let trim = v.get("trim").and_then(|t| t.as_array());
    arr.iter()
        .enumerate()
        .map(|(i, f)| {
            if let Some(tr) = trim.and_then(|t| t.get(i)) {
                let ow = tr.get(2).and_then(|x| x.as_i64()).unwrap_or(0) as i32;
                let oh = tr.get(3).and_then(|x| x.as_i64()).unwrap_or(0) as i32;
                if ow > 0 && oh > 0 {
                    return (ow, oh);
                }
            }
            let w = f.get(2).and_then(|x| x.as_i64()).unwrap_or(24) as i32;
            let h = f.get(3).and_then(|x| x.as_i64()).unwrap_or(40) as i32;
            (w, h)
        })
        .collect()
}

/// Only pin small core UI chrome (`spriteui`, etc.); split portraits (`ui/rgm/*`) and item icons
/// (`ui/ball/*`) are loaded on demand and managed by the LRU cache (#38).
fn is_pinned_ui_texture(key: &str) -> bool {
    key.contains("/ui/") && !key.contains("/ui/rgm/") && !key.contains("/ui/ball/")
}

/// Resolve a relative asset key safely inside `assets_root`, rejecting path traversal (`..`),
/// absolute paths, and OS prefixes.
fn resolve_asset_path(assets_root: &Path, key: &str) -> Option<PathBuf> {
    let rel = Path::new(key);
    if rel.is_absolute() {
        return None;
    }
    let mut out = assets_root.to_path_buf();
    for comp in rel.components() {
        match comp {
            std::path::Component::Normal(seg) => out.push(seg),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

/// Synchronously fulfill all pending render `AssetCache` requests from local disk (`assets_root`).
pub fn pump_render_assets_from_dir(assets_root: &Path, cache: &mut AssetCache) -> usize {
    let mut loaded = 0usize;
    let requests = cache.drain_requests();
    let mut tex_jobs: Vec<(String, Vec<u8>)> = Vec::new();
    for req in requests {
        let Some(full_path) = resolve_asset_path(assets_root, &req.key) else {
            cache.mark_missing_permanent(req.kind, &req.key);
            continue;
        };
        match req.kind {
            AssetKind::Texture => match fs::read(&full_path) {
                Ok(bytes) => tex_jobs.push((req.key, bytes)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    cache.mark_missing_permanent(AssetKind::Texture, &req.key);
                }
                Err(_) => {
                    cache.mark_failed(AssetKind::Texture, &req.key);
                }
            },
            AssetKind::AtlasMeta => match fs::read_to_string(&full_path) {
                Ok(text) => {
                    if cache.upload_atlas_json(req.key.clone(), &text) {
                        loaded += 1;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    cache.mark_missing_permanent(AssetKind::AtlasMeta, &req.key);
                }
                Err(_) => {
                    cache.mark_failed(AssetKind::AtlasMeta, &req.key);
                }
            },
            AssetKind::MapBinary => match fs::read(&full_path) {
                Ok(bytes) => {
                    cache.upload_map_binary(req.key, bytes);
                    loaded += 1;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    cache.mark_missing_permanent(AssetKind::MapBinary, &req.key);
                }
                Err(_) => {
                    cache.mark_failed(AssetKind::MapBinary, &req.key);
                }
            },
            AssetKind::HdMapMeta => match fs::read_to_string(&full_path) {
                Ok(text) => {
                    if cache.upload_hd_map_json(req.key.clone(), &text) {
                        loaded += 1;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    cache.mark_missing_permanent(AssetKind::HdMapMeta, &req.key);
                }
                Err(_) => {
                    cache.mark_failed(AssetKind::HdMapMeta, &req.key);
                }
            },
            _ => {
                cache.mark_failed(req.kind, &req.key);
            }
        }
    }
    for (key, decoded) in decode_texture_batch(tex_jobs) {
        match decoded {
            Some((w, h, rgba)) => {
                let pinned = is_pinned_ui_texture(&key);
                cache.upload_texture(key, w, h, rgba, pinned);
                loaded += 1;
            }
            None => cache.mark_failed(AssetKind::Texture, &key),
        }
    }
    loaded
}

/// Demo chapter save entry parsed from `saves/manifest.json`.
#[derive(Debug, Clone)]
pub struct PresetSaveEntry {
    pub index: usize,
    pub file: PathBuf,
    pub label_hans: String,
    pub label_hant: String,
    pub label_en: String,
}

impl PresetSaveEntry {
    pub fn label(&self, lang: pal_core::Language) -> &str {
        match lang {
            pal_core::Language::En => &self.label_en,
            pal_core::Language::ZhHans => &self.label_hans,
            pal_core::Language::ZhHant => &self.label_hant,
        }
    }
}

/// Locate a directory containing `manifest.json` for bundled chapter demo saves.
pub fn resolve_preset_saves_dir(assets_root: Option<&Path>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("saves"));
            candidates.push(dir.join("../saves"));
            candidates.push(dir.join("../../test_data/saves"));
            candidates.push(dir.join("../../../test_data/saves"));
        }
    }
    if let Some(root) = assets_root {
        candidates.push(root.join("saves"));
    }
    candidates.push(PathBuf::from("saves"));
    candidates.push(PathBuf::from("test_data/saves"));
    candidates
        .into_iter()
        .find(|dir| dir.join("manifest.json").is_file())
}

/// Load demo save metadata from `<saves_root>/manifest.json`.
pub fn load_preset_saves_manifest(saves_root: &Path) -> Vec<PresetSaveEntry> {
    let Ok(raw) = fs::read_to_string(saves_root.join("manifest.json")) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Vec::new();
    };
    let Some(arr) = v["presets"].as_array() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let entry_idx = item["index"].as_u64().map(|n| n as usize).unwrap_or(idx);
        let Some(rel) = item["file"].as_str() else {
            continue;
        };
        let rel_path = Path::new(rel);
        if rel_path.is_absolute()
            || rel_path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            continue;
        }
        let full = saves_root.join(rel_path);
        if !full.is_file() {
            continue;
        }
        let sid = item["scene_id"].as_u64().unwrap_or(1);
        let lv = item["level"].as_u64().unwrap_or(1);
        let label_en = item["label_en"]
            .as_str()
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("Scene #{sid} Lv.{lv}"));
        let label_hans = item["label_hans"]
            .as_str()
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("场景#{sid} Lv.{lv}"));
        let label_hant = item["label_hant"]
            .as_str()
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("場景#{sid} Lv.{lv}"));
        out.push(PresetSaveEntry {
            index: entry_idx,
            file: full,
            label_hans,
            label_hant,
            label_en,
        });
    }
    out
}

/// Find the demo save `.json` file path for `index` (0-indexed), if present.
pub fn find_preset_save_file(index: usize, assets_root: Option<&Path>) -> Option<PathBuf> {
    let dir = resolve_preset_saves_dir(assets_root)?;
    load_preset_saves_manifest(&dir)
        .into_iter()
        .find(|e| e.index == index)
        .map(|e| e.file)
}

#[derive(Debug, Clone)]
pub struct OrigSaveEntry {
    pub slot: usize,
    pub scene_id: u16,
    pub lv_part: String,
    pub file_key: String,
    pub detail_zh: String,
    pub detail_en: String,
}

/// Parse `orig_saves/manifest.yaml` into ordered original DOS save entries (`0.rpg`..`50.rpg`).
pub fn parse_orig_saves_manifest(yaml_str: &str) -> Vec<OrigSaveEntry> {
    let Ok(doc) = serde_yaml::from_str::<serde_yaml::Value>(yaml_str) else {
        return Vec::new();
    };
    let Some(arr) = doc["saves"].as_sequence() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(slot) = item["slot"].as_u64().map(|n| n as usize) else {
            continue;
        };
        let Some(file_key) = item["file"].as_str() else {
            continue;
        };
        if file_key.contains("..") || file_key.starts_with('/') {
            continue;
        }
        let sid = item["scene_id"].as_u64().unwrap_or(1) as u16;
        let sname = item["scene_name"].as_str().unwrap_or("");
        let party = item["party_summary"].as_str().unwrap_or("");
        let lv_part = party
            .split('/')
            .next()
            .and_then(|first| first.split("Lv.").nth(1))
            .map(|lv| format!("Lv.{}", lv.trim()))
            .unwrap_or_default();
        let short_scene = sname
            .split('·')
            .last()
            .unwrap_or(sname)
            .split(" (Map")
            .next()
            .unwrap_or(sname)
            .trim();
        let detail_zh = if lv_part.is_empty() {
            short_scene.to_string()
        } else {
            format!("{short_scene} {lv_part}")
        };
        let detail_en = if lv_part.is_empty() {
            format!("Scene #{sid}")
        } else {
            format!("Scene #{sid} {lv_part}")
        };
        out.push(OrigSaveEntry {
            slot,
            scene_id: sid,
            lv_part,
            file_key: file_key.to_string(),
            detail_zh,
            detail_en,
        });
    }
    out
}

/// Resolve the VFS / asset key (e.g. `"orig_saves/12.rpg"`) for `index` in `orig_saves`.
pub fn find_orig_save_key(index: usize, orig_manifest_yaml: Option<&str>) -> Option<String> {
    if let Some(yaml) = orig_manifest_yaml {
        if let Some(entry) = parse_orig_saves_manifest(yaml).into_iter().nth(index) {
            return Some(entry.file_key);
        }
    }
    Some(format!("orig_saves/{index}.rpg"))
}

fn populate_save_slots(
    saves_dir: &Path,
    has_orig_slot0: bool,
    orig_manifest_yaml: Option<&str>,
    preset_dir: Option<&Path>,
    rt: &mut crate::PalRuntime,
) {
    let lang = rt.ui.lang;
    let count = rt.ui.save_slots.len();
    for i in 0..count {
        let p = saves_dir.join(format!("slot_{i}.json"));
        let mut exists = false;
        let mut detail = match lang {
            pal_core::Language::En => "Empty".to_string(),
            _ => "空".to_string(),
        };
        if let Ok(raw) = fs::read_to_string(&p) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                exists = true;
                let sid = v["sceneId"].as_u64().unwrap_or(1) as u16;
                let lv = v["roles"][0]["level"].as_u64().unwrap_or(1);
                detail = rt.resolve_save_slot_detail(sid, lv, v["sceneName"].as_str());
            }
        } else if i == 0 && has_orig_slot0 {
            exists = true;
            detail = match lang {
                pal_core::Language::En => "Classic Save #10".to_string(),
                pal_core::Language::ZhHans => "经典存档 #10 (余杭客栈)".to_string(),
                pal_core::Language::ZhHant => "經典存檔 #10 (餘杭客棧)".to_string(),
            };
        }
        if let Some(s) = rt.ui.save_slots.get_mut(i) {
            s.exists = exists;
            s.detail = detail;
        }
    }

    rt.ui.demo_saves = preset_dir
        .map(load_preset_saves_manifest)
        .unwrap_or_default()
        .into_iter()
        .map(|e| pal_ui::SaveSlotSummary {
            slot: e.index,
            label: format!("演示 {:02}", e.index + 1),
            exists: true,
            detail: e.label(lang).to_string(),
            saved_times: 0,
        })
        .collect();

    rt.ui.orig_saves = orig_manifest_yaml
        .map(parse_orig_saves_manifest)
        .unwrap_or_default()
        .into_iter()
        .map(|e| {
            let detail = rt.resolve_orig_save_detail(
                e.scene_id,
                &e.lv_part,
                &e.detail_zh,
                &e.detail_en,
            );
            pal_ui::SaveSlotSummary {
                slot: e.slot,
                label: format!("原版 {:02}", e.slot),
                exists: true,
                detail,
                saved_times: 0,
            }
        })
        .collect();

    rt.ui.reset_save_marquee();
    rt.compositor.mark_ui_dirty();
}

/// Populate `rt.ui.save_slots`, `rt.ui.demo_saves`, and `rt.ui.orig_saves` from local files.
pub fn refresh_save_slots_from_dir(saves_dir: &Path, assets_root: &Path, rt: &mut crate::PalRuntime) {
    let has_orig_slot0 = assets_root.join("orig_saves/10.rpg").is_file();
    let orig_manifest = fs::read_to_string(assets_root.join("orig_saves/manifest.yaml")).ok();
    let preset_dir = resolve_preset_saves_dir(Some(assets_root));
    populate_save_slots(
        saves_dir,
        has_orig_slot0,
        orig_manifest.as_deref(),
        preset_dir.as_deref(),
        rt,
    );
}

/// Populate `rt.ui.save_slots`, `rt.ui.demo_saves`, and `rt.ui.orig_saves` from `OverlayVfs` + local dir.
pub fn refresh_save_slots_from_vfs(
    saves_dir: &Path,
    vfs: &mut crate::pack_vfs::OverlayVfs,
    rt: &mut crate::PalRuntime,
) {
    let has_orig_slot0 = vfs.exists("orig_saves/10.rpg");
    let orig_manifest = vfs.read_to_string("orig_saves/manifest.yaml").ok();
    let preset_dir = resolve_preset_saves_dir(None);
    populate_save_slots(
        saves_dir,
        has_orig_slot0,
        orig_manifest.as_deref(),
        preset_dir.as_deref(),
        rt,
    );
}

// ============================================================================
// OverlayVfs-backed Runtime Loaders (#237 — works identically with loose dirs & `.rpk` packs)
// ============================================================================

/// Load bundled TTF / `WOR16.ASC` fonts via [`crate::pack_vfs::OverlayVfs`] (with OS fallbacks).
pub fn load_fonts_from_vfs(vfs: &mut crate::pack_vfs::OverlayVfs, compositor: &mut PalCompositor) {
    let mut loaded_primary = false;
    for key in ["fonts/pal-cjk.ttf", "fonts/NotoSansTC-Regular.ttf"] {
        if let Ok(bytes) = vfs.read_bytes(key) {
            if compositor.fonts.load_primary_ttf(&bytes) {
                loaded_primary = true;
                break;
            }
        }
    }
    let mut loaded_fallback = false;
    if let Ok(bytes) = vfs.read_bytes("fonts/pal-latin.ttf") {
        loaded_fallback = compositor.fonts.load_fallback_ttf(&bytes);
    }
    load_os_fallback_fonts(compositor, !loaded_primary, !loaded_fallback);
    if let Ok(asc) = vfs.read_bytes("fonts/WOR16.ASC") {
        compositor.fonts.load_wor16_asc(asc);
    }
}

/// Load all 7 static YAML tables, English i18n overlays, and optional `sprite_visuals` via [`OverlayVfs`].
pub fn load_game_data_from_vfs(vfs: &mut crate::pack_vfs::OverlayVfs) -> Result<GameData, String> {
    let mut data = GameData::default();
    for table in ["scenes", "events", "roles", "items", "magic", "enemies", "shops"] {
        let key = format!("data/{table}.yaml");
        let text = vfs.read_to_string(&key)?;
        let val: serde_json::Value =
            serde_yaml::from_str(&text).map_err(|e| format!("parse {key}: {e}"))?;
        data.load_table(table, &val);
    }
    if let Ok(text) = vfs.read_to_string("data/poisons.yaml") {
        let val: serde_json::Value =
            serde_yaml::from_str(&text).map_err(|e| format!("parse data/poisons.yaml: {e}"))?;
        data.load_table("poisons", &val);
    }
    for key in vfs.list_prefix("data/i18n/en/") {
        if key.ends_with(".json") {
            if let Ok(text) = vfs.read_to_string(&key) {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) {
                    data.load_i18n_en(&val);
                }
            }
        }
    }
    for (key, is_json) in [
        ("data/sprite_visuals.yaml", false),
        ("data/sprite_visuals.json", true),
    ] {
        if let Ok(text) = vfs.read_to_string(key) {
            let parsed = if is_json {
                serde_json::from_str::<serde_json::Value>(&text).ok()
            } else {
                serde_yaml::from_str::<serde_json::Value>(&text).ok()
            };
            if let Some(val) = parsed {
                data.load_sprite_visuals(&val, true);
            }
        }
    }
    Ok(data)
}

/// Load all 11 YAML script chapters via [`OverlayVfs`].
pub fn load_all_chapters_from_vfs(
    vfs: &mut crate::pack_vfs::OverlayVfs,
    game: &mut Game,
) -> Result<(), String> {
    for ch in 0..=10u32 {
        let key = format!("data/scripts/scripts_{ch:02}.yaml");
        if !vfs.exists(&key) {
            continue;
        }
        let text = vfs.read_to_string(&key)?;
        let val: serde_json::Value =
            serde_yaml::from_str(&text).map_err(|e| format!("parse {key}: {e}"))?;
        game.load_chapter(ch, &val)
            .map_err(|e| format!("load chapter {ch}: {e}"))?;
    }
    Ok(())
}

/// Boot a full [`PalRuntime`] directly from [`OverlayVfs`] (supports `--packs-dir` plain or encrypted!).
pub fn boot_runtime_from_vfs(
    vfs: &mut crate::pack_vfs::OverlayVfs,
    hd_mode: bool,
) -> Result<PalRuntime, String> {
    let mut rt = PalRuntime::new(hd_mode);
    load_fonts_from_vfs(vfs, &mut rt.compositor);
    rt.data = load_game_data_from_vfs(vfs)?;
    rt.init_game();
    if let Some(g) = rt.game.as_mut() {
        load_all_chapters_from_vfs(vfs, g)?;
    }
    Ok(rt)
}

fn compute_gop_visual_flags_from_vfs(
    vfs: &mut crate::pack_vfs::OverlayVfs,
    map_id: u16,
) -> Option<pal_core::isometric::GopVisualFlags> {
    let json_key = format!("graphics/gop/gop_{map_id:03}.json");
    let tex_key = format!("graphics/gop/gop_{map_id:03}_1x.webp");
    let text = vfs.read_to_string(&json_key).ok()?;
    let img_bytes = vfs.read_bytes(&tex_key).ok()?;
    compute_gop_visual_flags_from_bytes(&text, &img_bytes)
}

/// Load a scene's collision map and event sprite frame dimensions via [`OverlayVfs`] (auto-mounting scene packs).
pub fn load_scene_assets_from_vfs(
    vfs: &mut crate::pack_vfs::OverlayVfs,
    game: &mut Game,
    map_id: u16,
) {
    if let Err(e) = vfs.ensure_scene_packs(game.world.scene_id, (map_id > 0).then_some(map_id)) {
        eprintln!(
            "[repal] warning: failed to mount packs for scene {} (map {}): {e}",
            game.world.scene_id, map_id
        );
    }
    if map_id > 0 {
        let key = format!("maps/map_{map_id:03}.bin");
        if let Ok(bytes) = vfs.read_bytes(&key) {
            if !game.gop_visual_flags.contains_key(&map_id) {
                if let Some(flags) = compute_gop_visual_flags_from_vfs(vfs, map_id) {
                    game.gop_visual_flags.insert(map_id, flags);
                }
            }
            if let Some(flags) = game.gop_visual_flags.get(&map_id).cloned() {
                let _ = game.set_map_collision_with_visuals(
                    &bytes,
                    flags.frame0_is_void,
                    &flags.opaque_frames,
                );
            } else {
                let _ = game.set_map_collision(&bytes);
            }
        }
    }
    let ids: Vec<u16> = game
        .world
        .current_event_ids()
        .into_iter()
        .filter_map(|id| game.world.event(id).map(|e| e.sprite_id))
        .filter(|&s| s > 0)
        .collect();
    for sid in ids {
        if game.sprite_frame_dims.contains_key(&sid) {
            continue;
        }
        let key = format!("graphics/mgo/mgo_{sid:03}.json");
        if let Ok(text) = vfs.read_to_string(&key) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                let dims = parse_logical_frame_dims(&v);
                if !dims.is_empty() {
                    game.set_sprite_frame_dims(sid, dims);
                }
            }
        }
    }
}

/// Fulfill pending render `AssetCache` requests via [`OverlayVfs`] (zero file extraction!).
pub fn pump_render_assets_from_vfs(
    vfs: &mut crate::pack_vfs::OverlayVfs,
    cache: &mut AssetCache,
) -> usize {
    let mut loaded = 0usize;
    let requests = cache.drain_requests();
    let mut tex_jobs: Vec<(String, Vec<u8>)> = Vec::new();
    for req in requests {
        match req.kind {
            AssetKind::Texture => match vfs.read_bytes(&req.key) {
                Ok(bytes) => tex_jobs.push((req.key, bytes)),
                Err(_) => cache.mark_missing_permanent(AssetKind::Texture, &req.key),
            },
            AssetKind::AtlasMeta => match vfs.read_to_string(&req.key) {
                Ok(text) => {
                    if cache.upload_atlas_json(req.key.clone(), &text) {
                        loaded += 1;
                    }
                }
                Err(_) => cache.mark_missing_permanent(AssetKind::AtlasMeta, &req.key),
            },
            AssetKind::MapBinary => match vfs.read_bytes(&req.key) {
                Ok(bytes) => {
                    cache.upload_map_binary(req.key, bytes);
                    loaded += 1;
                }
                Err(_) => cache.mark_missing_permanent(AssetKind::MapBinary, &req.key),
            },
            AssetKind::HdMapMeta => match vfs.read_to_string(&req.key) {
                Ok(text) => {
                    if cache.upload_hd_map_json(req.key.clone(), &text) {
                        loaded += 1;
                    }
                }
                Err(_) => cache.mark_missing_permanent(AssetKind::HdMapMeta, &req.key),
            },
            _ => cache.mark_failed(req.kind, &req.key),
        }
    }
    for (key, decoded) in decode_texture_batch(tex_jobs) {
        match decoded {
            Some((w, h, rgba)) => {
                let pinned = is_pinned_ui_texture(&key);
                cache.upload_texture(key, w, h, rgba, pinned);
                loaded += 1;
            }
            None => cache.mark_failed(AssetKind::Texture, &key),
        }
    }
    loaded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_saves_manifest_loads_all_demo_chapters() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test_data/saves");
        let entries = load_preset_saves_manifest(&dir);
        assert_eq!(entries.len(), 36);
        assert_eq!(entries[0].index, 0);
        assert_eq!(entries[35].index, 35);
        for e in &entries {
            assert!(e.file.is_file(), "missing preset file {}", e.file.display());
            let v: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(&e.file).unwrap()).unwrap();
            assert!(v["sceneId"].as_u64().is_some());
            assert!(v["roles"][0]["level"].as_u64().is_some());
        }
    }

    #[test]
    fn populate_save_slots_separates_user_demo_and_orig_tabs() {
        let preset_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test_data/saves");
        let tmp = std::env::temp_dir().join(format!("repal_preset_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        fs::write(
            tmp.join("slot_77.json"),
            r#"{"sceneId": 42, "roles": [{"level": 99}]}"#,
        )
        .unwrap();

        let sample_orig_yaml = r#"
saves:
- slot: 0
  file: orig_saves/0.rpg
  scene_id: 1
  scene_name: 盛渔村·客栈客房与厨房
  party_summary: 李逍遥 Lv.1
- slot: 10
  file: orig_saves/10.rpg
  scene_id: 1
  scene_name: 盛渔村·客栈客房与厨房
  party_summary: 李逍遥 Lv.1
"#;

        let mut rt = crate::PalRuntime::new(true);
        populate_save_slots(&tmp, false, Some(sample_orig_yaml), Some(&preset_dir), &mut rt);

        // User slots stay clean; slot 77 has user save, slot 78 stays empty
        assert!(rt.ui.save_slots[77].exists);
        assert!(rt.ui.save_slots[77].detail.contains("42"));
        assert!(!rt.ui.save_slots[78].exists);
        assert!(!rt.ui.save_slots[1].exists);

        // Demo tab has all 36 chapter saves
        assert_eq!(rt.ui.demo_saves.len(), 36);
        assert!(rt.ui.demo_saves[0].exists);

        // Original tab has parsed orig_saves
        assert_eq!(rt.ui.orig_saves.len(), 2);
        assert_eq!(rt.ui.orig_saves[0].slot, 0);
        assert_eq!(rt.ui.orig_saves[1].slot, 10);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn populate_save_slots_resolves_scene_names_across_languages() {
        let tmp = std::env::temp_dir().join(format!("repal_sname_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        // Slot 1 has json sceneName; Slot 2 lacks sceneName and relies on data.scenes / i18n_en.scenes
        fs::write(
            tmp.join("slot_1.json"),
            r#"{"sceneId": 1, "sceneName": "盛渔村·客栈客房与厨房", "roles": [{"level": 5}]}"#,
        )
        .unwrap();
        fs::write(
            tmp.join("slot_2.json"),
            r#"{"sceneId": 156, "roles": [{"level": 42}]}"#,
        )
        .unwrap();
        let orig_yaml = r#"
saves:
- slot: 6
  file: orig_saves/6.rpg
  scene_id: 28
  scene_name: '场景 #028 (Map 27)'
  party_summary: 李逍遥 Lv.85
"#;

        let mut rt = crate::PalRuntime::new(true);
        rt.data.scenes.insert(
            1,
            pal_core::game::data::SceneDef {
                id: 1,
                name: "盛渔村·客栈客房与厨房".into(),
                map_id: 12,
                script_enter: String::new(),
                script_teleport: String::new(),
                event_start: 1,
                event_end: 32,
            },
        );
        rt.data.scenes.insert(
            156,
            pal_core::game::data::SceneDef {
                id: 156,
                name: "锁妖塔·七层(血海铁链三机关)".into(),
                map_id: 120,
                script_enter: String::new(),
                script_teleport: String::new(),
                event_start: 1,
                event_end: 10,
            },
        );
        rt.data.scenes.insert(
            28,
            pal_core::game::data::SceneDef {
                id: 28,
                name: "隐龙窟·前厅".into(),
                map_id: 27,
                script_enter: String::new(),
                script_teleport: String::new(),
                event_start: 1,
                event_end: 10,
            },
        );
        rt.load_i18n_en(&serde_json::json!({
            "scenes": {
                "1": "Shengyu Village - Inn Rooms & Kitchen",
                "156": "Demon Lock Tower - Floor 7",
                "28": "Hidden Dragon Cave - Foyer"
            }
        }));

        // Simplified Chinese
        rt.ui.lang = pal_core::Language::ZhHans;
        populate_save_slots(&tmp, false, Some(orig_yaml), None, &mut rt);
        assert_eq!(rt.ui.save_slots[1].detail, "盛渔村·客栈客房与厨房 Lv.5");
        assert_eq!(rt.ui.save_slots[2].detail, "锁妖塔·七层(血海铁链三机关) Lv.42");
        assert_eq!(rt.ui.orig_saves[0].detail, "前厅 Lv.85");

        // English
        rt.ui.lang = pal_core::Language::En;
        populate_save_slots(&tmp, false, Some(orig_yaml), None, &mut rt);
        assert_eq!(rt.ui.save_slots[1].detail, "Shengyu Village - Inn Rooms & Kitchen Lv.5");
        assert_eq!(rt.ui.save_slots[2].detail, "Demon Lock Tower - Floor 7 Lv.42");
        assert_eq!(rt.ui.orig_saves[0].detail, "Foyer Lv.85");

        // Without game data loaded, slot 1 falls back to JSON sceneName in Zh, never leaks Zh in En
        let mut rt_empty = crate::PalRuntime::new(true);
        rt_empty.ui.lang = pal_core::Language::ZhHans;
        populate_save_slots(&tmp, false, Some(orig_yaml), None, &mut rt_empty);
        assert_eq!(rt_empty.ui.save_slots[1].detail, "盛渔村·客栈客房与厨房 Lv.5");
        rt_empty.ui.lang = pal_core::Language::En;
        populate_save_slots(&tmp, false, Some(orig_yaml), None, &mut rt_empty);
        assert_eq!(rt_empty.ui.save_slots[1].detail, "Scene #1 Lv.5");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn decode_image_rgba_handles_webp_png_and_parallel_batch_order() {
        // Encode a small 4x3 RGBA PNG and verify fallback decode.
        let mut png_bytes = Vec::new();
        {
            let img = image::RgbaImage::from_fn(4, 3, |x, y| {
                image::Rgba([(x * 40) as u8, (y * 60) as u8, 128, if x == 0 { 0 } else { 255 }])
            });
            let mut cursor = std::io::Cursor::new(&mut png_bytes);
            img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
        }
        let (pw, ph, prgba) = decode_image_rgba(&png_bytes).expect("png decode");
        assert_eq!((pw, ph), (4, 3));
        assert_eq!(prgba.len(), 4 * 3 * 4);
        assert_eq!(&prgba[0..4], &[0, 0, 128, 0]);
        assert_eq!(&prgba[4..8], &[40, 0, 128, 255]);

        // Encode both RGB (3 bpp) and RGBA (4 bpp) lossless WebP via `webp::Encoder` and decode via `decode_image_rgba`.
        let rgb_src: Vec<u8> = vec![
            10, 20, 30, 40, 50, 60,
            70, 80, 90, 100, 110, 120,
        ];
        let webp_rgb = webp::Encoder::from_rgb(&rgb_src, 2, 2).encode_lossless().to_vec();
        let (rw, rh, rrgba) = decode_image_rgba(&webp_rgb).expect("webp rgb decode");
        assert_eq!((rw, rh), (2, 2));
        assert_eq!(
            rrgba,
            vec![
                10, 20, 30, 255, 40, 50, 60, 255,
                70, 80, 90, 255, 100, 110, 120, 255,
            ]
        );

        let rgba_src: Vec<u8> = vec![
            11, 22, 33, 44, 55, 66, 77, 88,
            99, 111, 122, 133, 144, 155, 166, 255,
        ];
        let webp_rgba = webp::Encoder::from_rgba(&rgba_src, 2, 2).encode_lossless().to_vec();
        let (aw, ah, argba) = decode_image_rgba(&webp_rgba).expect("webp rgba decode");
        assert_eq!((aw, ah), (2, 2));
        assert_eq!(argba, rgba_src);

        // Parallel batch decode with 5 jobs (including 1 invalid) preserves exact deterministic order.
        let jobs = vec![
            ("k0".to_string(), webp_rgb.clone()),
            ("k1".to_string(), png_bytes.clone()),
            ("k2".to_string(), b"not-an-image".to_vec()),
            ("k3".to_string(), webp_rgba.clone()),
            ("k4".to_string(), webp_rgb),
        ];
        let out = decode_texture_batch(jobs);
        let keys: Vec<&str> = out.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, vec!["k0", "k1", "k2", "k3", "k4"]);
        assert_eq!(out[0].1.as_ref().map(|t| (t.0, t.1)), Some((2, 2)));
        assert_eq!(out[1].1.as_ref().map(|t| (t.0, t.1)), Some((4, 3)));
        assert!(out[2].1.is_none());
        assert_eq!(out[3].1.as_ref().map(|t| (t.0, t.1)), Some((2, 2)));
        assert_eq!(out[4].1.as_ref().map(|t| (t.0, t.1)), Some((2, 2)));
    }
}
