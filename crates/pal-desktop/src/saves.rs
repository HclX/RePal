//! Local filesystem save-slot manager (`slot_0.json`..`slot_99.json`) and user `config.json`.

use pal_runtime::PalRuntime;
use std::fs;
use std::path::{Path, PathBuf};

pub use pal_runtime::profile::UserConfig;

pub struct SaveStore {
    pub dir: PathBuf,
}

impl SaveStore {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn slot_path(&self, slot: usize) -> PathBuf {
        self.dir.join(format!("slot_{slot}.json"))
    }

    /// Populate all `rt.ui.save_slots` (100 slots) from local JSON files (with slot 0 falling
    /// back to `orig_saves/10.rpg` in `vfs` or `assets_root`, matching the web build).
    #[allow(dead_code)]
    pub fn refresh_slots(&self, assets_root: &Path, rt: &mut PalRuntime) {
        pal_runtime::disk::refresh_save_slots_from_dir(&self.dir, assets_root, rt);
    }

    pub fn refresh_slots_vfs(
        &self,
        vfs: &mut pal_runtime::pack_vfs::OverlayVfs,
        rt: &mut PalRuntime,
    ) {
        pal_runtime::disk::refresh_save_slots_from_vfs(&self.dir, vfs, rt);
    }

    pub fn save_slot(&self, slot: usize, rt: &PalRuntime) -> Result<(), String> {
        fs::create_dir_all(&self.dir).map_err(|e| format!("create save dir: {e}"))?;
        let note = format!("slot {}", slot + 1);
        let text = rt
            .save_json_str(&note, "local")
            .ok_or_else(|| "game not initialized".to_string())?;
        fs::write(self.slot_path(slot), text).map_err(|e| format!("write save: {e}"))
    }

    #[allow(dead_code)]
    pub fn load_slot(&self, slot: usize, assets_root: &Path, rt: &mut PalRuntime) -> bool {
        if let Ok(raw) = fs::read_to_string(self.slot_path(slot)) {
            if rt.load_save_json_str(&raw) {
                return true;
            }
        }
        if slot == 0 {
            if let Ok(bytes) = fs::read(assets_root.join("orig_saves/10.rpg")) {
                return rt.load_dos_rpg(&bytes);
            }
        }
        false
    }

    pub fn load_slot_vfs(
        &self,
        slot: usize,
        vfs: &mut pal_runtime::pack_vfs::OverlayVfs,
        rt: &mut PalRuntime,
    ) -> bool {
        if let Ok(raw) = fs::read_to_string(self.slot_path(slot)) {
            if rt.load_save_json_str(&raw) {
                return true;
            }
        }
        if slot == 0 {
            if let Ok(bytes) = vfs.read_bytes("orig_saves/10.rpg") {
                return rt.load_dos_rpg(&bytes);
            }
        }
        false
    }

    pub fn load_demo_save(&self, index: usize, rt: &mut PalRuntime) -> bool {
        if let Some(path) = pal_runtime::disk::find_preset_save_file(index, None) {
            if let Ok(raw) = fs::read_to_string(&path) {
                return rt.load_save_json_str(&raw);
            }
        }
        false
    }

    pub fn load_orig_save_vfs(
        &self,
        index: usize,
        vfs: &mut pal_runtime::pack_vfs::OverlayVfs,
        rt: &mut PalRuntime,
    ) -> bool {
        let manifest = vfs.read_to_string("orig_saves/manifest.yaml").ok();
        if let Some(key) = pal_runtime::disk::find_orig_save_key(index, manifest.as_deref()) {
            if let Ok(bytes) = vfs.read_bytes(&key) {
                return rt.load_dos_rpg(&bytes);
            }
        }
        false
    }
}
