//! Bounded LRU Texture & Asset Cache with Pull-Based Missing Asset Requests.
//!
//! Solves #22 (unbounded 294-scene preload memory leak) and #34 (permanent failed-promise cache poisoning).

use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum AssetKind {
    Texture = 1,
    AtlasMeta = 2,
    MapBinary = 3,
    HdMapMeta = 4,
    FontTtf = 5,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetRequest {
    pub kind: AssetKind,
    pub key: String,
}

#[derive(Clone, Debug)]
pub struct Texture {
    pub width: u32,
    pub height: u32,
    /// Either 4-byte-per-pixel RGBA (`width * height * 4`) or 1-byte-per-pixel `A8` alpha mask
    /// (`width * height`) for Track-B `maskOnly` occluder pages.
    pub pixels: Vec<u8>,
    pub last_used_tick: u64,
    pub pinned: bool,
    /// True when this is an RGBA HD room texture and every pixel has `alpha == 255` (always `false` for A8 or non-room textures).
    pub fully_opaque: bool,
    /// Coarse opacity bitset for semi-transparent HD room textures (`fully_opaque == false`).
    /// Each bit covers a `opaque_cell_px × opaque_cell_px` texel cell and is `1` iff every pixel
    /// in that cell has `alpha == 255`. Empty when `fully_opaque == true` or for non-room / A8 textures.
    opaque_cell_px: u32,
    opaque_grid_w: u32,
    opaque_grid_h: u32,
    opaque_bits: Vec<u64>,
}

impl Texture {
    /// True when `pixels` stores 1-byte-per-pixel alpha (`A8`) instead of 4-byte `RGBA`.
    pub fn is_alpha_only(&self) -> bool {
        let px = (self.width as usize).saturating_mul(self.height as usize);
        px > 0 && self.pixels.len() == px
    }

    /// Returns `true` iff every texel in `[x0, x1) × [y0, y1)` is guaranteed to have `alpha == 255`.
    /// Conservative: returns `false` if any overlapping coarse cell contains an `alpha < 255` pixel,
    /// if the rectangle extends outside `[0, width) × [0, height)`, or if opacity metadata was not
    /// computed (non-HD-room or A8 textures).
    pub fn is_tex_rect_opaque(&self, x0: u32, y0: u32, x1: u32, y1: u32) -> bool {
        if x0 >= x1 || y0 >= y1 {
            return true;
        }
        if x1 > self.width || y1 > self.height || self.is_alpha_only() {
            return false;
        }
        if self.fully_opaque {
            return true;
        }
        if self.opaque_cell_px == 0 || self.opaque_bits.is_empty() {
            return false;
        }
        let cell = self.opaque_cell_px;
        let cx0 = (x0 / cell) as usize;
        let cy0 = (y0 / cell) as usize;
        let cx1 = ((x1 - 1) / cell) as usize;
        let cy1 = ((y1 - 1) / cell) as usize;
        let gw = self.opaque_grid_w as usize;
        for cy in cy0..=cy1 {
            let row = cy * gw;
            for cx in cx0..=cx1 {
                let idx = row + cx;
                if (self.opaque_bits[idx >> 6] & (1u64 << (idx & 63))) == 0 {
                    return false;
                }
            }
        }
        true
    }
}

#[inline]
fn is_hd_room_texture_key(key: &str) -> bool {
    (key.contains("/maps_hd/") || key.starts_with("maps_hd/"))
        && !key.contains("/occ_")
        && !key.contains("/occluders")
}

/// Compute `(fully_opaque, cell_px, grid_w, grid_h, opaque_bits)` for an RGBA8 HD room texture.
/// Fast-exits with empty `opaque_bits` (0 extra bytes) when every pixel has `alpha == 255`.
fn compute_opacity_grid(width: u32, height: u32, pixels: &[u8]) -> (bool, u32, u32, u32, Vec<u64>) {
    let px_count = (width as usize).saturating_mul(height as usize);
    let expected_rgba = px_count.saturating_mul(4);
    if width == 0 || height == 0 || pixels.len() < expected_rgba {
        return (false, 0, 0, 0, Vec::new());
    }
    if pixels[..expected_rgba].chunks_exact(4).all(|p| p[3] == 255) {
        return (true, 0, 0, 0, Vec::new());
    }
    let cell_px: u32 = if width >= 64 || height >= 64 { 32 } else { 1 };
    let grid_w = width.div_ceil(cell_px);
    let grid_h = height.div_ceil(cell_px);
    let total_cells = (grid_w as usize).saturating_mul(grid_h as usize);
    let mut bits = vec![0u64; total_cells.div_ceil(64)];
    let w_usize = width as usize;
    let h_usize = height as usize;
    let cell_usize = cell_px as usize;
    let gw_usize = grid_w as usize;
    for cy in 0..grid_h as usize {
        let y0 = cy * cell_usize;
        let y1 = (y0 + cell_usize).min(h_usize);
        for cx in 0..gw_usize {
            let x0 = cx * cell_usize;
            let x1 = (x0 + cell_usize).min(w_usize);
            let mut all_opaque = true;
            'cell: for y in y0..y1 {
                let row_start = (y * w_usize + x0) * 4;
                let row_end = (y * w_usize + x1) * 4;
                for px in pixels[row_start..row_end].chunks_exact(4) {
                    if px[3] != 255 {
                        all_opaque = false;
                        break 'cell;
                    }
                }
            }
            if all_opaque {
                let idx = cy * gw_usize + cx;
                bits[idx >> 6] |= 1u64 << (idx & 63);
            }
        }
    }
    (false, cell_px, grid_w, grid_h, bits)
}

