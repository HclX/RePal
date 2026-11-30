#!/usr/bin/env python3
"""Reproducible offline batch renderer for RePal HD BGM tracks (HclX/RePal_Assets#3).

Renders all `audio/midi/mus_XXX.mid` files into loudness-normalized, seamlessly
looping 44.1 kHz stereo MP3 files (`audio/bgm_hd/mus_XXX.mp3`) using FluidSynth
and a high-quality GM SoundFont (default: MuseScore_General.sf3).

Pipeline per track:
  1. Parse exact musical duration from Standard MIDI File (handling all tempo
     change meta-events accurately).
  2. Render MIDI -> 44.1 kHz 16-bit stereo WAV via FluidSynth with warm hall
     reverb tuned for Chinese Paladin orchestral/folk music.
  3. Wrap any reverb tail past the exact MIDI loop end smoothly back into the
     beginning of the track (`t = 0..tail`) with a 5 ms micro-crossfade at the
     boundary so seamless looping (`end -> 0`) has zero clicks or abrupt cutoffs.
  4. Apply two-pass EBU R128 loudness normalization via FFmpeg
     (`I=-14 LUFS`, `TP=-1.0 dBTP`, `LRA=11`) and encode to 44.1 kHz stereo MP3
     (`libmp3lame -q:a 5`, ~96-112 kbps VBR — 100% compatible with iOS Safari,
     all desktop/mobile browsers, and Rust `symphonia`).

Usage:
  python3 tools/render_hd_bgm.py                     # Render all 86 tracks
  python3 tools/render_hd_bgm.py --ids 4 5 25        # Render specific track IDs
  python3 tools/render_hd_bgm.py --soundfont /path/to/font.sf3 --jobs 8
"""

from __future__ import annotations

import argparse
import array
import concurrent.futures
import json
import os
import re
import shutil
import struct
import subprocess
import tempfile
import wave
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
ASSETS_AUDIO = REPO_ROOT.parent / "RePal_Assets" / "assets" / "audio"
DEFAULT_MIDI_DIR = ASSETS_AUDIO / "midi"
DEFAULT_OUT_DIR = ASSETS_AUDIO / "bgm_hd"

SOUNDFONT_CANDIDATES = [
    Path("/usr/share/sounds/sf3/MuseScore_General.sf3"),
    Path("/usr/share/sounds/sf3/default-GM.sf3"),
    Path("/usr/share/sounds/sf2/FluidR3_GM.sf2"),
    Path("/usr/share/sounds/sf2/MuseScore_General.sf2"),
    Path("/usr/share/sounds/sf2/default-GM.sf2"),
    Path("/usr/share/sounds/sf2/TimGM6mb.sf2"),
]

SAMPLE_RATE = 44100


def find_soundfont(explicit: Path | None) -> Path:
    if explicit is not None:
        if not explicit.exists():
            raise FileNotFoundError(f"SoundFont not found: {explicit}")
        return explicit
    for cand in SOUNDFONT_CANDIDATES:
        if cand.exists():
            return cand
    raise FileNotFoundError(
        "No GM SoundFont found. Install `musescore-general-soundfont` or `fluid-soundfont-gm`, "
        "or pass `--soundfont /path/to/file.sf3`."
    )


