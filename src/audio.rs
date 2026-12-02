//! 음원(mp3·m4a·wav 등) → 채보 → MIDI 바이트.
//!
//! 구조: 소리 읽기 → (나중에: 소리 나누기) → 나눈 소리마다 채보 → 트랙으로 합친 MIDI.
//! 만든 MIDI는 기존 MIDI 읽기(read_midi_bytes)로 넘겨서 변환·악보 화면을 그대로 쓴다.
//!
//! 모델 두 가지 (ONNX, onnxruntime.dll 을 실행 중에 불러 씀):
//! - 피아노: ByteDance "High-resolution Piano Transcription" (Kong 외 2020, Apache-2.0), 16 kHz, 10초 조각.
//! - 일반: Spotify Basic Pitch (Apache-2.0), 22.05 kHz, 2초 창.
//! 후처리는 두 원본 파이썬 코드와 같은 결과가 나오게 옮겼다.

use crate::progress::Progress;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub type Log<'a> = Option<&'a (dyn Fn(&str) + Sync)>;

pub const AUDIO_EXTS: [&str; 8] = [".mp3", ".m4a", ".aac", ".mp4", ".wav", ".flac", ".ogg", ".oga"];

pub fn is_audio_ext(ext: &str) -> bool {
    AUDIO_EXTS.contains(&ext)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AudioMode {
    /// 피아노 곡: 피아노 전용 모델 (정확, 느림)
    #[default]
    Piano,
    /// 그 밖의 악기 한 덩어리: Basic Pitch (빠름)
    General,
    /// 노래·밴드 곡, 멜로디 라인 유지: 보컬=멜로디, 나머지=화음1, 베이스=화음2 (한 사람)
    Song,
    /// 노래·밴드 곡, 원곡 악기 유지: 보컬·기타·피아노·나머지·베이스·드럼을 트랙으로 (악기별 합주)
    SongInst,
}

impl AudioMode {
    pub const ALL: [AudioMode; 4] = [AudioMode::Piano, AudioMode::Song, AudioMode::SongInst, AudioMode::General];
    pub fn label(self) -> &'static str {
        match self {
            AudioMode::Piano => "피아노 곡 (정확)",
            AudioMode::General => "일반 (빠름)",
            AudioMode::Song => "노래·밴드: 멜로디 라인 유지",
            AudioMode::SongInst => "노래·밴드: 원곡 악기 유지",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            AudioMode::Piano => "piano",
            AudioMode::General => "general",
            AudioMode::Song => "song",
            AudioMode::SongInst => "song-inst",
        }
    }
    pub fn from_key(s: &str) -> AudioMode {
        match s {
            "general" => AudioMode::General,
            "song" => AudioMode::Song,
            "song-inst" => AudioMode::SongInst,
            _ => AudioMode::Piano,
        }
    }
}

/// 채보 결과 음 하나 (초 단위)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ANote {
    pub start: f64,
    pub end: f64,
    pub pitch: u8,
    pub vel: u8,
}

/// 채보 결과 한 줄(트랙)
#[derive(Debug, Clone, Default)]
pub struct Part {
    pub name: String,
    pub program: u8,
    pub notes: Vec<ANote>,
    /// 서스테인 페달 (켜짐, 꺼짐) 초
    pub pedals: Vec<(f64, f64)>,
    /// 드럼 트랙 (10번 채널)
    pub drum: bool,
}

// ---------------------------------------------------------------- 파일 위치

/// 모델·onnxruntime 을 찾는 폴더: 실행 파일 옆 audio\ → 사용자 폴더 .mabimml-rs-audio\
pub fn model_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(p) = std::env::var_os("MABIMML_AUDIO_DIR") {
        v.push(PathBuf::from(p));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            v.push(d.join("audio"));
        }
    }
    v.push(crate::config::home().join(".mabimml-rs-audio"));
    v
}

fn find_file(name: &str) -> Option<PathBuf> {
    model_dirs().into_iter().map(|d| d.join(name)).find(|p| p.is_file())
}

pub fn missing_files(mode: AudioMode) -> Vec<&'static str> {
    let mut need = vec!["onnxruntime.dll"];
    need.push(match mode {
        AudioMode::Piano => "piano.onnx",
        AudioMode::General => "basic_pitch.onnx",
        AudioMode::Song => "htdemucs_core.onnx",
        AudioMode::SongInst => "htdemucs_6s_core.onnx",
    });
    if matches!(mode, AudioMode::Song | AudioMode::SongInst) {
        need.push("basic_pitch.onnx");
    }
    need.into_iter().filter(|n| find_file(n).is_none()).collect()
}

// ---------------------------------------------------------------- 소리 읽기

/// 파일을 읽어 [왼쪽, 오른쪽] f32 와 샘플레이트로 (모노 파일은 같은 소리 두 개)
pub fn decode_file(path: &str) -> Result<([Vec<f32>; 2], u32), String> {
    use symphonia::core::audio::SampleBuffer;
    use symphonia::core::codecs::DecoderOptions;
    use symphonia::core::errors::Error as SErr;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;

    let file = std::fs::File::open(path).map_err(|e| format!("파일을 열 수 없습니다: {}", e))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(e) = Path::new(path).extension().and_then(|e| e.to_str()) {
        hint.with_extension(e);
    }
    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
        .map_err(|e| format!("소리 파일 형식을 알 수 없습니다 ({})", e))?;
    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != symphonia::core::codecs::CODEC_TYPE_NULL)
        .ok_or("소리 트랙이 없습니다")?;
    let track_id = track.id;
    let mut sr = track.codec_params.sample_rate.unwrap_or(0);
    let mut dec = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| format!("이 소리 형식은 읽을 수 없습니다 ({}). mp3·m4a·wav·flac·ogg 를 써 주세요", e))?;
    let mut left: Vec<f32> = Vec::new();
    let mut right: Vec<f32> = Vec::new();
    let mut sbuf: Option<SampleBuffer<f32>> = None;
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SErr::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SErr::ResetRequired) => break,
            Err(e) => return Err(format!("소리 읽기 실패: {}", e)),
        };
        if packet.track_id() != track_id {
            continue;
        }
        match dec.decode(&packet) {
            Ok(buf) => {
                let spec = *buf.spec();
                if sr == 0 {
                    sr = spec.rate;
                }
                let need = buf.capacity() as u64;
                if sbuf.as_ref().map_or(true, |b| (b.capacity() as u64) < need * spec.channels.count() as u64) {
                    sbuf = Some(SampleBuffer::<f32>::new(need, spec));
                }
                let sb = sbuf.as_mut().unwrap();
                sb.copy_interleaved_ref(buf);
                let ch = spec.channels.count().max(1);
                for fr in sb.samples().chunks(ch) {
                    left.push(fr[0]);
                    right.push(if ch > 1 { fr[1] } else { fr[0] });
                }
            }
            Err(SErr::DecodeError(_)) => continue,
            Err(SErr::IoError(_)) => break,
            Err(e) => return Err(format!("소리 읽기 실패: {}", e)),
        }
    }
    if sr == 0 || left.is_empty() {
        return Err("소리가 비어 있습니다".into());
    }
    Ok(([left, right], sr))
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let y = x * x / 4.0;
    for k in 1..50 {
        term *= y / (k as f64 * k as f64);
        sum += term;
        if term < 1e-12 * sum {
            break;
        }
    }
    sum
}

