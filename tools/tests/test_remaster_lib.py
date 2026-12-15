"""Comprehensive unit tests for `tools/remaster_lib/` and consolidated pipeline invariants.

Uses standard `unittest` (also runnable directly under `pytest`).
"""

from __future__ import annotations

import json
from pathlib import Path
import sys
import tempfile
import unittest

import numpy as np
from PIL import Image
import yaml

TOOLS_DIR = Path(__file__).resolve().parent.parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

from remaster_lib import align, matting, metadata, packing, qc, raw_store


class TestMatting(unittest.TestCase):
    def test_voronoi_alpha_bleed_clears_a0_bright_and_preserves_edge_rgb(self) -> None:
        # 24x24 canvas with stale white (255,255,255,0) transparent background
        arr = np.zeros((24, 24, 4), dtype=np.uint8)
        arr[:, :, :3] = 255  # stale white everywhere in a==0
        arr[:, :, 3] = 0
        # Place a mid-dark red square in the center [8:16, 8:16]
        arr[8:16, 8:16] = [160, 40, 30, 255]

        self.assertGreater(qc.compute_a0_bright_pct(arr), 99.0)

        out = matting.voronoi_alpha_bleed(Image.fromarray(arr, "RGBA"), radius=2)
        out_arr = np.array(out, dtype=np.uint8)

        # 1. Stale white a0_bright is completely eliminated
        self.assertEqual(qc.compute_a0_bright_pct(out_arr), 0.0)
        # 2. Visible core pixels are untouched
        self.assertTrue(np.array_equal(out_arr[8:16, 8:16], arr[8:16, 8:16]))
        # 3. 1px and 2px transparent ring inherits edge RGB (160, 40, 30) with alpha==0
        self.assertEqual(tuple(out_arr[7, 10]), (160, 40, 30, 0))
        self.assertEqual(tuple(out_arr[6, 10]), (160, 40, 30, 0))
        # 4. Transparent pixels beyond radius=2 are strictly (0, 0, 0, 0)
        self.assertEqual(tuple(out_arr[0, 0]), (0, 0, 0, 0))
        self.assertEqual(tuple(out_arr[5, 10]), (0, 0, 0, 0))

    def test_voronoi_alpha_bleed_empty_and_opaque_edges(self) -> None:
        empty = np.full((8, 8, 4), [255, 255, 255, 0], dtype=np.uint8)
        out_empty = matting.voronoi_alpha_bleed(empty, radius=2)
        self.assertTrue((out_empty == 0).all())

        opaque = np.full((8, 8, 4), [200, 100, 50, 255], dtype=np.uint8)
        out_opaque = matting.voronoi_alpha_bleed(opaque, radius=2)
        self.assertTrue(np.array_equal(out_opaque, opaque))

    def test_choose_chroma_bg_adaptive(self) -> None:
        # 1. Fire VFX always uses black additive key
        im_fire = Image.new("RGBA", (16, 16), (255, 120, 20, 255))
        rgb, hx = matting.choose_chroma_bg(im_fire, category="fire")
        self.assertEqual((rgb, hx), ((0, 0, 0), "#000000"))

        # 2. Blue/brown character defaults to magenta #FF00FF
        im_blue = Image.new("RGBA", (16, 16), (50, 90, 180, 255))
        rgb, hx = matting.choose_chroma_bg(im_blue, category="mgo")
        self.assertEqual((rgb, hx), ((255, 0, 255), "#FF00FF"))

        # 3. Purple/magenta-clad character automatically falls back to green #00E050
        im_purple = Image.new("RGBA", (16, 16), (210, 40, 200, 255))
        rgb, hx = matting.choose_chroma_bg(im_purple, category="mgo")
        self.assertEqual((rgb, hx), ((0, 224, 80), "#00E050"))

    def test_despill_chroma_fringe_protects_interior_purple(self) -> None:
        # 1x reference: 16x16 purple robe centered at [4:12, 4:12]
        ref1 = np.zeros((16, 16, 4), dtype=np.uint8)
        ref1[4:12, 4:12] = [170, 55, 165, 255]

        # 4x sprite (64x64): interior purple robe + exterior neon magenta fringe + stray magenta dot
        im4 = np.zeros((64, 64, 4), dtype=np.uint8)
        im4[16:48, 16:48] = [170, 55, 165, 255]
        # 1px neon magenta fringe around outside of robe
        im4[15, 16:48] = [250, 10, 250, 255]
        # Stray exterior neon magenta artifact
        im4[2:5, 2:5] = [255, 0, 255, 255]

        cleaned = matting.despill_chroma_fringe(im4, ref_1x=ref1, mode="magenta", bleed_radius=2)
        # Exterior neon fringe & stray dot removed
        self.assertEqual(int(cleaned[15, 30, 3]), 0)
        self.assertEqual(int(cleaned[3, 3, 3]), 0)
        # Interior purple robe pixel stays intact (protected by 1x reference!)
        self.assertEqual(tuple(cleaned[32, 32]), (170, 55, 165, 255))

    def test_key_additive_black_for_fire_vfx(self) -> None:
        arr = np.zeros((32, 32, 3), dtype=np.uint8)
        # Bright orange core + soft red halo on pure black background
        arr[12:20, 12:20] = [255, 140, 20]
        arr[10:22, 10:12] = [100, 30, 0]

        keyed = matting.key_additive_black(Image.fromarray(arr, "RGB"), bleed_radius=2)
        k_arr = np.array(keyed, dtype=np.uint8)

        # Background is fully transparent and zeroed
        self.assertEqual(tuple(k_arr[0, 0]), (0, 0, 0, 0))
        self.assertEqual(qc.compute_a0_bright_pct(k_arr), 0.0)
        # Core is opaque & vivid
        self.assertGreaterEqual(int(k_arr[16, 16, 3]), 245)
        self.assertGreaterEqual(int(k_arr[16, 16, 0]), 240)
        # Outer halo is semi-transparent (translucent glow preserved!)
        halo_a = int(k_arr[15, 11, 3])
        self.assertGreater(halo_a, 30)
        self.assertLess(halo_a, 220)


