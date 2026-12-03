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
    /// 고품질(서버): 채보 서버의 SheetSage2 로 멜로디·코드 리드시트
    Server,
    /// 밴드 곡 고품질 합주: 멜로디·코드는 서버, 베이스·드럼은 내 PC(SCNet)에서 나눠 악기별 합주로
    ServerBand,
    /// OST 고품질: 멜로디·코드는 서버, 서버 멜로디가 빈 곳은 내 PC 의 선율 악기(나머지·피아노 갈래)에서,
    /// 반주는 원곡 반주 악기 채보음, 베이스·드럼은 내 PC
    ServerOst,
    /// 리듬게임곡 고품질: 밴드 곡 고품질 합주 + Beat This! 박·마디에 맞추기(절반 빠르기 고침) + 신스 리드도 멜로디로
    ServerRhythm,
    /// 독주용 (자동): 한 사람 악보(멜로디·화음·베이스), 피아노 독주면 피아노 곡(내 PC).
    /// 서버가 안 되면 내 PC 노래 방식으로 (audio_auto.rs)
    Auto,
    /// 합주용 (자동): 서버 결과로 밴드 곡 / 리듬게임곡 / OST / 피아노 곡(내 PC) 중 알아서 골라 악기별 합주로.
    /// 서버가 안 되면 내 PC 원곡 악기 유지 방식으로 (audio_auto.rs)
    AutoInst,
}

impl AudioMode {
    pub const ALL: [AudioMode; 10] = [
        AudioMode::Auto,
        AudioMode::AutoInst,
        AudioMode::Piano,
        AudioMode::Song,
        AudioMode::SongInst,
        AudioMode::Server,
        AudioMode::ServerBand,
        AudioMode::ServerOst,
        AudioMode::ServerRhythm,
        AudioMode::General,
    ];
    /// 독주용/합주용만 고르는 자동 방식
    pub fn is_auto(self) -> bool {
        matches!(self, AudioMode::Auto | AudioMode::AutoInst)
    }
    /// 채보 서버를 쓰는 방식 (하루 횟수에 셈)
    pub fn uses_server(self) -> bool {
        matches!(self, AudioMode::Server | AudioMode::ServerBand | AudioMode::ServerOst | AudioMode::ServerRhythm | AudioMode::Auto | AudioMode::AutoInst)
    }
    pub fn label(self) -> &'static str {
        match self {
            AudioMode::Piano => "피아노 곡 (정확)",
            AudioMode::General => "일반 (빠름)",
            AudioMode::Song => "노래·밴드: 멜로디 라인 유지",
            AudioMode::SongInst => "노래·밴드: 원곡 악기 유지",
            AudioMode::Server => "고품질 (서버)",
            AudioMode::ServerBand => "밴드 곡 고품질 합주 (서버 + 내 PC)",
            AudioMode::ServerOst => "OST 고품질 (서버 + 내 PC)",
            AudioMode::ServerRhythm => "리듬게임곡 고품질 (서버 + 내 PC)",
            AudioMode::Auto => "독주용 (자동)",
            AudioMode::AutoInst => "합주용 (자동)",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            AudioMode::Piano => "piano",
            AudioMode::General => "general",
            AudioMode::Song => "song",
            AudioMode::SongInst => "song-inst",
            AudioMode::Server => "server",
            AudioMode::ServerBand => "server-band",
            AudioMode::ServerOst => "server-ost",
            AudioMode::ServerRhythm => "server-rhythm",
            AudioMode::Auto => "auto",
            AudioMode::AutoInst => "auto-inst",
        }
    }
    pub fn from_key(s: &str) -> AudioMode {
        match s {
            "general" => AudioMode::General,
            "song" => AudioMode::Song,
            "song-inst" => AudioMode::SongInst,
            "server" => AudioMode::Server,
            "server-band" => AudioMode::ServerBand,
            "server-ost" => AudioMode::ServerOst,
            "server-rhythm" => AudioMode::ServerRhythm,
            "auto" | "auto-vocal" => AudioMode::Auto,
            "auto-inst" => AudioMode::AutoInst,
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

/// 앱의 '설정 → 음원 채보 모델 출처·라이선스' 에 보여 주는 글 (처음 쓸 때 받는 파일들)
pub const MODEL_CREDITS: &str = "음원 채보 기능은 아래 모델·도구를 처음 쓸 때 받아 씁니다 (%USERPROFILE%\\.mabimml-rs-audio).\n\n\
• 피아노 채보: ByteDance High-resolution Piano Transcription (Qiuqiang Kong 외, 2020). 체크포인트 Zenodo 4034264, CC BY 4.0. ONNX로 변환함.\n\
• 일반 채보·반주: Spotify Basic Pitch (ICASSP 2022), Apache License 2.0.\n\
• 소리 나누기(멜로디 라인 유지·밴드 곡 고품질의 베이스·드럼): SCNet (Tong 외, ICASSP 2024), 가중치 MIT. ONNX: audiojs.\n\
• 소리 나누기(원곡 악기 유지): Demucs v4 htdemucs_6s (Meta). 코드 MIT, 가중치는 원 저장소 안내를 따름(비상업 이용). 신경망 부분만 ONNX로 내보냄.\n\
• 노래 음높이: CREPE tiny (Kim 외, 2018), torchcrepe 가중치, MIT. ONNX로 변환함.\n\
• 박·마디: Beat This! 소형 (CPJKU, ISMIR 2024), MIT. ONNX: beat-this-rs (MIT).\n\
• 실행기: Microsoft ONNX Runtime 1.24 (MIT), Visual C++ 재배포 런타임.\n\
• 유튜브 받기: yt-dlp (Unlicense), 처음 쓸 때 공식 GitHub에서 받음.\n\
• 고품질(서버) 중간 품질·고품질: MuScriptor medium·large (Kyutai × Mirelo, 2026, 코드 MIT, 가중치 CC BY-NC 4.0) + 노래 곡 멜로디는 SheetSage2 (m-a-p, CC BY-NC 4.0) + MERT-v2 (CC BY-NC 4.0). 채보 서버에서 실행. 보낸 음원과 결과는 전달 뒤 서버에서 지움.\n\n\
이 앱은 무료·비상업 프로그램입니다. 각 모델의 저작권은 원 저작자에게 있습니다.";

/// (파일 이름, 바이트 수)
const MODEL_SIZES: [(&str, u64); 13] = [
    ("scnet.int8.onnx", 12_900_277),
    ("mel_spectrogram.onnx", 270_742),
    ("beat_this_small.onnx", 10_555_592),
    ("onnxruntime.dll", 23_850_016),
    ("msvcp140.dll", 553_552),
    ("msvcp140_1.dll", 35_488),
    ("vcruntime140.dll", 123_472),
    ("vcruntime140_1.dll", 47_264),
    ("basic_pitch.onnx", 230_444),
    ("crepe_tiny.onnx", 1_963_195),
    ("piano.onnx", 154_206_657),
    ("htdemucs_core.onnx", 174_264_717),
    ("htdemucs_6s_core.onnx", 114_560_299),
];

fn need_files(mode: AudioMode) -> Vec<&'static str> {
    let mut v = vec!["onnxruntime.dll", "msvcp140.dll", "msvcp140_1.dll", "vcruntime140.dll", "vcruntime140_1.dll"];
    match mode {
        AudioMode::Piano => v.push("piano.onnx"),
        AudioMode::General => v.push("basic_pitch.onnx"),
        AudioMode::Song => v.extend(["scnet.int8.onnx", "basic_pitch.onnx", "crepe_tiny.onnx"]),
        AudioMode::SongInst => v.extend(["htdemucs_6s_core.onnx", "basic_pitch.onnx", "crepe_tiny.onnx"]),
        AudioMode::ServerBand | AudioMode::ServerOst | AudioMode::ServerRhythm => v.extend(["htdemucs_6s_core.onnx", "basic_pitch.onnx"]),
        AudioMode::Server | AudioMode::Auto | AudioMode::AutoInst => return vec![],
    }
    v
}

/// 있으면 쓰고, 못 받아도 채보는 되는 보조 파일 (박·마디 찾기)
const OPTIONAL_FILES: [&str; 2] = ["mel_spectrogram.onnx", "beat_this_small.onnx"];

/// 모델은 채보 서버(57 PC)에서 받는다: GET {서버}/api/v1/models/{파일명}, 헤더 X-Sha256 로 확인
fn model_url(name: &str) -> String {
    // 시험용: MABIMML_MODELS_URL 로 받는 곳 바꾸기
    if let Ok(base) = std::env::var("MABIMML_MODELS_URL") {
        return format!("{}{}", base, name);
    }
    format!("{}/api/v1/models/{}", crate::audio_server::server_url(), name)
}
fn download_one(agent: &ureq::Agent, dir: &Path, name: &str, prog: Option<&Arc<Progress>>, done: u64, total: u64) -> Result<u64, String> {
    let size = MODEL_SIZES.iter().find(|m| m.0 == name).map(|m| m.1).unwrap_or(0);
    // 서버를 다시 켜는 중(502·503)이면 몇 초 뒤 다시 받는다
    let url = model_url(name);
    let resp = crate::audio_server::call_retry(|| agent.get(&url).call(), prog, true).map_err(|e| format!("{} 을 받지 못했습니다 ({})", name, e))?;
    let want_sha = resp.header("X-Sha256").map(|s| s.trim().to_lowercase());
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    let tmp = dir.join(format!("{}.part", name));
    let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
    let mut r = resp.into_reader();
    let mut buf = vec![0u8; 1 << 16];
    let mut got: u64 = 0;
    loop {
        use std::io::{Read, Write};
        if prog.is_some_and(|p| p.is_cancelled()) {
            drop(f);
            let _ = std::fs::remove_file(&tmp);
            return Err("취소했습니다".into());
        }
        let k = match r.read(&mut buf) {
            Ok(k) => k,
            Err(e) => {
                drop(f);
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("{} 받는 중 끊김: {}", name, e));
            }
        };
        if k == 0 {
            break;
        }
        if let Err(e) = f.write_all(&buf[..k]) {
            drop(f);
            let _ = std::fs::remove_file(&tmp);
            return Err(e.to_string());
        }
        hasher.update(&buf[..k]);
        got += k as u64;
        if let Some(p) = prog {
            if total > 0 {
                p.set(Some((done + got) as f64 / total as f64), Some(&format!("모델 받는 중 {}/{}MB", (done + got) / 1_000_000, total / 1_000_000)));
            }
        }
    }
    drop(f);
    if size > 0 && got != size {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{} 크기가 맞지 않습니다 ({} / {}). 다시 시도해 주세요", name, got, size));
    }
    if let Some(w) = want_sha {
        let h: String = hasher.finalize().iter().map(|b| format!("{:02x}", b)).collect();
        if !w.is_empty() && h != w {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("{} 확인값이 맞지 않습니다. 다시 시도해 주세요", name));
        }
    }
    let dst = dir.join(name);
    let _ = std::fs::remove_file(&dst);
    std::fs::rename(&tmp, &dst).map_err(|e| e.to_string())?;
    Ok(got)
}