/// 카이저 창 sinc 다상 리샘플러 (librosa 기본 soxr_hq 와 비슷한 품질이면 충분)
pub fn resample(x: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || x.is_empty() {
        return x.to_vec();
    }
    let g = gcd(from as u64, to as u64);
    let up = (to as u64 / g) as usize; // 위상 수
    let down = (from as u64 / g) as usize;
    let cutoff = (to as f64 / from as f64).min(1.0) * 0.97;
    const HALF: isize = 24; // 입력 쪽 반폭 (cutoff 로 늘림)
    let half = (HALF as f64 / cutoff).ceil() as isize;
    let beta = 8.6;
    let i0b = bessel_i0(beta);
    // 위상 p: 출력 시각 = 입력 기준 정수 n + p/up
    let taps = (2 * half) as usize;
    let mut table = vec![0f32; up * taps];
    for p in 0..up {
        let frac = p as f64 / up as f64;
        let mut s = 0.0;
        for j in 0..taps {
            let k = j as isize - half + 1; // 입력 오프셋: n-half+1 .. n+half
            let t = k as f64 - frac;
            let w = {
                let r = t / half as f64;
                if r.abs() >= 1.0 { 0.0 } else { bessel_i0(beta * (1.0 - r * r).sqrt()) / i0b }
            };
            let sinc = if t.abs() < 1e-12 { 1.0 } else { (std::f64::consts::PI * t * cutoff).sin() / (std::f64::consts::PI * t * cutoff) };
            let v = cutoff * sinc * w;
            table[p * taps + j] = v as f32;
            s += v;
        }
        // 직류 이득 1 로 맞춤
        if s.abs() > 1e-9 {
            for j in 0..taps {
                table[p * taps + j] /= s as f32;
            }
        }
    }
    let n_out = (x.len() as u64 * up as u64 / down as u64) as usize;
    let mut out = Vec::with_capacity(n_out);
    for m in 0..n_out {
        let pos = m * down; // up 배 시간 격자
        let n = (pos / up) as isize;
        let p = pos % up;
        let row = &table[p * taps..(p + 1) * taps];
        let mut acc = 0f32;
        let base = n - half + 1;
        if base >= 0 && (base + taps as isize) <= x.len() as isize {
            let xs = &x[base as usize..base as usize + taps];
            for j in 0..taps {
                acc += xs[j] * row[j];
            }
        } else {
            for j in 0..taps {
                let i = base + j as isize;
                if i >= 0 && (i as usize) < x.len() {
                    acc += x[i as usize] * row[j];
                }
            }
        }
        out.push(acc);
    }
    out
}

// ---------------------------------------------------------------- onnxruntime

fn ort_init() -> Result<(), String> {
    use std::sync::OnceLock;
    static INIT: OnceLock<Result<(), String>> = OnceLock::new();
    INIT.get_or_init(|| {
        let dll = find_file("onnxruntime.dll").ok_or("onnxruntime.dll 이 없습니다")?;
        ort::init_from(dll.to_string_lossy().to_string())
            .map_err(|e| format!("onnxruntime 을 불러오지 못했습니다: {}", e))?
            .with_name("mabimml-audio")
            .commit();
        Ok(())
    })
    .clone()
}

fn open_session(name: &str) -> Result<ort::session::Session, String> {
    use ort::execution_providers::CPUExecutionProvider;
    use ort::session::{builder::GraphOptimizationLevel, Session};
    ort_init()?;
    let path = find_file(name).ok_or_else(|| format!("모델 파일 {} 이 없습니다", name))?;
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let threads = (threads / 2).clamp(1, 8);
    let err = |e: &dyn std::fmt::Display| format!("모델 {} 을 열지 못했습니다: {}", name, e);
    let b = Session::builder().map_err(|e| err(&e))?;
    let b = b.with_optimization_level(GraphOptimizationLevel::Level3).map_err(|e| err(&e))?;
    let b = b.with_intra_threads(threads).map_err(|e| err(&e))?;
    let b = b.with_inter_threads(1).map_err(|e| err(&e))?;
    let mut b = b.with_execution_providers([CPUExecutionProvider::default().build()]).map_err(|e| err(&e))?;
    b.commit_from_file(&path).map_err(|e| err(&e))
}

/// 한 번 실행해서 출력 이름별 (모양, 값) 을 돌려줌
fn run(sess: &mut ort::session::Session, input_name: &str, shape: Vec<i64>, data: Vec<f32>, outs: &[&str]) -> Result<Vec<(Vec<i64>, Vec<f32>)>, String> {
    use ort::value::Tensor;
    let t = Tensor::from_array((shape, data.into_boxed_slice())).map_err(|e| e.to_string())?;
    let res = sess.run(ort::inputs![input_name => t]).map_err(|e| format!("모델 실행 실패: {}", e))?;
    let mut v = Vec::new();
    for o in outs {
        let (s, d) = res[*o].try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
        v.push((s.iter().copied().collect(), d.to_vec()));
    }
    Ok(v)
}

/// 행렬 (프레임 × 88)
#[derive(Clone)]
pub struct Mat {
    pub rows: usize,
    pub cols: usize,
    pub v: Vec<f32>,
}

impl Mat {
    fn zeros(rows: usize, cols: usize) -> Mat {
        Mat { rows, cols, v: vec![0.0; rows * cols] }
    }
    #[inline]
    fn at(&self, r: usize, c: usize) -> f32 {
        self.v[r * self.cols + c]
    }
    #[inline]
    fn set(&mut self, r: usize, c: usize, x: f32) {
        self.v[r * self.cols + c] = x;
    }
}