class TestPacking(unittest.TestCase):
    def test_choose_grid_enforces_cols_divisible_by_3_for_12_frames(self) -> None:
        for cw, ch in ((120, 240), (160, 160), (240, 120), (88, 200), (300, 100)):
            cols, rows = packing.choose_grid(12, cw, ch)
            self.assertEqual(cols % 3, 0, f"cols={cols} must be divisible by 3 for 12-frame sprite ({cw}x{ch})")
            self.assertGreaterEqual(cols * rows, 12)

    def test_pack_native_sheet_43_24_and_pad_unpad_fbp(self) -> None:
        frames = [Image.new("RGBA", (24, 48), (100, 150, 200, 255)) for _ in range(12)]
        sheet, layout = packing.pack_native_sheet(frames, bg_rgb=(255, 0, 255))
        self.assertEqual(sheet.size, (1376, 768))
        self.assertEqual(layout["cols"] % 3, 0)
        self.assertEqual(len(layout["cells"]), 12)

        # FBP 320x200 -> native 1376x768 -> 1280x800 roundtrip
        fbp_1x = Image.new("RGB", (320, 200), (40, 80, 120))
        padded, cbox = packing.pad_to_native_aspect(fbp_1x)
        self.assertEqual(padded.size, (1376, 768))
        ox, oy, tw, th = cbox
        self.assertAlmostEqual(tw / float(th), 320.0 / 200.0, delta=0.01)
        restored = packing.unpad_from_native_aspect(padded, cbox, out_size=(1280, 800))
        self.assertEqual(restored.size, (1280, 800))
        self.assertEqual(restored.getpixel((640, 400)), (40, 80, 120))

    def test_find_best_grid_offset(self) -> None:
        # Build a 2x1 sheet where AI content shifted by (dx=+6, dy=-4)
        sheet = np.full((128, 256, 3), [255, 0, 255], dtype=np.uint8)
        ref_mask = np.zeros((48, 32), dtype=bool)
        ref_mask[8:40, 6:26] = True
        boxes = [(32, 40, 32, 48), (160, 40, 32, 48)]
        dx_true, dy_true = 6, -4
        for ox, oy, bw, bh in boxes:
            ys, xs = np.where(ref_mask)
            sheet[oy + dy_true + ys, ox + dx_true + xs] = [80, 120, 60]

        dx, dy = packing.find_best_grid_offset(sheet, boxes, [ref_mask, ref_mask], bg_rgb=(255, 0, 255))
        self.assertEqual((dx, dy), (dx_true, dy_true))

    def test_trim_and_split_atlas_roundtrip(self) -> None:
        # Trim roundtrip
        meta = {
            "id": 999,
            "w": 30,
            "h": 20,
            "frames": [[2, 2, 10, 12]],
            "trim": [[5, 4, 24, 32]],
        }
        atlas = Image.new("RGBA", (120, 80), (0, 0, 0, 0))
        logical_in = Image.new("RGBA", (24 * 4, 32 * 4), (0, 0, 0, 0))
        arr = np.array(logical_in)
        arr[4 * 4:(4 + 12) * 4, 5 * 4:(5 + 10) * 4] = [90, 140, 210, 255]
        logical_in = Image.fromarray(arr, "RGBA")

        packing.write_logical_frame_to_atlas(atlas, logical_in, meta, 0, scale=4)
        logical_out = packing.extract_logical_frame(atlas, meta, 0, scale=4)
        self.assertEqual(logical_out.size, (96, 128))
        self.assertTrue(np.array_equal(np.array(logical_in), np.array(logical_out)))

        # Split UI atlas roundtrip
        with tempfile.TemporaryDirectory() as td:
            ui_dir = Path(td) / "ui"
            ui_dir.mkdir(parents=True)
            ui_meta = {"w": 48, "h": 47, "frames": [[0, 0, 48, 47]], "split": True}
            (ui_dir / "ball.json").write_text(json.dumps(ui_meta), encoding="utf-8")
            ic = Image.new("RGBA", (192, 188), (30, 180, 90, 255))
            saved = packing.save_ui_frame(ui_dir, "ball", 0, ic, tier="4x", meta=ui_meta)
            self.assertTrue(saved.is_file())
            self.assertEqual(saved.name, "ball_000_4x.webp")
            loaded = packing.load_ui_frame(ui_dir, "ball", 0, tier="4x", meta=ui_meta)
            self.assertIsNotNone(loaded)
            self.assertEqual(loaded.size, (192, 188))