/// 없는 파일을 받아 둔다 (처음 한 번). 꼭 필요한 파일을 못 받으면 넣을 폴더와 파일을 알려 주고,
/// 보조 파일(박 찾기)은 못 받아도 건너뛴다
pub fn ensure_files(mode: AudioMode, prog: Option<&Arc<Progress>>, log: Log) -> Result<(), String> {
    let req: Vec<&str> = missing_files(mode);
    // 박 찾기 모델은 모든 방식에서 받아 둔다 (서버 박이 흔들릴 때 고침). 고품질(서버)는 실행기도 여기서 (못 받아도 채보는 됨)
    let opt_names: Vec<&str> = if mode == AudioMode::Server {
        vec!["onnxruntime.dll", "msvcp140.dll", "msvcp140_1.dll", "vcruntime140.dll", "vcruntime140_1.dll", "mel_spectrogram.onnx", "beat_this_small.onnx"]
    } else {
        OPTIONAL_FILES.to_vec()
    };
    let opt: Vec<&str> = opt_names.into_iter().filter(|n| find_file(n).is_none()).collect();
    if req.is_empty() && opt.is_empty() {
        return Ok(());
    }
    let size = |n: &str| MODEL_SIZES.iter().find(|m| m.0 == n).map(|m| m.1).unwrap_or(0);
    let total: u64 = req.iter().chain(opt.iter()).map(|n| size(n)).sum();
    let say = |m: &str| {
        if let Some(l) = log {
            l(m);
        }
    };
    say(&format!("음원 기능 처음 준비: 필요한 파일 {}개 받는 중 (약 {}MB, 한 번만)", req.len() + opt.len(), total / 1_000_000));
    let dir = crate::config::home().join(".mabimml-rs-audio");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // 읽기가 멎으면 60초 뒤 끊음 (선택 파일 하나가 채보 시작을 오래 막지 않게)
    let mut b = ureq::AgentBuilder::new().timeout_connect(std::time::Duration::from_secs(20)).timeout_read(std::time::Duration::from_secs(60)).user_agent("MabiMML");
    if let Ok(t) = native_tls::TlsConnector::new() {
        b = b.tls_connector(Arc::new(t));
    }
    let agent = b.build();
    let mut done: u64 = 0;
    for name in &req {
        match download_one(&agent, &dir, name, prog, done, total) {
            Ok(n) => done += n,
            Err(e) if e == "취소했습니다" => return Err(e),
            Err(e) => {
                let still: Vec<&str> = missing_files(mode);
                return Err(format!(
                    "{}\n\n음원 채보에 필요한 파일을 자동으로 받지 못했습니다. 아래 파일을 받아\n{}\n폴더에 넣은 뒤 다시 해 보세요:\n{}",
                    e,
                    dir.display(),
                    still.join(", ")
                ));
            }
        }
    }
    for name in &opt {
        match download_one(&agent, &dir, name, prog, done, total) {
            Ok(n) => done += n,
            Err(e) if e == "취소했습니다" => return Err(e),
            Err(e) => {
                say(&format!("{} — 박·마디 찾기는 건너뜁니다", e));
                // 실행기를 못 받았으면 남은 박 파일도 쓸 수 없으니 그만 받음
                if name.ends_with(".dll") {
                    break;
                }
            }
        }
    }
    Ok(())
}
pub fn missing_files(mode: AudioMode) -> Vec<&'static str> {
    if matches!(mode, AudioMode::Server | AudioMode::Auto | AudioMode::AutoInst) {
        return vec![];
    }
    let mut need = vec!["onnxruntime.dll"];
    need.push(match mode {
        AudioMode::Piano => "piano.onnx",
        AudioMode::General => "basic_pitch.onnx",
        AudioMode::Song => "scnet.int8.onnx",
        AudioMode::SongInst | AudioMode::ServerBand | AudioMode::ServerOst | AudioMode::ServerRhythm => "htdemucs_6s_core.onnx",
        AudioMode::Server | AudioMode::Auto | AudioMode::AutoInst => unreachable!(),
    });
    if matches!(mode, AudioMode::Song | AudioMode::SongInst | AudioMode::ServerBand | AudioMode::ServerOst | AudioMode::ServerRhythm) {
        need.push("basic_pitch.onnx");
    }
    need.extend(need_files(mode));
    need.sort();
    need.dedup();
    need.into_iter().filter(|n| find_file(n).is_none()).collect()
}

// ---------------------------------------------------------------- 소리 읽기

/// 파일을 읽어 [왼쪽, 오른쪽] f32 와 샘플레이트로 (모노 파일은 같은 소리 두 개)
/// 파일 머리의 정보로 곡 길이(초)만 본다 (전체를 풀지 않음). 모르면 None
pub fn probe_secs(path: &str) -> Option<f64> {
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;
    let file = std::fs::File::open(path).ok()?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(e) = Path::new(path).extension().and_then(|e| e.to_str()) {
        hint.with_extension(e);
    }
    let probed = symphonia::default::get_probe().format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default()).ok()?;
    let t = probed.format.tracks().iter().find(|t| t.codec_params.codec != symphonia::core::codecs::CODEC_TYPE_NULL)?;
    let p = &t.codec_params;
    let frames = p.n_frames?;
    let sr = p.sample_rate? as f64;
    (sr > 0.0).then(|| frames as f64 / sr)
}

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
                    if ch <= 2 {
                        left.push(fr[0]);
                        right.push(if ch > 1 { fr[1] } else { fr[0] });
                    } else {
                        // 5.1 등: 모든 채널 평균 (센터의 보컬이 빠지지 않게)
                        let m = fr.iter().sum::<f32>() / ch as f32;
                        left.push(m);
                        right.push(m);
                    }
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
        // onnxruntime 이 쓰는 C++ 런타임(msvcp140 등)을 같은 폴더에서 찾게
        #[cfg(windows)]
        if let Some(dir) = dll.parent() {
            use std::os::windows::ffi::OsStrExt;
            let w: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
            unsafe {
                windows_sys::Win32::System::LibraryLoader::SetDllDirectoryW(w.as_ptr());
            }
        }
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
        let val = res.get(*o).ok_or_else(|| format!("모델 출력 {} 이 없습니다 (모델 파일이 맞는지 확인)", o))?;
        let (s, d) = val.try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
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
        // 원래 길이 뒤의 채움(무음) 프레임은 버린다 (100 fps)
        let keep = (len.div_ceil(PT_SR as usize / 100) + 1).min(out.len() / cols);
        out.truncate(keep * cols);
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

fn binarize(x0: &[f32], threshold: f32, neighbour: usize) -> (Vec<bool>, Vec<f32>) {
    let mut x = vec![0f32; neighbour];
    x.extend_from_slice(x0);
    let (b, sh) = binarize_inner(&x, threshold, neighbour);
    let mut b: Vec<bool> = b[neighbour..].to_vec();
    let mut sh: Vec<f32> = sh[neighbour..].to_vec();
    if b.first() == Some(&true) && b.len() > 1 {
        b[0] = false;
        if !b[1] {
            b[1] = true;
            sh[1] = 0.0;
        }
    }
    (b, sh)
}

fn binarize_inner(x: &[f32], threshold: f32, neighbour: usize) -> (Vec<bool>, Vec<f32>) {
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
                let s = if x[i - 1] > x[i + 1] {
                    (x[i + 1] - x[i - 1]) / (x[i] - x[i + 1]) / 2.0
                } else {
                    (x[i + 1] - x[i - 1]) / (x[i] - x[i - 1]) / 2.0
                };
                // 평평한 꼭대기(0/0)는 보정 없이
                sh[i] = if s.is_finite() { s } else { 0.0 };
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
    notes.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.pitch.cmp(&b.pitch)));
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
    pedals.sort_by(|a, b| a.0.total_cmp(&b.0));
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
    bp_infer_with(audio22k, prog, true)
}

/// report=false: 진행 막대는 건드리지 않고 취소만 살핌
fn bp_infer_with(audio22k: &[f32], prog: Option<&Arc<Progress>>, report: bool) -> Result<BpOut, String> {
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
            if report {
                pr.set(Some((bi * BATCH) as f64 / starts.len() as f64), Some("채보 중"));
            }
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
        // 행마다 최댓값을 기억해 두고, 지운 행만 다시 계산 (긴 곡에서 전체를 매번 훑지 않게)
        let row_max = |rem: &Mat, r: usize| -> f32 { rem.v[r * nf..(r + 1) * nf].iter().cloned().fold(f32::MIN, f32::max) };
        let mut rmax: Vec<f32> = (0..n).map(|r| row_max(&rem, r)).collect();
        loop {
            // 첫 번째 최댓값 (행 우선, 같으면 앞쪽)
            let mut br = 0usize;
            let mut bv = f32::MIN;
            for (r, &x) in rmax.iter().enumerate() {
                if x > bv {
                    bv = x;
                    br = r;
                }
            }
            if bv <= p.frame_thresh {
                break;
            }
            let mut bc = 0usize;
            for c in 0..nf {
                if rem.at(br, c) == bv {
                    bc = c;
                    break;
                }
            }
            let (im, f) = (br, bc);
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
            // 지운 행들의 최댓값 다시
            let r0 = (i.max(0) as usize).min(n - 1);
            let r1 = (i_end + 1 + ENERGY_TOL).min(n - 1);
            for r in r0..=r1 {
                rmax[r] = row_max(&rem, r);
            }
            rmax[im] = row_max(&rem, im);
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
    notes.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.pitch.cmp(&b.pitch)));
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

/// 트랙들을 4분음표 기준 박자표의 SMF 1형식으로 쓴다.
pub fn parts_to_smf(parts: &[Part], bpm: f64, beats_per_bar: usize) -> Vec<u8> {
    parts_to_smf_meter(parts, bpm, beats_per_bar.clamp(2, 12) as u8, 4)
}