// ---------------------------------------------------------------- 피아노 모델

const PT_SR: u32 = 16000;
const PT_SEG: usize = 160000; // 10초
const PT_FPS: f64 = 100.0;

pub struct PianoOut {
    pub onset: Mat,
    pub offset: Mat,
    pub frame: Mat,
    pub velocity: Mat,
    pub p_offset: Vec<f32>,
    pub p_frame: Vec<f32>,
}

/// 16 kHz 모노 → 모델 출력 (파이썬 PianoTranscription.transcribe 와 같은 조각내기·잇기)
pub fn piano_infer(audio16k: &[f32], prog: Option<&Arc<Progress>>) -> Result<PianoOut, String> {
    let mut sess = open_session("piano.onnx")?;
    let len = audio16k.len();
    let padded = len.div_ceil(PT_SEG).max(1) * PT_SEG;
    let mut a = audio16k.to_vec();
    a.resize(padded, 0.0);
    let mut starts = Vec::new();
    let mut p = 0;
    while p + PT_SEG <= padded {
        starts.push(p);
        p += PT_SEG / 2;
    }
    let names = ["onset", "offset", "frame", "velocity", "p_offset", "p_frame"];
    let mut segs: Vec<Vec<(Vec<i64>, Vec<f32>)>> = Vec::new();
    for (i, &s) in starts.iter().enumerate() {
        if let Some(pr) = prog {
            pr.check().map_err(|_| "취소했습니다".to_string())?;
            pr.set(Some(i as f64 / starts.len() as f64), Some(&format!("피아노 채보 {}/{}", i + 1, starts.len())));
        }
        segs.push(run(&mut sess, "audio", vec![1, PT_SEG as i64], a[s..s + PT_SEG].to_vec(), &names)?);
    }
    // deframe: 조각마다 끝 프레임 하나 버리고 가운데 절반씩 잇기
    let deframe = |idx: usize| -> Mat {
        let (shape, _) = &segs[0][idx];
        let fr = shape[1] as usize; // 1001
        let cols = shape[2] as usize;
        let seg_frames = fr - 1; // 1000
        let n = segs.len();
        let mut out: Vec<f32> = Vec::new();
        for (k, s) in segs.iter().enumerate() {
            let d = &s[idx].1;
            let (b, e) = if n == 1 {
                (0, seg_frames + 1)
            } else if k == 0 {
                (0, seg_frames * 3 / 4)
            } else if k == n - 1 {
                (seg_frames / 4, seg_frames)
            } else {
                (seg_frames / 4, seg_frames * 3 / 4)
            };
            out.extend_from_slice(&d[b * cols..e * cols]);
        }
        let rows = out.len() / cols;
        Mat { rows, cols, v: out }
    };
    let onset = deframe(0);
    let offset = deframe(1);
    let frame = deframe(2);
    let velocity = deframe(3);
    let p_offset = deframe(4).v;
    let p_frame = deframe(5).v;
    Ok(PianoOut { onset, offset, frame, velocity, p_offset, p_frame })
}

fn binarize(x: &[f32], threshold: f32, neighbour: usize) -> (Vec<bool>, Vec<f32>) {
    let n = x.len();
    let mut b = vec![false; n];
    let mut sh = vec![0f32; n];
    if n <= 2 * neighbour {
        return (b, sh);
    }
    for i in neighbour..n - neighbour {
        if x[i] > threshold {
            let mut mono = true;
            for k in 0..neighbour {
                if x[i - k] < x[i - k - 1] || x[i + k] < x[i + k + 1] {
                    mono = false;
                }
            }
            if mono {
                b[i] = true;
                sh[i] = if x[i - 1] > x[i + 1] {
                    (x[i + 1] - x[i - 1]) / (x[i] - x[i + 1]) / 2.0
                } else {
                    (x[i + 1] - x[i - 1]) / (x[i] - x[i - 1]) / 2.0
                };
            }
        }
    }
    (b, sh)
}

fn col(m: &Mat, c: usize) -> Vec<f32> {
    (0..m.rows).map(|r| m.at(r, c)).collect()
}

/// 파이썬 truthiness 그대로: None 이거나 0 이면 거짓
#[inline]
fn truthy(x: Option<usize>) -> bool {
    matches!(x, Some(v) if v != 0)
}

pub fn piano_notes(o: &PianoOut) -> (Vec<ANote>, Vec<(f64, f64)>) {
    let (onset_th, offset_th, frame_th) = (0.3f32, 0.3f32, 0.1f32);
    let mut notes = Vec::new();
    for k in 0..o.frame.cols {
        let (on_b, on_s) = binarize(&col(&o.onset, k), onset_th, 2);
        let (off_b, off_s) = binarize(&col(&o.offset, k), offset_th, 4);
        let fr = col(&o.frame, k);
        let vel = col(&o.velocity, k);
        let n = fr.len();
        let mut tuples: Vec<(usize, usize, f32, f32, f32)> = Vec::new();
        let (mut bgn, mut fd, mut oo): (Option<usize>, Option<usize>, Option<usize>) = (None, None, None);
        for i in 0..n {
            if on_b[i] {
                if truthy(bgn) {
                    let b = bgn.unwrap();
                    let fin = i.saturating_sub(1);
                    tuples.push((b, fin, on_s[b], 0.0, vel[b]));
                    fd = None;
                    oo = None;
                }
                bgn = Some(i);
            }
            if truthy(bgn) && i > bgn.unwrap() {
                let b = bgn.unwrap();
                if fr[i] <= frame_th && !truthy(fd) {
                    fd = Some(i);
                }
                if off_b[i] && !truthy(oo) {
                    oo = Some(i);
                }
                if truthy(fd) {
                    let f = fd.unwrap();
                    let fin = match oo {
                        Some(o2) if o2 != 0 && o2 as i64 - b as i64 > f as i64 - o2 as i64 => o2,
                        _ => f,
                    };
                    tuples.push((b, fin, on_s[b], off_s[fin], vel[b]));
                    bgn = None;
                    fd = None;
                    oo = None;
                }
                if truthy(bgn) && (i - bgn.unwrap() >= 600 || i == n - 1) {
                    let b = bgn.unwrap();
                    tuples.push((b, i, on_s[b], off_s[i], vel[b]));
                    bgn = None;
                    fd = None;
                    oo = None;
                }
            }
        }
        for (b, f, bs, fs, v) in tuples {
            let s = (b as f64 + bs as f64) / PT_FPS;
            let e = (f as f64 + fs as f64) / PT_FPS;
            let vv = ((v * 128.0) as i32).clamp(1, 127) as u8;
            notes.push(ANote { start: s, end: e, pitch: (k + 21) as u8, vel: vv });
        }
    }
    notes.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap().then(a.pitch.cmp(&b.pitch)));
    // 페달
    let (poff_b, poff_s) = binarize(&o.p_offset, 0.2, 4);
    let pf = &o.p_frame;
    let mut pedals = Vec::new();
    let (mut bgn, mut fd, mut oo): (Option<usize>, Option<usize>, Option<usize>) = (None, None, None);
    for i in 1..pf.len() {
        if pf[i] >= 0.5 && pf[i] > pf[i - 1] && !truthy(bgn) {
            bgn = Some(i);
        }
        if truthy(bgn) && i > bgn.unwrap() {
            if pf[i] <= 0.5 && !truthy(fd) {
                fd = Some(i);
            }
            if poff_b[i] && !truthy(oo) {
                oo = Some(i);
            }
            if truthy(oo) {
                let fin = oo.unwrap();
                pedals.push((bgn.unwrap() as f64 / PT_FPS, (fin as f64 + poff_s[fin] as f64) / PT_FPS));
                bgn = None;
                fd = None;
                oo = None;
            }
            if truthy(fd) && i - fd.unwrap() >= 10 {
                let fin = fd.unwrap();
                pedals.push((bgn.unwrap() as f64 / PT_FPS, (fin as f64 + poff_s[fin] as f64) / PT_FPS));
                bgn = None;
                fd = None;
                oo = None;
            }
        }
    }
    pedals.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    (notes, pedals)
}