#[derive(Clone, Debug, Default)]
pub struct AtlasMeta {
    pub w: u32,
    pub h: u32,
    /// `[x, y, w, h]` in 1x logical atlas coordinates
    pub frames: Vec<[i32; 4]>,
    /// Optional per-frame trim metadata `[ox, oy, orig_w, orig_h]` in 1x logical pixels when
    /// transparent margins were stripped before packing. Empty for untrimmed atlases.
    pub trim: Vec<[i32; 4]>,
    /// True when each frame is stored as its own texture (`graphics/{cat}/{base}/{base}_{idx:03}_{1x|4x}.webp`)
    /// instead of a single monolithic atlas (e.g. split `ui/rgm` portraits & `ui/ball` item icons).
    pub split: bool,
    /// True when baked ground shadows were stripped from HD character frames (renderer draws soft ellipse shadow).
    pub shadow_stripped: bool,
    /// Optional per-frame shadow flags (`"shadowFrames":[0,1,0,...]` or `[false,true,...]`) for
    /// mixed-pose MGO archives (e.g. `mgo_056` Drunk Taoist sitting vs. standing). Empty falls back
    /// to `shadow_stripped`.
    pub shadow_frames: Vec<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HdRoomChunk {
    pub file: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HdOccluderStrip {
    pub page: u16,
    pub sort_y: i32,
    pub sx: i32,
    pub sy: i32,
    pub sw: i32,
    pub sh: i32,
    pub dx: i32,
    pub dy: i32,
    pub dw: i32,
    pub dh: i32,
}

const STRIP_GRID_CELL: i32 = 128;
const STRIP_GRID_DIM: usize = 16; // 16 * 128 = 2048 logical pixels
const STRIP_GRID_LEN: usize = STRIP_GRID_DIM * STRIP_GRID_DIM; // 256 buckets

#[derive(Clone, Debug, Default)]
pub struct HdMapMeta {
    pub map_id: u16,
    pub scale: u8,
    pub rooms: Vec<HdRoomChunk>,
    pub occluder_pages: Vec<String>,
    pub strips: Vec<HdOccluderStrip>,
    /// True when `occluder_pages` only encode an alpha mask (`RGB = 0`) and RGB comes from `rooms`.
    pub mask_only: bool,
    /// Pre-formatted asset keys for `occluder_pages` (`graphics/maps_hd/map_{:03}/<page>`).
    pub page_keys: Vec<String>,
    /// Pre-formatted asset keys for `rooms` (`graphics/maps_hd/map_{:03}/<room>`).
    room_keys: Vec<String>,
    /// 16×16 spatial buckets of 128×128 logical pixels over `[0..2048) × [0..2048)`.
    strip_grid: Vec<Vec<u32>>,
    /// Strip indices extending outside `[0..2048) × [0..2048)`.
    strip_overflow: Vec<u32>,
}

fn parse_json_rect_array(text: &str, key: &str) -> Option<Vec<[i32; 4]>> {
    let pos = text.find(key)?;
    let after = &text[pos..];
    let arr_start = after.find('[')?;
    let bytes = after[arr_start..].as_bytes();
    let mut out = Vec::new();
    let mut i = 1usize;
    while i < bytes.len() {
        match bytes[i] {
            b'[' => {
                i += 1;
                let mut nums = [0i32; 4];
                let mut n_idx = 0usize;
                while i < bytes.len() && bytes[i] != b']' {
                    if bytes[i] == b'-' || bytes[i].is_ascii_digit() {
                        let start = i;
                        if bytes[i] == b'-' {
                            i += 1;
                        }
                        while i < bytes.len() && bytes[i].is_ascii_digit() {
                            i += 1;
                        }
                        if n_idx < 4 {
                            if let Ok(s) = std::str::from_utf8(&bytes[start..i]) {
                                nums[n_idx] = s.parse().unwrap_or(0);
                            }
                            n_idx += 1;
                        }
                    } else {
                        i += 1;
                    }
                }
                if n_idx == 4 {
                    out.push(nums);
                }
                i += 1;
            }
            b']' => break,
            _ => i += 1,
        }
    }
    Some(out)
}

fn parse_json_shadow_frames(text: &str, key: &str) -> Vec<bool> {
    let Some(slice) = extract_json_array_slice(text, key) else {
        return Vec::new();
    };
    slice
        .split(',')
        .filter_map(|tok| match tok.trim() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        })
        .collect()
}

impl AtlasMeta {
    /// Zero-dependency parser for PalRemake atlas JSON (`{"w":..,"h":..,"frames":[[x,y,w,h],...]}`).
    pub fn parse_json(text: &str) -> Option<Self> {
        let w = extract_json_u32(text, "\"w\"")?;
        let h = extract_json_u32(text, "\"h\"")?;
        let shadow_stripped = extract_json_bool(text, "\"shadowStripped\"").unwrap_or(false);
        let shadow_frames = parse_json_shadow_frames(text, "\"shadowFrames\"");
        let split = extract_json_bool(text, "\"split\"").unwrap_or(false);
        let frames = parse_json_rect_array(text, "\"frames\"")?;
        let trim = parse_json_rect_array(text, "\"trim\"").unwrap_or_default();
        Some(Self {
            w,
            h,
            frames,
            trim,
            split,
            shadow_stripped,
            shadow_frames,
        })
    }

    /// Resolve `frame_idx` to a non-empty atlas frame rect `(actual_idx, rect, trim)`.
    /// Some DOS MGO archives (e.g. `mgo_035` farmer Ev#83, #121 and 8 sibling archives) contain
    /// trailing `[0,0,0,0]` sentinel slots that scripts still index into; falling back here keeps
    /// anchor/shadow calculation and blitting in lockstep (#79).
    pub fn resolve_frame(&self, frame_idx: usize) -> Option<(usize, [i32; 4], Option<[i32; 4]>)> {
        if self.frames.is_empty() {
            return None;
        }
        let mut idx = frame_idx.min(self.frames.len() - 1);
        let mut rect = self.frames[idx];
        if rect[2] <= 0 || rect[3] <= 0 {
            let valid: Vec<(usize, [i32; 4])> = self
                .frames
                .iter()
                .copied()
                .enumerate()
                .filter(|(_, r)| r[2] > 0 && r[3] > 0)
                .collect();
            if valid.is_empty() {
                return None;
            }
            let pick = valid[frame_idx % valid.len()];
            idx = pick.0;
            rect = pick.1;
        }
        let trim = self.trim.get(idx).copied();
        Some((idx, rect, trim))
    }

    /// Return whether `actual_idx` should draw a synthetic soft ground ellipse shadow.
    pub fn frame_has_shadow(&self, actual_idx: usize) -> bool {
        if !self.shadow_frames.is_empty() {
            self.shadow_frames.get(actual_idx).copied().unwrap_or(false)
        } else {
            self.shadow_stripped
        }
    }
}

impl HdMapMeta {
    /// Zero-dependency parser for Track-B `maps_hd/map_XXX/meta.json`.
    /// Supports both spatially paginated `"occluders":{"pages":[...],"strips":[{"page":0,...}]}`
    /// and legacy single-atlas `"occluders":{"file":"occluders_4x.webp","strips":[...]}`.
    pub fn parse_json(text: &str) -> Option<Self> {
        let map_id = extract_json_u32(text, "\"mapId\"").unwrap_or(0) as u16;
        let scale = extract_json_u32(text, "\"scale\"").unwrap_or(4) as u8;

        let mut rooms = Vec::new();
        if let Some(rooms_slice) = extract_json_array_slice(text, "\"rooms\"") {
            for obj in iter_json_objects(rooms_slice) {
                let Some(file) = extract_json_str(obj, "\"file\"") else {
                    continue;
                };
                let x = extract_json_i32(obj, "\"x\"").unwrap_or(0);
                let y = extract_json_i32(obj, "\"y\"").unwrap_or(0);
                let w = extract_json_i32(obj, "\"w\"").unwrap_or(0);
                let h = extract_json_i32(obj, "\"h\"").unwrap_or(0);
                if w > 0 && h > 0 {
                    rooms.push(HdRoomChunk { file, x, y, w, h });
                }
            }
        }

        if rooms.is_empty() {
            return None;
        }

        let mut occluder_pages = Vec::new();
        let mut strips = Vec::new();
        let mut mask_only = false;
        if let Some(occ_pos) = text.find("\"occluders\"") {
            let occ_slice = &text[occ_pos..];
            mask_only = extract_json_bool(occ_slice, "\"maskOnly\"").unwrap_or(false);
            if let Some(pages_slice) = extract_json_array_slice(occ_slice, "\"pages\"") {
                occluder_pages = parse_json_string_array(pages_slice);
            } else if let Some(single_file) = extract_json_str(occ_slice, "\"file\"") {
                occluder_pages.push(single_file);
            }
            if let Some(strips_slice) = extract_json_array_slice(occ_slice, "\"strips\"") {
                for obj in iter_json_objects(strips_slice) {
                    let page = extract_json_u32(obj, "\"page\"").unwrap_or(0) as u16;
                    let sort_y = extract_json_i32(obj, "\"sortY\"").unwrap_or(0);
                    let sx = extract_json_i32(obj, "\"sx\"").unwrap_or(0);
                    let sy = extract_json_i32(obj, "\"sy\"").unwrap_or(0);
                    let sw = extract_json_i32(obj, "\"sw\"").unwrap_or(0);
                    let sh = extract_json_i32(obj, "\"sh\"").unwrap_or(0);
                    let dx = extract_json_i32(obj, "\"dx\"").unwrap_or(0);
                    let dy = extract_json_i32(obj, "\"dy\"").unwrap_or(0);
                    let dw = extract_json_i32(obj, "\"dw\"").unwrap_or(0);
                    let dh = extract_json_i32(obj, "\"dh\"").unwrap_or(0);
                    if sw > 0 && sh > 0 && dw > 0 && dh > 0 {
                        strips.push(HdOccluderStrip {
                            page,
                            sort_y,
                            sx,
                            sy,
                            sw,
                            sh,
                            dx,
                            dy,
                            dw,
                            dh,
                        });
                    }
                }
            }
        }

        let page_keys: Vec<String> = occluder_pages
            .iter()
            .map(|pf| format!("graphics/maps_hd/map_{:03}/{}", map_id, pf))
            .collect();
        let room_keys: Vec<String> = rooms
            .iter()
            .map(|rm| format!("graphics/maps_hd/map_{:03}/{}", map_id, rm.file))
            .collect();

        let mut meta = Self {
            map_id,
            scale,
            rooms,
            occluder_pages,
            strips,
            mask_only,
            page_keys,
            room_keys,
            strip_grid: Vec::new(),
            strip_overflow: Vec::new(),
        };
        meta.rebuild_strip_grid();
        Some(meta)
    }