class TestAlignAndStaticLock(unittest.TestCase):
    def test_global_scale_prevents_per_frame_bounce(self) -> None:
        # 4 frames with identical 1x target height (20px -> 80px at 4x)
        ref_1x_list = []
        ai_list = []
        for i, ai_h in enumerate((100, 102, 100, 98)):
            r1 = np.zeros((32, 24, 4), dtype=np.uint8)
            r1[8:28, 6:18] = [120, 90, 60, 255]
            ref_1x_list.append(Image.fromarray(r1, "RGBA"))

            ai = np.zeros((120, 80, 4), dtype=np.uint8)
            ai[10:10 + ai_h, 16:64] = [130, 95, 65, 255]
            ai_list.append(Image.fromarray(ai, "RGBA"))

        aligned, info = align.align_frames_global(ai_list, ref_1x_list, scale_factor=4, anchor_mode="foot_centroid")
        self.assertAlmostEqual(info["s_global"], 0.80, delta=0.03)
        # All placed frames have nearly identical height & exact locked foot baseline
        bots = []
        heights = []
        for im in aligned:
            arr = np.array(im)
            ys = np.where(arr[:, :, 3] >= 64)[0]
            heights.append(int(ys.max()) - int(ys.min()) + 1)
            bots.append(int(ys.max()))
        self.assertLessEqual(max(heights) / float(min(heights)), 1.06)
        self.assertLessEqual(max(bots) - min(bots), 4)

    def test_lock_static_pixels_eliminates_flicker_while_preserving_motion(self) -> None:
        # 5 frames (16x16 in 1x, 64x64 in 4x):
        # - Static torso at 1x [2:14, 2:10] -> 4x [8:56, 8:40] (identical in 1x, boiling in 4x!)
        # - Moving arm at 1x [6:10, 11:15] -> 4x [24:40, 44:60] (different per frame in both 1x & 4x!)
        rng = np.random.default_rng(42)
        f1_list = []
        f4_list = []
        arm_colors = [(220, 40, 40), (40, 220, 40), (40, 40, 220), (220, 220, 40), (40, 220, 220)]
        for i in range(5):
            a1 = np.zeros((16, 16, 4), dtype=np.uint8)
            a1[2:14, 2:10] = [100, 110, 120, 255]  # static torso
            a1[6:10, 11:15] = [*arm_colors[i], 255]  # moving arm
            f1_list.append(Image.fromarray(a1, "RGBA"))

            a4 = np.zeros((64, 64, 4), dtype=np.uint8)
            # Boiling noise (+/- 35 RGB) on static torso across frames
            noise = rng.integers(-35, 36, size=(48, 32, 3))
            torso = np.clip(np.array([100, 110, 120]) + noise, 0, 255).astype(np.uint8)
            a4[8:56, 8:40, :3] = torso
            a4[8:56, 8:40, 3] = 255
            # Distinct moving arm per frame
            a4[24:40, 44:60, :3] = arm_colors[i]
            a4[24:40, 44:60, 3] = 255
            f4_list.append(Image.fromarray(a4, "RGBA"))

        locked, stats = align.lock_static_pixels(f1_list, f4_list, tol=10, feather_px=2.0, min_static_ratio=0.25)
        self.assertTrue(stats["locked"])
        self.assertGreater(stats["before_static_l1"], 15.0)
        # Interior static region L1 flicker drops to 0.0!
        self.assertLess(stats["after_static_l1"], 1.0)

        # Deep static torso pixels are bit-identical across all 5 frames
        ref_torso = np.array(locked[0])[16:48, 12:32]
        for im in locked[1:]:
            self.assertTrue(np.array_equal(np.array(im)[16:48, 12:32], ref_torso))

        # Moving arm pixels are 100% preserved per frame!
        for i, im in enumerate(locked):
            px = tuple(np.array(im)[32, 52, :3])
            self.assertEqual(px, arm_colors[i])