// ---------------------------------------------------------------- Basic Pitch

const BP_SR: u32 = 22050;
const BP_HOP: usize = 256;
const BP_N_SAMPLES: usize = 22050 * 2 - 256; // 43844
const BP_FRAMES: usize = 172; // ANNOT_N_FRAMES
const BP_FPS_INT: f64 = 86.0; // 22050 // 256
const BP_OVERLAP_FRAMES: usize = 30;

pub struct BpOut {
    pub note: Mat,
    pub onset: Mat,
}

pub fn bp_infer(audio22k: &[f32], prog: Option<&Arc<Progress>>) -> Result<BpOut, String> {
    let mut sess = open_session("basic_pitch.onnx")?;
    let overlap_len = BP_OVERLAP_FRAMES * BP_HOP;
    let hop = BP_N_SAMPLES - overlap_len;
    let orig_len = audio22k.len();
    let mut a = vec![0f32; overlap_len / 2];
    a.extend_from_slice(audio22k);
    let mut starts = Vec::new();
    let mut i = 0;
    while i < a.len() {
        starts.push(i);
        i += hop;
    }
    let n_olap = BP_OVERLAP_FRAMES / 2;
    let mut note_v = Vec::new();
    let mut onset_v = Vec::new();
    const BATCH: usize = 8;
    for (bi, chunk) in starts.chunks(BATCH).enumerate() {
        if let Some(pr) = prog {
            pr.check().map_err(|_| "취소했습니다".to_string())?;
            pr.set(Some((bi * BATCH) as f64 / starts.len() as f64), Some("채보 중"));
        }
        let mut data = Vec::with_capacity(chunk.len() * BP_N_SAMPLES);
        for &s in chunk {
            let e = (s + BP_N_SAMPLES).min(a.len());
            data.extend_from_slice(&a[s..e]);
            data.resize(data.len() + (BP_N_SAMPLES - (e - s)), 0.0);
        }
        let outs = run(
            &mut sess,
            "serving_default_input_2:0",
            vec![chunk.len() as i64, BP_N_SAMPLES as i64, 1],
            data,
            &["StatefulPartitionedCall:1", "StatefulPartitionedCall:2"],
        )?;
        for (dst, (shape, d)) in [&mut note_v, &mut onset_v].into_iter().zip(outs.into_iter()) {
            let (b, t, f) = (shape[0] as usize, shape[1] as usize, shape[2] as usize);
            for k in 0..b {
                for r in n_olap..t - n_olap {
                    dst.extend_from_slice(&d[(k * t + r) * f..(k * t + r + 1) * f]);
                }
            }
        }
    }
    let keep = (orig_len as f64 * (BP_FPS_INT / BP_SR as f64)).floor() as usize;
    let cols = 88;
    let rows = (note_v.len() / cols).min(keep);
    note_v.truncate(rows * cols);
    onset_v.truncate(rows * cols);
    Ok(BpOut { note: Mat { rows, cols, v: note_v }, onset: Mat { rows, cols, v: onset_v } })
}

fn bp_frame_time(i: usize) -> f64 {
    let t = i as f64 * BP_HOP as f64 / BP_SR as f64;
    let window_no = (i / BP_FRAMES) as f64;
    let window_offset = (BP_HOP as f64 / BP_SR as f64) * (BP_FRAMES as f64 - (BP_N_SAMPLES as f64 / BP_HOP as f64)) + 0.0018;
    t - window_offset * window_no
}

#[derive(Debug, Clone, Copy)]
pub struct BpParams {
    pub onset_thresh: f32,
    pub frame_thresh: f32,
    /// 최소 길이 (ms)
    pub min_note_ms: f64,
    pub min_hz: Option<f64>,
    pub max_hz: Option<f64>,
    pub melodia: bool,
}

impl Default for BpParams {
    fn default() -> Self {
        BpParams { onset_thresh: 0.5, frame_thresh: 0.3, min_note_ms: 127.70, min_hz: None, max_hz: None, melodia: true }
    }
}

fn hz_to_idx(hz: f64) -> usize {
    let midi = 12.0 * (hz / 440.0).log2() + 69.0;
    (midi - 21.0).round().max(0.0) as usize
}

