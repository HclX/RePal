"""Comprehensive unit tests for `tools/remaster_lib/` and consolidated pipeline invariants.

Uses standard `unittest` (also runnable directly under `pytest`).
"""

from __future__ import annotations

import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

import numpy as np
from PIL import Image
import yaml

TOOLS_DIR = Path(__file__).resolve().parent.parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

from remaster_lib import align, matting, metadata, packing, qc, raw_store
import mgo_consistency
import track_b_pipeline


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

    def test_chroma_key_cell_slate_fallback_with_ref_paste_box_zero_bg_leak(self) -> None:
        """PR #96 Critical #2 regression: narrow sprite in padded 220x140 slate cell."""
        slate = (46, 62, 72)
        cell = np.zeros((140, 220, 4), dtype=np.uint8)
        cell[:, :, :3] = slate
        cell[:, :, 3] = 255
        # Narrow 40x100 sprite centered at paste_box = (90, 20, 40, 100)
        cell[20:120, 90:130] = [200, 150, 90, 255]

        # Tight 1x crop (10x25, fully opaque)
        ref_1x = np.zeros((25, 10, 4), dtype=np.uint8)
        ref_1x[:, :] = [200, 150, 90, 255]

        # Verify without ref_paste_box, stretching ref_1x leaks slate background opaque
        leaked = np.array(matting.chroma_key_cell(cell, bg_rgb=slate, ref_1x=ref_1x, bleed_radius=2))
        bg_mask = np.ones((140, 220), dtype=bool)
        bg_mask[20:120, 90:130] = False
        self.assertGreater(int((leaked[bg_mask, 3] > 0).sum()), 1000)

        # With exact cell-relative ref_paste_box, ZERO background pixels leak opaque!
        clean = np.array(
            matting.chroma_key_cell(
                cell,
                bg_rgb=slate,
                ref_1x=ref_1x,
                ref_paste_box=(90, 20, 40, 100),
                bleed_radius=2,
            )
        )
        self.assertEqual(int((clean[bg_mask, 3] > 0).sum()), 0)
        # Sprite interior stays 100% opaque
        self.assertTrue((clean[24:116, 94:126, 3] == 255).all())

    def test_despill_and_additive_respect_ref_paste_box(self) -> None:
        # Padded 120x80 cell with purple sprite inside paste_box=(40, 20, 40, 40)
        ref_1x = np.full((10, 10, 4), [170, 55, 165, 255], dtype=np.uint8)
        cell = np.zeros((80, 120, 4), dtype=np.uint8)
        cell[20:60, 40:80] = [170, 55, 165, 255]
        # Stray neon magenta outside paste_box must be killed, interior purple protected
        cell[5:10, 5:10] = [255, 0, 255, 255]
        cleaned = matting.despill_chroma_fringe(
            cell, ref_1x=ref_1x, mode="magenta", ref_paste_box=(40, 20, 40, 40), bleed_radius=2
        )
        self.assertEqual(int(cleaned[7, 7, 3]), 0)
        self.assertEqual(tuple(cleaned[40, 60]), (170, 55, 165, 255))

        # Additive black VFX with faint noise outside paste_box=(40, 20, 20, 20)
        vfx = np.zeros((80, 120, 3), dtype=np.uint8)
        vfx[20:40, 40:60] = [255, 150, 30]
        vfx[2:8, 2:8] = [30, 20, 15]  # faint background haze far outside ref_paste_box
        keyed = matting.key_additive_black(
            vfx, ref_1x=ref_1x, ref_paste_box=(40, 20, 20, 20), bleed_radius=2
        )
        self.assertEqual(int(keyed[4, 4, 3]), 0)
        self.assertGreaterEqual(int(keyed[30, 50, 3]), 245)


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

    def test_embed_ref_in_cell_canvas_and_clamping(self) -> None:
        ref = Image.new("RGBA", (10, 20), (180, 90, 40, 255))
        emb = packing.embed_ref_in_cell_canvas(ref, (100, 80), (30, 15, 40, 50))
        arr = np.array(emb, dtype=np.uint8)
        self.assertEqual(arr.shape, (80, 100, 4))
        self.assertTrue((arr[15:65, 30:70, 3] == 255).all())
        self.assertEqual(int(arr[0, 0, 3]), 0)
        self.assertEqual(int(arr[79, 99, 3]), 0)

        # Partial overhang / negative coordinates clamp cleanly without raising
        emb_clip = packing.embed_ref_in_cell_canvas(ref, (60, 60), (-10, 40, 30, 30))
        arr_c = np.array(emb_clip, dtype=np.uint8)
        self.assertTrue((arr_c[40:60, 0:20, 3] == 255).all())
        self.assertEqual(int(arr_c[0, 0, 3]), 0)
        self.assertEqual(int(arr_c[50, 25, 3]), 0)

    def test_save_ui_frames_monolithic_saves_once(self) -> None:
        """PR #96 Moderate #9 regression: monolithic UI atlas saves ONCE instead of O(N^2) times."""
        with tempfile.TemporaryDirectory() as td:
            ui_dir = Path(td) / "ui"
            ui_dir.mkdir(parents=True)
            ui_meta = {
                "w": 32,
                "h": 16,
                "frames": [[0, 0, 8, 8], [8, 0, 8, 8], [16, 0, 8, 8], [24, 0, 8, 8]],
                "split": False,
            }
            (ui_dir / "rgm.json").write_text(json.dumps(ui_meta), encoding="utf-8")
            colors = [(220, 40, 40, 255), (40, 220, 40, 255), (40, 40, 220, 255), (220, 220, 40, 255)]
            batch = [(i, Image.new("RGBA", (32, 32), col)) for i, col in enumerate(colors)]

            orig_save = Image.Image.save
            save_calls = []

            def _counting_save(self_im, fp, *args, **kwargs):
                save_calls.append(str(fp))
                return orig_save(self_im, fp, *args, **kwargs)

            with mock.patch.object(Image.Image, "save", _counting_save):
                paths = packing.save_ui_frames(
                    ui_dir, "rgm", batch, tier="4x", meta=ui_meta, lossless=False, quality=94
                )

            self.assertEqual(len(save_calls), 1, f"Expected 1 monolithic save, got {len(save_calls)}")
            self.assertEqual(len(paths), 1)
            self.assertTrue((ui_dir / "rgm_4x.webp").is_file())
            for i, col in enumerate(colors):
                loaded = packing.load_ui_frame(ui_dir, "rgm", i, tier="4x", meta=ui_meta)
                self.assertIsNotNone(loaded)
                self.assertEqual(loaded.size, (32, 32))
                px = loaded.getpixel((16, 16))
                self.assertLess(max(abs(px[c] - col[c]) for c in range(3)), 10)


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

    def test_compute_global_scale_ignores_single_outlier_frame(self) -> None:
        """PR #96 Moderate #6 regression: one outlier frame must not shrink s_global for the sheet."""
        items = [
            {"ai_w": 40, "ai_h": 80, "t_w": 40, "t_h": 80, "slot_w": 48, "slot_h": 96}
            for _ in range(5)
        ]
        # Outlier frame 4x too large -> max_fit = 0.24
        items.append({"ai_w": 200, "ai_h": 240, "t_w": 40, "t_h": 80, "slot_w": 48, "slot_h": 96})
        s_global = align.compute_global_scale(items)
        self.assertAlmostEqual(s_global, 1.0, delta=0.01)

        # End-to-end align_frames_global keeps the 5 normal frames at 1.0x and clamps only the outlier
        refs = []
        ais = []
        for i in range(6):
            r1 = np.zeros((24, 12, 4), dtype=np.uint8)
            r1[2:22, 1:11] = [100, 120, 140, 255]  # target 4x bbox: 40x80 inside 48x96 slot
            refs.append(Image.fromarray(r1, "RGBA"))
            if i < 5:
                ai = np.zeros((96, 48, 4), dtype=np.uint8)
                ai[8:88, 4:44] = [100, 120, 140, 255]  # 40x80 -> ratio 1.0
            else:
                ai = np.zeros((250, 210, 4), dtype=np.uint8)
                ai[5:245, 5:205] = [100, 120, 140, 255]  # huge outlier 200x240
            ais.append(Image.fromarray(ai, "RGBA"))

        _, info = align.align_frames_global(ais, refs, scale_factor=4)
        self.assertAlmostEqual(info["s_global"], 1.0, delta=0.02)
        for f in info["frames"][:5]:
            self.assertAlmostEqual(f["scale"], 1.0, delta=0.02)
        self.assertLess(info["frames"][5]["scale"], 0.30)

    def test_lock_static_pixels_even_n_no_ghosting_premul_and_bob_skip(self) -> None:
        """PR #96 Moderate #7 + Wave 2: even-N medoid/frame0, premultiplied feather, 4x alpha gate, bob skip."""
        # 1. Even N=2: must pick frame 0 verbatim (NEVER 50/50 average ghosting!)
        f1 = [np.zeros((16, 16, 4), dtype=np.uint8) for _ in range(2)]
        for a in f1:
            a[2:14, 2:14] = [120, 120, 120, 255]
        f4_a = np.zeros((64, 64, 4), dtype=np.uint8)
        f4_b = np.zeros((64, 64, 4), dtype=np.uint8)
        f4_a[8:56, 8:56] = [200, 200, 200, 255]
        f4_b[8:56, 8:56] = [40, 40, 40, 255]
        locked2, st2 = align.lock_static_pixels(f1, [f4_a, f4_b], tol=10, feather_px=2.0)
        self.assertTrue(st2["locked"])
        # Exact frame 0 value (200), NOT averaged 120!
        self.assertEqual(int(locked2[0][32, 32, 0]), 200)
        self.assertEqual(int(locked2[1][32, 32, 0]), 200)

        # 2. Even N=4: medoid picks actual inlier frame (not average with outlier!)
        f1_4 = [f1[0].copy() for _ in range(4)]
        vals = [180, 182, 179, 20]  # 3 clustered inliers + 1 wild outlier
        f4_4 = []
        for v in vals:
            im = np.zeros((64, 64, 4), dtype=np.uint8)
            im[8:56, 8:56] = [v, v, v, 255]
            f4_4.append(im)
        locked4, st4 = align.lock_static_pixels(f1_4, f4_4, tol=10, feather_px=0.0)
        self.assertTrue(st4["locked"])
        self.assertIn(int(locked4[3][32, 32, 0]), (179, 180, 182))

        # 3. Premultiplied RGBA feathering + 4x alpha intersection gate
        # Static 1x torso [2:14, 2:10], moving arm [6:10, 10:14];
        # On boundary col x=39 (inside static_4x, 1px from moving_4x at x=40),
        # give frame 0 alpha=255 and frame 1 alpha=80 with identical bright RGB (240, 200, 160).
        # Under premultiplied blending RGB stays (240, 200, 160) (zero darkening!).
        f1_p = []
        for col in ((220, 40, 40), (40, 40, 220)):
            a1 = np.zeros((16, 16, 4), dtype=np.uint8)
            a1[2:14, 2:10] = [240, 200, 160, 255]
            a1[6:10, 10:14] = [*col, 255]
            f1_p.append(a1)
        p0 = np.zeros((64, 64, 4), dtype=np.uint8)
        p1 = np.zeros((64, 64, 4), dtype=np.uint8)
        p0[8:56, 8:40] = [240, 200, 160, 255]
        p1[8:56, 8:40] = [240, 200, 160, 255]
        # Semi-transparent edge on frame 1 at feather zone x=39
        p1[24:40, 39] = [240, 200, 160, 80]
        # 4x silhouette difference: frame 0 has alpha=255 at x=8, frame 1 has alpha=0 at x=8
        p1[8:56, 8] = [0, 0, 0, 0]
        p0[24:40, 40:56] = [220, 40, 40, 255]
        p1[24:40, 40:56] = [40, 40, 220, 255]
        lp, stp = align.lock_static_pixels(f1_p, [p0, p1], tol=10, feather_px=2.0)
        self.assertTrue(stp["locked"])
        # Semi-transparent feathered pixel did NOT darken
        self.assertEqual(tuple(lp[1][30, 39, :3]), (240, 200, 160))
        # 4x alpha intersection gate preserved frame 1's transparent x=8 and frame 0's opaque x=8
        self.assertEqual(int(lp[1][30, 8, 3]), 0)
        self.assertEqual(int(lp[0][30, 8, 3]), 255)

        # 4. Rigid vertical bobbing (1px vertical translation like mgo_196 boat) -> skipped!
        boat0 = np.zeros((20, 30, 4), dtype=np.uint8)
        for y in range(6, 15):
            # Striped hull so dy=0 has low match while dy=+1 has 100% match
            c = 80 if (y % 2 == 0) else 190
            boat0[y, 4:26] = [c, c // 2, 40, 255]
        boat1 = np.zeros_like(boat0)
        boat1[7:16, 4:26] = boat0[6:15, 4:26]
        b4_0 = np.repeat(np.repeat(boat0, 4, axis=0), 4, axis=1)
        b4_1 = np.repeat(np.repeat(boat1, 4, axis=0), 4, axis=1)
        locked_b, st_b = align.lock_static_pixels([boat0, boat1], [b4_0, b4_1], tol=12)
        self.assertFalse(st_b["locked"])
        self.assertEqual(st_b.get("skipped_reason"), "rigid_vertical_translation")
        self.assertTrue(np.array_equal(locked_b[1], b4_1))

    def test_lock_static_pixels_registers_shifted_face_without_overwriting_hair_rim(self) -> None:
        """mgo_002 f02 regression: 3px horizontally shifted face + dark side-hair strand.

        With rigid pre-registration + outer-rim protection, frame 1 aligns cleanly and keeps
        its dark side-hair strand intact instead of letting peach skin overwrite the hair rim.
        """
        f1_a = np.zeros((30, 22, 4), dtype=np.uint8)
        f1_b = np.zeros((30, 22, 4), dtype=np.uint8)
        for a1 in (f1_a, f1_b):
            a1[2:14, 5:17] = [200, 150, 120, 255]
            a1[14:22, 6:16] = [80, 90, 110, 255]
        f1_a[22:28, 6:10] = [40, 40, 40, 255]
        f1_b[22:28, 12:16] = [40, 40, 40, 255]

        def _make_4x_face(x_shift: int, leg_x0: int) -> np.ndarray:
            arr = np.zeros((120, 88, 4), dtype=np.uint8)
            x0 = 20 + x_shift
            arr[8:56, x0 + 3 : x0 + 48] = [210, 155, 130, 255]
            arr[24:44, x0 : x0 + 3] = [18, 12, 12, 255]
            arr[44:56, x0 : x0 + 3] = [0, 0, 0, 0]
            arr[56:88, x0 + 4 : x0 + 44] = [80, 90, 110, 255]
            arr[88:112, leg_x0 : leg_x0 + 16] = [40, 40, 40, 255]
            return arr

        f4_a = _make_4x_face(0, 24)
        f4_b = _make_4x_face(+3, 48)

        locked, st = align.lock_static_pixels([f1_a, f1_b], [f4_a, f4_b], tol=12, feather_px=2.0)
        self.assertTrue(st["registered"], f"Expected pre-registration shift, got {st}")
        self.assertEqual(st["shifts"][1], -3)
        self.assertLess(st["after_static_l1"], 5.0)
        hair_luma = float(locked[1][26:42, 20:23, :3].mean())
        self.assertLess(hair_luma, 45.0, f"Dark hair rim was overwritten with skin! luma={hair_luma}")
        self.assertEqual(int(locked[1][48, 21, 3]), 0)

    def test_lock_static_pixels_splice_guard_rejects_rim_contrast_flip(self) -> None:
        """If two aligned frames strongly disagree at a dark rim, splice guard rejects overwrite."""
        f1_a = np.zeros((24, 20, 4), dtype=np.uint8)
        f1_b = np.zeros((24, 20, 4), dtype=np.uint8)
        for a1 in (f1_a, f1_b):
            a1[2:14, 4:16] = [180, 140, 110, 255]
        f1_a[16:22, 4:10] = [200, 40, 40, 255]
        f1_b[16:22, 10:16] = [40, 40, 200, 255]

        f4_a = np.zeros((96, 80, 4), dtype=np.uint8)
        f4_b = np.zeros((96, 80, 4), dtype=np.uint8)
        f4_a[8:56, 16:64] = [210, 160, 130, 255]
        f4_b[8:56, 16:64] = [210, 160, 130, 255]
        f4_b[11:53, 19:23] = [15, 10, 10, 255]
        f4_b[11:53, 57:61] = [15, 10, 10, 255]
        f4_a[64:88, 16:40] = [200, 40, 40, 255]
        f4_b[64:88, 40:64] = [40, 40, 200, 255]

        locked, st = align.lock_static_pixels(
            [f1_a, f1_b], [f4_a, f4_b], pre_register=False, edge_margin_px=2, splice_guard=True
        )
        self.assertGreaterEqual(st.get("splice_rejected", 0), 1)
        self.assertLess(float(locked[1][25:40, 20:22, :3].mean()), 40.0)

    def test_lock_static_pixels_splice_guard_rejects_nonrigid_head_warp(self) -> None:
        """mgo_013 f11 regression: non-rigid head shift relative to torso must NOT double-face splice."""
        f1_a = np.zeros((32, 20, 4), dtype=np.uint8)
        f1_b = np.zeros((32, 20, 4), dtype=np.uint8)
        for a1 in (f1_a, f1_b):
            a1[2:12, 4:16] = [200, 160, 130, 255]   # static head in 1x
            a1[12:24, 5:15] = [120, 90, 60, 255]    # static torso in 1x
        f1_a[24:30, 5:9] = [50, 40, 30, 255]        # moving leg A
        f1_b[24:30, 11:15] = [50, 40, 30, 255]      # moving leg B

        f4_a = np.zeros((128, 80, 4), dtype=np.uint8)
        f4_b = np.zeros((128, 80, 4), dtype=np.uint8)
        # Same torso alignment in both frames
        for a4 in (f4_a, f4_b):
            a4[48:96, 20:60] = [120, 90, 60, 255]
        # Frame A: face on left half, dark hair on right half of head box
        f4_a[8:48, 16:40] = [220, 175, 145, 255]
        f4_a[8:48, 40:64] = [20, 18, 18, 255]
        # Frame B: non-rigidly turned head (dark hair on left, bright face on right)
        f4_b[8:48, 16:40] = [20, 18, 18, 255]
        f4_b[8:48, 40:64] = [220, 175, 145, 255]
        f4_a[96:120, 20:36] = [50, 40, 30, 255]
        f4_b[96:120, 44:60] = [50, 40, 30, 255]

        locked, st = align.lock_static_pixels([f1_a, f1_b], [f4_a, f4_b], tol=12, feather_px=2.0)
        self.assertGreaterEqual(st.get("splice_rejected", 0), 1)
        # Frame B keeps its own intact head orientation (no double-face splice!)
        self.assertLess(float(locked[1][20:36, 20:34, :3].mean()), 40.0)
        self.assertGreater(float(locked[1][20:36, 46:60, :3].mean()), 150.0)

    def test_lock_static_pixels_prunes_small_moving_islands_and_guards_feature_dots(self) -> None:
        """mgo_048/197 regression: tiny 1x static islands inside a moving face must never stamp eyebrow dots."""
        # 3 frames (32x32 in 1x -> 128x128 in 4x):
        # - Large stationary tub at y=16..30, x=2..30 (area=392 px) -> MUST lock cleanly!
        # - Moving head at y=2..14, x=8..24 with a 2x2 (area=4) overlapping skin-tone island at y=6..8, x=14..16.
        f1_list = []
        f4_list = []
        rng = np.random.default_rng(19)
        for i in range(3):
            a1 = np.zeros((32, 32, 4), dtype=np.uint8)
            a1[16:30, 2:30] = [130, 95, 65, 255]                 # stationary tub
            a1[2:14, 8:24] = [190 + i * 15, 145, 120, 255]       # moving head (changes per frame)
            a1[6:8, 14:16] = [215, 170, 140, 255]                # 2x2 static island inside moving face!
            f1_list.append(a1)

            a4 = np.zeros((128, 128, 4), dtype=np.uint8)
            noise = rng.integers(-25, 26, size=(56, 112, 3))
            a4[64:120, 8:120, :3] = np.clip(np.array([130, 95, 65]) + noise, 0, 255)
            a4[64:120, 8:120, 3] = 255
            # Smooth bright forehead on frame 0; dark eyebrow crossing the 2x2 island on frames 1 & 2
            a4[8:56, 32:96] = [225, 180, 150, 255]
            if i >= 1:
                a4[24:32, 56:64] = [25, 20, 20, 255]             # dark eyebrow at 4x of 1x [6:8, 14:16]
            f4_list.append(a4)

        locked, st = align.lock_static_pixels(f1_list, f4_list, tol=12, feather_px=2.0)
        self.assertTrue(st["locked"])
        self.assertLess(st["after_static_l1"], 1.0)
        # Frame 0's smooth bright forehead at [24:32, 56:64] MUST stay bright skin (no dark eyebrow dot!)
        self.assertGreater(float(locked[0][24:32, 56:64, :3].mean()), 170.0)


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

    def test_raw_store_versioned_iterations_and_inputs(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td) / "RePal_Raw"
            inp = Path(td) / "mgo_002_1x.webp"
            Image.new("RGBA", (16, 16), (10, 20, 30, 255)).save(inp, format="WEBP", lossless=True)
            im1 = Image.new("RGB", (32, 32), (10, 10, 10))
            im2 = Image.new("RGB", (32, 32), (99, 88, 77))

            p1, r1 = raw_store.save_raw_output(
                "mgo", 2, im1, input_1x_path=inp, store_root=root,
                iteration="auto", save_input_copy=True, model="v1",
            )
            p2, r2 = raw_store.save_raw_output(
                "mgo", 2, im2, input_1x_path=inp, store_root=root,
                iteration="auto", save_input_copy=True, model="v2",
            )
            self.assertIn("iterations/iter_001", str(p1))
            self.assertIn("iterations/iter_002", str(p2))
            self.assertTrue((root / "mgo" / "002" / "inputs" / "mgo_002_1x.webp").is_file())
            self.assertEqual(raw_store.list_iterations(root / "mgo" / "002"), ["iter_001", "iter_002"])
            self.assertEqual(raw_store.read_latest_iteration(root / "mgo" / "002"), "iter_002")

            loaded_latest, rec_latest = raw_store.load_raw_output("mgo", 2, store_root=root)
            self.assertEqual(loaded_latest.getpixel((0, 0)), (99, 88, 77))
            self.assertEqual(rec_latest["iteration"], "iter_002")
            self.assertEqual(rec_latest["input_file"], "inputs/mgo_002_1x.webp")

            loaded_v1, rec_v1 = raw_store.load_raw_output("mgo", 2, store_root=root, iteration="iter_001")
            self.assertEqual(loaded_v1.getpixel((0, 0)), (10, 10, 10))
            self.assertEqual(rec_v1["model"], "v1")

            mp1 = raw_store.map_store_paths(6, iteration="auto", store_root=root)
            self.assertEqual(mp1["iteration"], "iter_001")
            self.assertEqual(mp1["inputs_dir"], root / "maps" / "map_006" / "inputs")
            mp1["iter_dir"].mkdir(parents=True, exist_ok=True)
            raw_store.write_latest_iteration(mp1["map_base"], "iter_001")
            mp2 = raw_store.map_store_paths(6, iteration="auto", store_root=root)
            self.assertEqual(mp2["iteration"], "iter_002")
            mp_lat = raw_store.map_store_paths(6, iteration="latest", store_root=root)
            self.assertEqual(mp_lat["iteration"], "iter_001")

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

    def test_a0_bright_pct_excludes_voronoi_bleed_ring_for_white_robe_sprite(self) -> None:
        """PR #96 Critical #3 regression: white-robe sprite + voronoi_alpha_bleed(r=2) -> 0.0% & 100/100 PASS."""
        # White-robe sprite (luma ~ 238) on 16x24 (1x) / 64x96 (4x)
        im1 = np.zeros((24, 16, 4), dtype=np.uint8)
        im1[4:20, 4:12] = [242, 238, 234, 255]
        im4 = np.zeros((96, 64, 4), dtype=np.uint8)
        im4[16:80, 16:48] = [242, 238, 234, 255]
        im4_bled = matting.voronoi_alpha_bleed(im4, radius=2)

        # Verify 2px Voronoi ring really has bright RGB with a==0 (prevents black halos)
        self.assertEqual(tuple(im4_bled[15, 32]), (242, 238, 234, 0))
        self.assertEqual(tuple(im4_bled[14, 32]), (242, 238, 234, 0))
        # Gate 1 must ignore the <=2px bleed ring and report 0.0%
        self.assertEqual(qc.compute_a0_bright_pct(im4_bled, bleed_radius=2), 0.0)

        meta = {"id": 42, "w": 16, "h": 24, "frames": [[0, 0, 16, 24]], "hdTrackB": True}
        res = qc.audit_sprite_images(
            "mgo", 42, Image.fromarray(im1, "RGBA"), Image.fromarray(im4_bled, "RGBA"), meta
        )
        self.assertEqual(res["a0_bright_pct"], 0.0)
        self.assertTrue(res["gates"]["a0_bright"])
        self.assertEqual(res["score"], 100)
        self.assertEqual(res["status"], "pass")

        # Stray bright a==0 pixels BEYOND radius=2 MUST still fail Gate 1
        im4_polluted = im4_bled.copy()
        im4_polluted[0:10, 0:10] = [255, 255, 255, 0]
        self.assertGreater(qc.compute_a0_bright_pct(im4_polluted, bleed_radius=2), 0.5)

    def test_adjacent_zero_gutter_frames_do_not_bleed_across_boundary(self) -> None:
        """PR #96 Moderate #5 regression: 0px-gutter frames must not bleed RGB across frame borders."""
        with tempfile.TemporaryDirectory() as td:
            assets = Path(td) / "assets"
            mgo_dir = assets / "graphics" / "mgo"
            mgo_dir.mkdir(parents=True)

            # Two 16x16 (1x) frames packed tightly at x=0 and x=16 (0px gutter!)
            frames = [[0, 0, 16, 16], [16, 0, 16, 16]]
            im1 = np.zeros((16, 32, 4), dtype=np.uint8)
            im1[2:14, 8:16] = [230, 30, 30, 255]    # Frame 0 touches right border x=15
            im1[2:14, 24:30] = [30, 60, 220, 255]   # Frame 1 leaves left border x=16..23 empty

            im4 = np.repeat(np.repeat(im1, 4, axis=0), 4, axis=1)
            Image.fromarray(im1, "RGBA").save(mgo_dir / "mgo_005_1x.webp", format="WEBP", lossless=True, exact=True)
            Image.fromarray(im4, "RGBA").save(mgo_dir / "mgo_005_4x.webp", format="WEBP", lossless=True, exact=True)
            (mgo_dir / "mgo_005.json").write_text(
                json.dumps({"id": 5, "w": 32, "h": 16, "frames": frames, "hdTrackB": True}),
                encoding="utf-8",
            )

            qc.repair_mgo_deterministic(5, assets_root=assets, dry_run=False, sprite_frames=0)
            repaired = np.array(Image.open(mgo_dir / "mgo_005_4x.webp").convert("RGBA"), dtype=np.uint8)
            # Frame 1's left-edge pixels (x=64, 65) right next to Frame 0's red x=63 MUST remain (0,0,0,0)!
            self.assertTrue((repaired[8:56, 64:66] == 0).all())

    def test_repair_mgo_deterministic_locks_mixed_dim_directional_subgroups(self) -> None:
        """Wave 2 refinement: lock same-dim same-direction subgroups without crossing directions."""
        with tempfile.TemporaryDirectory() as td:
            assets = Path(td) / "assets"
            mgo_dir = assets / "graphics" / "mgo"
            mgo_dir.mkdir(parents=True)

            # 12-frame 4x3 directional MGO: dirs 0..2 are 12x16, dir 3 is 12x18 (mixed height!)
            frames = []
            x_cur = 0
            for i in range(12):
                fh = 16 if i < 9 else 18
                frames.append([x_cur, 0, 12, fh])
                x_cur += 12
            im1 = np.zeros((18, x_cur, 4), dtype=np.uint8)
            im4 = np.zeros((72, x_cur * 4, 4), dtype=np.uint8)
            dir_colors = [(180, 60, 60), (60, 120, 75), (60, 60, 180), (180, 160, 50)]
            rng = np.random.default_rng(11)
            for i, (fx, fy, fw, fh) in enumerate(frames):
                d = i // 3
                col = np.array(dir_colors[d], dtype=np.int16)
                im1[2:14, fx + 2:fx + 10, :3] = col
                im1[2:14, fx + 2:fx + 10, 3] = 255
                # Boiling noise in 4x
                noise = rng.integers(-30, 31, size=(48, 32, 3))
                im4[8:56, fx * 4 + 8:fx * 4 + 40, :3] = np.clip(col + noise, 0, 255)
                im4[8:56, fx * 4 + 8:fx * 4 + 40, 3] = 255

            Image.fromarray(im1, "RGBA").save(mgo_dir / "mgo_013_1x.webp", format="WEBP", lossless=True, exact=True)
            Image.fromarray(im4, "RGBA").save(mgo_dir / "mgo_013_4x.webp", format="WEBP", lossless=True, exact=True)
            (mgo_dir / "mgo_013.json").write_text(
                json.dumps({"id": 13, "w": x_cur, "h": 18, "frames": frames, "hdTrackB": True}),
                encoding="utf-8",
            )

            res = qc.repair_mgo_deterministic(13, assets_root=assets, dry_run=False, sprite_frames=3)
            self.assertTrue(res["lock_stats"]["locked"])
            self.assertGreater(res["before"]["static_l1_mean"], 15.0)
            self.assertLess(res["after"]["static_l1_mean"], 1.0)
            self.assertEqual(res["after"]["status"], "pass")

            # Verify each direction retained its own distinct color (no cross-direction bleed!)
            repaired = np.array(Image.open(mgo_dir / "mgo_013_4x.webp").convert("RGBA"), dtype=np.uint8)
            for d, expected_rgb in enumerate(dir_colors):
                fx = frames[d * 3][0]
                mean_rgb = repaired[16:48, fx * 4 + 12:fx * 4 + 36, :3].mean(axis=(0, 1))
                self.assertLess(float(np.abs(mean_rgb - np.array(expected_rgb)).max()), 20.0)

    def test_qc_baseline_jitter_hard_fail_and_no_empty_ious_shortcut(self) -> None:
        """PR #96 Moderate #8 regressions: baseline_jitter hard_fail & no empty-ious pass/100 shortcut."""
        # 1. Pure baseline_jitter > 24 with scale_ratio == 1.0 & good IoU/color -> hard FAIL!
        frames = [[0, 0, 20, 40], [20, 0, 20, 40]]
        im1 = np.zeros((40, 40, 4), dtype=np.uint8)
        im1[10:36, 4:16] = [120, 100, 80, 255]
        im1[10:36, 24:36] = [120, 100, 80, 255]
        im4 = np.zeros((160, 160, 4), dtype=np.uint8)
        # Same exact height (104px -> scale_ratio == 1.0), but frame 1 shifted up by 30px!
        im4[40:144, 16:64] = [120, 100, 80, 255]
        im4[10:114, 96:144] = [120, 100, 80, 255]
        meta = {"id": 8, "w": 40, "h": 40, "frames": frames, "hdTrackB": True}
        res_jit = qc.audit_sprite_images("mgo", 8, Image.fromarray(im1, "RGBA"), Image.fromarray(im4, "RGBA"), meta, sprite_frames=0)
        self.assertAlmostEqual(res_jit["scale_ratio_max"], 1.0, delta=0.02)
        self.assertGreater(res_jit["baseline_jitter_px"], 24)
        self.assertEqual(res_jit["status"], "fail")

        # 2. Empty 1x (`ious == []`) MUST still evaluate a0_bright, chroma_leak, and metadata_parity!
        im1_tiny = np.zeros((16, 16, 4), dtype=np.uint8)
        im1_tiny[0:2, 0:2] = [100, 100, 100, 255]  # only 4 px (< 8) -> `ious` is empty!
        im4_bad = np.zeros((64, 64, 4), dtype=np.uint8)
        im4_bad[:, :, :3] = 250  # 100% bright stale a==0!
        im4_bad[:, :, 3] = 0
        im4_bad[10:20, 10:20] = [255, 0, 255, 255]  # neon magenta chroma leak!
        meta_bad = {"id": 9, "w": 16, "h": 16, "frames": [[0, 0, 16, 16]], "hdTrackB": False}
        res_empty = qc.audit_sprite_images("mgo", 9, Image.fromarray(im1_tiny, "RGBA"), Image.fromarray(im4_bad, "RGBA"), meta_bad)
        self.assertNotEqual(res_empty["status"], "pass")
        self.assertLess(res_empty["score"], 100)
        self.assertFalse(res_empty["gates"]["a0_bright"])
        self.assertFalse(res_empty["gates"]["metadata_parity"])
        self.assertTrue(any(r.startswith("a0_bright:") for r in res_empty["reasons"]))
        self.assertTrue(any(r.startswith("chroma_leak:") for r in res_empty["reasons"]))
        self.assertIn("meta:missing_hdTrackB", res_empty["reasons"])

    def test_qc_excludes_cross_direction_boundaries_in_static_l1(self) -> None:
        """Wave 2 refinement: 4-dir NPCs never fail static_l1 across facing direction boundaries."""
        # 4-frame standing NPC (sprite_frames=1): 4 different facing directions with distinct colors
        frames4 = [[i * 16, 0, 16, 32] for i in range(4)]
        im1_4 = np.zeros((32, 64, 4), dtype=np.uint8)
        im4_4 = np.zeros((128, 256, 4), dtype=np.uint8)
        # Share a common 1x torso color (~30% overlap) while 4x has distinct directional details
        dir_4x = [(200, 80, 60), (60, 180, 90), (70, 90, 210), (190, 170, 50)]
        for i in range(4):
            im1_4[6:26, i * 16 + 4:i * 16 + 12] = [110, 110, 110, 255]
            im4_4[24:104, i * 64 + 16:i * 64 + 48] = [*dir_4x[i], 255]
        meta4 = {"id": 40, "w": 64, "h": 32, "frames": frames4, "hdTrackB": True}

        res_dir = qc.audit_sprite_images(
            "mgo", 40, Image.fromarray(im1_4, "RGBA"), Image.fromarray(im4_4, "RGBA"), meta4, sprite_frames=1
        )
        self.assertEqual(res_dir["static_l1_mean"], 0.0)
        self.assertTrue(res_dir["gates"]["static_flicker"])

        # Non-directional prop (sprite_frames=0) with same boiling frames MUST still be flagged!
        res_prop = qc.audit_sprite_images(
            "mgo", 40, Image.fromarray(im1_4, "RGBA"), Image.fromarray(im4_4, "RGBA"), meta4, sprite_frames=0
        )
        self.assertGreater(res_prop["static_l1_mean"], 32.0)
        self.assertFalse(res_prop["gates"]["static_flicker"])

    def test_mgo_consistency_eff_shadow_stripped_respects_ai_repainted_shadow(self) -> None:
        """PR #96 Moderate #8 regression: honest shadowStripped when AI paints shadow back."""
        # 1x had shadow, AI painted shadow back -> MUST write False!
        self.assertFalse(
            mgo_consistency.resolve_eff_shadow_stripped(True, {"shadow_px_1x": 45, "shadow_stripped": False})
        )
        # 1x had shadow, AI cleanly omitted it -> True
        self.assertTrue(
            mgo_consistency.resolve_eff_shadow_stripped(True, {"shadow_px_1x": 45, "shadow_stripped": True})
        )
        # 1x had no detectable shadow -> fall back to layout flag
        self.assertTrue(
            mgo_consistency.resolve_eff_shadow_stripped(True, {"shadow_px_1x": 0, "shadow_stripped": False})
        )
        self.assertFalse(
            mgo_consistency.resolve_eff_shadow_stripped(False, {"shadow_px_1x": 0, "shadow_stripped": False})
        )

    def test_chained_overlap_canvas_defaults_and_self_exclusion(self) -> None:
        """PR #96 Critical #4 regression: --chained must NOT load maps_hd by default or paste self."""
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            gfx = root / "graphics"
            mdir = gfx / "maps_hd" / "map_001"
            mdir.mkdir(parents=True)
            work_dir = root / "work"
            work_dir.mkdir(parents=True)

            # Create an existing baked maps_hd/map_001 with chunks at (0,0) and (700, 0)
            c0 = np.full((256, 256, 4), [90, 140, 190, 255], dtype=np.uint8)
            c1 = np.full((256, 256, 4), [190, 120, 80, 255], dtype=np.uint8)
            Image.fromarray(c0, "RGBA").save(mdir / "r0.webp", format="WEBP", lossless=True)
            Image.fromarray(c1, "RGBA").save(mdir / "r1.webp", format="WEBP", lossless=True)
            (mdir / "meta.json").write_text(
                json.dumps({
                    "mapId": 1,
                    "scale": 4,
                    "rooms": [
                        {"name": "r0", "file": "r0.webp", "x": 0, "y": 0, "w": 64, "h": 64},
                        {"name": "r1", "file": "r1.webp", "x": 700, "y": 0, "w": 64, "h": 64},
                    ],
                }),
                encoding="utf-8",
            )

            with mock.patch.object(track_b_pipeline, "GFX", gfx):
                # 1. Default preserve_existing=False -> valid_2x MUST be 0% even though map_001 exists!
                _, valid_def = track_b_pipeline._build_chained_overlap_canvas_2x(1, work_dir)
                self.assertEqual(int(valid_def.sum()), 0)

                # 2. preserve_existing=True with exclude_bbox_1x=(0, 0, 688, 384):
                #    inside exclude_bbox_1x MUST be 0, outside (at x=700) MUST be valid!
                _, valid_pres = track_b_pipeline._build_chained_overlap_canvas_2x(
                    1,
                    work_dir,
                    preserve_existing=True,
                    exclude_bbox_1x=(0, 0, 688, 384),
                )
                self.assertEqual(int(valid_pres[0:384 * 2, 0:688 * 2].sum()), 0)
                self.assertGreater(int(valid_pres[0:64 * 2, 700 * 2:764 * 2].sum()), 0)

                # 3. prepare_chained_map_patch seeds neighbor p01 overlap while NEVER pasting p02 onto itself!
                p01_in = work_dir / "p01_in.png"
                p02_in = work_dir / "p02_in.png"
                Image.new("RGB", (1376, 768), (50, 50, 50)).save(p01_in)
                Image.new("RGB", (1376, 768), (60, 60, 60)).save(p02_in)

                p01_ai = work_dir / "p01_ai.png"
                p02_ai = work_dir / "p02_ai.png"
                Image.new("RGB", (1376, 768), (20, 200, 40)).save(p01_ai)   # neighbor green
                Image.new("RGB", (1376, 768), (220, 20, 20)).save(p02_ai)   # p02's own old red roll!

                islands = [{
                    "island_id": 1,
                    "bbox_1x": [0, 0, 1280, 384],
                    "patches": [
                        {"key": "map001_isl1_p01", "box_1x": [0, 0, 688, 384], "input_path": str(p01_in)},
                        {"key": "map001_isl1_p02", "box_1x": [592, 0, 688, 384], "input_path": str(p02_in)},
                    ],
                }]
                (work_dir / "map_001_islands.json").write_text(json.dumps(islands), encoding="utf-8")
                (work_dir / "ai_outputs.json").write_text(
                    json.dumps({"map001_isl1_p01": str(p01_ai), "map001_isl1_p02": str(p02_ai)}),
                    encoding="utf-8",
                )

                track_b_pipeline.prepare_chained_map_patch(1, "map001_isl1_p02", work_dir)
                out_p02 = np.array(Image.open(p02_in).convert("RGB"), dtype=np.uint8)
                # Left overlap strip [0..(688-592)*2 = 0..192] got neighbor p01's green!
                self.assertEqual(tuple(out_p02[100, 50]), (20, 200, 40))
                # Right non-overlapping body [200..1376] stayed original 1x gray (60,60,60), NEVER p02's own red!
                self.assertEqual(tuple(out_p02[100, 600]), (60, 60, 60))

    def test_bfs_skips_outgoing_doorway_party_set_pos(self) -> None:
        """Wave 2 refinement: BFS must skip outgoing doorway party_set_pos before scene_change."""
        with tempfile.TemporaryDirectory() as td:
            maps_bin = Path(td)
            # Build 128x64x2x4 map_099.bin: ALL tiles blocked EXCEPT two disconnected islands:
            # - Playable island around (tx=10..12, ty=10..12)
            # - Exterior "sea" around (tx=50..54, ty=90..94) targeted by an outgoing doorway teleport!
            arr = np.zeros((128, 64, 2, 4), dtype=np.uint8)
            arr[:, :, :, 1] = 0x20  # blocked everywhere
            arr[10:13, 10:13, :, 1] = 0x00  # genuine playable island
            arr[90:95, 50:55, :, 1] = 0x00  # exterior sea (unreachable except via outgoing teleport bug!)
            (maps_bin / "map_099.bin").write_bytes(arr.tobytes())

            scenes = [{"id": 99, "name": "TestMap", "map_id": 99, "script_enter": "", "event_start": 1, "event_end": 1}]
            events = [{
                "id": 1,
                "x": 11 * 32,
                "y": 11 * 16,
                "state": 1,
                "vanish_time": 0,
                "sprite_id": 0,
                "trigger_mode": 4,
                "script_trigger": "s_door_out",
                "script_auto": "",
            }]
            all_scripts = {
                "s_enter_99": [
                    {"op": "party_set_pos", "x": 11, "y": 11},
                    {"op": "scene_change", "scene_id": 99},
                ],
                "s_door_out": [
                    {"op": "party_set_pos", "x": 52, "y": 92},
                    {"op": "scene_change", "scene_id": 100},
                ],
            }

            with mock.patch.object(track_b_pipeline, "MAPS_BIN", maps_bin):
                vis, _, _ = track_b_pipeline.compute_reachable_walkable_and_events(
                    99, scenes, events, all_scripts
                )

            self.assertIn((11, 11, 0), vis)
            # Exterior sea tiles MUST NOT be visited!
            self.assertFalse(any(ty >= 90 for ty, _, _ in vis))

    def test_gitignore_includes_raw_store(self) -> None:
        """PR #96 Moderate #10 regression: .raw_store/ must be listed in .gitignore."""
        gitignore = (TOOLS_DIR.parent / ".gitignore").read_text(encoding="utf-8")
        lines = [ln.strip() for ln in gitignore.splitlines()]
        self.assertTrue(any(ln in (".raw_store/", "/.raw_store/") for ln in lines))

    def test_native_4x_chained_patch_and_global_anchor_crop(self) -> None:
        """Native-4x prepare_chained_map_patch composites neighbor overlap directly at 4x and crops Stage-1 anchor."""
        with tempfile.TemporaryDirectory() as td:
            work_dir = Path(td)
            # Full 1x map (2048x2048) with grey non-black geometry inside [0..688, 0..192]
            full_1x = np.zeros((2048, 2048, 4), dtype=np.uint8)
            full_1x[0:192, 0:688] = [90, 90, 90, 255]
            Image.fromarray(full_1x, "RGBA").save(work_dir / "map_010_full_1x.png")

            # Two 344x192 native-4x tiles with 48px 1x (=192px 4x) overlap: p01 at x=0, p02 at x=296
            p01_in = work_dir / "map010_isl1_p01_input_1376x768.png"
            p02_in = work_dir / "map010_isl1_p02_input_1376x768.png"
            Image.new("RGB", (1376, 768), (90, 90, 90)).save(p01_in)
            Image.new("RGB", (1376, 768), (90, 90, 90)).save(p02_in)

            # Finished neighbor p01 has crisp 4x checkerboard detail on its right overlap strip
            p01_ai_arr = np.full((768, 1376, 3), [30, 180, 70], dtype=np.uint8)
            p01_ai_arr[::2, ::2] = [40, 220, 90]  # 1px native-4x high-frequency pattern!
            p01_ai = work_dir / "p01_ai.png"
            Image.fromarray(p01_ai_arr, "RGB").save(p01_ai)

            # Completed Stage-1 global anchor (1376x768 1x) painted warm gold
            g01_ai = work_dir / "g01_ai.png"
            Image.new("RGB", (1376, 768), (200, 160, 80)).save(g01_ai)

            islands = [{
                "island_id": 1,
                "bbox_1x": [0, 0, 640, 192],
                "native_4x": True,
                "style": "hybrid",
                "global_anchors": [{"key": "map010_isl1_global01", "box_1x": [0, 0, 1376, 768], "input_path": str(g01_ai)}],
                "patches": [
                    {"key": "map010_isl1_p01", "box_1x": [0, 0, 344, 192], "input_path": str(p01_in), "native_4x": True},
                    {"key": "map010_isl1_p02", "box_1x": [296, 0, 344, 192], "input_path": str(p02_in), "native_4x": True},
                ],
            }]
            (work_dir / "map_010_islands.json").write_text(json.dumps(islands), encoding="utf-8")
            (work_dir / "ai_outputs.json").write_text(
                json.dumps({"map010_isl1_global01": str(g01_ai), "map010_isl1_p01": str(p01_ai)}),
                encoding="utf-8",
            )

            track_b_pipeline.prepare_chained_map_patch(10, "map010_isl1_p02", work_dir)
            out_p02 = np.array(Image.open(p02_in).convert("RGB"), dtype=np.uint8)
            # Left 192px (48*4) overlap preserved EXACT native-4x 1px pattern from p01 (not blurred through 2x!)
            self.assertEqual(tuple(out_p02[100, 100]), (40, 220, 90))
            self.assertEqual(tuple(out_p02[100, 101]), (30, 180, 70))
            # Right non-overlapping body stayed crisp 1x geometry grey
            self.assertEqual(tuple(out_p02[100, 400]), (90, 90, 90))
            # Stage-1 global anchor crop was written at 1376x768 with warm gold
            ga_crop = work_dir / "map010_isl1_p02_global_anchor_1376x768.png"
            self.assertTrue(ga_crop.is_file())
            ga_im = Image.open(ga_crop).convert("RGB")
            self.assertEqual(ga_im.size, (1376, 768))
            self.assertEqual(ga_im.getpixel((600, 300)), (200, 160, 80))

    def test_map_style_presets_and_preserve_native_detail(self) -> None:
        """All map style presets produce valid prompts and preserve_native_detail keeps k_detail==1.0."""
        seen = set()
        for preset in track_b_pipeline.MAP_STYLE_PRESETS:
            p_glob = track_b_pipeline.build_map_patch_prompt("TestScene", style=preset, native_4x=True, stage="global")
            p_det = track_b_pipeline.build_map_patch_prompt(
                "TestScene",
                style=preset,
                native_4x=True,
                stage="detail",
                has_global_anchor=True,
                has_chained_overlap=True,
                prompt_hint="All brown areas are calm harbor water.",
            )
            self.assertIn("TestScene", p_glob)
            self.assertIn("Image 2", p_det)
            self.assertIn("calm harbor water", p_det)
            seen.add(p_glob)
        self.assertEqual(len(seen), len(track_b_pipeline.MAP_STYLE_PRESETS))
        with self.assertRaises(ValueError):
            track_b_pipeline.build_map_patch_prompt("TestScene", style="nonexistent_style")

        # preserve_native_detail=True must keep k_detail == 1.0 (never blurring crisp native-4x tiles)
        ref_1x = np.full((64, 64, 3), 120, dtype=np.uint8)
        ref_1x[::2, ::2] = 180
        isl_rgb = np.repeat(np.repeat(ref_1x, 4, axis=0), 4, axis=1)
        isl_rgb[::2, ::2] = np.clip(isl_rgb[::2, ::2].astype(np.int16) + 35, 0, 255).astype(np.uint8)
        isl_a = np.full((256, 256), 255, dtype=np.uint8)
        valid_1x = np.ones((64, 64), dtype=bool)
        _, stats = track_b_pipeline.calibrate_hd_island_to_canonical_1x(
            isl_rgb, isl_a, ref_1x, valid_1x, preserve_native_detail=True
        )
        self.assertEqual(stats["k_detail"], 1.0)

    def test_armed_cutscene_expands_camera_bounds_without_seeding_bfs(self) -> None:
        """Dynamically armed boat-ride scripts expand camera points without flooding walkable BFS."""
        with tempfile.TemporaryDirectory() as td:
            maps_bin = Path(td)
            # Create a 128x64x2x4 map binary: walkable only on a tiny island at (tx=5..7, ty=10..12)
            # plus an unblocked ocean region at (tx=40..50, ty=70..80) separated by blocked shoreline!
            arr = np.zeros((128, 64, 2, 4), dtype=np.uint8)
            arr[:, :, :, 1] = 0x20  # blocked everywhere by default
            arr[10:13, 5:8, :, 1] = 0x00   # walkable village island
            arr[70:81, 40:51, :, 1] = 0x00  # unblocked open ocean (must NOT be BFS-flooded!)
            (maps_bin / "map_099.bin").write_bytes(arr.tobytes())

            scenes = [{"id": 5, "map_id": 99, "event_start": 100, "event_end": 102, "script_enter": "s_enter"}]
            events = [
                {"id": 100, "x": 192, "y": 176, "trigger_mode": 1, "state": 1, "vanish_time": 0, "sprite_id": 1,
                 "script_trigger": "", "script_auto": ""},
            ]
            all_scripts = {
                "s_enter": [{"op": "party_set_pos", "x": 6, "y": 11, "h": 0}],
                "s_other_scene": [
                    {"op": "event_set_trigger_script", "event_id": 100, "target": "s_boat_ride"},
                ],
                "s_boat_ride": [
                    {"op": "party_set_pos", "x": 42, "y": 72, "h": 0},
                    {"op": "ride_npc_to", "args": [47, 77]},
                    {"op": "scene_change", "scene_id": 15},
                ],
            }
            orig_maps_bin = track_b_pipeline.MAPS_BIN
            try:
                track_b_pipeline.MAPS_BIN = maps_bin
                vis, _, all_pts = track_b_pipeline.compute_reachable_walkable_and_events(
                    99, scenes, events, all_scripts
                )
            finally:
                track_b_pipeline.MAPS_BIN = orig_maps_bin

            # Walkable BFS must stay strictly inside the tiny village island (<= 18 half-tiles), NOT flood ocean!
            self.assertLessEqual(len(vis), 18)
            # Yet camera points MUST include the armed boat-ride destination (47*32=1504, 77*16=1232)!
            self.assertIn((1504, 1232), all_pts)
            self.assertIn((42 * 32, 72 * 16), all_pts)

    def test_map_remaster_recipes_and_overview_bbox_alignment(self) -> None:
        """Declarative recipes load cleanly and render_map_overview aligns mismatched bboxes without stretching."""
        import render_map_overview

        rec2 = track_b_pipeline.load_map_remaster_recipe(2)
        self.assertEqual(rec2["style"], "hybrid")
        self.assertTrue(rec2["native_4x"])
        self.assertIn("HARBOR WATER", rec2["prompt_hint"])

        rec_default = track_b_pipeline.load_map_remaster_recipe(999)
        self.assertEqual(rec_default["style"], "hybrid")
        self.assertTrue(rec_default["native_4x"])

        with tempfile.TemporaryDirectory() as td:
            td_p = Path(td)
            # Old backup covers [0, 0, 100, 50] (400x200 at 4x) with bright red marker at 1x (20, 10) -> 4x (80, 40)
            old_p = td_p / "old.png"
            old_arr = np.zeros((200, 400, 3), dtype=np.uint8)
            old_arr[40:48, 80:88] = [240, 30, 30]
            Image.fromarray(old_arr, "RGB").save(old_p)
            old_p.with_suffix(".png.bbox.json").write_text(
                json.dumps({"map_id": 2, "bbox_1x": [0, 0, 100, 50]}), encoding="utf-8"
            )
            # New map widened to [0, 0, 140, 50] (560x200 at 4x): marker MUST remain at (80, 40), not stretched!
            aligned = render_map_overview._load_old_aligned_4x(old_p, (0, 0, 140, 50))
            self.assertEqual(aligned.size, (560, 200))
            self.assertEqual(aligned.getpixel((82, 42)), (240, 30, 30))
            self.assertEqual(aligned.getpixel((500, 100)), (0, 0, 0))

    def test_qc_compute_map_tile_occ_uses_pixel_exact_tile_mask(self) -> None:
        """Indoor diagonal doorway tiles must not flag pure-black corner pixels as uncovered map art."""
        with tempfile.TemporaryDirectory() as td:
            assets = Path(td)
            (assets / "maps").mkdir(parents=True)
            (assets / "graphics" / "gop").mkdir(parents=True)

            # Single GOP tile (32x15): only right half x>=16 is non-black; left half x<16 is transparent/black
            gop = np.zeros((15, 32, 4), dtype=np.uint8)
            gop[:, 16:32] = [140, 120, 100, 255]
            Image.fromarray(gop, "RGBA").save(
                assets / "graphics" / "gop" / "gop_098_1x.webp", format="WEBP", lossless=True, exact=True
            )
            (assets / "graphics" / "gop" / "gop_098.json").write_text(
                json.dumps({"frames": [[0, 0, 32, 15]]}), encoding="utf-8"
            )
            # Place tile 0 only at (ty=10, tx=5, h=0) -> dx=144, dy=152; real non-black pixels live at x=160..176
            arr = np.zeros((128, 64, 2, 4), dtype=np.uint8)
            arr[:, :, :, 0] = 255  # out-of-range empty elsewhere
            arr[10, 5, 0, 0] = 0
            (assets / "maps" / "map_098.bin").write_bytes(arr.tobytes())

            occ = qc._compute_map_tile_occ_1x(98, assets)
            self.assertIsNotNone(occ)
            self.assertTrue(occ[152:167, 160:176].all())
            self.assertFalse(occ[152:167, 144:160].any())

    def test_trace_reachable_scripts_filters_foreign_event_bindings(self) -> None:
        """Cross-scene `event_set_trigger_script` must not leak foreign scripts when `allowed_event_ids` is set."""
        scripts = {
            "s_root": [
                {"op": "event_set_trigger_script", "event_id": 10, "target": "s_local"},
                {"op": "event_set_trigger_script", "event_id": 999, "target": "s_foreign"},
                {"op": "call", "target": "s_shared"},
            ],
            "s_local": [{"op": "end"}],
            "s_foreign": [{"op": "party_set_pos", "x": 2, "y": 2}],
            "s_shared": [{"op": "end"}],
        }
        unscoped = track_b_pipeline.trace_reachable_scripts(["s_root"], scripts, max_hops=3)
        self.assertIn("s_foreign", unscoped)

        scoped = track_b_pipeline.trace_reachable_scripts(
            ["s_root"], scripts, max_hops=3, allowed_event_ids={10, 11}
        )
        self.assertIn("s_local", scoped)
        self.assertIn("s_shared", scoped)
        self.assertNotIn("s_foreign", scoped)

    def test_camera_visible_mask_prunes_open_water_margin_keeps_fence_and_cutscenes(self) -> None:
        """Open-water/field maps whose BFS leaks to the border must fall back to fence + scripts + events envelope."""
        with tempfile.TemporaryDirectory() as td:
            maps_dir = Path(td)
            # Build a 64x128x2 map where outer water/grass is completely unblocked (`blk == False`),
            # and a maze obstacle fence (`0x2000`) sits only in `y = [20..70]` (pixel y = 320..1128).
            arr = np.zeros((128, 64, 2, 4), dtype=np.uint8)
            arr[20, 20:44, 0, 1] = 0x20
            arr[70, 20:44, 0, 1] = 0x20
            arr[20:71, 20, 0, 1] = 0x20
            arr[20:71, 44, 0, 1] = 0x20
            # Leave a dock gap on the south fence so BFS escapes into the open ocean/grass margin
            arr[70, 32, 0, 1] = 0x00
            (maps_dir / "map_099.bin").write_bytes(arr.tobytes())

            scenes = [{"id": 99, "map_id": 99, "event_start": 100, "event_end": 101, "script_enter": "s_enter", "script_teleport": ""}]
            events = [
                {"id": 100, "x": 1024, "y": 800, "state": 1, "vanish_time": 0, "sprite_id": 0, "trigger_mode": 0, "script_trigger": "s_ride", "script_auto": ""},
                {"id": 101, "x": 1152, "y": 900, "state": 1, "vanish_time": 0, "sprite_id": 0, "trigger_mode": 0, "script_trigger": "", "script_auto": ""},
            ]
            scripts = {
                "s_enter": [{"op": "party_set_pos", "x": 32, "y": 50}, {"op": "scene_change", "scene_id": 99}],
                "s_ride": [{"op": "ride_npc_to_normal", "args": [36, 75, 0]}],
            }
            tile_occ = np.ones((2048, 2048), dtype=bool)
            with mock.patch.object(track_b_pipeline, "MAPS_BIN", maps_dir):
                vis, _, all_pts = track_b_pipeline.compute_reachable_walkable_and_events(99, scenes, events, scripts)
                vis_mask = track_b_pipeline.compute_camera_visible_mask_1x(99, tile_occ, scenes, events, scripts)

            # Raw BFS did escape past the dock gap to the border
            self.assertGreater(len(vis), 8000)
            # Pruned mask keeps 100% of obstacle fence, event points, and scripted ride_npc_to target viewport
            self.assertTrue(vis_mask[320, 640])      # NW fence corner
            self.assertTrue(vis_mask[800, 1024])     # ev#100
            self.assertTrue(vis_mask[1200, 1152])    # ride_npc_to_normal (36, 75) -> (1152, 1200)
            # Far southern unblocked margin (`y >= 1600`) and far northern margin (`y < 100`) are pruned!
            self.assertFalse(vis_mask[1900, 1024])
            self.assertFalse(vis_mask[40, 1024])
            self.assertLess(float(vis_mask.mean()), 0.70)


if __name__ == "__main__":
    unittest.main()
