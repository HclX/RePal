//! Native desktop stereo audio engine: mixes `pal_core::synth::DualSynth` BGM with
//! decoded local PCM WAV sound effects (`assets/audio/sfx/sfx_XXX.wav`).
//!
//! Output playback uses `cpal` on macOS/Windows by default and on Linux with `--features audio`.

use pal_core::synth::DualSynth;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};

#[allow(dead_code)]
struct SfxVoice {
    samples: Arc<Vec<f32>>,
    pos: f64,
    step: f64,
}

/// Decoded HD BGM channel, stored as 16-bit PCM (half the memory of f32; the source MP3s are 16-bit).
type Pcm16 = Arc<Vec<i16>>;

/// Decoded HD BGM tracks kept in memory: the current one plus one more for back-and-forth scene
/// changes (a decoded track is ~5-20 MB even as i16; caching 6 f32 tracks cost up to ~200 MB).
const HD_BGM_CACHE_TRACKS: usize = 2;

#[allow(dead_code)]
struct HdBgmStream {
    left: Pcm16,
    right: Pcm16,
    pos: f64,
    step: f64,
    looped: bool,
}

pub struct AudioMixer {
    pub synth: DualSynth,
    pub sample_rate: u32,
    pub music_enabled: bool,
    pub sfx_enabled: bool,
    pub paused: bool,
    hd_bgm: Option<HdBgmStream>,
    voices: Vec<SfxVoice>,
    scratch_l: Vec<f32>,
    scratch_r: Vec<f32>,
}

impl AudioMixer {
    pub fn new(sample_rate: u32, hd_mode: bool) -> Self {
        let mut synth = DualSynth::new(sample_rate);
        synth.hd_mode = hd_mode;
        synth.master_volume = 0.72;
        Self {
            synth,
            sample_rate,
            music_enabled: true,
            sfx_enabled: true,
            paused: false,
            hd_bgm: None,
            voices: Vec::new(),
            scratch_l: vec![0.0f32; 2048],
            scratch_r: vec![0.0f32; 2048],
        }
    }

    #[allow(dead_code)]
    pub fn render_interleaved_stereo(&mut self, out: &mut [f32]) {
        if self.paused {
            out.fill(0.0);
            return;
        }
        let frames = out.len() / 2;
        if frames == 0 {
            return;
        }
        if self.scratch_l.len() < frames {
            self.scratch_l.resize(frames, 0.0);
            self.scratch_r.resize(frames, 0.0);
        }
        let l = &mut self.scratch_l[..frames];
        let r = &mut self.scratch_r[..frames];
        l.fill(0.0);
        r.fill(0.0);
        if self.music_enabled {
            if self.synth.hd_mode {
                if let Some(bgm) = self.hd_bgm.as_mut() {
                    let len = bgm.left.len().min(bgm.right.len());
                    if len > 0 {
                        let len_f = len as f64;
                        let vol = 0.85f32;
                        for i in 0..frames {
                            if bgm.pos >= len_f {
                                if bgm.looped {
                                    bgm.pos %= len_f;
                                } else {
                                    break;
                                }
                            }
                            let idx = bgm.pos as usize;
                            let next = if idx + 1 < len {
                                idx + 1
                            } else if bgm.looped {
                                0
                            } else {
                                idx
                            };
                            let frac = (bgm.pos - idx as f64) as f32;
                            let k = vol * (1.0 / 32768.0);
                            let (l0, l1) = (bgm.left[idx] as f32, bgm.left[next] as f32);
                            let (r0, r1) = (bgm.right[idx] as f32, bgm.right[next] as f32);
                            l[i] = (l0 + (l1 - l0) * frac) * k;
                            r[i] = (r0 + (r1 - r0) * frac) * k;
                            bgm.pos += bgm.step;
                        }
                    }
                } else {
                    self.synth.render_stereo(l, r);
                }
            } else {
                self.synth.render_stereo(l, r);
            }
        }
        if self.sfx_enabled && !self.voices.is_empty() {
            for i in 0..frames {
                let mut sfx_sum = 0.0f32;
                for v in &mut self.voices {
                    let idx = v.pos as usize;
                    if idx < v.samples.len() {
                        sfx_sum += v.samples[idx];
                        v.pos += v.step;
                    }
                }
                let s = (sfx_sum * 0.85).clamp(-1.0, 1.0);
                l[i] = (l[i] + s).clamp(-1.0, 1.0);
                r[i] = (r[i] + s).clamp(-1.0, 1.0);
            }
            self.voices.retain(|v| (v.pos as usize) < v.samples.len());
        }
        for i in 0..frames {
            out[i * 2] = l[i];
            out[i * 2 + 1] = r[i];
        }
    }
}