pub fn bp_notes(o: &BpOut, p: &BpParams) -> Vec<ANote> {
    let mut frames = o.note.clone();
    let mut onsets = o.onset.clone();
    let (n, nf) = (frames.rows, frames.cols);
    if n < 3 {
        return vec![];
    }
    let min_len = (p.min_note_ms / 1000.0 * (BP_SR as f64 / BP_HOP as f64)).round() as usize;
    const MAX_IDX: usize = 87;
    const ENERGY_TOL: usize = 11;
    // 주파수 제한
    if let Some(h) = p.max_hz {
        let k0 = hz_to_idx(h);
        for r in 0..n {
            for c in k0.min(nf)..nf {
                onsets.set(r, c, 0.0);
                frames.set(r, c, 0.0);
            }
        }
    }
    if let Some(h) = p.min_hz {
        let k0 = hz_to_idx(h).min(nf);
        for r in 0..n {
            for c in 0..k0 {
                onsets.set(r, c, 0.0);
                frames.set(r, c, 0.0);
            }
        }
    }
    // 프레임 변화로 시작점 보태기
    {
        let mut diff = Mat::zeros(n, nf);
        let mut dmax = 0f32;
        for r in 0..n {
            for c in 0..nf {
                let cur = frames.at(r, c);
                let d1 = cur - if r >= 1 { frames.at(r - 1, c) } else { 0.0 };
                let d2 = cur - if r >= 2 { frames.at(r - 2, c) } else { 0.0 };
                let mut d = d1.min(d2);
                if d < 0.0 || r < 2 {
                    d = 0.0;
                }
                diff.set(r, c, d);
                dmax = dmax.max(d);
            }
        }
        let omax = onsets.v.iter().cloned().fold(0f32, f32::max);
        if dmax > 0.0 {
            for i in 0..onsets.v.len() {
                onsets.v[i] = onsets.v[i].max(omax * diff.v[i] / dmax);
            }
        }
    }
    // 시간축 극대값
    let mut peaks: Vec<(usize, usize)> = Vec::new();
    for r in 1..n - 1 {
        for c in 0..nf {
            let x = onsets.at(r, c);
            if x > onsets.at(r - 1, c) && x > onsets.at(r + 1, c) && x >= p.onset_thresh {
                peaks.push((r, c));
            }
        }
    }
    peaks.reverse(); // 시간 거꾸로
    let mut rem = frames.clone();
    let mut ev: Vec<(usize, usize, usize, f32)> = Vec::new();
    for (s, f) in peaks {
        if s >= n - 1 {
            continue;
        }
        let mut i = s + 1;
        let mut k = 0;
        while i < n - 1 && k < ENERGY_TOL {
            if rem.at(i, f) < p.frame_thresh { k += 1 } else { k = 0 }
            i += 1;
        }
        i -= k;
        if i - s <= min_len {
            continue;
        }
        for r in s..i {
            rem.set(r, f, 0.0);
            if f < MAX_IDX {
                rem.set(r, f + 1, 0.0);
            }
            if f > 0 {
                rem.set(r, f - 1, 0.0);
            }
        }
        let amp = (s..i).map(|r| frames.at(r, f)).sum::<f32>() / (i - s) as f32;
        ev.push((s, i, f, amp));
    }
    if p.melodia {
        loop {
            // 첫 번째 최댓값 (행 우선)
            let mut best = 0usize;
            let mut bv = f32::MIN;
            for (j, &x) in rem.v.iter().enumerate() {
                if x > bv {
                    bv = x;
                    best = j;
                }
            }
            if bv <= p.frame_thresh {
                break;
            }
            let (im, f) = (best / nf, best % nf);
            rem.set(im, f, 0.0);
            let clear = |rem: &mut Mat, i: usize| {
                rem.set(i, f, 0.0);
                if f < MAX_IDX {
                    rem.set(i, f + 1, 0.0);
                }
                if f > 0 {
                    rem.set(i, f - 1, 0.0);
                }
            };
            let mut i = im + 1;
            let mut k = 0;
            while i < n - 1 && k < ENERGY_TOL {
                if rem.at(i, f) < p.frame_thresh { k += 1 } else { k = 0 }
                clear(&mut rem, i);
                i += 1;
            }
            let i_end = i - 1 - k;
            let mut i = im as isize - 1;
            let mut k = 0;
            while i > 0 && k < ENERGY_TOL {
                if rem.at(i as usize, f) < p.frame_thresh { k += 1 } else { k = 0 }
                clear(&mut rem, i as usize);
                i -= 1;
            }
            let i_start = (i + 1 + k as isize).max(0) as usize;
            if i_end <= i_start || i_end - i_start <= min_len {
                continue;
            }
            let amp = (i_start..i_end).map(|r| frames.at(r, f)).sum::<f32>() / (i_end - i_start) as f32;
            ev.push((i_start, i_end, f, amp));
        }
    }
    let mut notes: Vec<ANote> = ev
        .into_iter()
        .map(|(s, e, f, a)| ANote {
            start: bp_frame_time(s),
            end: bp_frame_time(e),
            pitch: (f + 21) as u8,
            vel: ((127.0 * a).round() as i32).clamp(1, 127) as u8,
        })
        .collect();
    notes.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap().then(a.pitch.cmp(&b.pitch)));
    notes
}

// ---------------------------------------------------------------- MIDI 만들기

const PPQ: u32 = 480;

fn vlq(mut v: u32, out: &mut Vec<u8>) {
    let mut buf = [0u8; 5];
    let mut i = 4;
    buf[i] = (v & 0x7f) as u8;
    v >>= 7;
    while v > 0 {
        i -= 1;
        buf[i] = ((v & 0x7f) as u8) | 0x80;
        v >>= 7;
    }
    out.extend_from_slice(&buf[i..]);
}

fn track_chunk(events: &mut Vec<(u32, u8, Vec<u8>)>) -> Vec<u8> {
    events.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    let mut body = Vec::new();
    let mut last = 0u32;
    for (t, _, data) in events.iter() {
        vlq(t - last, &mut body);
        body.extend_from_slice(data);
        last = *t;
    }
    body.extend_from_slice(&[0x00, 0xFF, 0x2F, 0x00]);
    let mut c = b"MTrk".to_vec();
    c.extend_from_slice(&(body.len() as u32).to_be_bytes());
    c.extend(body);
    c
}