def parse_midi_duration_sec(midi_path: Path) -> float:
    """Parse exact SMF musical duration in seconds, accounting for all tempo changes."""
    data = midi_path.read_bytes()
    if len(data) < 14 or data[:4] != b"MThd":
        return 0.0
    _hdr_len, _fmt, ntracks, division = struct.unpack(">IHHH", data[4:14])
    if division & 0x8000:
        # SMPTE timing fallback
        return 0.0
    tpq = max(1, division)

    tempo_events: list[tuple[int, int]] = [(0, 500000)]  # (tick, us_per_quarter)
    max_note_tick = 0
    max_any_tick = 0

    pos = 8 + _hdr_len
    for _ in range(ntracks):
        if pos + 8 > len(data) or data[pos : pos + 4] != b"MTrk":
            break
        trk_len = struct.unpack(">I", data[pos + 4 : pos + 8])[0]
        trk_end = min(len(data), pos + 8 + trk_len)
        p = pos + 8
        tick = 0
        running_status = 0

        while p < trk_end:
            # Read VLQ delta time
            delta = 0
            while p < trk_end:
                b = data[p]
                p += 1
                delta = (delta << 7) | (b & 0x7F)
                if not (b & 0x80):
                    break
            tick += delta
            if p >= trk_end:
                break

            status = data[p]
            if status & 0x80:
                p += 1
                if status < 0xF0:
                    running_status = status
            else:
                status = running_status

            if status == 0xFF:
                if p >= trk_end:
                    break
                meta_type = data[p]
                p += 1
                mlen = 0
                while p < trk_end:
                    b = data[p]
                    p += 1
                    mlen = (mlen << 7) | (b & 0x7F)
                    if not (b & 0x80):
                        break
                if meta_type == 0x51 and mlen == 3 and p + 3 <= trk_end:
                    us_per_q = (data[p] << 16) | (data[p + 1] << 8) | data[p + 2]
                    tempo_events.append((tick, max(1, us_per_q)))
                elif meta_type == 0x2F:
                    if tick > max_any_tick:
                        max_any_tick = tick
                p += mlen
            elif status in (0xF0, 0xF7):
                slen = 0
                while p < trk_end:
                    b = data[p]
                    p += 1
                    slen = (slen << 7) | (b & 0x7F)
                    if not (b & 0x80):
                        break
                p += slen
            else:
                ev_type = status & 0xF0
                nbytes = 1 if ev_type in (0xC0, 0xD0) else 2
                if ev_type in (0x80, 0x90) and tick > max_note_tick:
                    max_note_tick = tick
                p += nbytes

        if tick > max_any_tick:
            max_any_tick = tick
        pos = trk_end

    end_tick = max_note_tick if max_note_tick > 0 else max_any_tick
    if end_tick <= 0:
        return 0.0

    # Sort tempo changes and integrate tick -> seconds
    tempo_events.sort(key=lambda x: x[0])
    sec = 0.0
    cur_tick = 0
    cur_tempo = 500000
    for t_tick, t_us in tempo_events:
        if t_tick >= end_tick:
            break
        if t_tick > cur_tick:
            sec += (t_tick - cur_tick) * (cur_tempo / 1_000_000.0) / tpq
            cur_tick = t_tick
        cur_tempo = t_us
    if end_tick > cur_tick:
        sec += (end_tick - cur_tick) * (cur_tempo / 1_000_000.0) / tpq
    return sec