struct BgmDecodeRequest {
    track_id: i32,
    ext: &'static str,
    bytes: Vec<u8>,
    from_vfs: bool,
}

struct BgmDecodeResult {
    track_id: i32,
    from_vfs: bool,
    decoded: Option<(u32, Pcm16, Pcm16)>,
}

pub struct NativeAudio {
    assets_root: PathBuf,
    mixer: Arc<Mutex<AudioMixer>>,
    midi_cache: HashMap<i32, Vec<u8>>,
    hd_bgm_cache: HashMap<i32, (u32, Pcm16, Pcm16)>,
    hd_bgm_order: Vec<i32>,
    hd_bgm_missing: HashSet<i32>,
    bgm_req_tx: mpsc::Sender<BgmDecodeRequest>,
    bgm_res_rx: mpsc::Receiver<BgmDecodeResult>,
    pending_bgm_decode: HashSet<i32>,
    sfx_cache: HashMap<i32, (u32, Arc<Vec<f32>>)>,
    current_track: i32,
    current_loop: bool,
    #[cfg(any(feature = "audio", target_os = "macos", target_os = "windows"))]
    _stream: Option<cpal::Stream>,
}

impl NativeAudio {
    pub fn new(assets_root: PathBuf, hd_mode: bool) -> Self {
        #[cfg(any(feature = "audio", target_os = "macos", target_os = "windows"))]
        let (sample_rate, mixer, stream) = start_cpal_stream(hd_mode);
        #[cfg(not(any(feature = "audio", target_os = "macos", target_os = "windows")))]
        let (sample_rate, mixer) = (
            44100u32,
            Arc::new(Mutex::new(AudioMixer::new(44100, hd_mode))),
        );
        let _ = sample_rate;
        let (bgm_req_tx, bgm_req_rx) = mpsc::channel::<BgmDecodeRequest>();
        let (bgm_res_tx, bgm_res_rx) = mpsc::channel::<BgmDecodeResult>();
        let _ = std::thread::Builder::new()
            .name("repal-bgm-decode".to_string())
            .spawn(move || {
                while let Ok(req) = bgm_req_rx.recv() {
                    let decoded =
                        decode_compressed_stereo(&req.bytes, req.ext).map(|(sr, l, r)| {
                            let al = Arc::new(to_pcm16(&l));
                            let ar = Arc::new(to_pcm16(&r));
                            (sr, al, ar)
                        });
                    if bgm_res_tx
                        .send(BgmDecodeResult {
                            track_id: req.track_id,
                            from_vfs: req.from_vfs,
                            decoded,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });
        Self {
            assets_root,
            mixer,
            midi_cache: HashMap::new(),
            hd_bgm_cache: HashMap::new(),
            hd_bgm_order: Vec::new(),
            hd_bgm_missing: HashSet::new(),
            bgm_req_tx,
            bgm_res_rx,
            pending_bgm_decode: HashSet::new(),
            sfx_cache: HashMap::new(),
            current_track: 0,
            current_loop: true,
            #[cfg(any(feature = "audio", target_os = "macos", target_os = "windows"))]
            _stream: stream,
        }
    }

    pub fn set_hd_mode(&mut self, hd: bool) {
        self.poll_async_bgm();
        if let Ok(mut m) = self.mixer.lock() {
            m.synth.hd_mode = hd;
            if !hd {
                // Switching to 1995 Retro mode: ensure OPL2 MIDI is active for current track.
                if self.current_track > 0 {
                    if let Some(bytes) = self.midi_cache.get(&self.current_track) {
                        let _ = m.synth.load_midi(bytes, self.current_loop);
                    }
                }
            } else if self.current_track > 0 {
                if let Some((sr, left, right)) = self.hd_bgm_cache.get(&self.current_track) {
                    let step = (*sr as f64 / m.sample_rate.max(1) as f64).max(0.05);
                    m.hd_bgm = Some(HdBgmStream {
                        left: left.clone(),
                        right: right.clone(),
                        pos: 0.0,
                        step,
                        looped: self.current_loop,
                    });
                    m.synth.stop();
                }
            }
        }
    }

    pub fn set_paused(&mut self, paused: bool) {
        if let Ok(mut m) = self.mixer.lock() {
            m.paused = paused;
        }
    }

    pub fn toggle_music(&mut self) -> bool {
        if let Ok(mut m) = self.mixer.lock() {
            m.music_enabled = !m.music_enabled;
            return m.music_enabled;
        }
        false
    }

    pub fn toggle_sfx(&mut self) -> bool {
        if let Ok(mut m) = self.mixer.lock() {
            m.sfx_enabled = !m.sfx_enabled;
            return m.sfx_enabled;
        }
        false
    }

    #[allow(dead_code)]
    pub fn play_music(&mut self, track_id: i32, looped: bool) {
        self.play_music_vfs(track_id, looped, None);
    }

    fn touch_hd_bgm_order(&mut self, track_id: i32) {
        if let Some(pos) = self.hd_bgm_order.iter().position(|&id| id == track_id) {
            self.hd_bgm_order.remove(pos);
        }
        self.hd_bgm_order.push(track_id);
    }

    fn insert_hd_bgm_cache(&mut self, track_id: i32, sr: u32, left: Pcm16, right: Pcm16) {
        if self.hd_bgm_cache.contains_key(&track_id) {
            self.touch_hd_bgm_order(track_id);
            self.hd_bgm_cache.insert(track_id, (sr, left, right));
            return;
        }
        while self.hd_bgm_cache.len() >= HD_BGM_CACHE_TRACKS {
            let Some(old_id) = self.hd_bgm_order.first().copied() else {
                self.hd_bgm_cache.clear();
                break;
            };
            self.hd_bgm_order.remove(0);
            if old_id == self.current_track && !self.hd_bgm_order.is_empty() {
                self.hd_bgm_order.push(old_id);
                let victim = self.hd_bgm_order.remove(0);
                self.hd_bgm_cache.remove(&victim);
            } else {
                self.hd_bgm_cache.remove(&old_id);
            }
        }
        self.hd_bgm_order.push(track_id);
        self.hd_bgm_cache.insert(track_id, (sr, left, right));
    }

    /// Drain completed background HD BGM decodes into `hd_bgm_cache`, and if the completed track
    /// is still the active track in HD mode, seamlessly switch from MIDI fallback to HD PCM.
    pub fn poll_async_bgm(&mut self) {
        while let Ok(res) = self.bgm_res_rx.try_recv() {
            self.pending_bgm_decode.remove(&res.track_id);
            let Some((sr, left, right)) = res.decoded else {
                if !res.from_vfs {
                    self.hd_bgm_missing.insert(res.track_id);
                }
                continue;
            };
            self.insert_hd_bgm_cache(res.track_id, sr, left.clone(), right.clone());
            if res.track_id == self.current_track {
                if let Ok(mut m) = self.mixer.lock() {
                    if m.synth.hd_mode {
                        let step = (sr as f64 / m.sample_rate.max(1) as f64).max(0.05);
                        m.hd_bgm = Some(HdBgmStream {
                            left,
                            right,
                            pos: 0.0,
                            step,
                            looped: self.current_loop,
                        });
                        m.synth.stop();
                    }
                }
            }
        }
    }

    /// Return cached HD BGM immediately on hit; on miss, read the compressed `.mp3`/`.ogg` bytes
    /// and dispatch decoding to the persistent background worker thread so the UI never freezes.
    fn lookup_or_queue_hd_bgm(
        &mut self,
        track_id: i32,
        vfs: Option<&mut pal_runtime::pack_vfs::OverlayVfs>,
    ) -> Option<(u32, Pcm16, Pcm16)> {
        if let Some(entry) = self.hd_bgm_cache.get(&track_id).cloned() {
            self.touch_hd_bgm_order(track_id);
            return Some(entry);
        }
        if self.hd_bgm_missing.contains(&track_id) || self.pending_bgm_decode.contains(&track_id) {
            return None;
        }
        let mut vfs_opt = vfs;
        let has_vfs = vfs_opt.is_some();
        for ext in ["mp3", "ogg"] {
            let key = format!("audio/bgm_hd/mus_{:03}.{ext}", track_id);
            let raw = if let Some(v) = vfs_opt.as_deref_mut() {
                v.read_bytes(&key).ok()
            } else {
                fs::read(self.assets_root.join(&key)).ok()
            };
            if let Some(bytes) = raw {
                if self
                    .bgm_req_tx
                    .send(BgmDecodeRequest {
                        track_id,
                        ext,
                        bytes,
                        from_vfs: has_vfs,
                    })
                    .is_ok()
                {
                    self.pending_bgm_decode.insert(track_id);
                }
                return None;
            }
        }
        // Only permanently mark missing for loose-file mode; in VFS pack mode a chapter pack
        // containing this track may be mounted moments later by `ensure_scene_packs`.
        if !has_vfs {
            self.hd_bgm_missing.insert(track_id);
        }
        None
    }

    pub fn play_music_vfs(
        &mut self,
        track_id: i32,
        looped: bool,
        mut vfs: Option<&mut pal_runtime::pack_vfs::OverlayVfs>,
    ) {
        self.poll_async_bgm();
        if track_id <= 0 {
            self.stop_music();
            return;
        }
        if self.current_track == track_id && self.current_loop == looped {
            return;
        }
        let hd_mode = self
            .mixer
            .lock()
            .map(|m| m.synth.hd_mode)
            .unwrap_or(true);

        // Pre-cache MIDI bytes so instant [F2] HD <-> 1995 OPL2 toggling always works,
        // and so MIDI plays immediately as a zero-stutter fallback while HD BGM decodes async.
        let midi_bytes = if let Some(b) = self.midi_cache.get(&track_id) {
            Some(b.clone())
        } else {
            let key = format!("audio/midi/mus_{:03}.mid", track_id);
            let loaded = if let Some(v) = vfs.as_deref_mut() {
                v.read_bytes(&key).ok()
            } else {
                fs::read(self.assets_root.join(&key)).ok()
            };
            if let Some(b) = loaded {
                self.midi_cache.insert(track_id, b.clone());
                Some(b)
            } else {
                None
            }
        };

        // Hybrid HD BGM (#3): prefer pre-rendered `audio/bgm_hd/mus_XXX.{mp3,ogg}` when in HD mode.
        // On cache miss, decode runs asynchronously on the background thread while MIDI plays.
        let hd_entry = if hd_mode {
            self.lookup_or_queue_hd_bgm(track_id, vfs)
        } else {
            None
        };
        let async_pending = self.pending_bgm_decode.contains(&track_id);

        if let Ok(mut m) = self.mixer.lock() {
            if let Some((sr, left, right)) = hd_entry {
                let step = (sr as f64 / m.sample_rate.max(1) as f64).max(0.05);
                m.hd_bgm = Some(HdBgmStream {
                    left,
                    right,
                    pos: 0.0,
                    step,
                    looped,
                });
                m.synth.stop();
                self.current_track = track_id;
                self.current_loop = looped;
                return;
            }
            m.hd_bgm = None;
            if let Some(bytes) = midi_bytes {
                if m.synth.load_midi(&bytes, looped) {
                    self.current_track = track_id;
                    self.current_loop = looped;
                } else if async_pending {
                    self.current_track = track_id;
                    self.current_loop = looped;
                }
            } else if async_pending {
                m.synth.stop();
                self.current_track = track_id;
                self.current_loop = looped;
            }
        }
    }

    pub fn stop_music(&mut self) {
        self.current_track = 0;
        if let Ok(mut m) = self.mixer.lock() {
            m.hd_bgm = None;
            m.synth.stop();
        }
    }

    #[allow(dead_code)]
    pub fn play_sfx(&mut self, sfx_id: i32) {
        self.play_sfx_vfs(sfx_id, None);
    }

    pub fn play_sfx_vfs(
        &mut self,
        sfx_id: i32,
        vfs: Option<&mut pal_runtime::pack_vfs::OverlayVfs>,
    ) {
        if sfx_id <= 0 {
            return;
        }
        let cached = if let Some(entry) = self.sfx_cache.get(&sfx_id) {
            Some(entry.clone())
        } else {
            let key = format!("audio/sfx/sfx_{:03}.wav", sfx_id);
            let parsed = if let Some(v) = vfs {
                v.read_bytes(&key).ok().and_then(|b| parse_wav_mono(&b))
            } else {
                load_wav_mono(&self.assets_root.join(&key))
            };
            parsed.map(|(sr, pcm)| {
                let arc = Arc::new(pcm);
                self.sfx_cache.insert(sfx_id, (sr, arc.clone()));
                (sr, arc)
            })
        };
        if let Some((src_rate, samples)) = cached {
            if let Ok(mut m) = self.mixer.lock() {
                if !m.sfx_enabled {
                    return;
                }
                let step = (src_rate as f64 / m.sample_rate.max(1) as f64).max(0.05);
                if m.voices.len() >= 16 {
                    m.voices.remove(0);
                }
                m.voices.push(SfxVoice {
                    samples,
                    pos: 0.0,
                    step,
                });
            }
        }
    }
}

/// Decode a pre-rendered compressed HD BGM file (`.mp3` or `.ogg` Vorbis) into stereo `f32` PCM
/// via pure-Rust `symphonia` (zero native C dependencies).
/// f32 samples in [-1, 1] -> 16-bit PCM (clamped).
fn to_pcm16(x: &[f32]) -> Vec<i16> {
    x.iter().map(|&v| (v.clamp(-1.0, 1.0) * 32767.0).round() as i16).collect()
}

pub fn decode_compressed_stereo(bytes: &[u8], ext: &str) -> Option<(u32, Vec<f32>, Vec<f32>)> {
    use symphonia::core::audio::SampleBuffer;
    use symphonia::core::codecs::DecoderOptions;
    use symphonia::core::errors::Error as SymphoniaError;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;

    let mut hint = Hint::new();
    if !ext.is_empty() {
        hint.with_extension(ext);
    }
    let mss = MediaSourceStream::new(Box::new(Cursor::new(bytes.to_vec())), Default::default());
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .ok()?;
    let mut format = probed.format;
    let track = format.default_track()?;
    let track_id = track.id;
    let sample_rate = track.codec_params.sample_rate.unwrap_or(44100).max(1000);
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .ok()?;

    let mut left = Vec::new();
    let mut right = Vec::new();
    let mut sample_buf: Option<SampleBuffer<f32>> = None;

    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphoniaError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                break;
            }
            Err(_) => break,
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(_) => break,
        };
        let spec = *decoded.spec();
        let ch = spec.channels.count().max(1);
        let frames = decoded.frames();
        if frames == 0 {
            continue;
        }
        let buf = sample_buf.get_or_insert_with(|| {
            SampleBuffer::<f32>::new(decoded.capacity() as u64, spec)
        });
        buf.copy_interleaved_ref(decoded);
        let samples = buf.samples();
        left.reserve(frames);
        right.reserve(frames);
        if ch == 1 {
            for &s in samples {
                left.push(s);
                right.push(s);
            }
        } else {
            for frame in samples.chunks_exact(ch) {
                left.push(frame[0]);
                right.push(frame[1]);
            }
        }
    }
    if left.is_empty() {
        None
    } else {
        Some((sample_rate, left, right))
    }
}