/// 트랙들을 SMF 1형식 바이트로 (템포 120 고정, 1초 = 960틱)
pub fn parts_to_smf(parts: &[Part], bpm: f64) -> Vec<u8> {
    let tick = |s: f64| -> u32 { (s.max(0.0) * bpm / 60.0 * PPQ as f64).round() as u32 };
    let mut out = b"MThd".to_vec();
    out.extend_from_slice(&6u32.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&((parts.len() + 1) as u16).to_be_bytes());
    out.extend_from_slice(&(PPQ as u16).to_be_bytes());
    let us = (60_000_000.0 / bpm) as u32;
    let mut t0 = vec![
        (0u32, 0u8, vec![0xFF, 0x51, 0x03, (us >> 16) as u8, (us >> 8) as u8, us as u8]),
        (0u32, 0u8, vec![0xFF, 0x58, 0x04, 4, 2, 24, 8]),
    ];
    out.extend(track_chunk(&mut t0));
    for (i, p) in parts.iter().enumerate() {
        let ch = if p.drum { 9u8 } else { (if i >= 9 { i + 1 } else { i }) as u8 & 0x0f }; // 드럼만 10번
        let mut ev: Vec<(u32, u8, Vec<u8>)> = Vec::new();
        let mut name = vec![0xFF, 0x03];
        let nb = p.name.as_bytes();
        name.push(nb.len().min(127) as u8);
        name.extend_from_slice(&nb[..nb.len().min(127)]);
        ev.push((0, 0, name));
        ev.push((0, 1, vec![0xC0 | ch, p.program & 0x7f]));
        for n in &p.notes {
            let s = tick(n.start);
            let e = tick(n.end).max(s + 1);
            ev.push((s, 3, vec![0x90 | ch, n.pitch & 0x7f, n.vel.clamp(1, 127)]));
            ev.push((e, 2, vec![0x80 | ch, n.pitch & 0x7f, 0]));
        }
        for &(a, b) in &p.pedals {
            ev.push((tick(a), 1, vec![0xB0 | ch, 64, 127]));
            ev.push((tick(b), 1, vec![0xB0 | ch, 64, 0]));
        }
        out.extend(track_chunk(&mut ev));
    }
    out
}

// ---------------------------------------------------------------- 전체

/// 음원 파일 → 채보한 트랙들과 (노래 곡이면) 드럼 타격 시점 (초, 세기)
pub fn transcribe_parts(path: &str, mode: AudioMode, prog: Option<&Arc<Progress>>, log: Log) -> Result<(Vec<Part>, Vec<(f64, f64)>), String> {
    let miss = missing_files(mode);
    if !miss.is_empty() {
        return Err(format!(
            "음원 채보에 필요한 파일이 없습니다: {}\n다음 폴더 중 한 곳에 넣어 주세요:\n{}",
            miss.join(", "),
            model_dirs().iter().map(|d| d.to_string_lossy().to_string()).collect::<Vec<_>>().join("\n")
        ));
    }
    let say = |m: &str| {
        if let Some(l) = log {
            l(m);
        }
    };
    say("소리 파일 읽는 중");
    let (lr, sr) = decode_file(path)?;
    let pcm: Vec<f32> = lr[0].iter().zip(lr[1].iter()).map(|(a, b)| (a + b) * 0.5).collect();
    let secs = pcm.len() as f64 / sr as f64;
    say(&format!("소리 {:.0}초 읽음, 채보 준비 중", secs));
    if let Some(p) = prog {
        let per_sec = match mode {
            AudioMode::Piano => 0.35,
            AudioMode::General => 0.03,
            AudioMode::Song => 1.0,
            AudioMode::SongInst => 0.7,
        };
        p.stage(0, Some((secs * per_sec).max(1.0)), "");
    }
    match mode {
        AudioMode::Piano => {
            let a = resample(&pcm, sr, PT_SR);
            let out = piano_infer(&a, prog)?;
            let (notes, pedals) = piano_notes(&out);
            Ok((vec![Part { name: "Piano".into(), program: 0, notes, pedals, drum: false }], vec![]))
        }
        AudioMode::General => {
            let a = resample(&pcm, sr, BP_SR);
            let out = bp_infer(&a, prog)?;
            let notes = bp_notes(&out, &BpParams::default());
            Ok((vec![Part { name: "Audio".into(), program: 0, notes, pedals: vec![], drum: false }], vec![]))
        }
        AudioMode::Song => song_parts(&lr, sr, false, prog, log),
        AudioMode::SongInst => song_parts(&lr, sr, true, prog, log),
    }
}

pub fn transcribe_to_smf(path: &str, mode: AudioMode, prog: Option<&Arc<Progress>>, log: Log) -> Result<Vec<u8>, String> {
    let (mut parts, drum_onsets) = transcribe_parts(path, mode, prog, log)?;
    let n: usize = parts.iter().map(|p| p.notes.len()).sum();
    if n == 0 {
        return Err("음을 하나도 찾지 못했습니다. 다른 채보 방식을 골라 보세요".into());
    }
    if let Some(l) = log {
        l(&format!("음 {}개 찾음", n));
    }
    // 빠르기 찾기: 노래 곡은 드럼, 나머지는 음 시작점
    let onsets = if drum_onsets.len() >= 16 { drum_onsets } else { note_onsets(&parts) };
    let bpm = match fit_tempo(&onsets) {
        Some((bpm, phase, score)) => {
            let bpm_r = bpm.round().clamp(40.0, 240.0);
            let p4 = 60.0 / bpm;
            let shift = p4 - phase; // 첫 박 앞에 여유를 두고 박을 박 자리에
            let scale = bpm / bpm_r;
            for p in parts.iter_mut() {
                for n in p.notes.iter_mut() {
                    n.start = (n.start + shift) * scale;
                    n.end = (n.end + shift) * scale;
                }
                for pd in p.pedals.iter_mut() {
                    pd.0 = (pd.0 + shift) * scale;
                    pd.1 = (pd.1 + shift) * scale;
                }
            }
            if let Some(l) = log {
                l(&format!("빠르기 {} 로 맞춤 (맞음 정도 {:.2})", bpm_r, score));
            }
            bpm_r
        }
        None => 120.0,
    };
    let smf = parts_to_smf(&parts, bpm);
    // 시험용: 채보한 MIDI 그대로 저장
    if let Some(p) = std::env::var_os("MABIMML_AUDIO_DUMP") {
        let _ = std::fs::write(p, &smf);
    }
    Ok(smf)
}

// ---------------------------------------------------------------- 노래·밴드 곡