    /// Build or rebuild the 16×16 (`128×128` logical px) spatial strip index over `0..2048`.
    pub fn rebuild_strip_grid(&mut self) {
        self.strip_grid.clear();
        self.strip_grid.resize_with(STRIP_GRID_LEN, Vec::new);
        self.strip_overflow.clear();
        for (i, st) in self.strips.iter().enumerate() {
            let x0 = st.dx;
            let y0 = st.dy;
            let x1 = st.dx.saturating_add(st.dw);
            let y1 = st.dy.saturating_add(st.dh);
            if x0 >= 0 && y0 >= 0 && x0 <= x1 && y0 <= y1 && x1 < 2048 && y1 < 2048 {
                let bx0 = (x0 / STRIP_GRID_CELL) as usize;
                let bx1 = (x1 / STRIP_GRID_CELL) as usize;
                let by0 = (y0 / STRIP_GRID_CELL) as usize;
                let by1 = (y1 / STRIP_GRID_CELL) as usize;
                for by in by0..=by1 {
                    let row = by * STRIP_GRID_DIM;
                    for bx in bx0..=bx1 {
                        self.strip_grid[row + bx].push(i as u32);
                    }
                }
            } else {
                self.strip_overflow.push(i as u32);
            }
        }
    }

    /// Query all strips whose `[dx..=dx+dw] × [dy..=dy+dh]` intersects `[x0..=x1] × [y0..=y1]`,
    /// writing ascending strip indices into `out` (exact match to a linear filter over `self.strips`).
    pub fn query_strips_in_rect(&self, x0: i32, y0: i32, x1: i32, y1: i32, out: &mut Vec<u32>) {
        out.clear();
        if x0 > x1 || y0 > y1 || self.strips.is_empty() {
            return;
        }
        if self.strip_grid.len() != STRIP_GRID_LEN {
            for (i, st) in self.strips.iter().enumerate() {
                if st.dx.saturating_add(st.dw) >= x0
                    && st.dx <= x1
                    && st.dy.saturating_add(st.dh) >= y0
                    && st.dy <= y1
                {
                    out.push(i as u32);
                }
            }
            return;
        }
        if x1 >= 0 && x0 < 2048 && y1 >= 0 && y0 < 2048 {
            let cx0 = (x0.max(0) / STRIP_GRID_CELL).min((STRIP_GRID_DIM - 1) as i32) as usize;
            let cx1 = (x1.min(2047) / STRIP_GRID_CELL).max(0) as usize;
            let cy0 = (y0.max(0) / STRIP_GRID_CELL).min((STRIP_GRID_DIM - 1) as i32) as usize;
            let cy1 = (y1.min(2047) / STRIP_GRID_CELL).max(0) as usize;
            for by in cy0..=cy1 {
                let row = by * STRIP_GRID_DIM;
                for bx in cx0..=cx1 {
                    for &idx in &self.strip_grid[row + bx] {
                        let st = &self.strips[idx as usize];
                        if st.dx.saturating_add(st.dw) >= x0
                            && st.dx <= x1
                            && st.dy.saturating_add(st.dh) >= y0
                            && st.dy <= y1
                        {
                            out.push(idx);
                        }
                    }
                }
            }
        }
        for &idx in &self.strip_overflow {
            let st = &self.strips[idx as usize];
            if st.dx.saturating_add(st.dw) >= x0
                && st.dx <= x1
                && st.dy.saturating_add(st.dh) >= y0
                && st.dy <= y1
            {
                out.push(idx);
            }
        }
        out.sort_unstable();
        out.dedup();
    }
}

fn extract_json_u32(text: &str, key: &str) -> Option<u32> {
    let pos = text.find(key)?;
    let rest = &text[pos + key.len()..];
    let colon = rest.find(':')?;
    let digits = rest[colon + 1..].trim_start();
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    digits[..end].parse().ok()
}

fn extract_json_i32(text: &str, key: &str) -> Option<i32> {
    let pos = text.find(key)?;
    let rest = &text[pos + key.len()..];
    let colon = rest.find(':')?;
    let val = rest[colon + 1..].trim_start();
    let bytes = val.as_bytes();
    let mut end = 0usize;
    if end < bytes.len() && bytes[end] == b'-' {
        end += 1;
    }
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end == 0 || (end == 1 && bytes[0] == b'-') {
        return None;
    }
    val[..end].parse().ok()
}

fn extract_json_bool(text: &str, key: &str) -> Option<bool> {
    let pos = text.find(key)?;
    let rest = &text[pos + key.len()..];
    let colon = rest.find(':')?;
    let val = rest[colon + 1..].trim_start();
    if val.starts_with("true") {
        Some(true)
    } else if val.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

fn decode_json_string_at(text: &str) -> Option<(String, usize)> {
    let mut chars = text.char_indices();
    if chars.next()?.1 != '"' {
        return None;
    }
    let mut out = String::new();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '\\' => {
                let (_, esc) = chars.next()?;
                match esc {
                    '"' | '\\' | '/' => out.push(esc),
                    'b' => out.push('\u{0008}'),
                    'f' => out.push('\u{000C}'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    other => out.push(other),
                }
            }
            '"' => return Some((out, idx + 1)),
            c => out.push(c),
        }
    }
    None
}

fn extract_json_str(text: &str, key: &str) -> Option<String> {
    let pos = text.find(key)?;
    let rest = &text[pos + key.len()..];
    let colon = rest.find(':')?;
    let val = rest[colon + 1..].trim_start();
    decode_json_string_at(val).map(|(s, _)| s)
}

fn extract_json_array_slice<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let pos = text.find(key)?;
    let rest = &text[pos + key.len()..];
    let colon = rest.find(':')?;
    let after = rest[colon + 1..].trim_start();
    if !after.starts_with('[') {
        return None;
    }
    let bytes = after.as_bytes();
    let mut depth = 0i32;
    let mut in_str = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
        } else {
            match b {
                b'"' => in_str = true,
                b'[' => depth += 1,
                b']' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(&after[1..i]);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn iter_json_objects(array_inner: &str) -> Vec<&str> {
    let bytes = array_inner.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut in_str = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
        } else {
            match b {
                b'"' => in_str = true,
                b'{' => {
                    if depth == 0 {
                        start = i;
                    }
                    depth += 1;
                }
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        out.push(&array_inner[start..=i]);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    out
}

fn parse_json_string_array(array_inner: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = array_inner;
    while let Some(q) = rest.find('"') {
        if let Some((s, consumed)) = decode_json_string_at(&rest[q..]) {
            out.push(s);
            rest = &rest[q + consumed..];
        } else {
            break;
        }
    }
    out
}

pub struct AssetCache {
    textures: HashMap<String, Texture>,
    atlases: HashMap<String, AtlasMeta>,
    maps: HashMap<String, Vec<u8>>,
    hd_maps: HashMap<String, HdMapMeta>,
    /// Texture keys belonging to `maskOnly: true` Track-B occluder pages, compacted from
    /// 4-byte RGBA to 1-byte `A8` on upload (75% RAM reduction).
    mask_only_textures: HashSet<String>,
    total_texture_bytes: usize,
    pub max_texture_bytes: usize,
    pub tick: u64,
    pending_queue: VecDeque<AssetRequest>,
    in_flight: HashSet<(AssetKind, String)>,
    failed_until: HashMap<(AssetKind, String), u64>,
    permanent_missing: HashSet<(AssetKind, String)>,
    /// Bumped whenever cached content or availability changes (upload, failure, missing mark), so
    /// hosts can tell that an otherwise unchanged frame must be redrawn (asset pop-in).
    pub generation: u64,
    /// Lifetime counters (diagnostics): texture uploads, LRU evictions, and uploads of a key that
    /// had been evicted before (re-decodes caused by cache pressure).
    pub stats_uploads: u64,
    pub stats_evictions: u64,
    pub stats_reuploads: u64,
    evicted_keys: HashSet<String>,
}

impl Default for AssetCache {
    fn default() -> Self {
        Self::new(256 * 1024 * 1024) // 256 MB default LRU budget (fits 4x UI atlases + active scene)
    }
}

impl AssetCache {
    pub fn new(max_texture_bytes: usize) -> Self {
        Self {
            textures: HashMap::new(),
            atlases: HashMap::new(),
            maps: HashMap::new(),
            hd_maps: HashMap::new(),
            mask_only_textures: HashSet::new(),
            total_texture_bytes: 0,
            max_texture_bytes,
            tick: 0,
            pending_queue: VecDeque::new(),
            in_flight: HashSet::new(),
            failed_until: HashMap::new(),
            permanent_missing: HashSet::new(),
            generation: 0,
            stats_uploads: 0,
            stats_evictions: 0,
            stats_reuploads: 0,
            evicted_keys: HashSet::new(),
        }
    }

    pub fn advance_tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        if self.total_texture_bytes > self.max_texture_bytes {
            self.evict_lru_if_needed();
        }
    }

    /// Resident texture bytes grouped by asset family (`maps_hd`, `ui`, `mgo`, `gop`, `fbp`, ...;
    /// pinned bytes reported separately), largest first. Diagnostics only (`REPAL_PERF`).
    pub fn texture_bytes_by_family(&self) -> Vec<(String, usize)> {
        let mut m: HashMap<String, usize> = HashMap::new();
        for (k, t) in &self.textures {
            let fam = if t.pinned {
                "pinned".to_string()
            } else {
                k.split('/').rev().nth(1).unwrap_or("other").to_string()
            };
            *m.entry(fam).or_default() += t.pixels.len();
        }
        let mut v: Vec<_> = m.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1));
        v
    }

    pub fn total_texture_bytes(&self) -> usize {
        self.total_texture_bytes
    }

    pub fn texture_count(&self) -> usize {
        self.textures.len()
    }

    fn enqueue_if_needed(&mut self, kind: AssetKind, key: &str) {
        let id = (kind, key.to_string());
        if self.in_flight.contains(&id) || self.permanent_missing.contains(&id) {
            return;
        }
        if let Some(&retry_tick) = self.failed_until.get(&id) {
            if self.tick < retry_tick {
                return;
            }
        }
        self.in_flight.insert(id);
        self.pending_queue.push_back(AssetRequest {
            kind,
            key: key.to_string(),
        });
    }

    pub fn pop_request(&mut self) -> Option<AssetRequest> {
        self.pending_queue.pop_front()
    }

    pub fn drain_requests(&mut self) -> Vec<AssetRequest> {
        self.pending_queue.drain(..).collect()
    }

    pub fn has_pending_requests(&self) -> bool {
        !self.pending_queue.is_empty()
    }

    pub fn get_or_request_texture(&mut self, key: &str) -> Option<&Texture> {
        if let Some(tex) = self.textures.get_mut(key) {
            tex.last_used_tick = self.tick;
            return self.textures.get(key);
        }
        self.enqueue_if_needed(AssetKind::Texture, key);
        None
    }

    pub fn has_texture(&self, key: &str) -> bool {
        self.textures.contains_key(key)
    }

    pub fn get_texture(&self, key: &str) -> Option<&Texture> {
        self.textures.get(key)
    }

    pub fn get_or_request_atlas(&mut self, key: &str) -> Option<&AtlasMeta> {
        if self.atlases.contains_key(key) {
            return self.atlases.get(key);
        }
        self.enqueue_if_needed(AssetKind::AtlasMeta, key);
        None
    }

    pub fn get_atlas(&self, key: &str) -> Option<&AtlasMeta> {
        self.atlases.get(key)
    }

    pub fn get_or_request_map(&mut self, key: &str) -> Option<&[u8]> {
        if self.maps.contains_key(key) {
            return self.maps.get(key).map(|v| v.as_slice());
        }
        self.enqueue_if_needed(AssetKind::MapBinary, key);
        None
    }

    pub fn get_map(&self, key: &str) -> Option<&[u8]> {
        self.maps.get(key).map(|v| v.as_slice())
    }

    pub fn get_or_request_hd_map(&mut self, key: &str) -> Option<&HdMapMeta> {
        if self.hd_maps.contains_key(key) {
            return self.hd_maps.get(key);
        }
        self.enqueue_if_needed(AssetKind::HdMapMeta, key);
        None
    }

    pub fn get_hd_map(&self, key: &str) -> Option<&HdMapMeta> {
        self.hd_maps.get(key)
    }

    /// Touch or enqueue an HD room texture by index without allocating a key string on cache hit.
    /// Returns `Some(fully_opaque)` when resident, or `None` while loading.
    pub(crate) fn touch_or_request_hd_room(&mut self, meta_key: &str, room_idx: usize) -> Option<bool> {
        let key = self
            .hd_maps
            .get(meta_key)
            .and_then(|m| m.room_keys.get(room_idx))?;
        if let Some(tex) = self.textures.get_mut(key.as_str()) {
            tex.last_used_tick = self.tick;
            return Some(tex.fully_opaque);
        }
        let owned = key.clone();
        self.enqueue_if_needed(AssetKind::Texture, &owned);
        None
    }

    /// Touch or enqueue an HD occluder page texture by index without allocating on cache hit.
    pub(crate) fn touch_or_request_hd_page(&mut self, meta_key: &str, page_idx: usize) -> bool {
        let Some(key) = self
            .hd_maps
            .get(meta_key)
            .and_then(|m| m.page_keys.get(page_idx))
        else {
            return false;
        };
        if let Some(tex) = self.textures.get_mut(key.as_str()) {
            tex.last_used_tick = self.tick;
            return true;
        }
        let owned = key.clone();
        self.enqueue_if_needed(AssetKind::Texture, &owned);
        false
    }

    pub(crate) fn get_hd_room_texture(&self, meta_key: &str, room_idx: usize) -> Option<&Texture> {
        let key = self
            .hd_maps
            .get(meta_key)
            .and_then(|m| m.room_keys.get(room_idx))?;
        self.textures.get(key.as_str())
    }

    pub(crate) fn get_hd_page_texture(&self, meta_key: &str, page_idx: usize) -> Option<&Texture> {
        let key = self
            .hd_maps
            .get(meta_key)
            .and_then(|m| m.page_keys.get(page_idx))?;
        self.textures.get(key.as_str())
    }

    pub(crate) fn upscale_hd_room_in_place_2x(&mut self, meta_key: &str, room_idx: usize) -> Option<&Texture> {
        let key = self
            .hd_maps
            .get(meta_key)
            .and_then(|m| m.room_keys.get(room_idx))?
            .clone();
        self.upscale_texture_in_place_2x(&key)
    }

    pub fn is_missing_permanent(&self, kind: AssetKind, key: &str) -> bool {
        self.permanent_missing.contains(&(kind, key.to_string()))
    }

    /// Replace texture `key` with its 2x bilinear upscale in place (width/height doubled), so a 2x
    /// Track-B map chunk is upscaled once and then blitted 1:1 without keeping the 2x source around
    /// (a separate cached copy cost 25% extra and forced a larger LRU budget). Returns the upscaled
    /// texture; `None` while `key` is not loaded. Re-uploads after eviction simply upscale again.
    pub fn upscale_texture_in_place_2x(&mut self, key: &str) -> Option<&Texture> {
        let tick = self.tick;
        let tex = self.textures.get_mut(key)?;
        if tex.is_alpha_only() {
            return None;
        }
        let pixels = crate::framebuffer::upscale_2x_bilinear(&tex.pixels, tex.width, tex.height);
        self.total_texture_bytes = self.total_texture_bytes - tex.pixels.len() + pixels.len();
        tex.width *= 2;
        tex.height *= 2;
        tex.pixels = pixels;
        if is_hd_room_texture_key(key) && !tex.fully_opaque {
            let (fully_opaque, cell_px, grid_w, grid_h, bits) =
                compute_opacity_grid(tex.width, tex.height, &tex.pixels);
            tex.fully_opaque = fully_opaque;
            tex.opaque_cell_px = cell_px;
            tex.opaque_grid_w = grid_w;
            tex.opaque_grid_h = grid_h;
            tex.opaque_bits = bits;
        }
        tex.last_used_tick = tick;
        self.evict_lru_if_needed();
        self.textures.get(key)
    }

    pub fn upload_texture(&mut self, key: String, width: u32, height: u32, pixels: Vec<u8>, pinned: bool) {
        self.generation = self.generation.wrapping_add(1);
        let px_count = (width as usize).saturating_mul(height as usize);
        let expected_rgba = px_count.saturating_mul(4);
        let is_mask_only = self.mask_only_textures.contains(&key);
        let (pixels, fully_opaque, opaque_cell_px, opaque_grid_w, opaque_grid_h, opaque_bits) =
            if width == 0 || height == 0 {
                self.mark_failed(AssetKind::Texture, &key);
                return;
            } else if is_mask_only && pixels.len() == px_count {
                (pixels, false, 0, 0, 0, Vec::new())
            } else if pixels.len() >= expected_rgba {
                if is_mask_only {
                    let a8: Vec<u8> = pixels[..expected_rgba]
                        .chunks_exact(4)
                        .map(|p| p[3])
                        .collect();
                    (a8, false, 0, 0, 0, Vec::new())
                } else if is_hd_room_texture_key(&key) {
                    let (opaque, cell_px, grid_w, grid_h, bits) =
                        compute_opacity_grid(width, height, &pixels);
                    (pixels, opaque, cell_px, grid_w, grid_h, bits)
                } else {
                    (pixels, false, 0, 0, 0, Vec::new())
                }
            } else {
                self.mark_failed(AssetKind::Texture, &key);
                return;
            };
        self.stats_uploads += 1;
        if self.evicted_keys.remove(&key) {
            self.stats_reuploads += 1;
        }
        self.in_flight.remove(&(AssetKind::Texture, key.clone()));
        self.failed_until.remove(&(AssetKind::Texture, key.clone()));
        if let Some(old) = self.textures.remove(&key) {
            self.total_texture_bytes = self.total_texture_bytes.saturating_sub(old.pixels.len());
        }
        let byte_len = pixels.len();
        self.textures.insert(
            key,
            Texture {
                width,
                height,
                pixels,
                last_used_tick: self.tick,
                pinned,
                fully_opaque,
                opaque_cell_px,
                opaque_grid_w,
                opaque_grid_h,
                opaque_bits,
            },
        );
        self.total_texture_bytes += byte_len;
        self.evict_lru_if_needed();
    }

    pub fn upload_atlas_json(&mut self, key: String, json_text: &str) -> bool {
        self.generation = self.generation.wrapping_add(1);
        self.in_flight.remove(&(AssetKind::AtlasMeta, key.clone()));
        if let Some(meta) = AtlasMeta::parse_json(json_text) {
            self.failed_until.remove(&(AssetKind::AtlasMeta, key.clone()));
            self.atlases.insert(key, meta);
            true
        } else {
            self.mark_failed(AssetKind::AtlasMeta, &key);
            false
        }
    }

    pub fn upload_map_binary(&mut self, key: String, bytes: Vec<u8>) {
        self.generation = self.generation.wrapping_add(1);
        self.in_flight.remove(&(AssetKind::MapBinary, key.clone()));
        self.failed_until.remove(&(AssetKind::MapBinary, key.clone()));
        self.maps.insert(key, bytes);
    }

    pub fn upload_hd_map_json(&mut self, key: String, json_text: &str) -> bool {
        self.generation = self.generation.wrapping_add(1);
        self.in_flight.remove(&(AssetKind::HdMapMeta, key.clone()));
        if let Some(mut meta) = HdMapMeta::parse_json(json_text) {
            self.failed_until.remove(&(AssetKind::HdMapMeta, key.clone()));
            self.permanent_missing.remove(&(AssetKind::HdMapMeta, key.clone()));
            let prefix = key.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
            meta.page_keys = meta
                .occluder_pages
                .iter()
                .map(|pf| {
                    if meta.map_id > 0 {
                        format!("graphics/maps_hd/map_{:03}/{}", meta.map_id, pf)
                    } else if !prefix.is_empty() {
                        format!("{}/{}", prefix, pf)
                    } else {
                        pf.clone()
                    }
                })
                .collect();
            meta.room_keys = meta
                .rooms
                .iter()
                .map(|rm| {
                    if meta.map_id > 0 {
                        format!("graphics/maps_hd/map_{:03}/{}", meta.map_id, rm.file)
                    } else if !prefix.is_empty() {
                        format!("{}/{}", prefix, rm.file)
                    } else {
                        rm.file.clone()
                    }
                })
                .collect();
            if meta.mask_only {
                for pf in &meta.occluder_pages {
                    let page_key = if prefix.is_empty() {
                        pf.clone()
                    } else {
                        format!("{}/{}", prefix, pf)
                    };
                    self.mask_only_textures.insert(page_key.clone());
                    // Compact any already-resident RGBA copy in place
                    if let Some(tex) = self.textures.get_mut(&page_key) {
                        let px_count = (tex.width as usize).saturating_mul(tex.height as usize);
                        let expected_rgba = px_count.saturating_mul(4);
                        if tex.pixels.len() >= expected_rgba && px_count > 0 {
                            let old_len = tex.pixels.len();
                            let a8: Vec<u8> = tex.pixels[..expected_rgba]
                                .chunks_exact(4)
                                .map(|p| p[3])
                                .collect();
                            let new_len = a8.len();
                            tex.pixels = a8;
                            tex.fully_opaque = false;
                            tex.opaque_cell_px = 0;
                            tex.opaque_grid_w = 0;
                            tex.opaque_grid_h = 0;
                            tex.opaque_bits.clear();
                            self.total_texture_bytes =
                                self.total_texture_bytes.saturating_sub(old_len) + new_len;
                        }
                    }
                }
            }
            self.hd_maps.insert(key, meta);
            true
        } else {
            self.mark_failed(AssetKind::HdMapMeta, &key);
            false
        }
    }

    /// Record a transient fetch/decode failure with cooldown (180 frames ~ 3s) instead of permanent poisoning.
    pub fn mark_failed(&mut self, kind: AssetKind, key: &str) {
        self.generation = self.generation.wrapping_add(1);
        let id = (kind, key.to_string());
        self.in_flight.remove(&id);
        self.failed_until.insert(id, self.tick.saturating_add(180));
    }

    /// Mark an optional asset (such as an un-remastered map's `maps_hd/map_XXX/meta.json` returning 404)
    /// as permanently absent for this session so we never spam repeated 404 requests.
    pub fn mark_missing_permanent(&mut self, kind: AssetKind, key: &str) {
        self.generation = self.generation.wrapping_add(1);
        let id = (kind, key.to_string());
        self.in_flight.remove(&id);
        self.failed_until.remove(&id);
        self.permanent_missing.insert(id);
    }

    /// Forget all permanent-missing / failed-cooldown marks so those assets are requested again.
    /// Hosts call this after new asset packages become available (e.g. a chapter package finished
    /// downloading), because assets requested while it was still downloading were marked missing.
    pub fn forget_missing(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.permanent_missing.clear();
        self.failed_until.clear();
    }

    fn evict_lru_if_needed(&mut self) {
        while self.total_texture_bytes > self.max_texture_bytes {
            let victim = self
                .textures
                .iter()
                .filter(|(_, t)| !t.pinned && t.last_used_tick < self.tick)
                .min_by_key(|(_, t)| t.last_used_tick)
                .map(|(k, _)| k.clone());
            let Some(k) = victim else {
                break;
            };
            if let Some(removed) = self.textures.remove(&k) {
                self.total_texture_bytes = self.total_texture_bytes.saturating_sub(removed.pixels.len());
                self.stats_evictions += 1;
                self.evicted_keys.insert(k);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lru_eviction_never_evicts_current_frame_texture() {
        let mut cache = AssetCache::new(64);
        cache.advance_tick();
        cache.upload_texture("cur_a".into(), 4, 4, vec![255; 64], false);
        // Same frame (last_used_tick == self.tick): must not evict cur_a when cur_b arrives
        cache.upload_texture("cur_b".into(), 4, 4, vec![255; 64], false);
        assert!(cache.get_texture("cur_a").is_some());
        assert!(cache.get_texture("cur_b").is_some());
        // Next frame: cur_a/cur_b become eligible for eviction
        cache.advance_tick();
        cache.upload_texture("next_c".into(), 4, 4, vec![255; 64], false);
        assert!(cache.total_texture_bytes() <= 64);
        assert!(cache.get_texture("next_c").is_some());
    }

    #[test]
    fn test_lru_eviction_respects_budget_and_pins() {
        let mut cache = AssetCache::new(100);
        cache.advance_tick();
        cache.upload_texture("pinned".into(), 4, 4, vec![255; 64], true);
        cache.advance_tick();
        cache.upload_texture("old".into(), 3, 3, vec![255; 36], false);
        assert_eq!(cache.total_texture_bytes(), 100);

        cache.advance_tick();
        cache.upload_texture("new".into(), 3, 3, vec![255; 36], false);
        assert!(cache.get_texture("pinned").is_some());
        assert!(cache.get_texture("old").is_none());
        assert!(cache.get_texture("new").is_some());
        assert!(cache.total_texture_bytes() <= 100);
    }

    #[test]
    fn test_atlas_json_parser() {
        let s = r#"{"w":832,"h":765,"shadowStripped":true,"frames":[[2,2,48,47],[54,2,48,47]]}"#;
        let meta = AtlasMeta::parse_json(s).unwrap();
        assert_eq!(meta.w, 832);
        assert_eq!(meta.h, 765);
        assert!(meta.shadow_stripped);
        assert!(meta.frame_has_shadow(0));
        assert!(meta.frame_has_shadow(1));

        let mixed = AtlasMeta::parse_json(
            r#"{"w":165,"h":56,"shadowStripped":true,"shadowFrames":[0,0,1],"frames":[[2,2,51,47],[57,2,51,47],[112,2,39,52]]}"#,
        )
        .unwrap();
        assert!(!mixed.frame_has_shadow(0));
        assert!(!mixed.frame_has_shadow(1));
        assert!(mixed.frame_has_shadow(2));
        assert!(!mixed.frame_has_shadow(99));

        // Sentinel `[0,0,0,0]` frames must resolve to the same non-empty frame rect used by blitting (#79).
        let sentinel = AtlasMeta::parse_json(
            r#"{"w":10,"h":10,"frames":[[0,0,4,5],[4,0,4,5],[0,0,0,0],[0,0,0,0]]}"#,
        )
        .unwrap();
        let (idx, rect, _) = sentinel.resolve_frame(2).unwrap();
        assert_eq!(idx, 0);
        assert_eq!(rect, [0, 0, 4, 5]);
        assert_eq!(meta.frames.len(), 2);
        assert_eq!(meta.frames[1], [54, 2, 48, 47]);
    }

    #[test]
    fn test_hd_map_meta_parser_paginated_and_legacy() {
        let paginated = r#"{"mapId":55,"scale":4,"rooms":[{"name":"isl1_r0_c0","file":"isl1_r0_c0_4x.webp","x":24,"y":48,"w":488,"h":512}],"occluders":{"pages":["occ_r0_c0_p0_4x.webp","occ_r1_c0_p0_4x.webp"],"maskOnly":true,"strips":[{"page":1,"sortY":775,"sx":4,"sy":4,"sw":128,"sh":300,"dx":511,"dy":695,"dw":32,"dh":75}]}}"#;
        let meta = HdMapMeta::parse_json(paginated).unwrap();
        assert_eq!(meta.map_id, 55);
        assert!(meta.mask_only);
        assert_eq!(meta.rooms.len(), 1);
        assert_eq!(meta.rooms[0].file, "isl1_r0_c0_4x.webp");
        assert_eq!(meta.occluder_pages.len(), 2);
        assert_eq!(meta.occluder_pages[1], "occ_r1_c0_p0_4x.webp");
        assert_eq!(meta.strips.len(), 1);
        assert_eq!(meta.strips[0].page, 1);
        assert_eq!(meta.strips[0].sort_y, 775);

        let legacy = r#"{"mapId":1,"scale":4,"rooms":[{"file":"r0.webp","x":0,"y":0,"w":512,"h":512}],"occluders":{"file":"occluders_4x.webp","strips":[{"sortY":911,"sx":4,"sy":4,"sw":64,"sh":64,"dx":10,"dy":20,"dw":16,"dh":16}]}}"#;
        let lmeta = HdMapMeta::parse_json(legacy).unwrap();
        assert_eq!(lmeta.occluder_pages, vec!["occluders_4x.webp".to_string()]);
        assert_eq!(lmeta.strips[0].page, 0);
        assert_eq!(lmeta.strips[0].dx, 10);
    }

    #[test]
    fn test_permanent_missing_stops_retry_spam() {
        let mut cache = AssetCache::default();
        assert!(cache.get_or_request_hd_map("graphics/maps_hd/map_200/meta.json").is_none());
        assert!(cache.pop_request().is_some());
        cache.mark_missing_permanent(AssetKind::HdMapMeta, "graphics/maps_hd/map_200/meta.json");
        for _ in 0..500 {
            cache.advance_tick();
        }
        assert!(cache.get_or_request_hd_map("graphics/maps_hd/map_200/meta.json").is_none());
        assert!(cache.pop_request().is_none());
    }

    #[test]
    fn forget_missing_allows_rerequest_after_packages_arrive() {
        let mut cache = AssetCache::new(64 * 1024 * 1024);
        let key = "graphics/maps_hd/map_012/meta.json";
        cache.mark_missing_permanent(AssetKind::HdMapMeta, key);
        assert!(cache.get_or_request_hd_map(key).is_none());
        assert!(
            cache.pop_request().is_none(),
            "poisoned while the chapter was downloading"
        );
        cache.forget_missing();
        assert!(cache.get_or_request_hd_map(key).is_none());
        assert!(
            cache.pop_request().is_some(),
            "requested again once the package is available"
        );
    }

    #[test]
    fn test_json_utf8_strings_and_advance_tick_lru_eviction() {
        let meta_json = r#"{"mapId":7,"scale":4,"rooms":[{"file":"客栈_r0.webp","x":0,"y":0,"w":64,"h":64}],"occluders":{"pages":["遮挡_0.webp"],"strips":[]}}"#;
        let meta = HdMapMeta::parse_json(meta_json).expect("utf8 meta");
        assert_eq!(meta.rooms[0].file, "客栈_r0.webp");
        assert_eq!(meta.occluder_pages, vec!["遮挡_0.webp".to_string()]);

        // #269: advance_tick() evicts over-budget textures from prior frames even without a new upload.
        let mut cache = AssetCache::new(64);
        cache.advance_tick();
        cache.upload_texture("a".into(), 4, 4, vec![1; 64], false);
        cache.upload_texture("b".into(), 4, 4, vec![2; 64], false);
        assert_eq!(cache.total_texture_bytes(), 128);
        cache.advance_tick();
        assert!(cache.total_texture_bytes() <= 64, "advance_tick must evict stale over-budget textures");
    }

    #[test]
    fn test_mask_only_occluders_compact_to_a8() {
        let mut cache = AssetCache::new(64 * 1024 * 1024);
        let meta_key = "graphics/maps_hd/map_052/meta.json".to_string();
        let meta_json = r#"{"mapId":52,"scale":4,"rooms":[{"file":"r0.webp","x":0,"y":0,"w":64,"h":64}],"occluders":{"pages":["occ_r0_c0_p0_4x.webp","occ_r0_c0_p1_4x.webp"],"maskOnly":true,"strips":[]}}"#;

        // Case 1: uploaded BEFORE meta.json -> compacted in-place when meta arrives
        let page0 = "graphics/maps_hd/map_052/occ_r0_c0_p0_4x.webp".to_string();
        let mut rgba0 = vec![0u8; 8 * 4 * 4];
        for (i, px) in rgba0.chunks_exact_mut(4).enumerate() {
            px[0] = 10;
            px[1] = 20;
            px[2] = 30;
            px[3] = (i * 7) as u8;
        }
        cache.upload_texture(page0.clone(), 8, 4, rgba0, false);
        assert_eq!(cache.total_texture_bytes(), 128);
        assert!(!cache.get_texture(&page0).unwrap().is_alpha_only());

        assert!(cache.upload_hd_map_json(meta_key, meta_json));
        assert_eq!(cache.total_texture_bytes(), 32);
        let t0 = cache.get_texture(&page0).unwrap();
        assert!(t0.is_alpha_only());
        assert_eq!(t0.pixels.len(), 32);
        assert_eq!(t0.pixels[3], 21);

        // Case 2: uploaded AFTER meta.json -> compacted directly on upload
        let page1 = "graphics/maps_hd/map_052/occ_r0_c0_p1_4x.webp".to_string();
        let mut rgba1 = vec![0u8; 4 * 4 * 4];
        for (i, px) in rgba1.chunks_exact_mut(4).enumerate() {
            px[3] = (i * 11) as u8;
        }
        cache.upload_texture(page1.clone(), 4, 4, rgba1, false);
        assert_eq!(cache.total_texture_bytes(), 32 + 16);
        let t1 = cache.get_texture(&page1).unwrap();
        assert!(t1.is_alpha_only());
        assert_eq!(t1.pixels[5], 55);

        // Case 3: regular room chunk remains 4-byte RGBA
        let room0 = "graphics/maps_hd/map_052/r0.webp".to_string();
        cache.upload_texture(room0.clone(), 4, 4, vec![255u8; 64], false);
        assert!(!cache.get_texture(&room0).unwrap().is_alpha_only());
        assert!(cache.get_texture(&room0).unwrap().fully_opaque);
        assert_eq!(cache.total_texture_bytes(), 32 + 16 + 64);
    }

    #[test]
    fn test_texture_fully_opaque_and_upscale_preservation() {
        let mut cache = AssetCache::new(64 * 1024 * 1024);

        // Non-HD-room textures (sprites/UI/occluders) skip opacity scanning completely.
        cache.upload_texture("graphics/mgo/mgo_002_4x.webp".into(), 4, 4, vec![255u8; 4 * 4 * 4], false);
        let sprite = cache.get_texture("graphics/mgo/mgo_002_4x.webp").unwrap();
        assert!(!sprite.fully_opaque);
        assert!(!sprite.is_tex_rect_opaque(0, 0, 4, 4));

        cache.upload_texture(
            "graphics/maps_hd/map_001/occ_r0_c0_p0_4x.webp".into(),
            4,
            4,
            vec![255u8; 4 * 4 * 4],
            false,
        );
        assert!(!cache.get_texture("graphics/maps_hd/map_001/occ_r0_c0_p0_4x.webp").unwrap().fully_opaque);

        // Fully opaque HD room RGBA (0 extra bytes for opaque_bits)
        let op_key = "graphics/maps_hd/map_001/r0_4x.webp".to_string();
        cache.upload_texture(op_key.clone(), 4, 4, vec![255u8; 4 * 4 * 4], false);
        let op = cache.get_texture(&op_key).unwrap();
        assert!(op.fully_opaque);
        assert!(op.opaque_bits.is_empty());
        assert!(op.is_tex_rect_opaque(0, 0, 4, 4));
        let up = cache.upscale_texture_in_place_2x(&op_key).unwrap();
        assert_eq!((up.width, up.height), (8, 8));
        assert!(up.fully_opaque);
        assert!(up.opaque_bits.is_empty());
        assert!(up.is_tex_rect_opaque(0, 0, 8, 8));

        // Semi-transparent HD room (< 64px -> 1x1 cell precision)
        let semi_key = "graphics/maps_hd/map_001/r1_4x.webp".to_string();
        let mut semi = vec![255u8; 4 * 4 * 4];
        semi[3 * 4 + 3] = 254; // pixel (3, 0)
        cache.upload_texture(semi_key.clone(), 4, 4, semi, false);
        let t_semi = cache.get_texture(&semi_key).unwrap();
        assert!(!t_semi.fully_opaque);
        assert!(t_semi.is_tex_rect_opaque(0, 0, 3, 4));
        assert!(!t_semi.is_tex_rect_opaque(3, 0, 4, 1));
        assert!(t_semi.is_tex_rect_opaque(3, 1, 4, 4));
        let up_semi = cache.upscale_texture_in_place_2x(&semi_key).unwrap();
        assert!(!up_semi.fully_opaque);
        // Bottom rows (y >= 3) are unaffected by bilinear bleed from (3, 0)
        assert!(up_semi.is_tex_rect_opaque(0, 3, 8, 8));
        // Top-right corner around upscaled (3, 0) must remain non-opaque
        assert!(!up_semi.is_tex_rect_opaque(6, 0, 8, 2));

        // Large semi-transparent HD room (>= 64px -> 32x32 coarse cell grid)
        let big_key = "graphics/maps_hd/map_002/r0_4x.webp".to_string();
        let mut big = vec![0u8; 128 * 64 * 4];
        for y in 0..64usize {
            for x in 0..64usize {
                let i = (y * 128 + x) * 4;
                big[i..i + 4].copy_from_slice(&[20, 180, 60, 255]);
            }
        }
        cache.upload_texture(big_key.clone(), 128, 64, big, false);
        let t_big = cache.get_texture(&big_key).unwrap();
        assert!(!t_big.fully_opaque);
        assert_eq!(t_big.opaque_cell_px, 32);
        assert!(t_big.is_tex_rect_opaque(0, 0, 64, 64));
        assert!(!t_big.is_tex_rect_opaque(64, 0, 128, 64));
        assert!(!t_big.is_tex_rect_opaque(32, 0, 96, 64));

        // Mask-only A8 texture (even if alpha is 255 everywhere) must report fully_opaque == false
        let meta_key = "graphics/maps_hd/map_003/meta.json".to_string();
        let meta_json = r#"{"mapId":3,"scale":4,"rooms":[{"file":"r0.webp","x":0,"y":0,"w":64,"h":64}],"occluders":{"pages":["p0.webp","p1.webp"],"maskOnly":true,"strips":[]}}"#;
        let p0 = "graphics/maps_hd/map_003/p0.webp".to_string();
        cache.upload_texture(p0.clone(), 4, 4, vec![255u8; 4 * 4 * 4], false);
        assert!(cache.get_texture(&p0).unwrap().fully_opaque);
        assert!(cache.upload_hd_map_json(meta_key, meta_json));
        // Compacted in-place to A8 -> fully_opaque & opaque_bits must be cleared
        let t_p0 = cache.get_texture(&p0).unwrap();
        assert!(!t_p0.fully_opaque);
        assert!(!t_p0.is_tex_rect_opaque(0, 0, 4, 4));
        let p1 = "graphics/maps_hd/map_003/p1.webp".to_string();
        cache.upload_texture(p1.clone(), 4, 4, vec![255u8; 4 * 4], false);
        assert!(!cache.get_texture(&p1).unwrap().fully_opaque);
    }

    #[test]
    fn test_hd_map_meta_spatial_strip_grid_matches_bruteforce_and_page_keys() {
        let mut strips_json = String::from("[");
        let mut seed = 0x5EED_CAFEu32;
        let mut rnd = || -> u32 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        // Mix of interior strips, 128px-boundary-crossing strips, edge x=2048 strips, and negative overflow strips.
        let mut raw_strips: Vec<(i32, i32, i32, i32, u16)> = vec![
            (-20, -10, 40, 30, 0),    // negative overflow
            (0, 0, 32, 32, 0),        // top-left corner
            (120, 120, 24, 24, 1),    // crosses 128x128 cell corner (4 buckets)
            (2016, 1980, 32, 68, 1),  // touches x=2048, y=2048 (overflow)
            (2040, 100, 30, 40, 0),   // extends past 2048 (overflow)
        ];
        for _ in 0..400 {
            let dx = (rnd() % 2040) as i32;
            let dy = (rnd() % 2040) as i32;
            let dw = 1 + (rnd() % 180) as i32;
            let dh = 1 + (rnd() % 180) as i32;
            let page = (rnd() % 2) as u16;
            raw_strips.push((dx, dy, dw, dh, page));
        }
        for (i, &(dx, dy, dw, dh, page)) in raw_strips.iter().enumerate() {
            if i > 0 {
                strips_json.push(',');
            }
            strips_json.push_str(&format!(
                r#"{{"page":{page},"sortY":{},"sx":0,"sy":0,"sw":{},"sh":{},"dx":{dx},"dy":{dy},"dw":{dw},"dh":{dh}}}"#,
                dy + dh,
                dw * 4,
                dh * 4
            ));
        }
        strips_json.push(']');
        let json = format!(
            r#"{{"mapId":42,"scale":4,"rooms":[{{"file":"r0.webp","x":0,"y":0,"w":2048,"h":2048}}],"occluders":{{"pages":["occ_0.webp","occ_1.webp"],"maskOnly":true,"strips":{strips_json}}}}}"#
        );

        let mut cache = AssetCache::new(4 * 1024 * 1024);
        let key = "graphics/maps_hd/map_042/meta.json".to_string();
        assert!(cache.upload_hd_map_json(key.clone(), &json));
        let meta = cache.get_hd_map(&key).unwrap();
        assert_eq!(
            meta.page_keys,
            vec![
                "graphics/maps_hd/map_042/occ_0.webp".to_string(),
                "graphics/maps_hd/map_042/occ_1.webp".to_string(),
            ]
        );

        let queries = [
            (-50, -50, 10, 10),
            (0, 0, 320, 200),
            (124, 124, 132, 132),
            (500, 600, 828, 808),
            (1724, 1844, 2052, 2052),
            (2048, 0, 2200, 200),
            (-100, -100, -30, -30),
        ];
        let mut got = Vec::new();
        for (x0, y0, x1, y1) in queries {
            meta.query_strips_in_rect(x0, y0, x1, y1, &mut got);
            let expected: Vec<u32> = meta
                .strips
                .iter()
                .enumerate()
                .filter(|(_, st)| {
                    st.dx + st.dw >= x0 && st.dx <= x1 && st.dy + st.dh >= y0 && st.dy <= y1
                })
                .map(|(i, _)| i as u32)
                .collect();
            assert_eq!(
                got, expected,
                "spatial grid mismatch for query ({x0},{y0})..=({x1},{y1})"
            );
        }
    }
}