def wrap_reverb_tail_for_loop(in_wav: Path, out_wav: Path, midi_dur_sec: float) -> float:
    """Wrap reverb decay tail past `midi_dur_sec` back into the start for seamless looping."""
    with wave.open(str(in_wav), "rb") as wf:
        nch = wf.getnchannels()
        sw = wf.getsampwidth()
        sr = wf.getframerate()
        nframes = wf.getnframes()
        raw = wf.readframes(nframes)

    if sw != 2 or nch != 2 or nframes == 0:
        shutil.copy2(in_wav, out_wav)
        return nframes / max(1, sr)

    samples = array.array("h")
    samples.frombytes(raw)

    # Target loop frame count: clamp within rendered WAV length
    if midi_dur_sec > 1.0:
        loop_frames = min(nframes, max(sr, int(round(midi_dur_sec * sr))))
    else:
        loop_frames = nframes

    # Wrap up to 2.5s of reverb decay tail back into t=0..tail (softly tapered at tail end)
    tail_frames = min(nframes - loop_frames, loop_frames, int(2.5 * sr))
    out = samples[: loop_frames * 2]

    if tail_frames > 0:
        fade_len = min(tail_frames, int(0.05 * sr))  # 50 ms tail end fade-out
        for i in range(tail_frames):
            scale = 1.0
            if i >= tail_frames - fade_len:
                scale = (tail_frames - i) / max(1, fade_len)
            src_idx = (loop_frames + i) * 2
            dst_idx = i * 2
            for ch in (0, 1):
                mixed = int(round(out[dst_idx + ch] + samples[src_idx + ch] * scale))
                if mixed > 32767:
                    mixed = 32767
                elif mixed < -32768:
                    mixed = -32768
                out[dst_idx + ch] = mixed

    # 3 ms micro-taper at exact start & end prevents any residual DC/sample click on wrap
    edge_frames = min(loop_frames // 20, int(0.003 * sr))
    for i in range(edge_frames):
        g = i / max(1, edge_frames)
        for ch in (0, 1):
            out[i * 2 + ch] = int(round(out[i * 2 + ch] * g))
            eidx = (loop_frames - 1 - i) * 2 + ch
            out[eidx] = int(round(out[eidx] * g))

    with wave.open(str(out_wav), "wb") as wf:
        wf.setnchannels(2)
        wf.setsampwidth(2)
        wf.setframerate(sr)
        wf.writeframes(out.tobytes())

    return loop_frames / sr


def encode_wav_to_mp3(
    loop_wav: Path,
    out_mp3: Path,
    target_lufs: float = -14.0,
    target_tp: float = -1.0,
    vbr_quality: int = 5,
) -> dict:
    """Apply two-pass EBU R128 loudnorm (-14 LUFS / -1 dBTP) and encode WAV -> MP3."""
    with wave.open(str(loop_wav), "rb") as wf:
        final_dur = wf.getnframes() / max(1, wf.getframerate())

    pass1 = subprocess.run(
        [
            "ffmpeg",
            "-y",
            "-i",
            str(loop_wav),
            "-af",
            f"loudnorm=I={target_lufs}:TP={target_tp}:LRA=11:print_format=json",
            "-f",
            "null",
            "-",
        ],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        text=True,
    )
    m = re.search(r"\{[^{}]*\"input_i\"[^{}]*\}", pass1.stderr, re.DOTALL)
    if m:
        stats = json.loads(m.group(0))
        in_i = stats.get("input_i", "-20.0")
        in_tp = stats.get("input_tp", "-2.0")
        in_lra = stats.get("input_lra", "7.0")
        in_thresh = stats.get("input_thresh", "-30.0")
        offset = stats.get("target_offset", "0.0")
        if str(in_i) in ("-inf", "inf", "nan"):
            af = f"loudnorm=I={target_lufs}:TP={target_tp}:LRA=11"
        else:
            af = (
                f"loudnorm=I={target_lufs}:TP={target_tp}:LRA=11:linear=true:"
                f"measured_I={in_i}:measured_TP={in_tp}:measured_LRA={in_lra}:"
                f"measured_thresh={in_thresh}:offset={offset}"
            )
    else:
        af = f"loudnorm=I={target_lufs}:TP={target_tp}:LRA=11"

    out_mp3.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        [
            "ffmpeg",
            "-y",
            "-i",
            str(loop_wav),
            "-af",
            af,
            "-ar",
            str(SAMPLE_RATE),
            "-ac",
            "2",
            "-c:a",
            "libmp3lame",
            "-q:a",
            str(vbr_quality),
            str(out_mp3),
        ],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
    )

    size_kb = out_mp3.stat().st_size / 1024.0
    return {
        "file": out_mp3.name,
        "midi_dur_s": round(final_dur, 2),
        "final_dur_s": round(final_dur, 2),
        "size_kb": round(size_kb, 1),
    }