/// 겹치는 음 가운데 가장 높은(top) 또는 낮은 음만 남겨 한 줄로
pub fn skyline(mut notes: Vec<ANote>, top: bool) -> Vec<ANote> {
    notes.sort_by(|a, b| {
        a.start.partial_cmp(&b.start).unwrap().then(if top { b.pitch.cmp(&a.pitch) } else { a.pitch.cmp(&b.pitch) })
    });
    let mut out: Vec<ANote> = Vec::new();
    for n in notes {
        if let Some(prev) = out.last_mut() {
            if n.start < prev.end - 0.03 {
                let better = if top { n.pitch > prev.pitch } else { n.pitch < prev.pitch };
                if better {
                    prev.end = n.start;
                    if prev.end - prev.start < 0.06 {
                        out.pop();
                    }
                    out.push(n);
                }
                continue;
            }
        }
        out.push(n);
    }
    out.into_iter().filter(|n| n.end - n.start >= 0.08).collect()
}

fn song_parts(lr: &[Vec<f32>; 2], sr: u32, keep_instruments: bool, prog: Option<&Arc<Progress>>, log: Log) -> Result<(Vec<Part>, Vec<(f64, f64)>), String> {
    let say = |m: &str| {
        if let Some(l) = log {
            l(m);
        }
    };
    say(if keep_instruments { "소리 나누기 준비 중 (보컬·기타·피아노·베이스·드럼·나머지)" } else { "소리 나누기 준비 중 (보컬·베이스·나머지)" });
    let st: [Vec<f32>; 2] = [resample(&lr[0], sr, crate::audio_sep::SR), resample(&lr[1], sr, crate::audio_sep::SR)];
    let mut sess = open_session(if keep_instruments { "htdemucs_6s_core.onnx" } else { "htdemucs_core.onnx" })?;
    let stems = crate::audio_sep::separate(&mut sess, &st, prog)?;
    drop(sess);
    if let Some(d) = std::env::var_os("MABIMML_AUDIO_STEMS") {
        // 시험용: 나눈 소리 저장 (32비트 실수 wav 대신 원시 f32 모노)
        for (i, name) in crate::audio_sep::SOURCES6.iter().enumerate().take(stems.len()) {
            let mono: Vec<u8> = stems[i][0].iter().zip(stems[i][1].iter()).flat_map(|(a, b)| ((a + b) * 0.5).to_le_bytes()).collect();
            let _ = std::fs::write(Path::new(&d).join(format!("{}.f32", name)), mono);
        }
    }
    // (이름, 소리 번호, 악기, 한 줄로, 설정). 이름은 합주의 악기 고르기(instrument_for_track)가 읽는다
    let vocal = BpParams { onset_thresh: 0.4, frame_thresh: 0.3, min_note_ms: 80.0, min_hz: Some(90.0), max_hz: Some(1100.0), melodia: true };
    let poly = BpParams { min_note_ms: 100.0, ..BpParams::default() };
    let bass = BpParams { min_note_ms: 100.0, max_hz: Some(400.0), ..BpParams::default() };
    let plan: Vec<(&str, usize, u8, Option<bool>, BpParams)> = if keep_instruments && stems.len() >= 6 {
        vec![
            ("Vocal (flute)", 3, 73, Some(true), vocal),
            ("Guitar", 4, 25, None, poly),
            ("Piano", 5, 0, None, poly),
            ("Other (strings)", 2, 48, None, poly),
            ("Bass", 1, 33, Some(false), bass),
        ]
    } else {
        vec![("Vocal", 3, 73, Some(true), vocal), ("Other", 2, 0, None, poly), ("Bass", 1, 33, Some(false), bass)]
    };
    let n_plan = plan.len();
    let mut parts = Vec::new();
    for (k, (name, si, program, mono, params)) in plan.iter().enumerate() {
        if let Some(p) = prog {
            p.check().map_err(|_| "취소했습니다".to_string())?;
            p.set(Some(0.97), Some(&format!("{} 채보 중 ({}/{})", name, k + 1, n_plan)));
        }
        let m: Vec<f32> = stems[*si][0].iter().zip(stems[*si][1].iter()).map(|(a, b)| (a + b) * 0.5).collect();
        let a = resample(&m, crate::audio_sep::SR, BP_SR);
        let out = bp_infer(&a, None)?;
        let mut notes = bp_notes(&out, params);
        if let Some(top) = mono {
            notes = skyline(notes, *top);
        }
        say(&format!("{}: 음 {}개", name, notes.len()));
        // 거의 비어 있는 소리(예: 기타 없는 곡의 기타)는 빼기
        if keep_instruments && notes.len() < 8 {
            continue;
        }
        parts.push(Part { name: name.to_string(), program: *program, notes, pedals: vec![], drum: false });
    }
    let dm: Vec<f32> = stems[0][0].iter().zip(stems[0][1].iter()).map(|(a, b)| (a + b) * 0.5).collect();
    let hits = drum_hits(&resample(&dm, crate::audio_sep::SR, 22050), 22050);
    if keep_instruments && hits.len() >= 16 {
        let notes: Vec<ANote> = hits
            .iter()
            .map(|&(t, w, n)| ANote { start: t, end: t + 0.1, pitch: n, vel: (40.0 + 87.0 * w).round().clamp(1.0, 127.0) as u8 })
            .collect();
        say(&format!("Drums: 타격 {}개", notes.len()));
        parts.push(Part { name: "Drums".into(), program: 0, notes, pedals: vec![], drum: true });
    }
    let drums = hits.into_iter().map(|h| (h.0, h.1)).collect();
    Ok((parts, drums))
}

// ---------------------------------------------------------------- 빠르기 찾기

/// 소리의 타격 시점 (스펙트럼 증가량 극대값) → (초, 세기 0~1)
pub fn drum_onsets(x: &[f32], sr: u32) -> Vec<(f64, f64)> {
    drum_hits(x, sr).into_iter().map(|h| (h.0, h.1)).collect()
}