class TestRawStoreAndMetadata(unittest.TestCase):
    def test_raw_store_roundtrip(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            inp = root / "mgo_002_1x.webp"
            Image.new("RGBA", (32, 32), (10, 20, 30, 255)).save(inp, format="WEBP", lossless=True)
            raw_im = Image.new("RGB", (64, 64), (255, 0, 255))
            raw_im.putpixel((10, 10), (12, 34, 56))

            png_p, rec_p = raw_store.save_raw_output(
                "mgo",
                2,
                raw_im,
                input_1x_path=inp,
                grid={"cols": 6, "rows": 2},
                chroma_bg="#FF00FF",
                model="test-model-v1",
                prompt="test prompt",
                store_root=root / ".raw_store",
            )
            self.assertTrue(png_p.is_file() and rec_p.is_file())
            self.assertTrue(raw_store.has_raw_output("mgo", 2, store_root=root / ".raw_store"))

            loaded_im, recipe = raw_store.load_raw_output("mgo", 2, store_root=root / ".raw_store")
            self.assertEqual(loaded_im.getpixel((10, 10)), (12, 34, 56))
            self.assertEqual(recipe["grid"], {"cols": 6, "rows": 2})
            self.assertEqual(recipe["chroma_bg"], "#FF00FF")
            self.assertEqual(recipe["model"], "test-model-v1")
            self.assertEqual(recipe["prompt_hash"], raw_store.prompt_sha256("test prompt"))
            self.assertTrue(recipe["created_at"])
            self.assertTrue(raw_store.verify_recipe_input(recipe, inp))

    def test_update_atlas_metadata_and_shadow_detection(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            mp = Path(td) / "mgo_259.json"
            orig = {
                "id": 259,
                "w": 64,
                "h": 64,
                "frames": [[0, 0, 16, 32]],
                "trim": [[4, 2, 24, 36]],
                "split": False,
            }
            mp.write_text(json.dumps(orig), encoding="utf-8")
            updated = metadata.update_atlas_metadata(mp, hd_track_b=True, shadow_stripped=True)
            self.assertTrue(updated["hdTrackB"])
            self.assertTrue(updated["shadowStripped"])
            self.assertEqual(updated["trim"], [[4, 2, 24, 36]])
            self.assertEqual(updated["split"], False)

            # Map maskOnly metadata
            mmp = Path(td) / "meta.json"
            mmp.write_text(json.dumps({"mapId": 1, "occluders": {"pages": [], "strips": []}}), encoding="utf-8")
            m_upd = metadata.update_atlas_metadata(mmp, hd_track_b=None, mask_only=True, compact=True)
            self.assertTrue(m_upd["occluders"]["maskOnly"])

        # Shadow detection: 1x has DOS dark-green shadow (0, 36, 0) in bottom 30%
        im1 = np.zeros((32, 16, 4), dtype=np.uint8)
        im1[4:24, 4:12] = [180, 140, 100, 255]  # character body
        im1[25:30, 3:13] = [0, 36, 0, 255]  # DOS foot shadow (50 px)

        im4_stripped = np.zeros((128, 64, 4), dtype=np.uint8)
        im4_stripped[16:96, 16:48] = [180, 140, 100, 255]  # shadow stripped!
        det_stripped = metadata.detect_shadow_stripped(im1, im4_stripped, [[0, 0, 16, 32]])
        self.assertTrue(det_stripped["has_1x_shadow"])
        self.assertTrue(det_stripped["shadow_stripped"])

        im4_kept = im4_stripped.copy()
        im4_kept[100:120, 12:52] = [10, 24, 10, 255]  # shadow kept dark & opaque!
        det_kept = metadata.detect_shadow_stripped(im1, im4_kept, [[0, 0, 16, 32]])
        self.assertTrue(det_kept["has_1x_shadow"])
        self.assertFalse(det_kept["shadow_stripped"])


class TestQCGatesAndRepair(unittest.TestCase):
    def test_qc_gates_and_deterministic_repair(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            assets = Path(td) / "assets"
            mgo_dir = assets / "graphics" / "mgo"
            mgo_dir.mkdir(parents=True)

            # Build 4-frame MGO (each 16x24 in 1x -> 64x96 in 4x), total atlas 64x24 (1x) / 256x96 (4x)
            frames = [[i * 16, 0, 16, 24] for i in range(4)]
            im1 = np.zeros((24, 64, 4), dtype=np.uint8)
            im4 = np.zeros((96, 256, 4), dtype=np.uint8)
            # Pollute a==0 with stale bright white RGB!
            im4[:, :, :3] = 245
            im4[:, :, 3] = 0

            rng = np.random.default_rng(7)
            for i in range(4):
                # 1x: static torso [4:18, 3:13], DOS shadow [19:22, 4:12], small moving hand [10:12, 13:15]
                im1[4:18, i * 16 + 3:i * 16 + 13] = [80, 120, 160, 255]
                im1[19:22, i * 16 + 4:i * 16 + 12] = [0, 36, 0, 255]
                im1[10:12, i * 16 + 13:i * 16 + 15] = [200 - i * 25, 160, 120, 255]

                # 4x: shadow stripped, but boiling static torso + neon magenta rim leak!
                noise = rng.integers(-30, 31, size=(56, 40, 3))
                im4[16:72, i * 64 + 12:i * 64 + 52, :3] = np.clip(np.array([80, 120, 160]) + noise, 0, 255)
                im4[16:72, i * 64 + 12:i * 64 + 52, 3] = 255
                im4[40:48, i * 64 + 52:i * 64 + 60] = [200 - i * 25, 160, 120, 255]
                im4[15, i * 64 + 12:i * 64 + 52] = [255, 0, 255, 255]  # magenta fringe

            Image.fromarray(im1, "RGBA").save(mgo_dir / "mgo_001_1x.webp", format="WEBP", lossless=True, exact=True)
            Image.fromarray(im4, "RGBA").save(mgo_dir / "mgo_001_4x.webp", format="WEBP", lossless=True, exact=True)
            # Intentionally omit hdTrackB & set shadowStripped=False to test metadata gate + sync
            (mgo_dir / "mgo_001.json").write_text(
                json.dumps({"id": 1, "w": 64, "h": 24, "frames": frames, "shadowStripped": False}),
                encoding="utf-8",
            )

            before = qc.audit_mgo(1, assets_root=assets)
            self.assertFalse(before["gates"]["a0_bright"])
            self.assertGreater(before["a0_bright_pct"], 50.0)
            self.assertFalse(before["gates"]["static_flicker"])
            self.assertFalse(before["gates"]["metadata_parity"])
            self.assertIn("shadowStripped_false_but_stripped", before["meta_issues"])

            # Dry-run must compute AFTER without modifying disk
            dry = qc.repair_mgo_deterministic(1, assets_root=assets, dry_run=True)
            self.assertTrue(dry["changed"])
            self.assertEqual(dry["after"]["a0_bright_pct"], 0.0)
            self.assertLess(dry["after"]["static_l1_mean"], 2.0)
            self.assertTrue(dry["after"]["shadowStripped"])
            self.assertTrue(dry["after"]["hdTrackB"])
            # Disk unchanged on dry_run
            disk_meta = json.loads((mgo_dir / "mgo_001.json").read_text(encoding="utf-8"))
            self.assertFalse(disk_meta["shadowStripped"])

            # Real repair updates disk & passes all gates!
            real = qc.repair_mgo_deterministic(1, assets_root=assets, dry_run=False)
            self.assertTrue(real["changed"])
            after_disk = qc.audit_mgo(1, assets_root=assets)
            self.assertEqual(after_disk["a0_bright_pct"], 0.0)
            self.assertLess(after_disk["static_l1_mean"], 2.0)
            self.assertTrue(after_disk["gates"]["a0_bright"])
            self.assertTrue(after_disk["gates"]["static_flicker"])
            self.assertTrue(after_disk["gates"]["metadata_parity"])
            self.assertEqual(after_disk["status"], "pass")

    def test_qc_scale_bounce_and_baseline_jitter_gates(self) -> None:
        frames = [[0, 0, 20, 30], [20, 0, 20, 30]]
        im1 = np.zeros((30, 40, 4), dtype=np.uint8)
        im1[4:28, 4:16] = [120, 100, 80, 255]
        im1[4:28, 24:36] = [120, 100, 80, 255]

        im4 = np.zeros((120, 160, 4), dtype=np.uint8)
        # Frame 0: tall (96px), foot at y=111
        im4[16:112, 16:64] = [120, 100, 80, 255]
        # Frame 1: shrunken (48px -> 2.0x scale bounce!) and floating 32px above foot baseline!
        im4[32:80, 96:144] = [120, 100, 80, 255]

        meta = {"id": 7, "w": 40, "h": 30, "frames": frames, "hdTrackB": True}
        res = qc.audit_sprite_images("abc", 7, Image.fromarray(im1, "RGBA"), Image.fromarray(im4, "RGBA"), meta)
        self.assertGreater(res["scale_ratio_max"], 1.8)
        self.assertGreater(res["baseline_jitter_px"], 24)
        self.assertFalse(res["gates"]["scale_stability"])
        self.assertFalse(res["gates"]["baseline_stability"])
        self.assertEqual(res["status"], "fail")

    def test_map_seams_metadata_and_camera_bounds_gates(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            assets = Path(td) / "assets"
            mdir = assets / "graphics" / "maps_hd" / "map_099"
            mdir.mkdir(parents=True)
            sdir = assets / "data" / "scripts"
            sdir.mkdir(parents=True)

            # Create two adjacent 64x64 logical (256x256 HD) rooms sharing vertical edge at x=64
            r0 = np.full((256, 256, 4), [60, 80, 90, 255], dtype=np.uint8)
            r1_smooth = np.full((256, 256, 4), [61, 80, 90, 255], dtype=np.uint8)
            r1_seam = np.full((256, 256, 4), [140, 150, 160, 255], dtype=np.uint8)  # sharp 80-luma jump!

            occ_ok = Image.new("RGBA", (64, 64), (0, 0, 0, 0))
            occ_ok.save(mdir / "occ_r0_c0_p0_4x.webp", format="WEBP", lossless=True)
            Image.fromarray(r0, "RGBA").save(mdir / "isl1_r0_c0_4x.webp", format="WEBP", lossless=True)
            Image.fromarray(r1_smooth, "RGBA").save(mdir / "isl1_r0_c1_4x.webp", format="WEBP", lossless=True)

            meta = {
                "mapId": 99,
                "scale": 4,
                "rooms": [
                    {"name": "isl1_r0_c0", "file": "isl1_r0_c0_4x.webp", "x": 0, "y": 0, "w": 64, "h": 64},
                    {"name": "isl1_r0_c1", "file": "isl1_r0_c1_4x.webp", "x": 64, "y": 0, "w": 64, "h": 64},
                ],
                "occluders": {"pages": ["occ_r0_c0_p0_4x.webp"], "strips": [], "maskOnly": True},
            }
            (mdir / "meta.json").write_text(json.dumps(meta), encoding="utf-8")

            # Gate 4: metadata parity passes with maskOnly=True and 64x64 page
            mres = qc.audit_map_metadata(99, assets_root=assets)
            self.assertTrue(mres["passed"])

            # Gate 5: smooth boundary passes
            s_ok = qc.audit_map_seams(99, assets_root=assets)
            self.assertTrue(s_ok["passed"])
            self.assertEqual(s_ok["boundaries_checked"], 1)

            # Inject sharp seam discontinuity -> Gate 5 fails!
            Image.fromarray(r1_seam, "RGBA").save(mdir / "isl1_r0_c1_4x.webp", format="WEBP", lossless=True)
            s_bad = qc.audit_map_seams(99, assets_root=assets)
            self.assertFalse(s_bad["passed"])
            self.assertGreater(s_bad["max_seam_excess"], 50.0)

            # Gate 6: camera bounds check against ride_npc_to extending outside [0..128, 0..64]
            (assets / "data" / "scenes.yaml").write_text(
                yaml.safe_dump({"scenes": [{"id": 99, "name": "Test", "map_id": 99, "script_enter": "s_test", "event_start": 1, "event_end": 1}]}),
                encoding="utf-8",
            )
            (assets / "data" / "events.yaml").write_text(
                yaml.safe_dump({"events": [{"id": 1, "x": 32, "y": 32, "sprite_id": 1, "script_trigger": ""}]}),
                encoding="utf-8",
            )
            (sdir / "scripts_00.yaml").write_text(
                yaml.safe_dump({
                    "scripts": {
                        "s_test": [
                            {"op": "ride_npc_to", "args": [30, 50, 0]},
                            {"op": "party_set_pos", "x": 50, "y": 90},
                            {"op": "scene_change", "scene_id": 100},
                        ]
                    }
                }),
                encoding="utf-8",
            )
            cam_res = qc.audit_map_camera_bounds(99, assets_root=assets)
            self.assertFalse(cam_res["passed"])
            # Caught ride_npc_to(30,50,0) OOB, and did NOT attribute outgoing party_set_pos(50,90)!
            sources = [e["source"] for e in cam_res["out_of_bounds_events"]]
            self.assertTrue(any("ride_npc_to" in s for s in sources))
            self.assertFalse(any("party_set_pos(50,90" in s for s in sources))


if __name__ == "__main__":
    unittest.main()