def render_one_track(
    midi_path: Path,
    out_mp3: Path,
    soundfont: Path,
    target_lufs: float = -14.0,
    target_tp: float = -1.0,
    vbr_quality: int = 5,
) -> dict:
    """Render a single MIDI file via FluidSynth to loudness-normalized MP3."""
    midi_dur = parse_midi_duration_sec(midi_path)

    with tempfile.TemporaryDirectory(prefix="repal_bgm_") as td:
        tdir = Path(td)
        raw_wav = tdir / "raw.wav"
        loop_wav = tdir / "loop.wav"

        fs_cmd = [
            "fluidsynth",
            "-ni",
            "-F",
            str(raw_wav),
            "-r",
            str(SAMPLE_RATE),
            "-g",
            "0.65",
            "-R",
            "1",
            "-C",
            "1",
            "-o",
            "synth.reverb.room-size=0.55",
            "-o",
            "synth.reverb.damp=0.35",
            "-o",
            "synth.reverb.level=0.45",
            "-o",
            "synth.chorus.level=0.35",
            str(soundfont),
            str(midi_path),
        ]
        subprocess.run(fs_cmd, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        wrap_reverb_tail_for_loop(raw_wav, loop_wav, midi_dur)
        res = encode_wav_to_mp3(loop_wav, out_mp3, target_lufs, target_tp, vbr_quality)
        res["midi_dur_s"] = round(midi_dur, 2)
        return res


def main() -> None:
    ap = argparse.ArgumentParser(description="Batch-render RePal MIDI/DualSynth BGM tracks to HD MP3.")
    ap.add_argument("--midi-dir", type=Path, default=DEFAULT_MIDI_DIR)
    ap.add_argument(
        "--wav-dir",
        type=Path,
        default=None,
        help="Encode pre-rendered WAVs (e.g. from `cargo run --release -p pal-headless --bin render_bgm_hd`) instead of FluidSynth",
    )
    ap.add_argument("--out-dir", type=Path, default=DEFAULT_OUT_DIR)
    ap.add_argument("--soundfont", type=Path, default=None)
    ap.add_argument("--ids", type=int, nargs="*", help="Optional subset of track IDs (e.g. 4 5 25)")
    ap.add_argument("--jobs", type=int, default=max(1, min(8, os.cpu_count() or 4)))
    ap.add_argument("--lufs", type=float, default=-14.0)
    ap.add_argument("--tp", type=float, default=-1.0)
    ap.add_argument("--vbr-q", type=int, default=5, help="LAME VBR quality (5 ≈ 96-130 kbps, 6 ≈ 96-115 kbps)")
    args = ap.parse_args()

    if not shutil.which("ffmpeg"):
        raise SystemExit("Required binary `ffmpeg` not found. Install via: sudo apt-get install -y ffmpeg")

    args.out_dir.mkdir(parents=True, exist_ok=True)
    results = []

    if args.wav_dir is not None:
        wavs = sorted(args.wav_dir.glob("mus_*.wav"))
        if args.ids:
            wanted = set(args.ids)
            wavs = [p for p in wavs if int(p.stem.split("_")[1]) in wanted]
        if not wavs:
            raise SystemExit(f"No WAV files matched in {args.wav_dir}")
        print(f"Source    : Native DualSynth WAVs ({args.wav_dir})")
        print(f"Tracks    : {len(wavs)} ({wavs[0].name} .. {wavs[-1].name})")
        print(f"Output    : {args.out_dir} (44.1 kHz stereo MP3, LAME -q:a {args.vbr_q}, {args.lufs} LUFS)")
        print(f"Workers   : {args.jobs}")
        with concurrent.futures.ProcessPoolExecutor(max_workers=args.jobs) as ex:
            futs = {
                ex.submit(
                    encode_wav_to_mp3,
                    w,
                    args.out_dir / f"{w.stem}.mp3",
                    args.lufs,
                    args.tp,
                    args.vbr_q,
                ): w
                for w in wavs
            }
            for done_idx, fut in enumerate(concurrent.futures.as_completed(futs), 1):
                res = fut.result()
                results.append(res)
                if done_idx % 10 == 0 or done_idx == len(wavs):
                    print(f"  [{done_idx:2d}/{len(wavs)}] {res['file']} ({res['final_dur_s']}s, {res['size_kb']} KB)")
    else:
        if not shutil.which("fluidsynth"):
            raise SystemExit(
                "Required binary `fluidsynth` not found (or pass `--wav-dir` with native DualSynth WAVs)."
            )
        sf = find_soundfont(args.soundfont)
        midis = sorted(args.midi_dir.glob("mus_*.mid"))
        if args.ids:
            wanted = set(args.ids)
            midis = [p for p in midis if int(p.stem.split("_")[1]) in wanted]
        if not midis:
            raise SystemExit(f"No MIDI files matched in {args.midi_dir}")

        print(f"SoundFont : {sf}")
        print(f"Tracks    : {len(midis)} ({midis[0].name} .. {midis[-1].name})")
        print(f"Output    : {args.out_dir} (44.1 kHz stereo MP3, LAME -q:a {args.vbr_q}, {args.lufs} LUFS)")
        print(f"Workers   : {args.jobs}")
        with concurrent.futures.ProcessPoolExecutor(max_workers=args.jobs) as ex:
            futs = {
                ex.submit(
                    render_one_track,
                    m,
                    args.out_dir / f"{m.stem}.mp3",
                    sf,
                    args.lufs,
                    args.tp,
                    args.vbr_q,
                ): m
                for m in midis
            }
            for done_idx, fut in enumerate(concurrent.futures.as_completed(futs), 1):
                res = fut.result()
                results.append(res)
                if done_idx % 10 == 0 or done_idx == len(midis):
                    print(f"  [{done_idx:2d}/{len(midis)}] {res['file']} ({res['final_dur_s']}s, {res['size_kb']} KB)")

    results.sort(key=lambda r: r["file"])
    total_mb = sum(r["size_kb"] for r in results) / 1024.0
    avg_kb = sum(r["size_kb"] for r in results) / max(1, len(results))
    print(f"DONE: {len(results)} tracks -> {total_mb:.2f} MiB total (avg {avg_kb:.1f} KB/track)")


if __name__ == "__main__":
    main()