/// Minimal zero-dependency PCM WAV reader (8-bit unsigned or 16-bit signed, mono/stereo -> mono f32).
pub fn parse_wav_mono(bytes: &[u8]) -> Option<(u32, Vec<f32>)> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut pos = 12usize;
    let mut channels = 1u16;
    let mut sample_rate = 22050u32;
    let mut bits_per_sample = 8u16;
    let mut data_slice: Option<&[u8]> = None;

    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        pos += 8;
        let end = pos.saturating_add(size).min(bytes.len());
        if id == b"fmt " && end - pos >= 16 {
            let fmt_tag = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]);
            if fmt_tag != 1 {
                return None;
            }
            channels = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]).max(1);
            sample_rate = u32::from_le_bytes([
                bytes[pos + 4],
                bytes[pos + 5],
                bytes[pos + 6],
                bytes[pos + 7],
            ])
            .max(1000);
            bits_per_sample = u16::from_le_bytes([bytes[pos + 14], bytes[pos + 15]]);
        } else if id == b"data" {
            data_slice = Some(&bytes[pos..end]);
            break;
        }
        pos = end.saturating_add(size & 1);
    }

    let raw = data_slice?;
    let ch = channels as usize;
    let mut out = Vec::new();
    match bits_per_sample {
        8 => {
            for frame in raw.chunks_exact(ch) {
                let mut sum = 0.0f32;
                for &b in frame {
                    sum += (b as f32 - 128.0) / 128.0;
                }
                out.push(sum / ch as f32);
            }
        }
        16 => {
            for frame in raw.chunks_exact(ch * 2) {
                let mut sum = 0.0f32;
                for c in 0..ch {
                    let s = i16::from_le_bytes([frame[c * 2], frame[c * 2 + 1]]);
                    sum += s as f32 / 32768.0;
                }
                out.push(sum / ch as f32);
            }
        }
        _ => return None,
    }
    Some((sample_rate, out))
}