pub(crate) fn parts_to_smf_meter(parts: &[Part], bpm: f64, numerator: u8, denominator: u8) -> Vec<u8> {
    let tick = |s: f64| -> u32 { (s.max(0.0) * bpm / 60.0 * PPQ as f64).round() as u32 };
    let mut out = b"MThd".to_vec();
    out.extend_from_slice(&6u32.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&((parts.len() + 1) as u16).to_be_bytes());
    out.extend_from_slice(&(PPQ as u16).to_be_bytes());
    let us = (60_000_000.0 / bpm) as u32;
    let mut t0 = vec![
        (0u32, 0u8, vec![0xFF, 0x51, 0x03, (us >> 16) as u8, (us >> 8) as u8, us as u8]),
        (0u32, 0u8, crate::midi_io::meter_event(numerator, denominator)),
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

// ---------------------------------------------------------------- 파트 음량 (원곡 크기 흐름)

/// 소리 하나의 크기 흐름: 1초 창 RMS 를 0.5초마다, 앞뒤 4초쯤 고르게 (곡 흐름의 큰·작은 구간)
#[derive(Clone, Debug, Default)]
pub struct Env {
    pub hop: f64,
    pub v: Vec<f32>,
}

impl Env {
    pub fn of(x: &[f32], sr: u32) -> Env {
        let hop = (sr as usize / 2).max(1);
        let win = sr as usize;
        let mut raw = Vec::new();
        let mut i = 0;
        while i < x.len() {
            let e = (i + win).min(x.len());
            let s = (i + hop).saturating_sub(win / 2).min(i);
            let seg = &x[s..e];
            let ms = seg.iter().map(|v| v * v).sum::<f32>() / seg.len().max(1) as f32;
            raw.push(ms.sqrt());
            i += hop;
        }
        // 앞뒤 4프레임(약 4초) 평균
        let k = 4usize;
        let v = (0..raw.len())
            .map(|j| {
                let a = j.saturating_sub(k);
                let b = (j + k + 1).min(raw.len());
                raw[a..b].iter().sum::<f32>() / (b - a) as f32
            })
            .collect();
        Env { hop: 0.5, v }
    }

    pub fn at(&self, t: f64) -> f32 {
        if self.v.is_empty() {
            return 0.0;
        }
        let i = ((t / self.hop).round().max(0.0) as usize).min(self.v.len() - 1);
        self.v[i]
    }

    /// 큰 구간의 크기 (95번째 백분위)
    pub fn loud(&self) -> f32 {
        let mut s = self.v.clone();
        s.sort_by(|a, b| a.total_cmp(b));
        s.get(s.len() * 95 / 100).copied().unwrap_or(0.0)
    }
}

/// 파트 이름 → 크기 흐름 열쇠 (보컬·반주·기타·피아노·베이스·드럼·전체)
pub fn level_key(p: &Part) -> &'static str {
    let n = p.name.to_lowercase();
    if p.drum {
        "drums"
    } else if n.contains("chord") || n.starts_with("strings") || n.starts_with("harmony") || n.starts_with("other") {
        "accomp"
    } else if n.starts_with("vocal") || n.starts_with("melody") {
        "vocal"
    } else if n.starts_with("bass") {
        "bass"
    } else if n.starts_with("guitar") {
        "guitar"
    } else if n.starts_with("piano") && !n.contains("chord") {
        "piano"
    } else {
        "accomp"
    }
}

/// 원곡에서 나눈 소리마다의 크기에 맞춰 음 세기를 정한다: 가장 큰 파트의 큰 구간이 127(v15),
/// 크기 비율의 제곱근(들리는 크기)으로 낮추고, 너무 작아도 v6 아래로는 안 내린다. 곡 흐름(조용한·큰 구간)도 따라간다.
/// to_orig: 지금 음 시각 → 원음 시각
/// 나눈 소리가 사실상 없는 구간(그 갈래 큰 구간보다 34dB 넘게 작음)에서 나온 베이스 음을 뺀다. 뺀 음 수.
/// 12-03 제보 I8d4VQEeCV4: 베이스가 없는 도입부(베이스 갈래 -74dB, 본곡 -18dB)에 새어 든 소리로 F2 등 엉뚱한 음 6개가
/// 생기고, apply_levels 의 가장 작은 세기(51)로 그대로 들렸다. 갈래 자신의 크기 흐름이 있을 때만 (전체 소리로 대신하면 그대로 둠)
pub fn drop_silent_bass(parts: &mut [Part], envs: &[(&str, Env)], to_orig: &dyn Fn(f64) -> f64) -> usize {
    const FLOOR: f32 = 0.02;
    let Some(env) = envs.iter().find(|(n, _)| *n == "bass").map(|(_, e)| e) else { return 0 };
    let loud = env.loud();
    if loud <= 0.0 {
        return 0;
    }
    let mut n = 0;
    for p in parts.iter_mut().filter(|p| !p.drum && level_key(p) == "bass") {
        let before = p.notes.len();
        p.notes.retain(|x| env.at(to_orig(x.start)) >= loud * FLOOR);
        n += before - p.notes.len();
    }
    n
}

pub fn apply_levels(parts: &mut [Part], envs: &[(&str, Env)], to_orig: &dyn Fn(f64) -> f64) {
    let find = |k: &str| envs.iter().find(|(n, _)| *n == k).map(|(_, e)| e).or_else(|| envs.iter().find(|(n, _)| *n == "all").map(|(_, e)| e));
    let reference = parts.iter().filter_map(|p| find(level_key(p))).map(|e| e.loud()).fold(0.0f32, f32::max);
    if reference <= 0.0 {
        return;
    }
    for p in parts.iter_mut() {
        let Some(env) = find(level_key(p)) else { continue };
        for n in p.notes.iter_mut() {
            let r = (env.at(to_orig(n.start)) / reference).max(0.0).sqrt().min(1.0);
            n.vel = (127.0 * r).round().clamp(51.0, 127.0) as u8;
        }
    }
}

// ---------------------------------------------------------------- 전체

/// 음원 파일 → 채보한 트랙들과 (노래 곡이면) 드럼 타격 시점 (초, 세기)
/// 원음 반주의 크로마 (초, 12음 세기)
pub type ChromaFrames = Vec<(f64, [f32; 12])>;

pub type Envs = Vec<(&'static str, Env)>;

pub fn transcribe_parts(path: &str, mode: AudioMode, prog: Option<&Arc<Progress>>, log: Log) -> Result<(Vec<Part>, Vec<(f64, f64)>, Option<Beats>, ChromaFrames, Envs), String> {
    ensure_files(mode, prog, log)?;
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
    let secs = lr[0].len() as f64 / sr as f64;
    if secs < 1.0 {
        return Err(format!("소리가 너무 짧습니다 ({:.1}초). 1초 이상인 파일을 넣어 주세요", secs));
    }
    let mono = |lr: &[Vec<f32>; 2]| -> Vec<f32> { lr[0].iter().zip(lr[1].iter()).map(|(a, b)| (a + b) * 0.5).collect() };
    say(&format!("소리 {:.0}초 읽음, 채보 준비 중", secs));
    if let Some(p) = prog {
        let per_sec = match mode {
            AudioMode::Piano => 0.35,
            AudioMode::General => 0.03,
            AudioMode::Song => 1.0,
            AudioMode::SongInst => 0.7,
            AudioMode::Server | AudioMode::ServerBand | AudioMode::ServerOst | AudioMode::ServerRhythm | AudioMode::Auto | AudioMode::AutoInst => 1.0,
        };
        p.stage(0, Some((secs * per_sec).max(1.0)), "");
    }
    // 박·마디 첫 박 (Beat This! 소형, 모델이 있으면)
    let beats = if find_file("beat_this_small.onnx").is_some() && find_file("mel_spectrogram.onnx").is_some() {
        match beat_track(&resample(&mono(&lr), sr, 22050)) {
            Ok(b) => Some(b),
            Err(e) => {
                say(&format!("박 찾기 모델은 건너뜀: {}", e));
                None
            }
        }
    } else {
        None
    };
    let all_env = Env::of(&mono(&lr), sr);
    let (parts, drums, chroma, mut envs) = match mode {
        AudioMode::Piano => {
            let a = resample(&mono(&lr), sr, PT_SR);
            let out = piano_infer(&a, prog)?;
            let (notes, pedals) = piano_notes(&out);
            Ok((vec![Part { name: "Piano".into(), program: 0, notes, pedals, drum: false }], vec![], vec![], Envs::new()))
        }
        AudioMode::General => {
            let a = resample(&mono(&lr), sr, BP_SR);
            let out = bp_infer(&a, prog)?;
            let notes = bp_notes(&out, &BpParams::default());
            Ok((vec![Part { name: "Audio".into(), program: 0, notes, pedals: vec![], drum: false }], vec![], vec![], Envs::new()))
        }
        AudioMode::Song => song_parts(lr, sr, false, prog, log),
        AudioMode::SongInst => song_parts(lr, sr, true, prog, log),
        AudioMode::Server | AudioMode::ServerBand | AudioMode::ServerOst | AudioMode::ServerRhythm | AudioMode::Auto | AudioMode::AutoInst => Err("고품질(서버) 방식은 서버에서 채보합니다".to_string()),
    }?;
    envs.push(("all", all_env));
    Ok((parts, drums, beats, chroma, envs))
}

/// ai_refine: 노래·밴드(멜로디 라인 유지)에서 정리 뒤 Claude(서버 중계)로 한 번 더 다듬기 (선택, 기본 끔)
pub fn transcribe_to_smf(path: &str, mode: AudioMode, ai_refine: bool, prog: Option<&Arc<Progress>>, log: Log) -> Result<Vec<u8>, String> {
    let (mut parts, drum_onsets, beats, mut chroma, envs) = transcribe_parts(path, mode, prog, log)?;
    // 박 맞추기로 바뀐 시각을 원음 시각으로 되돌리는 값 (음량 적용용)
    let (mut shift_used, mut scale_used) = (0.0f64, 1.0f64);
    let n: usize = parts.iter().map(|p| p.notes.len()).sum();
    if n == 0 {
        return Err("음을 하나도 찾지 못했습니다. 다른 채보 방식을 골라 보세요".into());
    }
    if let Some(l) = log {
        l(&format!("음 {}개 찾음", n));
    }
    // 시험용: 박 맞추기 전 채보 그대로 (원래 시간)
    if let Some(p) = std::env::var_os("MABIMML_AUDIO_DUMP_RAW") {
        let _ = std::fs::write(p, parts_to_smf(&parts, 120.0, 4));
    }
    // 빠르기 찾기: 노래 곡은 드럼, 나머지는 음 시작점
    let onsets = if drum_onsets.len() >= 16 { drum_onsets } else { note_onsets(&parts) };
    let mut bpb = 4usize;
    let bpm = match fit_tempo(&onsets) {
        Some((bpm, phase, score)) => {
            let bpm_r = bpm.round().clamp(40.0, 240.0);
            let p4 = 60.0 / bpm;
            // 마디 첫 박을 알면 첫 마디가 마디선에 오게, 모르면 박만 맞춤
            let shift = match beats.as_ref().and_then(|b| bar_phase(b, bpm, phase)) {
                Some((first_bar, n)) => {
                    bpb = n;
                    if let Some(l) = log {
                        l(&format!("마디: {}박, 첫 마디 {:.2}초", n, first_bar));
                    }
                    n as f64 * p4 - first_bar
                }
                None => p4 - phase, // 첫 박 앞에 여유를 두고 박을 박 자리에
            };
            let scale = bpm / bpm_r;
            shift_used = shift;
            scale_used = scale;
            for c in chroma.iter_mut() {
                c.0 = (c.0 + shift) * scale;
            }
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
    // 노래·밴드 곡: 박마다 코드를 찾아 짧고 튀는 음을 정리 (멜로디 라인 유지는 멜로디·화음·베이스 세 줄로 다시 씀)
    if matches!(mode, AudioMode::Song | AudioMode::SongInst) {
        if std::env::var_os("MABIMML_NO_AUDIO_CHROMA").is_some() {
            chroma.clear();
        }
        let chords = crate::audio_arrange::arrange(&mut parts, 60.0 / bpm, mode == AudioMode::Song, bpb, &chroma);
        if let Some(l) = log {
            let changes = chords.windows(2).filter(|w| w[0] != w[1]).count();
            // 점검용: 멜로디 음(박 위) 가운데 그 박 코드의 음인 비율
            let beat = 60.0 / bpm;
            let (mut fit, mut tot) = (0usize, 0usize);
            if let Some(v) = parts.iter().find(|p| p.name.starts_with("Vocal")) {
                for n in &v.notes {
                    let b = (n.start / beat) as usize;
                    if let Some(Some((r, m))) = chords.get(b) {
                        tot += 1;
                        let pc = n.pitch % 12;
                        if pc == *r || pc == (r + if *m { 3 } else { 4 }) % 12 || pc == (r + 7) % 12 {
                            fit += 1;
                        }
                    }
                }
            }
            l(&format!("코드 찾아 정리함 (코드 바뀜 {}번, 멜로디가 코드 음인 비율 {:.0}%)", changes, fit as f64 * 100.0 / tot.max(1) as f64));
        }
        if ai_refine && mode == AudioMode::Song {
            if let Some(l) = log {
                l("AI로 편곡 다듬는 중");
            }
            let (system, user) = crate::audio_arrange::ai_prompt(&parts, 60.0 / bpm, bpm, &chords);
            let params = serde_json::json!({"system": system, "messages": [{"role": "user", "content": user}], "max_tokens": 16000});
            let res = crate::ai::ask_relay(&params, crate::VERSION, &crate::ai::relay_url())
                .map_err(|e| e.0)
                .and_then(|ans| crate::audio_arrange::ai_apply(&ans, 60.0 / bpm, &mut parts));
            if let Some(l) = log {
                match res {
                    Ok(()) => l("AI 다듬기 반영함"),
                    Err(e) => l(&format!("AI 다듬기는 건너뜀: {}", e)),
                }
            }
        }
    }
    // 파트마다 원곡 크기 흐름에 맞춘 세기 (채보 기본 볼륨은 '벨로시티 반영')
    apply_levels(&mut parts, &envs, &|t| t / scale_used - shift_used);
    let smf = parts_to_smf(&parts, bpm, bpb);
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
        a.start.total_cmp(&b.start).then(if top { b.pitch.cmp(&a.pitch) } else { a.pitch.cmp(&b.pitch) })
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

/// 노래 곡(멜로디 라인 유지)에서 보컬이 있다고 볼 기준: 보컬 갈래 크기 비율·보컬 음이 울리는 시간 비율
const VOCAL_MIN_SHARE: f64 = 0.03;
const VOCAL_MIN_COVER: f64 = 0.15;
/// 멜로디가 이만큼(초) 넘게 비면 선율 악기 줄로 채운다
const MELODY_GAP: f64 = 3.0;

/// 멜로디(한 줄)가 gap 초 넘게 쉬는 구간마다 lead 의 음을 넣는다 (구간 앞뒤 0.05초는 비움).
/// 돌려주는 것: (넣은 음 수, 채운 구간 수). 구간 길이의 30% 넘게 lead 가 울릴 때만 채운다
fn fill_melody_gaps(mel: &mut Vec<ANote>, lead: &[ANote], secs: f64, gap: f64) -> (usize, usize) {
    mel.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut spans: Vec<(f64, f64)> = Vec::new();
    let mut t = 0.0f64;
    for n in mel.iter() {
        if n.start - t >= gap {
            spans.push((t, n.start));
        }
        t = t.max(n.end);
    }
    if secs - t >= gap {
        spans.push((t, secs));
    }
    let (mut added, mut filled) = (0, 0);
    let mut extra = Vec::new();
    for (a, b) in spans {
        let inside: Vec<ANote> = lead
            .iter()
            .filter(|n| n.start >= a + 0.05 && n.start < b - 0.05)
            // 선율 악기 맨 윗소리는 배음·장식음이 섞여 아주 높게 나올 때가 있어 o6c(84) 위는 옥타브 내림
            .map(|n| ANote { end: n.end.min(b - 0.05), pitch: if n.pitch > 84 { n.pitch - 12 * ((n.pitch - 73) / 12) } else { n.pitch }, ..*n })
            .filter(|n| n.end - n.start >= 0.05)
            .collect();
        let sound: f64 = inside.iter().map(|n| n.end - n.start).sum();
        if inside.len() >= 3 && sound >= (b - a) * 0.3 {
            added += inside.len();
            filled += 1;
            extra.extend(inside);
        }
    }
    mel.extend(extra);
    mel.sort_by(|a, b| a.start.total_cmp(&b.start));
    (added, filled)
}

fn song_parts(lr: [Vec<f32>; 2], sr: u32, keep_instruments: bool, prog: Option<&Arc<Progress>>, log: Log) -> Result<(Vec<Part>, Vec<(f64, f64)>, ChromaFrames, Envs), String> {
    let say = |m: &str| {
        if let Some(l) = log {
            l(m);
        }
    };
    say(if keep_instruments { "소리 나누기 준비 중 (보컬·기타·피아노·베이스·드럼·나머지)" } else { "소리 나누기 준비 중 (보컬·베이스·나머지)" });
    let st: [Vec<f32>; 2] = [resample(&lr[0], sr, crate::audio_sep::SR), resample(&lr[1], sr, crate::audio_sep::SR)];
    drop(lr);
    // 멜로디 라인 유지는 SCNet(MIT, 13MB), 원곡 악기 유지는 6갈래가 필요해 htdemucs_6s
    let stems = if !keep_instruments && find_file("scnet.int8.onnx").is_some() {
        let mut sess = open_session("scnet.int8.onnx")?;
        crate::audio_sep::separate_scnet(&mut sess, st, prog)?
    } else {
        let mut sess = open_session(if keep_instruments { "htdemucs_6s_core.onnx" } else { "htdemucs_core.onnx" })?;
        crate::audio_sep::separate(&mut sess, st, prog)?
    };
    if let Some(d) = std::env::var_os("MABIMML_AUDIO_STEMS") {
        // 시험용: 나눈 소리 저장 (32비트 실수 wav 대신 원시 f32 모노)
        for (i, name) in crate::audio_sep::SOURCES6.iter().enumerate().take(stems.len()) {
            let mono: Vec<u8> = stems[i].iter().flat_map(|a| a.to_le_bytes()).collect();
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
            // '나머지'(신스·현악·효과음 섞임)는 악기를 알 수 없으니 억지로 잇지 않고 뺀다
            ("Bass", 1, 33, Some(false), bass),
        ]
    } else {
        vec![("Vocal", 3, 73, Some(true), vocal), ("Other", 2, 0, None, poly), ("Bass", 1, 33, Some(false), bass)]
    };
    let n_plan = plan.len();
    // 소리마다 크기 비율 (원곡 악기 유지에서 거의 안 들리는 악기는 빼려고)
    let energy: Vec<f64> = stems.iter().map(|s| s.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / s.len().max(1) as f64).collect();
    let etotal: f64 = energy.iter().sum::<f64>().max(1e-12);
    let share = |si: usize| energy.get(si).copied().unwrap_or(0.0) / etotal;
    let mut parts = Vec::new();
    for (k, (name, si, program, mono, params)) in plan.iter().enumerate() {
        if let Some(p) = prog {
            p.check().map_err(|_| "취소했습니다".to_string())?;
            p.set(Some(0.97), Some(&format!("{} 채보 중 ({}/{})", name, k + 1, n_plan)));
        }
        let mut notes = if *si == 3 && find_file("crepe_tiny.onnx").is_some() {
            // 보컬은 노래 전용 음높이 모델로
            vocal_melody(&resample(&stems[*si], crate::audio_sep::SR, 16000), prog)?
        } else {
            let a = resample(&stems[*si], crate::audio_sep::SR, BP_SR);
            let out = bp_infer_with(&a, prog, false)?;
            bp_notes(&out, params)
        };
        if let Some(top) = mono {
            notes = skyline(notes, *top);
        }
        say(&format!("{}: 음 {}개", name, notes.len()));
        // 원곡 악기 유지: 확실히 들리는 악기만 (기타·피아노는 전체 소리의 8% 이상, 베이스 3% 이상, 음 30개 이상)
        if keep_instruments {
            let need = match *si {
                4 | 5 => 0.08,
                1 => 0.01,
                _ => 0.0,
            };
            if notes.len() < 30 || share(*si) < need {
                say(&format!("{}: 소리가 작거나 음이 적어 뺌 (크기 {:.0}%)", name, share(*si) * 100.0));
                continue;
            }
        }
        parts.push(Part { name: name.to_string(), program: *program, notes, pedals: vec![], drum: false });
    }
    // 멜로디 라인 유지인데 보컬이 거의 없는 곡(OST·기악곡): 보컬 갈래에서 찾은 음은 잔음뿐이라 멜로디가 비어 버린다
    // (12-03 제보 '광화수월': 마디 30%가 빈 멜로디) → 나머지 악기에서 가장 두드러진 선율 줄을 멜로디로
    let mut vocal_missing = false;
    // 원곡 악기 유지인데 보컬이 거의 없는 곡(OST·기악곡): 멜로디를 보컬 갈래에서만 찾아 음이 수십 개뿐이던 것
    // (12-03 8600 시험: 기악곡 멜로디 42~96음) → 기타·피아노·나머지 갈래를 합친 소리에서 가장 두드러진 선율 줄을 멜로디로
    if keep_instruments && stems.len() >= 6 {
        let secs = stems[3].len() as f64 / crate::audio_sep::SR as f64;
        let vi = parts.iter().position(|p| p.name.starts_with("Vocal"));
        let cover = vi.map(|i| parts[i].notes.iter().map(|n| n.end - n.start).sum::<f64>()).unwrap_or(0.0) / secs.max(1.0);
        say(&format!("보컬: 크기 {:.0}%, 음이 울리는 시간 {:.0}%", share(3) * 100.0, cover * 100.0));
        {
            if let Some(p) = prog {
                p.check().map_err(|_| "취소했습니다".to_string())?;
                p.set(Some(0.97), Some("선율 악기에서 멜로디 줄 찾는 중"));
            }
            let a = resample(&stems[2], crate::audio_sep::SR, BP_SR);
            let mut pool = bp_notes(&bp_infer_with(&a, prog, false)?, &poly);
            for p in parts.iter().filter(|p| p.name == "Guitar" || p.name == "Piano") {
                pool.extend(p.notes.iter().copied());
            }
            pool.sort_by(|a, b| a.start.total_cmp(&b.start));
            let lead = lead_line(&pool, 55, 0.095);
            let lead_cover = lead.iter().map(|n| n.end - n.start).sum::<f64>() / secs.max(1.0);
            let weak = share(3) < VOCAL_MIN_SHARE || cover < VOCAL_MIN_COVER;
            if weak && lead.len() >= 16 && lead_cover > cover * 1.5 {
                say(&format!("보컬이 거의 없는 곡이라 멜로디를 원곡 선율 악기에서 찾음 (음 {}개)", lead.len()));
                match vi {
                    Some(i) => parts[i].notes = lead,
                    None => parts.insert(0, Part { name: "Vocal (flute)".into(), program: 73, notes: lead, pedals: vec![], drum: false }),
                }
                vocal_missing = true;
            } else if let Some(i) = vi {
                // 보컬(또는 보컬 갈래에 섞인 독주 악기)이 오래 쉬는 곳은 선율 악기 줄로 채운다 (멜로디 라인 유지와 같게)
                let (n, gaps) = fill_melody_gaps(&mut parts[i].notes, &lead, secs, MELODY_GAP);
                if n > 0 {
                    say(&format!("멜로디가 {:.0}초 넘게 빈 곳 {}군데를 원곡 선율 악기에서 찾은 줄로 채움 (음 {}개)", MELODY_GAP, gaps, n));
                }
            }
        }
    }
    if !keep_instruments {
        let secs = stems[3].len() as f64 / crate::audio_sep::SR as f64;
        let vi = parts.iter().position(|p| p.name == "Vocal");
        let oi = parts.iter().position(|p| p.name == "Other");
        let cover = vi.map(|i| parts[i].notes.iter().map(|n| n.end - n.start).sum::<f64>()).unwrap_or(0.0) / secs.max(1.0);
        say(&format!("보컬: 크기 {:.0}%, 음이 울리는 시간 {:.0}%", share(3) * 100.0, cover * 100.0));
        if let (Some(vi), Some(oi)) = (vi, oi) {
            let lead = lead_line(&parts[oi].notes, 55, 0.095);
            let lead_cover = lead.iter().map(|n| n.end - n.start).sum::<f64>() / secs.max(1.0);
            if (share(3) < VOCAL_MIN_SHARE || cover < VOCAL_MIN_COVER) && lead_cover > cover * 1.5 && lead.len() >= 16 {
                say(&format!("보컬이 거의 없는 곡이라 멜로디를 원곡 선율 악기에서 찾음 (음 {}개)", lead.len()));
                parts[vi].notes = lead;
                vocal_missing = true;
            } else {
                // 보컬(또는 보컬 갈래에 섞인 독주 악기)이 오래 쉬는 곳(전주·간주, 악기가 멜로디를 맡는 곳)은 선율 악기 줄로 채운다
                let (n, gaps) = fill_melody_gaps(&mut parts[vi].notes, &lead, secs, MELODY_GAP);
                if n > 0 {
                    say(&format!("멜로디가 {:.0}초 넘게 빈 곳 {}군데를 원곡 선율 악기에서 찾은 줄로 채움 (음 {}개)", MELODY_GAP, gaps, n));
                }
            }
        }
    }
    let hits = drum_hits(&resample(&stems[0], crate::audio_sep::SR, 22050), 22050);
    if keep_instruments && hits.len() >= 16 && share(0) >= 0.03 {
        let notes: Vec<ANote> = hits
            .iter()
            .map(|&(t, w, n)| ANote { start: t, end: t + 0.1, pitch: n, vel: (40.0 + 87.0 * w).round().clamp(1.0, 127.0) as u8 })
            .collect();
        say(&format!("Drums: 타격 {}개", notes.len()));
        parts.push(Part { name: "Drums".into(), program: 0, notes, pedals: vec![], drum: true });
    }
    let drums = hits.into_iter().map(|h| (h.0, h.1)).collect();
    // 코드 읽기용: 보컬·드럼을 뺀 반주 소리의 크로마
    let len = stems[1].len();
    let acc: Vec<f32> = (0..len).map(|i| stems.iter().enumerate().filter(|(k, _)| *k != 0 && *k != 3).map(|(_, s)| s[i]).sum()).collect();
    let chroma = audio_chroma(&resample(&acc, crate::audio_sep::SR, 22050), 22050);
    let mut envs: Envs = vec![("drums", Env::of(&stems[0], crate::audio_sep::SR)), ("bass", Env::of(&stems[1], crate::audio_sep::SR))];
    // 반주: 보컬·드럼·베이스를 뺀 나머지 전부, 6갈래면 기타·피아노 따로도
    let rest: Vec<f32> = (0..len).map(|i| stems.iter().enumerate().filter(|(k, _)| *k >= 2 && *k != 3).map(|(_, s)| s[i]).sum()).collect();
    // 멜로디를 선율 악기에서 찾았으면 멜로디 크기 흐름도 그 소리로
    envs.push(("vocal", Env::of(if vocal_missing { &rest } else { &stems[3] }, crate::audio_sep::SR)));
    envs.push(("accomp", Env::of(&rest, crate::audio_sep::SR)));
    if stems.len() >= 6 {
        envs.push(("guitar", Env::of(&stems[4], crate::audio_sep::SR)));
        envs.push(("piano", Env::of(&stems[5], crate::audio_sep::SR)));
    }
    Ok((parts, drums, chroma, envs))
}

/// 밴드 곡 고품질 합주의 내 PC 몫: 6갈래로 소리를 나눠 베이스 음·드럼 타격을 찾고,
/// 반주가 기타·피아노·그 밖(현악·신스) 중 무엇이 큰지 본다 (멜로디·코드는 서버).
#[derive(Clone)]
pub struct BandBacking {
    pub bass: Vec<ANote>,
    pub hits: Vec<(f64, f64, u8)>,
    pub bass_share: f64,
    pub drum_share: f64,
    /// 반주 소리 비율: (기타, 피아노, 그 밖)
    pub accomp: (f64, f64, f64),
    /// 나눈 소리마다의 크기 흐름 (원음 시각)
    pub envs: Envs,
}

pub fn band_backing(path: &str, prog: Option<&Arc<Progress>>, log: Log) -> Result<BandBacking, String> {
    let say = |m: &str| {
        if let Some(l) = log {
            l(m);
        }
    };
    say("베이스·드럼·반주 악기 나누는 중 (내 PC)");
    let (stems, six) = separate_file(path, prog)?;
    backing_from_stems(&stems, six, prog, log)
}

/// 음원 파일 → 나눈 소리 (44.1 kHz 모노 f32). 6갈래(드럼·베이스·그 밖·보컬·기타·피아노)가 있으면 그것, 없으면 SCNet 4갈래.
/// 시험용: 환경 변수 MABIMML_STEMS_CACHE=폴더 이면 곡 이름별로 저장해 두고 다음부터는 다시 나누지 않는다
pub fn separate_file(path: &str, prog: Option<&Arc<Progress>>) -> Result<(Vec<Vec<f32>>, bool), String> {
    let six = find_file("htdemucs_6s_core.onnx").is_some();
    let cache = std::env::var_os("MABIMML_STEMS_CACHE").map(|d| {
        let stem = Path::new(path).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        (PathBuf::from(d), format!("{}.{}.{}", stem, size, if six { "6s" } else { "4s" }))
    });
    if let Some((d, name)) = &cache {
        let n = if six { 6 } else { 4 };
        let got: Vec<Vec<f32>> = (0..n)
            .filter_map(|k| std::fs::read(d.join(format!("{}.{}.f32", name, k))).ok())
            .map(|b| b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
            .collect();
        if got.len() == n && got.iter().all(|s| s.len() == got[0].len() && !s.is_empty()) {
            return Ok((got, six));
        }
    }
    let (lr, sr) = decode_file(path)?;
    let st: [Vec<f32>; 2] = [resample(&lr[0], sr, crate::audio_sep::SR), resample(&lr[1], sr, crate::audio_sep::SR)];
    drop(lr);
    let stems = if six {
        let mut sess = open_session("htdemucs_6s_core.onnx")?;
        crate::audio_sep::separate(&mut sess, st, prog)?
    } else {
        let mut sess = open_session("scnet.int8.onnx")?;
        crate::audio_sep::separate_scnet(&mut sess, st, prog)?
    };
    if stems.len() < 4 {
        return Err("소리를 나누지 못했습니다".into());
    }
    if let Some((d, name)) = &cache {
        let _ = std::fs::create_dir_all(d);
        for (k, s) in stems.iter().enumerate() {
            let b: Vec<u8> = s.iter().flat_map(|v| v.to_le_bytes()).collect();
            let _ = std::fs::write(d.join(format!("{}.{}.f32", name, k)), b);
        }
    }
    Ok((stems, six))
}

/// 나눈 소리 → 밴드 반주 정보 (베이스 음·드럼 타격·소리 비율·크기 흐름)
pub fn backing_from_stems(stems: &[Vec<f32>], six: bool, prog: Option<&Arc<Progress>>, log: Log) -> Result<BandBacking, String> {
    let say = |m: &str| {
        if let Some(l) = log {
            l(m);
        }
    };
    if stems.len() < 4 {
        return Err("소리를 나누지 못했습니다".into());
    }
    let energy: Vec<f64> = stems.iter().map(|s| s.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / s.len().max(1) as f64).collect();
    let etotal: f64 = energy.iter().sum::<f64>().max(1e-12);
    let share = |i: usize| energy.get(i).copied().unwrap_or(0.0) / etotal;
    // stems: 0 드럼, 1 베이스, 2 그 밖, 3 보컬, (4 기타, 5 피아노)
    let bass_params = BpParams { min_note_ms: 100.0, max_hz: Some(400.0), ..BpParams::default() };
    let out = bp_infer_with(&resample(&stems[1], crate::audio_sep::SR, BP_SR), prog, false)?;
    let bass = skyline(bp_notes(&out, &bass_params), false);
    let hits = drum_hits(&resample(&stems[0], crate::audio_sep::SR, 22050), 22050);
    let accomp = if six { (share(4), share(5), share(2)) } else { (0.0, 0.0, share(2)) };
    say(&format!(
        "내 PC: 베이스 음 {}개, 드럼 타격 {}개, 반주 크기 기타 {:.0}%·피아노 {:.0}%·그 밖 {:.0}%",
        bass.len(),
        hits.len(),
        accomp.0 * 100.0,
        accomp.1 * 100.0,
        accomp.2 * 100.0
    ));
    let sr = crate::audio_sep::SR;
    let rest: Vec<f32> = (0..stems[0].len()).map(|i| stems.iter().enumerate().filter(|(k, _)| *k >= 2 && *k != 3).map(|(_, s)| s[i]).sum()).collect();
    let envs: Envs = vec![("drums", Env::of(&stems[0], sr)), ("bass", Env::of(&stems[1], sr)), ("vocal", Env::of(&stems[3], sr)), ("accomp", Env::of(&rest, sr))];
    Ok(BandBacking { bass, hits, bass_share: share(1), drum_share: share(0), accomp, envs })
}

/// 고품질(서버)·밴드 곡 고품질의 내 PC 몫: 원곡 전체에서 박·마디(Beat This!)와 타격 시점만 찾는다 (서버 박 고침용).
/// 박 찾기 파일이 없으면 박은 None
pub fn local_beats(path: &str, prog: Option<&Arc<Progress>>, log: Log) -> Result<(Option<Beats>, Vec<(f64, f64)>), String> {
    // 박 찾기 파일이 없으면 풀지 않고 끝 (서버 박 그대로)
    if !(find_file("beat_this_small.onnx").is_some() && find_file("mel_spectrogram.onnx").is_some() && find_file("onnxruntime.dll").is_some()) {
        return Ok((None, Vec::new()));
    }
    if probe_secs(path).is_some_and(|s| s > crate::audio_server::MAX_SECS + 0.05) {
        return Err("곡이 6분을 넘어 박 찾기는 하지 않습니다".into());
    }
    let (lr, sr) = decode_file(path)?;
    let mono: Vec<f32> = lr[0].iter().zip(lr[1].iter()).map(|(a, b)| (a + b) * 0.5).collect();
    drop(lr);
    let y = resample(&mono, sr, 22050);
    drop(mono);
    if let Some(p) = prog {
        p.check().map_err(|_| "취소했습니다".to_string())?;
    }
    // 타격 시각은 분석 창(2048) 시작 기준이라 창 절반만큼 옮김 (stem_local 과 같음)
    let onsets: Vec<(f64, f64)> = drum_onsets(&y, 22050).into_iter().map(|(t, w)| (t + 1024.0 / 22050.0, w)).collect();
    if let Some(p) = prog {
        p.check().map_err(|_| "취소했습니다".to_string())?;
    }
    // 타격이 적으면 박을 바꿀 근거가 없으니 박 찾기도 하지 않음
    let beats = if onsets.len() >= 16 {
        match beat_track(&y) {
            Ok(b) => Some(b),
            Err(e) => {
                if let Some(l) = log {
                    l(&format!("박 찾기는 건너뜀: {}", e));
                }
                None
            }
        }
    } else {
        None
    };
    Ok((beats, onsets))
}

/// OST·리듬게임곡 고품질의 내 PC 몫: 밴드 반주 정보 + 선율 악기 소리(보컬·그 밖·기타·피아노)의 다성 채보 + 박
pub struct StemLocal {
    pub band: BandBacking,
    /// 선율 악기 소리를 Basic Pitch 로 채보한 음 (원음 시각, 세기 = 소리 크기)
    pub poly: Vec<ANote>,
    /// 선율 악기 소리의 크기 흐름
    pub poly_env: Env,
    /// Beat This! 박·마디 첫 박 (모델이 있을 때)
    pub beats: Option<Beats>,
    /// 원곡 전체의 타격 시점 (빠르기 절반 판단용)
    pub onsets: Vec<(f64, f64)>,
    /// 선율 줄에 넣는 가장 짧은 음 (초)
    pub min_len: f64,
}

/// fast: 빠른 곡(리듬게임곡) — 200 BPM 16분음표(75ms)도 잡게 짧은 음까지
pub fn stem_local(path: &str, want_beats: bool, fast: bool, prog: Option<&Arc<Progress>>, log: Log) -> Result<StemLocal, String> {
    let say = |m: &str| {
        if let Some(l) = log {
            l(m);
        }
    };
    say("소리 나누는 중 (내 PC: 선율·베이스·드럼)");
    let (stems, six) = separate_file(path, prog)?;
    let band = backing_from_stems(&stems, six, prog, log)?;
    let sr = crate::audio_sep::SR;
    let len = stems[0].len();
    // 선율 악기: 드럼·베이스를 뺀 전부 (보컬 갈래에 독주 악기가 들어가는 일이 많아 함께)
    let mel: Vec<f32> = (0..len).map(|i| stems.iter().enumerate().filter(|(k, _)| *k >= 2).map(|(_, s)| s[i]).sum()).collect();
    // 전체 소리 = 선율 + 드럼 + 베이스 (나눈 소리는 여기서 놓아 메모리를 줄임)
    let mix: Vec<f32> = (0..len).map(|i| mel[i] + stems[0][i] + stems[1][i]).collect();
    drop(stems);
    if let Some(p) = prog {
        p.check().map_err(|_| "취소했습니다".to_string())?;
    }
    let min_ms = if fast { 60.0 } else { 90.0 };
    let params = BpParams { min_note_ms: min_ms, min_hz: Some(70.0), ..BpParams::default() };
    let out = bp_infer_with(&resample(&mel, sr, BP_SR), prog, false)?;
    let poly = bp_notes(&out, &params);
    let poly_env = Env::of(&mel, sr);
    drop(mel);
    let mix22 = resample(&mix, sr, 22050);
    // 타격 시각은 분석 창(2048) 시작 기준이라 실제보다 창 절반(약 46ms)만큼 이르다 → 창 가운데로 옮김 (격자 맞음 비교용)
    let onsets: Vec<(f64, f64)> = drum_onsets(&mix22, 22050).into_iter().map(|(t, w)| (t + 1024.0 / 22050.0, w)).collect();
    let beats = if want_beats && find_file("beat_this_small.onnx").is_some() && find_file("mel_spectrogram.onnx").is_some() {
        match beat_track(&mix22) {
            Ok(b) => Some(b),
            Err(e) => {
                say(&format!("박 찾기 모델은 건너뜀: {}", e));
                None
            }
        }
    } else {
        None
    };
    if let Some(p) = prog {
        p.check().map_err(|_| "취소했습니다".to_string())?;
    }
    say(&format!("내 PC: 선율 악기 음 {}개{}", poly.len(), beats.as_ref().map(|b| format!(", 박 {}개", b.beats.len())).unwrap_or_default()));
    Ok(StemLocal { band, poly, poly_env, beats, onsets, min_len: min_ms / 1000.0 - 0.005 })
}

/// 여러 악기가 겹친 채보 음에서 가장 두드러진 선율 한 줄 (연속성 있는 skyline).
/// 25ms 칸마다 울리는 음 가운데 하나(또는 쉼)를 고르는 비터비: 소리가 크고 높을수록 점수, 음을 바꾸면 벌점(크게 뛸수록 더).
pub fn lead_line(poly: &[ANote], min_pitch: u8, min_len: f64) -> Vec<ANote> {
    const HOP: f64 = 0.025;
    let notes: Vec<&ANote> = poly.iter().filter(|n| n.pitch >= min_pitch && n.end - n.start >= min_len).collect();
    if notes.is_empty() {
        return vec![];
    }
    let end = notes.iter().map(|n| n.end).fold(0.0f64, f64::max);
    let nf = (end / HOP).ceil() as usize + 1;
    // 칸마다 후보 음 (notes 번호)
    let mut cand: Vec<Vec<usize>> = vec![Vec::new(); nf];
    for (i, n) in notes.iter().enumerate() {
        let a = (n.start / HOP).round() as usize;
        let b = ((n.end / HOP).round() as usize).min(nf);
        for c in cand.iter_mut().take(b).skip(a) {
            c.push(i);
        }
    }
    let vmax = notes.iter().map(|n| n.vel).max().unwrap_or(1).max(1) as f64;
    let sal = |i: usize| -> f64 {
        let n = notes[i];
        0.7 * (n.vel as f64 / vmax) + 0.3 * ((n.pitch as f64 - 48.0) / 36.0).clamp(0.0, 1.0)
    };
    const REST: f64 = 0.35;
    // 상태: 0 = 쉼, k+1 = cand[f][k]
    let mut score: Vec<f64> = vec![0.0];
    let mut prev_ids: Vec<usize> = vec![usize::MAX];
    let mut back: Vec<Vec<usize>> = Vec::with_capacity(nf);
    for c in cand.iter() {
        let mut ids = vec![usize::MAX];
        ids.extend(c.iter().copied());
        let mut ns = vec![f64::NEG_INFINITY; ids.len()];
        let mut nb = vec![0usize; ids.len()];
        for (j, &id) in ids.iter().enumerate() {
            let gain = if id == usize::MAX { REST } else { sal(id) };
            for (k, &pid) in prev_ids.iter().enumerate() {
                let cost = if pid == id {
                    0.0
                } else if pid == usize::MAX || id == usize::MAX {
                    0.15
                } else {
                    // 다른 음으로: 이어지는 음(앞 음이 끝나며 바로 다음)은 싸게, 크게 뛰면 비싸게
                    let jump = (notes[pid].pitch as f64 - notes[id].pitch as f64).abs();
                    0.1 + 0.015 * jump.min(24.0)
                };
                let v = score[k] + gain - cost;
                if v > ns[j] {
                    ns[j] = v;
                    nb[j] = k;
                }
            }
        }
        back.push(nb);
        score = ns;
        prev_ids = ids;
    }
    // 거꾸로 따라가며 고른 음
    let mut path = vec![usize::MAX; nf];
    let mut k = (0..score.len()).max_by(|a, b| score[*a].total_cmp(&score[*b])).unwrap_or(0);
    for f in (0..nf).rev() {
        let ids_f: Vec<usize> = std::iter::once(usize::MAX).chain(cand[f].iter().copied()).collect();
        path[f] = ids_f[k];
        k = back[f][k];
    }
    // 같은 음이 이어진 칸 → 음 하나 (원래 음의 시작·끝으로 다듬음)
    let mut out: Vec<ANote> = Vec::new();
    let mut f = 0;
    while f < nf {
        let id = path[f];
        let mut g = f + 1;
        while g < nf && path[g] == id {
            g += 1;
        }
        if id != usize::MAX {
            let n = notes[id];
            let s = (f as f64 * HOP).max(n.start);
            let e = (g as f64 * HOP).min(n.end).max(s);
            if e - s >= min_len {
                out.push(ANote { start: s, end: e, pitch: n.pitch, vel: n.vel });
            }
        }
        f = g;
    }
    out
}
// ---------------------------------------------------------------- 보컬 멜로디 (CREPE)

/// 보컬(나눈 소리, 16 kHz) → 한 줄 멜로디. CREPE tiny(MIT, torchcrepe 무게) + 비터비 + 음 나누기.
/// 보컬에 Basic Pitch 를 쓰면 꺾는 창법에서 음이 절반쯤 틀려(12-02 Ado 곡 pyin 대비 52%), CREPE 는 78%.
pub fn vocal_melody(y: &[f32], prog: Option<&Arc<Progress>>) -> Result<Vec<ANote>, String> {
    const W: usize = 1024;
    const HOP: usize = 160;
    const BINS: usize = 360;
    let mut sess = open_session("crepe_tiny.onnx")?;
    let n_frames = 1 + y.len() / HOP;
    let mut padded = vec![0f32; W / 2];
    padded.extend_from_slice(y);
    padded.resize(padded.len() + W / 2 + W, 0.0);
    let mut probs: Vec<f32> = Vec::with_capacity(n_frames * BINS);
    let mut db = vec![0f32; n_frames];
    const BATCH: usize = 512;
    let mut f = 0;
    while f < n_frames {
        if let Some(p) = prog {
            p.check().map_err(|_| "취소했습니다".to_string())?;
        }
        let b = BATCH.min(n_frames - f);
        let mut data = Vec::with_capacity(b * W);
        for k in 0..b {
            let fr = &padded[(f + k) * HOP..(f + k) * HOP + W];
            let mean = fr.iter().map(|v| *v as f64).sum::<f64>() / W as f64;
            let var = fr.iter().map(|v| (*v as f64 - mean).powi(2)).sum::<f64>() / (W - 1) as f64;
            let sd = var.sqrt().max(1e-10);
            let ms = fr.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / W as f64;
            db[f + k] = (20.0 * (ms.sqrt() + 1e-9).log10()) as f32;
            data.extend(fr.iter().map(|v| ((*v as f64 - mean) / sd) as f32));
        }
        let out = run(&mut sess, "frames", vec![b as i64, W as i64], data, &["probs"])?;
        probs.extend_from_slice(&out[0].1);
        f += b;
    }
    // 50~1100 Hz 밖은 지움
    let to_bin = |hz: f64| (1200.0 * (hz / 10.0).log2() - 1997.3794084376191) / 20.0;
    let lo = to_bin(50.0).floor().max(0.0) as usize;
    let hi = (to_bin(1100.0).ceil() as usize).min(BINS);
    // 비터비 (전이는 ±11 칸 삼각형, librosa.sequence.viterbi 와 같게 로그 영역)
    let mut trans = vec![[0f64; 23]; BINS]; // trans[i][d+11] = ln P(i -> i+d)
    for i in 0..BINS {
        let row: f64 = (0..BINS).map(|j| (12 - (i as i64 - j as i64).abs()).max(0) as f64).sum();
        for d in -11i64..=11 {
            let j = i as i64 + d;
            trans[i][(d + 11) as usize] = if j >= 0 && (j as usize) < BINS { ((12 - d.abs()) as f64 / row).ln() } else { f64::NEG_INFINITY };
        }
    }
    let tiny = f64::MIN_POSITIVE;
    // 프레임마다 softmax(범위 안) 의 로그
    let frame_logp = |t: usize| -> Vec<f64> {
        let row = &probs[t * BINS..(t + 1) * BINS];
        let m = row[lo..hi].iter().cloned().fold(f32::MIN, f32::max) as f64;
        let s: f64 = row[lo..hi].iter().map(|v| (*v as f64 - m).exp()).sum();
        (0..BINS).map(|j| if j < lo || j >= hi { tiny.ln() } else { ((row[j] as f64 - m).exp() / s + tiny).ln() }).collect()
    };
    let lp0 = frame_logp(0);
    let mut val: Vec<f64> = (0..BINS).map(|j| (1.0 / BINS as f64).ln() + lp0[j]).collect();
    let mut ptr = vec![0u16; n_frames * BINS];
    for t in 1..n_frames {
        let lp = frame_logp(t);
        let mut nv = vec![f64::NEG_INFINITY; BINS];
        for j in 0..BINS {
            let mut best = f64::NEG_INFINITY;
            let mut bi = j;
            let i0 = j.saturating_sub(11);
            let i1 = (j + 11).min(BINS - 1);
            for i in i0..=i1 {
                let d = j as i64 - i as i64;
                let v = val[i] + trans[i][(d + 11) as usize];
                if v > best {
                    best = v;
                    bi = i;
                }
            }
            nv[j] = best + lp[j];
            ptr[t * BINS + j] = bi as u16;
        }
        val = nv;
    }
    let mut bins = vec![0usize; n_frames];
    bins[n_frames - 1] = (0..BINS).max_by(|a, b| val[*a].total_cmp(&val[*b]).then(b.cmp(a))).unwrap_or(0);
    for t in (1..n_frames).rev() {
        bins[t - 1] = ptr[t * BINS + bins[t]] as usize;
    }
    // 음높이·확신도
    let midi: Vec<f64> = bins
        .iter()
        .map(|&b| {
            let hz = 10.0 * 2f64.powf((20.0 * b as f64 + 1997.3794084376191) / 1200.0);
            12.0 * (hz / 440.0).log2() + 69.0
        })
        .collect();
    let per_raw: Vec<f32> = (0..n_frames).map(|t| if bins[t] >= lo && bins[t] < hi { probs[t * BINS + bins[t]] } else { 0.0 }).collect();
    let per: Vec<f32> = (0..n_frames)
        .map(|t| {
            let a = t.saturating_sub(2);
            let b = (t + 3).min(n_frames);
            let mut w: Vec<f32> = per_raw[a..b].to_vec();
            w.sort_by(|x, y| x.total_cmp(y));
            w[w.len() / 2]
        })
        .collect();
    let dbmax = db.iter().cloned().fold(f32::MIN, f32::max);
    let voiced: Vec<bool> = (0..n_frames).map(|t| per[t] > 0.45 && db[t] > dbmax - 40.0).collect();
    // 음절 나누기용 짧은 창(20 ms) 크기: 위의 1024 창(64 ms)은 같은 음 두 음절 사이의 짧은 골을 뭉갠다
    let short_db: Vec<f32> = (0..n_frames)
        .map(|t| {
            let c = t * HOP;
            let a = c.saturating_sub(HOP).min(y.len());
            let b = (c + HOP).min(y.len());
            if b <= a {
                return -120.0;
            }
            let ms = y[a..b].iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / (b - a) as f64;
            (10.0 * (ms + 1e-12).log10()) as f32
        })
        .collect();
    Ok(segment_melody_with(&midi, &voiced, HOP as f64 / 16000.0, Some(Syllables { db: &short_db, per: &per_raw })))
}

/// 같은 높이로 다시 부른 음("다-다"의 둘째 음절) 표시. 세기 칸에 실어 보내고(나중에 원곡 크기로 다시 정함),
/// audio_arrange::quantize_mono_with 가 이 음은 앞 음과 이어 붙이지 않는다
pub const REARTIC_VEL: u8 = 91;

/// 음절 찾기 재료 (프레임마다): 짧은 창 크기(dB)와 CREPE 확신도(거르기 전)
pub struct Syllables<'a> {
    pub db: &'a [f32],
    pub per: &'a [f32],
}

/// 다시 부름 사이 최소 간격 (떨림·트레몰로가 쪼개지지 않게)
const REARTIC_MIN: f64 = 0.12;
/// 크기 골 깊이 (양옆 120 ms 안의 가장 큰 크기보다 이만큼 작아야)
const REARTIC_DIP_DB: f32 = 6.0;

/// 한 음 [a, b) 안에서 음절이 새로 시작하는 프레임들 (크기 골 뒤 다시 커짐, 또는 무성 2프레임 이상 뒤 다시 유성)
fn reartic_points(a: usize, b: usize, hop: f64, syl: &Syllables) -> Vec<usize> {
    let m = (REARTIC_MIN / hop).round().max(1.0) as usize;
    if b < a + 2 * m || b > syl.db.len() || b > syl.per.len() {
        return vec![];
    }
    // 3프레임 평균 크기
    let es: Vec<f32> = (a..b)
        .map(|t| {
            let lo = t.saturating_sub(1).max(a);
            let hi = (t + 2).min(b);
            syl.db[lo..hi].iter().sum::<f32>() / (hi - lo) as f32
        })
        .collect();
    let len = b - a;
    let mut cand: Vec<usize> = Vec::new(); // 음 안 위치 (0 기준)
    // 1) 크기 골: 둘레 ±2 에서 가장 작고, 양옆 m 프레임 안 최고점보다 6 dB 넘게 낮음 → 반쯤 다시 커진 곳에서 나눔
    for t in 2..len.saturating_sub(2) {
        let here = es[t];
        if es[t - 2..=t + 2].iter().any(|v| *v < here) || es[t - 1] <= here {
            continue;
        }
        let left = es[t.saturating_sub(m)..t].iter().cloned().fold(f32::MIN, f32::max);
        let right = es[t + 1..(t + 1 + m).min(len)].iter().cloned().fold(f32::MIN, f32::max);
        let depth = left.min(right) - here;
        if depth < REARTIC_DIP_DB {
            continue;
        }
        if let Some(u) = (t + 1..(t + 1 + m).min(len)).find(|&u| es[u] >= here + depth / 2.0) {
            cand.push(u);
        }
    }
    // 2) 무성(확신도 0.3 미만) 2프레임 이상 뒤 다시 유성(0.5 이상)
    let mut t = 1;
    while t < len {
        if syl.per[a + t] < 0.3 && syl.per[a + t - 1] >= 0.3 {
            let mut r = t;
            while r < len && syl.per[a + r] < 0.3 {
                r += 1;
            }
            if r - t >= 2 && r < len && syl.per[a + r] >= 0.5 {
                cand.push(r);
            }
            t = r;
            continue;
        }
        t += 1;
    }
    cand.sort_unstable();
    cand.dedup();
    let mut out = Vec::new();
    let mut last = 0usize;
    for c in cand {
        if c >= last + m && c + m <= len {
            out.push(a + c);
            last = c;
        }
    }
    out
}

/// 음높이 곡선을 음표로: 유성 구간마다, 5프레임 평균을 반올림한 음이 7프레임 넘게 바뀌면 새 음
pub fn segment_melody(midi: &[f64], voiced: &[bool], hop: f64) -> Vec<ANote> {
    segment_melody_with(midi, voiced, hop, None)
}

/// syl 이 있으면 같은 높이로 길게 이어진 음도 음절이 새로 시작하는 곳(크기 골·무성 뒤 다시 유성)에서 나누고,
/// 그 둘째 음은 세기 REARTIC_VEL 로 표시한다 (박 맞출 때 다시 붙지 않게).
/// 유성 구간이 60 ms 이상 끊긴 뒤 같은 높이로 다시 시작한 음도 같은 표시 (60 ms 미만 끊김은 잡음으로 보고 예전처럼 붙임)
pub fn segment_melody_with(midi: &[f64], voiced: &[bool], hop: f64, syl: Option<Syllables>) -> Vec<ANote> {
    let n = midi.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        if !voiced[i] {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < n && voiced[j] {
            j += 1;
        }
        let seg = &midi[i..j];
        let len = seg.len();
        // np.convolve(seg, ones(5)/5, 'same')
        let sm: Vec<f64> = (0..len)
            .map(|k| {
                let mut s = 0.0;
                for d in -2i64..=2 {
                    let q = k as i64 + d;
                    if q >= 0 && (q as usize) < len {
                        s += seg[q as usize];
                    }
                }
                (s / 5.0).round()
            })
            .collect();
        let median = |a: usize, b: usize| -> f64 {
            let mut v: Vec<f64> = seg[a..b].to_vec();
            v.sort_by(|x, y| x.total_cmp(y));
            let m = v.len();
            if m % 2 == 1 { v[m / 2] } else { (v[m / 2 - 1] + v[m / 2]) / 2.0 }
        };
        let mut k0 = 0;
        let mut cp = sm[0];
        let mut k = 1;
        while k < len {
            if sm[k] != cp {
                let mut run = 1;
                while k + run < len && sm[k + run] == sm[k] {
                    run += 1;
                }
                if run >= 7 {
                    out.push((i + k0, i + k, median(k0, k)));
                    k0 = k;
                    cp = sm[k];
                }
                k += run;
                continue;
            }
            k += 1;
        }
        out.push((i + k0, i + len, median(k0, len)));
        i = j;
    }
    // (시작, 끝, 높이, 다시 부름)
    let mut pieces: Vec<(usize, usize, f64, bool)> = Vec::new();
    for (a, b, p) in out {
        let cuts = syl.as_ref().map(|s| reartic_points(a, b, hop, s)).unwrap_or_default();
        let mut s0 = a;
        for c in cuts {
            pieces.push((s0, c, p, s0 != a));
            s0 = c;
        }
        pieces.push((s0, b, p, s0 != a));
    }
    let mut notes: Vec<(ANote, bool)> = pieces
        .into_iter()
        .filter(|(a, b, _, _)| (*b - *a) as f64 * hop >= 0.08)
        .map(|(a, b, p, r)| (ANote { start: a as f64 * hop, end: b as f64 * hop, pitch: p.round().clamp(0.0, 127.0) as u8, vel: 90 }, r))
        .collect();
    if syl.is_some() {
        for k in 1..notes.len() {
            let (prev, cur) = (notes[k - 1].0, notes[k].0);
            if notes[k].1 || prev.pitch != cur.pitch || cur.start - prev.start < REARTIC_MIN - 1e-9 {
                continue;
            }
            // 유성 구간이 끊겼다가 같은 높이로 다시: 60 ms 이상 끊겼으면 새 음절
            if cur.start - prev.end >= 0.06 - 1e-9 {
                notes[k].1 = true;
            }
        }
    }
    notes.into_iter().map(|(n, r)| ANote { vel: if r { REARTIC_VEL } else { n.vel }, ..n }).collect()
}
/// 소리 → 크로마 (n 8192, hop 2048 ≈ 93ms, 60Hz~2kHz, 로그 압축). 반주 코드 읽기용
pub fn audio_chroma(x: &[f32], sr: u32) -> ChromaFrames {
    const N: usize = 8192;
    const H: usize = 2048;
    if x.len() < N {
        return vec![];
    }
    let mut planner = realfft::RealFftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(N);
    let win: Vec<f32> = (0..N).map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / N as f32).cos()).collect();
    let mut buf = fft.make_input_vec();
    let mut spec = fft.make_output_vec();
    let hz = sr as f32 / N as f32;
    let pc: Vec<Option<usize>> = (0..N / 2 + 1)
        .map(|k| {
            let f = k as f32 * hz;
            if !(60.0..=2000.0).contains(&f) {
                return None;
            }
            let m = 12.0 * (f / 440.0).log2() + 69.0;
            Some((m.round() as i64).rem_euclid(12) as usize)
        })
        .collect();
    let frames = (x.len() - N) / H + 1;
    (0..frames)
        .map(|f| {
            for k in 0..N {
                buf[k] = x[f * H + k] * win[k];
            }
            fft.process(&mut buf, &mut spec).unwrap();
            let mut c = [0f32; 12];
            for (k, v) in spec.iter().enumerate() {
                if let Some(p) = pc[k] {
                    c[p] += (1.0 + 10.0 * v.norm()).ln();
                }
            }
            ((f * H + N / 2) as f64 / sr as f64, c)
        })
        .collect()
}
// ---------------------------------------------------------------- 박·마디 (Beat This!)

/// Beat This! 결과: 박과 마디 첫 박 (초)
#[derive(Debug, Clone, Default)]
pub struct Beats {
    pub beats: Vec<f64>,
    pub downbeats: Vec<f64>,
}

/// Beat This! 소형(CPJKU, MIT; ONNX 는 beat-this-rs 의 mel_spectrogram.onnx·beat_this_small.onnx)
/// 22.05 kHz 모노 → 50fps 로그 멜 → 1500프레임 조각(가장자리 6) → 봉우리 → 마디 첫 박을 박에 붙임
pub fn beat_track(y: &[f32]) -> Result<Beats, String> {
    const CH: usize = 1500;
    const B: usize = 6;
    const ST: usize = CH - 2 * B;
    let mut mel_s = open_session("mel_spectrogram.onnx")?;
    let out = run(&mut mel_s, "audio_pcm", vec![1, y.len() as i64], y.to_vec(), &["mel_spectrogram"])?;
    drop(mel_s);
    let (shape, mel) = &out[0];
    let t_len = shape[1] as usize;
    if t_len < 20 {
        return Err("소리가 너무 짧습니다".into());
    }
    let mut bt = open_session("beat_this_small.onnx")?;
    let mut starts: Vec<i64> = Vec::new();
    let mut pos = -(B as i64);
    while pos < t_len as i64 - B as i64 {
        starts.push(pos);
        pos += ST as i64;
    }
    if t_len > ST {
        if let Some(l) = starts.last_mut() {
            *l = t_len as i64 - (CH as i64 - B as i64);
        }
    }
    let mut beat = vec![-1000f32; t_len];
    let mut down = vec![-1000f32; t_len];
    for &s in starts.iter().rev() {
        let a = s.max(0) as usize;
        let e = ((s + CH as i64) as usize).min(t_len);
        let pl = (-s).max(0) as usize;
        let pr = (s + CH as i64 - t_len as i64).clamp(0, B as i64) as usize;
        let ct = pl + (e - a) + pr;
        let mut data = vec![0f32; ct * 128];
        data[pl * 128..(pl + e - a) * 128].copy_from_slice(&mel[a * 128..e * 128]);
        let o = run(&mut bt, "spectrogram", vec![1, ct as i64, 128], data, &["beat", "downbeat"])?;
        let w = s + B as i64;
        for i in 0..ct.saturating_sub(2 * B) {
            let d = w + i as i64;
            if d >= 0 && (d as usize) < t_len {
                beat[d as usize] = o[0].1[B + i];
                down[d as usize] = o[1].1[B + i];
            }
        }
    }
    let peaks = |x: &[f32]| -> Vec<f64> {
        let n = x.len();
        let mut p: Vec<usize> = Vec::new();
        for i in 0..n {
            if x[i] <= 0.0 {
                continue;
            }
            if (i.saturating_sub(3)..(i + 4).min(n)).any(|j| x[j] > x[i]) {
                continue;
            }
            p.push(i);
        }
        // 이웃한 봉우리는 평균 하나로
        let mut out: Vec<f64> = Vec::new();
        let mut cnt = 0.0;
        let mut last = usize::MAX;
        for q in p {
            if last != usize::MAX && q - last <= 1 {
                cnt += 1.0;
                let m = out.last_mut().unwrap();
                *m += (q as f64 - *m) / cnt;
            } else {
                out.push(q as f64);
                cnt = 1.0;
            }
            last = q;
        }
        out.into_iter().map(|f| f / 50.0).collect()
    };
    let beats = peaks(&beat);
    let mut downbeats: Vec<f64> = peaks(&down)
        .into_iter()
        .filter_map(|d| beats.iter().cloned().min_by(|a, b| (a - d).abs().total_cmp(&(b - d).abs())))
        .collect();
    downbeats.sort_by(|a, b| a.total_cmp(b));
    downbeats.dedup();
    Ok(Beats { beats, downbeats })
}

/// 마디 첫 박 위치와 마디당 박 수(3 또는 4). bpm·phase 는 fit_tempo 결과 (원래 시간)
pub fn bar_phase(b: &Beats, bpm: f64, phase: f64) -> Option<(f64, usize)> {
    if b.downbeats.len() < 4 || b.beats.len() < 8 {
        return None;
    }
    // 마디당 박 수: 마디 첫 박 사이 박 개수의 최빈값
    let idx: Vec<usize> = b.downbeats.iter().filter_map(|d| b.beats.iter().position(|x| (x - d).abs() < 1e-6)).collect();
    let mut cnt = [0usize; 13];
    for w in idx.windows(2) {
        let d = w[1] - w[0];
        if d < 13 {
            cnt[d] += 1;
        }
    }
    let bpb = if cnt[3] > cnt[4] { 3 } else { 4 };
    let p4 = 60.0 / bpm;
    // 마디 첫 박들이 fit_tempo 의 박 격자에서 몇 번째 박 자리에 많이 오는지
    let mut votes = vec![0usize; bpb];
    for d in &b.downbeats {
        let k = ((d - phase) / p4).round() as i64;
        votes[k.rem_euclid(bpb as i64) as usize] += 1;
    }
    let r = (0..bpb).max_by_key(|i| votes[*i]).unwrap_or(0);
    let bar = bpb as f64 * p4;
    let first = (phase + r as f64 * p4).rem_euclid(bar);
    Some((first, bpb))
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
    sorted.sort_by(|a, b| a.total_cmp(b));
    let delta = sorted[sorted.len() * 6 / 10] * 0.5;
    let emax = sorted.last().copied().unwrap_or(0.0);
    if emax <= 1e-6 {
        return vec![];
    }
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
        // 무음·아주 작은 소리는 타격이 아님
        if v <= 0.0 || v < emax * 0.05 || v < avg + delta || (i as isize - last) <= 4 {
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
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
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

    /// 프레임 10 ms 짜리 합성 곡선: (음높이, 짧은 창 크기 dB, 확신도)
    fn syl_notes(midi: &[f64], db: &[f32], per: &[f32]) -> Vec<ANote> {
        let voiced: Vec<bool> = per.iter().map(|p| *p > 0.45).collect();
        segment_melody_with(midi, &voiced, 0.01, Some(Syllables { db, per }))
    }

    #[test]
    fn same_pitch_syllables_split_at_dip() {
        // "다-다": 같은 높이 0.7초, 가운데 50 ms 동안 크기가 15 dB 떨어졌다 다시 커짐 (유성은 유지)
        let n = 70;
        let midi = vec![60.0; n];
        let db: Vec<f32> = (0..n).map(|t| if (33..38).contains(&t) { -25.0 } else { -10.0 }).collect();
        let per = vec![0.9f32; n];
        let v = syl_notes(&midi, &db, &per);
        assert_eq!(v.len(), 2, "{:?}", v);
        assert_eq!(v[0].vel, 90);
        assert_eq!(v[1].vel, REARTIC_VEL);
        assert!((v[1].start - 0.37).abs() < 0.03, "{:?}", v);
        // 박 맞출 때(16분 = 0.125초) 다시 붙지 않음
        let q = crate::audio_arrange::quantize_mono_with(&v, 0.125, 0.125, true);
        assert_eq!(q.len(), 2, "{:?}", q);
        assert_eq!(q[0].end, q[1].start);
    }

    #[test]
    fn unvoiced_reentry_splits() {
        // 무성 자음 3프레임 (확신도만 떨어짐, 거른 유성은 이어짐)
        let n = 60;
        let midi = vec![62.0; n];
        let db = vec![-10.0f32; n];
        let per: Vec<f32> = (0..n).map(|t| if (28..31).contains(&t) { 0.1 } else { 0.9 }).collect();
        let voiced = vec![true; n];
        let v = segment_melody_with(&midi, &voiced, 0.01, Some(Syllables { db: &db, per: &per }));
        assert_eq!(v.len(), 2, "{:?}", v);
        assert_eq!(v[1].vel, REARTIC_VEL);
    }

    #[test]
    fn vibrato_stays_one_note() {
        // 떨림: ±0.4 반음, 6 Hz, 크기도 ±2.5 dB 로 출렁임 → 한 음
        let n = 150;
        let midi: Vec<f64> = (0..n).map(|t| 60.0 + 0.4 * (2.0 * std::f64::consts::PI * 6.0 * t as f64 * 0.01).sin()).collect();
        let db: Vec<f32> = (0..n).map(|t| -10.0 + 2.5 * (2.0 * std::f32::consts::PI * 6.0 * t as f32 * 0.01).sin()).collect();
        let per = vec![0.9f32; n];
        let v = syl_notes(&midi, &db, &per);
        assert_eq!(v.len(), 1, "{:?}", v);
    }

    #[test]
    fn short_voicing_glitch_still_merges() {
        // 유성 끊김 30 ms(잡음) → 표시 없음, 박 맞추면 한 음 / 80 ms 끊김 → 다시 부름
        let mk = |gap: usize| {
            let n = 40 + gap + 40;
            let midi = vec![64.0; n];
            let db = vec![-10.0f32; n];
            let per: Vec<f32> = (0..n).map(|t| if (40..40 + gap).contains(&t) { 0.1 } else { 0.9 }).collect();
            syl_notes(&midi, &db, &per)
        };
        let a = mk(3);
        assert_eq!(a.len(), 2);
        assert_eq!(a[1].vel, 90);
        // 8분(0.25초) 격자: 두 음이 맞닿게 됨 → 표시 없으면 이어 붙임, 표시 있으면 따로
        let qa = crate::audio_arrange::quantize_mono_with(&a, 0.25, 0.25, true);
        assert_eq!(qa.len(), 1, "{:?} -> {:?}", a, qa);
        let b = mk(8);
        assert_eq!(b[1].vel, REARTIC_VEL);
        let qb = crate::audio_arrange::quantize_mono_with(&b, 0.25, 0.25, true);
        assert_eq!(qb.len(), 2, "{:?} -> {:?}", b, qb);
        assert_eq!(qb[0].end, qb[1].start);
    }

    #[test]
    fn melody_gaps_filled_from_lead() {
        let n = |s: f64, e: f64, p: u8| ANote { start: s, end: e, pitch: p, vel: 80 };
        // 멜로디: 0~2초, 8~10초 (2~8초 6초 빔). 선율 줄은 0.5초마다
        let mut mel = vec![n(0.0, 2.0, 72), n(8.0, 10.0, 72)];
        let lead: Vec<ANote> = (0..20).map(|i| n(i as f64 * 0.5, i as f64 * 0.5 + 0.4, 67)).collect();
        let (added, gaps) = fill_melody_gaps(&mut mel, &lead, 10.0, 3.0);
        assert_eq!(gaps, 1);
        assert!(added >= 10);
        assert!(mel.iter().filter(|x| x.pitch == 67).all(|x| x.start > 2.0 && x.end < 8.0));
        // 짧은 쉼(3초 미만)은 그대로
        let mut m2 = vec![n(0.0, 2.0, 72), n(4.0, 10.0, 72)];
        assert_eq!(fill_melody_gaps(&mut m2, &lead, 10.0, 3.0), (0, 0));
    }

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
        let smf = parts_to_smf(&[p], 120.0, 4);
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
    #[test]
    fn lead_line_follows_loud_line() {
        let n = |s: f64, e: f64, p: u8, v: u8| ANote { start: s, end: e, pitch: p, vel: v };
        // 큰 선율(72→74→76)과 작은 반주(60) 가 겹침 → 선율만 한 줄로
        let poly = vec![n(0.0, 1.0, 72, 100), n(1.0, 2.0, 74, 100), n(2.0, 3.0, 76, 100), n(0.0, 3.0, 60, 40), n(3.0, 4.0, 60, 40)];
        let l = lead_line(&poly, 55, 0.08);
        assert_eq!(l.iter().filter(|x| x.start < 3.0 - 1e-9).map(|x| x.pitch).collect::<Vec<_>>(), vec![72, 74, 76]);
        for w in l.windows(2) {
            assert!(w[0].end <= w[1].start + 1e-9);
        }
        assert!(lead_line(&[], 55, 0.08).is_empty());
    }

}