/// 드럼 타격 → (초, 세기, GM 드럼 번호: 36 킥 / 38 스네어 / 42 하이햇)
pub fn drum_hits(x: &[f32], sr: u32) -> Vec<(f64, f64, u8)> {
    const N: usize = 2048;
    const H: usize = 256;
    if x.len() < N * 4 {
        return vec![];
    }
    let mut planner = realfft::RealFftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(N);
    let win: Vec<f32> = (0..N).map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / N as f32).cos()).collect();
    let mut buf = fft.make_input_vec();
    let mut spec = fft.make_output_vec();
    let frames = (x.len() - N) / H + 1;
    let mut prev: Vec<f32> = vec![0.0; N / 2 + 1];
    let mut env = vec![0f32; frames];
    let mut bands = vec![[0f32; 3]; frames];
    let hz_per_bin = sr as f32 / N as f32;
    for f in 0..frames {
        for k in 0..N {
            buf[k] = x[f * H + k] * win[k];
        }
        fft.process(&mut buf, &mut spec).unwrap();
        let mut flux = 0f32;
        for (k, c) in spec.iter().enumerate() {
            let m = (1.0 + 100.0 * c.norm()).ln();
            if f > 0 {
                flux += (m - prev[k]).max(0.0);
            }
            let hz = k as f32 * hz_per_bin;
            let e = c.norm_sqr();
            let b = if hz < 150.0 { 0 } else if hz < 5000.0 { 1 } else { 2 };
            bands[f][b] += e;
            prev[k] = m;
        }
        env[f] = flux;
    }
    let mut sorted = env.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let delta = sorted[sorted.len() * 6 / 10] * 0.5;
    let emax = sorted.last().copied().unwrap_or(1.0).max(1e-9);
    let mut out = Vec::new();
    let mut last: isize = -100;
    for i in 3..frames.saturating_sub(10) {
        let v = env[i];
        let lo = i.saturating_sub(3);
        if (lo..=i + 3).any(|j| env[j] > v) {
            continue;
        }
        let a0 = i.saturating_sub(10);
        let avg = env[a0..=i + 10].iter().sum::<f32>() / (i + 10 - a0 + 1) as f32;
        if v < avg + delta || (i as isize - last) <= 4 {
            continue;
        }
        last = i as isize;
        // 소리 갈래: 시작 직후 두 프레임의 대역 에너지 (높은 대역은 작게 나오므로 가중)
        let mut be = [0f32; 3];
        for j in i..(i + 3).min(frames) {
            for b in 0..3 {
                be[b] += bands[j][b];
            }
        }
        let (lo, mid, hi) = (be[0], be[1], be[2] * 4.0);
        let note = if lo > mid && lo > hi { 36 } else if hi > mid { 42 } else { 38 };
        out.push((i as f64 * H as f64 / sr as f64, (v / emax) as f64, note));
    }
    out
}

/// 음 시작점 (20ms 안의 여러 음은 하나로) → (초, 세기)
pub fn note_onsets(parts: &[Part]) -> Vec<(f64, f64)> {
    let mut v: Vec<(f64, f64)> = parts.iter().flat_map(|p| p.notes.iter().map(|n| (n.start, n.vel as f64 / 127.0))).collect();
    v.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    let mut out: Vec<(f64, f64)> = Vec::new();
    for x in v {
        if out.last().is_some_and(|l| x.0 - l.0 <= 0.02) {
            continue;
        }
        out.push(x);
    }
    out
}

/// 타격 시점이 16·8·4분음표 격자에 가장 잘 맞는 빠르기 (70~190) → (BPM, 첫 박 위치 초, 맞음 정도)
pub fn fit_tempo(on: &[(f64, f64)]) -> Option<(f64, f64, f64)> {
    if on.len() < 16 {
        return None;
    }
    let wsum: f64 = on.iter().map(|o| o.1).sum();
    if wsum <= 0.0 {
        return None;
    }
    let tau = 2.0 * std::f64::consts::PI;
    let z = |period: f64| -> (f64, f64) {
        let (mut re, mut im) = (0.0, 0.0);
        for &(t, w) in on {
            let a = tau * t / period;
            re += w * a.cos();
            im += w * a.sin();
        }
        (re / wsum, im / wsum)
    };
    let score = |bpm: f64| -> (f64, f64, f64) {
        let p = 60.0 / bpm;
        let z4 = z(p);
        let z8 = z(p / 2.0);
        let z16 = z(p / 4.0);
        let m = |c: (f64, f64)| (c.0 * c.0 + c.1 * c.1).sqrt();
        (m(z16) + 0.7 * m(z8) + 0.5 * m(z4), z4.0, z4.1)
    };
    // 거칠게 훑고 가장 좋은 곳 주변을 촘촘히
    let mut best = (0.0, 120.0);
    let mut b = 70.0;
    while b <= 190.0 {
        let s = score(b).0;
        if s > best.0 {
            best = (s, b);
        }
        b += 0.1;
    }
    let mut b = best.1 - 0.1;
    while b <= best.1 + 0.1 {
        let s = score(b).0;
        if s > best.0 {
            best = (s, b);
        }
        b += 0.005;
    }
    let mut bpm = best.1;
    // 두 배로 잡히기 쉬우니, 절반 빠르기도 거의 같게 맞으면 절반으로
    if bpm / 2.0 >= 70.0 && score(bpm / 2.0).0 >= 0.9 * best.0 {
        bpm /= 2.0;
    }
    let (s, re, im) = score(bpm);
    let p4 = 60.0 / bpm;
    let phase = (im.atan2(re) / tau * p4).rem_euclid(p4);
    Some((bpm, phase, s))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_keeps_sine() {
        let sr = 44100;
        let x: Vec<f32> = (0..sr).map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / sr as f32).sin()).collect();
        let y = resample(&x, sr, 16000);
        assert_eq!(y.len(), 16000);
        // 가운데 부분이 같은 사인과 거의 같아야
        let mut err = 0f32;
        for (i, &v) in y.iter().enumerate().skip(1000).take(10000) {
            let want = (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 16000.0).sin();
            err = err.max((v - want).abs());
        }
        assert!(err < 0.02, "err {}", err);
    }

    #[test]
    fn smf_roundtrip() {
        let p = Part {
            name: "Piano".into(),
            program: 0,
            notes: vec![ANote { start: 0.5, end: 1.0, pitch: 60, vel: 80 }, ANote { start: 1.0, end: 2.0, pitch: 64, vel: 70 }],
            pedals: vec![],
            drum: false,
        };
        let smf = parts_to_smf(&[p], 120.0);
        let song = crate::midi_io::read_midi_bytes(&smf, false, false).unwrap();
        let n: usize = song.tracks.iter().map(|t| t.notes.len()).sum();
        assert_eq!(n, 2);
    }

    #[test]
    fn binarize_peak() {
        let x = [0.0, 0.1, 0.2, 0.5, 0.9, 0.6, 0.3, 0.1, 0.0, 0.0];
        let (b, _) = binarize(&x, 0.3, 2);
        assert!(b[4]);
        assert_eq!(b.iter().filter(|v| **v).count(), 1);
    }
}