fn load_wav_mono(path: &Path) -> Option<(u32, Vec<f32>)> {
    let bytes = fs::read(path).ok()?;
    parse_wav_mono(&bytes)
}

#[cfg(any(feature = "audio", target_os = "macos", target_os = "windows"))]
fn start_cpal_stream(hd_mode: bool) -> (u32, Arc<Mutex<AudioMixer>>, Option<cpal::Stream>) {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    let host = cpal::default_host();
    let Some(device) = host.default_output_device() else {
        let mixer = Arc::new(Mutex::new(AudioMixer::new(44100, hd_mode)));
        return (44100, mixer, None);
    };
    let Ok(default_cfg) = device.default_output_config() else {
        let mixer = Arc::new(Mutex::new(AudioMixer::new(44100, hd_mode)));
        return (44100, mixer, None);
    };
    let sample_rate = default_cfg.sample_rate().0;
    let channels = default_cfg.channels() as usize;
    let sample_format = default_cfg.sample_format();
    let stream_cfg: cpal::StreamConfig = default_cfg.into();
    let mixer = Arc::new(Mutex::new(AudioMixer::new(sample_rate, hd_mode)));
    let mixer_cb = mixer.clone();

    // Non-blocking try_lock on the real-time audio thread (#267): never stall the audio callback
    // waiting for main-thread MIDI/SFX mutations; emit silence on rare lock contention instead.
    let render_into_stereo = |mixer_cb: &Arc<Mutex<AudioMixer>>, stereo: &mut [f32]| {
        if let Ok(mut m) = mixer_cb.try_lock() {
            m.render_interleaved_stereo(stereo);
        } else {
            stereo.fill(0.0);
        }
    };

    let err_cb = |err| eprintln!("[pal-desktop] audio stream error: {err}");
    let stream = match sample_format {
        cpal::SampleFormat::F32 => {
            let mut stereo = vec![0.0f32; 4096];
            device
                .build_output_stream(
                    &stream_cfg,
                    move |data: &mut [f32], _| {
                        if channels == 2 {
                            render_into_stereo(&mixer_cb, data);
                        } else {
                            let frames = data.len() / channels.max(1);
                            if stereo.len() < frames * 2 {
                                stereo.resize(frames * 2, 0.0);
                            }
                            let st = &mut stereo[..frames * 2];
                            render_into_stereo(&mixer_cb, st);
                            for f in 0..frames {
                                let mono = 0.5 * (st[f * 2] + st[f * 2 + 1]);
                                for c in 0..channels {
                                    data[f * channels + c] = if channels == 1 {
                                        mono
                                    } else if c < 2 {
                                        st[f * 2 + c]
                                    } else {
                                        0.0
                                    };
                                }
                            }
                        }
                    },
                    err_cb,
                    None,
                )
                .ok()
        }
        cpal::SampleFormat::I16 => {
            let mut stereo = vec![0.0f32; 4096];
            device
                .build_output_stream(
                    &stream_cfg,
                    move |data: &mut [i16], _| {
                        let frames = data.len() / channels.max(1);
                        if stereo.len() < frames * 2 {
                            stereo.resize(frames * 2, 0.0);
                        }
                        let st = &mut stereo[..frames * 2];
                        render_into_stereo(&mixer_cb, st);
                        for f in 0..frames {
                            let mono = 0.5 * (st[f * 2] + st[f * 2 + 1]);
                            for c in 0..channels {
                                let s = if channels == 1 {
                                    mono
                                } else if c < 2 {
                                    st[f * 2 + c]
                                } else {
                                    0.0
                                };
                                data[f * channels + c] =
                                    (s.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16;
                            }
                        }
                    },
                    err_cb,
                    None,
                )
                .ok()
        }
        cpal::SampleFormat::U16 => {
            let mut stereo = vec![0.0f32; 4096];
            device
                .build_output_stream(
                    &stream_cfg,
                    move |data: &mut [u16], _| {
                        let frames = data.len() / channels.max(1);
                        if stereo.len() < frames * 2 {
                            stereo.resize(frames * 2, 0.0);
                        }
                        let st = &mut stereo[..frames * 2];
                        render_into_stereo(&mixer_cb, st);
                        for f in 0..frames {
                            let mono = 0.5 * (st[f * 2] + st[f * 2 + 1]);
                            for c in 0..channels {
                                let s = if channels == 1 {
                                    mono
                                } else if c < 2 {
                                    st[f * 2 + c]
                                } else {
                                    0.0
                                };
                                data[f * channels + c] =
                                    ((s.clamp(-1.0, 1.0) * 0.5 + 0.5) * u16::MAX as f32).round()
                                        as u16;
                            }
                        }
                    },
                    err_cb,
                    None,
                )
                .ok()
        }
        other => {
            eprintln!("[pal-desktop] unsupported audio sample format: {other:?}");
            None
        }
    };
    if let Some(s) = &stream {
        let _ = s.play();
    }
    (sample_rate, mixer, stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_8bit_and_mixer_render() {
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36u32 + 4).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&22050u32.to_le_bytes());
        wav.extend_from_slice(&22050u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&8u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&4u32.to_le_bytes());
        wav.extend_from_slice(&[128, 255, 0, 128]);
        let (sr, pcm) = parse_wav_mono(&wav).expect("valid 8-bit wav");
        assert_eq!(sr, 22050);
        assert_eq!(pcm.len(), 4);
        assert!(pcm[1] > 0.9);
        assert!(pcm[2] < -0.9);

        let mut mixer = AudioMixer::new(44100, true);
        let mut out = vec![0.0f32; 256];
        mixer.render_interleaved_stereo(&mut out);
        assert_eq!(out.len(), 256);
    }

    #[test]
    fn hd_bgm_stream_loops_and_respects_hd_toggle() {
        let mut mixer = AudioMixer::new(44100, true);
        mixer.hd_bgm = Some(HdBgmStream {
            left: Arc::new(vec![16384i16; 4]),
            right: Arc::new(vec![-16384i16; 4]),
            pos: 0.0,
            step: 1.0,
            looped: true,
        });
        let mut out = vec![0.0f32; 16]; // 8 stereo frames (>4, tests wrap-around loop)
        mixer.render_interleaved_stereo(&mut out);
        assert!(out[0] > 0.4 && out[1] < -0.4);
        assert!(out[14] > 0.4 && out[15] < -0.4);

        // Switching to 1995 Retro mode bypasses hd_bgm (silencing it when no MIDI is loaded)
        mixer.synth.hd_mode = false;
        out.fill(0.0);
        mixer.render_interleaved_stereo(&mut out);
        assert_eq!(out[0], 0.0);

        // Pausing silences all output without discarding active HD BGM position
        mixer.synth.hd_mode = true;
        mixer.paused = true;
        out.fill(1.0);
        mixer.render_interleaved_stereo(&mut out);
        assert!(out.iter().all(|&s| s == 0.0));
        mixer.paused = false;
        mixer.render_interleaved_stereo(&mut out);
        assert!(out[0] > 0.4 && out[1] < -0.4);
    }

    #[test]
    fn decode_real_hd_bgm_mp3_if_present() {
        let p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../site/assets/audio/bgm_hd/mus_004.mp3");
        let Ok(bytes) = std::fs::read(&p) else {
            return; // skip in public CI without assets
        };
        let (sr, left, right) = decode_compressed_stereo(&bytes, "mp3")
            .expect("symphonia must decode real pre-rendered HD BGM mus_004.mp3");
        assert_eq!(sr, 44100);
        assert_eq!(left.len(), right.len());
        assert!(left.len() > 44100 * 10, "title track must be >10s, got {} samples", left.len());
        let peak = left.iter().chain(right.iter()).fold(0.0f32, |m, &x| m.max(x.abs()));
        assert!(peak > 0.05 && peak <= 1.05, "unexpected peak amplitude: {peak}");
    }

    /// Build a minimal valid silent MPEG-1 Layer III (44.1 kHz, 128 kbps, stereo) MP3 byte stream.
    fn synthetic_silent_mp3(frames: usize) -> Vec<u8> {
        const FRAME_LEN: usize = 417; // floor(144 * 128_000 / 44_100)
        let mut out = Vec::with_capacity(frames * FRAME_LEN);
        for _ in 0..frames {
            out.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
            out.resize(out.len() + FRAME_LEN - 4, 0u8);
        }
        out
    }

    #[test]
    fn async_hd_bgm_decode_is_non_blocking_and_populates_cache() {
        let root = std::env::temp_dir().join(format!("repal_async_bgm_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let bgm_dir = root.join("audio/bgm_hd");
        fs::create_dir_all(&bgm_dir).unwrap();

        let mp3 = synthetic_silent_mp3(4);
        assert!(
            decode_compressed_stereo(&mp3, "mp3").is_some(),
            "synthetic MP3 test fixture must decode"
        );
        fs::write(bgm_dir.join("mus_001.mp3"), &mp3).unwrap();
        fs::write(bgm_dir.join("mus_002.mp3"), &mp3).unwrap();
        fs::write(bgm_dir.join("mus_003.mp3"), &mp3).unwrap();

        let mut audio = NativeAudio::new(root.clone(), true);
        audio.play_music_vfs(1, true, None);
        // Must return immediately without synchronously populating hd_bgm_cache.
        assert!(audio.pending_bgm_decode.contains(&1));
        assert!(!audio.hd_bgm_cache.contains_key(&1));
        assert_eq!(audio.current_track, 1);

        // Wait for background worker to finish and poll into cache + active mixer.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !audio.hd_bgm_cache.contains_key(&1) {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for async HD BGM decode"
            );
            audio.poll_async_bgm();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!audio.pending_bgm_decode.contains(&1));
        assert!(audio.mixer.lock().unwrap().hd_bgm.is_some());

        // Decode two more tracks and verify HD_BGM_CACHE_TRACKS eviction cap is honored.
        for id in [2, 3] {
            audio.play_music_vfs(id, true, None);
            let dl = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !audio.hd_bgm_cache.contains_key(&id) {
                assert!(std::time::Instant::now() < dl);
                audio.poll_async_bgm();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        assert!(audio.hd_bgm_cache.len() <= HD_BGM_CACHE_TRACKS);
        assert!(audio.hd_bgm_cache.contains_key(&3));

        let _ = fs::remove_dir_all(&root);
    }
}
