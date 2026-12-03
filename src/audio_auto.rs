//! 음원 채보 '보컬 있음 / 보컬 없음' 자동 방식과 6분 넘는 곡의 구간 고르기.
//!
//! 사용자는 보컬이 있는지만 고르고, 서버에 한 번만 보내(반주 정보까지) 받은 소리 비율·빠르기로 그 안에서 방식을 고른다.
//! - 보컬 있음: 빠르고 드럼이 세면 리듬게임곡, 드럼·베이스·기타가 다 들리면 밴드 곡, 그 밖은 노래 곡 고품질(한 사람 악보)
//! - 보컬 없음: 빠르고 드럼이 세면 리듬게임곡, 피아노 독주면 피아노 곡(내 PC), 그 밖은 OST 고품질
//!
//! 모든 채보는 server_result 의 기억(마지막 결과 하나)을 써서 서버에 다시 보내지 않는다.
//! 서버가 안 되면(횟수 다 씀, 꺼짐 등) 내 PC 방식으로 넘어간다: 보컬 있음은 노래 방식, 보컬 없음은 일반 (convert::load_song).
//!
//! 구간 고르기: 6분 넘는 곡은 크로마 자기 유사도로 되풀이 길이(45~300초)를 찾아 한 바퀴만 추천,
//! 못 찾으면 앞 6분. 고른 구간은 trim_to_wav 로 임시 WAV 를 만들어 그 파일을 채보한다.

use crate::audio_server::MAX_SECS;
use crate::progress::Progress;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

type Log<'a> = crate::audio::Log<'a>;

// ---------------------------------------------------------------- 자동 방식

/// 자동 방식이 간 길 (채보 창의 편곡 후보 줄을 보일지 정할 때도 씀)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoRoute {
    /// 노래 곡 (고품질 서버, 한 사람 멜로디·코드): 편곡 후보가 다름
    Song,
    /// 밴드 노래 곡 (밴드 곡 고품질: 베이스·드럼은 원곡에서)
    Band,
    /// 빠르고 드럼이 센 곡 (리듬게임곡 고품질)
    Rhythm,
    /// 연주곡 (OST 고품질)
    Ost,
    /// 피아노 독주 (내 PC 피아노 모델, 가장 정확)
    Piano,
    /// 서버를 못 써 내 PC 방식
    Local,
}

/// 자동 방식이 고른 길과 까닭
#[derive(Debug, Clone, PartialEq)]
pub struct AutoPick {
    pub route: AutoRoute,
    /// 기록에 남길 까닭 (한국어)
    pub why: String,
}

/// 자동 방식 실패: Fallback 은 서버를 못 써서 내 PC 방식으로 넘어가도 되는 경우, Fail 은 그대로 오류
#[derive(Debug, Clone, PartialEq)]
pub enum AutoErr {
    Fallback(String),
    Fail(String),
}

/// 자동 방식 결과: 서버로 만든 MIDI(SMF), 또는 내 PC 방식으로 다시 읽으라는 뜻
#[derive(Debug, Clone, PartialEq)]
pub enum AutoOut {
    Smf(Vec<u8>),
    Local(crate::audio::AudioMode),
}

/// 보컬 비율이 이 이상이면 노래가 뚜렷함 (사용자가 '보컬 없음'을 골랐을 때 알림만)
const VOCAL_SONG: f64 = 0.12;
/// 이 아래면 노래가 거의 없음 (사용자가 '보컬 있음'을 골랐을 때 알림만)
const VOCAL_FEW: f64 = 0.03;
/// 밴드: 드럼·베이스·기타가 모두 이만큼은 들릴 때
const BAND_DRUMS: f64 = 0.10;
const BAND_BASS: f64 = 0.06;
const BAND_GUITAR: f64 = 0.08;
/// 리듬게임곡: 드럼이 이만큼 들리고, 빠르기가 RHYTHM_BPM 이상이거나 킥·스네어가 초당 RHYTHM_HITS 번 이상
const RHYTHM_DRUMS: f64 = 0.10;
const RHYTHM_BPM: f64 = 160.0;
const RHYTHM_HITS: f64 = 3.5;
/// 피아노 독주: 피아노가 소리의 대부분이고 드럼·베이스·보컬이 거의 없을 때
const PIANO_SOLO: f64 = 0.6;
const PIANO_REST: f64 = 0.04;

fn pct(x: f64) -> String {
    format!("{:.0}%", x * 100.0)
}

/// 서버가 잰 소리 비율 (backing.share, 0~1). 반주 오류면 None
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Shares {
    vocals: f64,
    bass: f64,
    drums: f64,
    guitar: f64,
    piano: f64,
}

fn shares(res: &Value) -> Option<Shares> {
    let b = res.get("backing")?;
    if b.get("error").is_some() {
        return None;
    }
    let s = b.get("share")?;
    let g = |k: &str| s.get(k).and_then(|v| v.as_f64()).filter(|v| v.is_finite()).unwrap_or(0.0);
    let vocals = s.get("vocals").or_else(|| s.get("vocal")).and_then(|v| v.as_f64()).filter(|v| v.is_finite())?;
    Some(Shares { vocals, bass: g("bass"), drums: g("drums"), guitar: g("guitar"), piano: g("piano") })
}

/// 서버 결과 MIDI 의 멜로디 트랙 이름별 음 수: (Vocal 음, Ins 음). 서버는 노래 부분을 Vocal, 악기 부분을 Ins 로 적는다
fn melody_track_counts(res: &Value) -> Option<(usize, usize)> {
    let b64 = res.get("transcription_mid_b64").and_then(|v| v.as_str())?;
    let mid = crate::audio_server::b64_decode(b64).ok()?;
    let song = crate::midi_io::read_midi_bytes(&mid, false, false).ok()?;
    let (mut v, mut i) = (0usize, 0usize);
    for t in &song.tracks {
        let name = t.name.trim().to_lowercase();
        if name.starts_with("vocal") {
            v += t.notes.len();
        } else if name.starts_with("ins") {
            i += t.notes.len();
        }
    }
    Some((v, i))
}

/// 서버 빠르기 (BPM)
fn server_bpm(res: &Value) -> Option<f64> {
    res.get("bpm").and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))).filter(|v| v.is_finite() && *v > 0.0)
}

/// 서버 드럼 채보의 킥·스네어 타격이 초당 몇 번인지 (드럼이 친 구간 안에서). 서버 빠르기가 절반으로 잡혀도 빠른 곡을 알아보려고
fn kick_snare_rate(res: &Value) -> Option<f64> {
    let a = res.get("backing")?.get("drums")?.as_array()?;
    let mut ts: Vec<f64> = a
        .iter()
        .filter_map(|n| {
            let t = n.get(0)?.as_f64()?;
            let p = n.get(1)?.as_f64()? as i64;
            (35..=40).contains(&p).then_some(t)
        })
        .collect();
    if ts.len() < 32 {
        return None;
    }
    ts.sort_by(|a, b| a.total_cmp(b));
    let span = ts[ts.len() - 1] - ts[0];
    (span >= 10.0).then(|| ts.len() as f64 / span)
}

/// 빠르고 드럼이 센 곡인지 (리듬게임곡 방식): Some(까닭)
fn rhythm_why(res: &Value, sh: &Shares) -> Option<String> {
    if sh.drums < RHYTHM_DRUMS {
        return None;
    }
    let bpm = server_bpm(res);
    let rate = kick_snare_rate(res);
    if bpm.is_some_and(|b| b >= RHYTHM_BPM) || rate.is_some_and(|r| r >= RHYTHM_HITS) {
        Some(format!(
            "드럼 {}, 빠르기 {}{}",
            pct(sh.drums),
            bpm.map(|b| format!("{:.0}", b)).unwrap_or_else(|| "-".into()),
            rate.map(|r| format!(", 킥·스네어 초당 {:.1}번", r)).unwrap_or_default()
        ))
    } else {
        None
    }
}

/// 사용자가 고른 '보컬 있음 / 없음' 안에서 서버 결과로 알맞은 방식을 고른다
pub fn pick_route(res: &Value, vocal: bool) -> AutoPick {
    let sh = shares(res);
    let pick = |route: AutoRoute, what: &str, why: String| AutoPick { route, why: format!("자동({}): {} ({})", if vocal { "보컬 있음" } else { "보컬 없음" }, what, why) };
    let Some(sh) = sh else {
        // 소리 비율을 모르면 기본 방식으로
        return if vocal {
            pick(AutoRoute::Song, "노래 곡 고품질로", "곡 소리 비율을 받지 못함".into())
        } else {
            pick(AutoRoute::Ost, "연주곡(OST) 고품질로", "곡 소리 비율을 받지 못함".into())
        };
    };
    if let Some(why) = rhythm_why(res, &sh) {
        return pick(AutoRoute::Rhythm, "빠른 곡이라 리듬게임곡 고품질로", why);
    }
    if vocal {
        if sh.drums >= BAND_DRUMS && sh.bass >= BAND_BASS && sh.guitar >= BAND_GUITAR {
            return pick(AutoRoute::Band, "밴드 곡 고품질로", format!("드럼 {}, 베이스 {}, 기타 {}", pct(sh.drums), pct(sh.bass), pct(sh.guitar)));
        }
        return pick(AutoRoute::Song, "노래 곡 고품질로", format!("보컬 {}", pct(sh.vocals)));
    }
    if sh.piano >= PIANO_SOLO && sh.drums < PIANO_REST && sh.bass < PIANO_REST && sh.vocals < PIANO_REST {
        return pick(AutoRoute::Piano, "피아노 독주라 피아노 곡(내 PC)으로", format!("피아노 {}", pct(sh.piano)));
    }
    pick(AutoRoute::Ost, "연주곡(OST) 고품질로", format!("보컬 {}, 드럼 {}", pct(sh.vocals), pct(sh.drums)))
}

/// 고른 것과 서버가 들은 것이 크게 다르면 알림 (고른 대로 채보는 함)
fn vocal_mismatch(res: &Value, vocal: bool) -> Option<String> {
    let frac = melody_track_counts(res).filter(|(v, i)| v + i > 0).map(|(v, i)| v as f64 / (v + i) as f64);
    match shares(res).map(|s| s.vocals) {
        Some(s) if vocal && s < VOCAL_FEW && frac.map_or(true, |f| f < 0.1) => Some(format!("참고: '보컬 있음'을 골랐지만 서버가 잰 보컬이 {}로 거의 없어요. 결과가 이상하면 '보컬 없음'으로 다시 해 보세요", pct(s))),
        Some(s) if !vocal && s >= VOCAL_SONG => Some(format!("참고: '보컬 없음'을 골랐지만 서버가 잰 보컬이 {}예요. 결과가 이상하면 '보컬 있음'으로 다시 해 보세요", pct(s))),
        _ => None,
    }
}

static LAST_ROUTE: std::sync::Mutex<Option<AutoRoute>> = std::sync::Mutex::new(None);

/// 자동 방식이 마지막으로 간 길 (아직 없으면 None)
pub fn last_route() -> Option<AutoRoute> {
    LAST_ROUTE.lock().ok().and_then(|r| *r)
}

fn set_route(r: Option<AutoRoute>) {
    if let Ok(mut m) = LAST_ROUTE.lock() {
        *m = r;
    }
}

/// 6분 넘는 곡이라 거절된 오류인지 (자동 방식은 이때 내 PC 로 넘어가지 않고 구간을 고르게 함)
pub fn is_too_long(err: &str) -> bool {
    err.contains("곡이 너무 깁니다")
}

/// 자동 방식 채보: 서버 결과를 한 번 받아(반주 정보 포함) 보컬 있음/없음 안에서 알맞은 방식을 고른 뒤 그 방식으로 채보.
/// 고른 방식은 모두 같은 서버 결과(기억)를 써서 서버에 다시 보내지 않는다
pub fn transcribe_auto(path: &str, vocal: bool, prog: Option<&Arc<Progress>>, log: Log) -> Result<AutoOut, AutoErr> {
    let say = |m: &str| {
        if let Some(l) = log {
            l(m);
        }
    };
    let is_cancel = || prog.is_some_and(|p| p.is_cancelled());
    set_route(None);
    crate::audio_server::check_length(path).map_err(AutoErr::Fail)?;
    say("자동: 곡을 살펴보려고 고품질 채보 서버에 보내는 중");
    let res = match crate::audio_server::server_result(path, prog, log, true) {
        Ok(v) => v,
        Err(e) if is_cancel() => return Err(AutoErr::Fail(if e.is_empty() { "취소했습니다".into() } else { e })),
        Err(e) if is_too_long(&e) => return Err(AutoErr::Fail(e)),
        // 편곡 후보 다시 만들기(서버에 보내지 않음)에서 기억이 없으면 내 PC 로 넘어가지 않고 오류
        Err(e) if crate::audio_server::memo_only() => return Err(AutoErr::Fail(e)),
        Err(e) => {
            set_route(Some(AutoRoute::Local));
            return Err(AutoErr::Fallback(e));
        }
    };
    let pick = pick_route(&res, vocal);
    say(&pick.why);
    if let Some(m) = vocal_mismatch(&res, vocal) {
        say(&m);
    }
    set_route(Some(pick.route));
    let song = |why: &str| {
        say(&format!("자동: {} 서버 멜로디·코드로 만듭니다", why));
        set_route(Some(AutoRoute::Song));
        crate::audio_server::transcribe(path, prog, log).map(AutoOut::Smf).map_err(AutoErr::Fail)
    };
    let run = match pick.route {
        AutoRoute::Song => return crate::audio_server::transcribe(path, prog, log).map(AutoOut::Smf).map_err(AutoErr::Fail),
        AutoRoute::Piano => {
            // 피아노 모델을 못 받으면 OST 방식으로 (받아 둔 서버 결과를 씀)
            match crate::audio::ensure_files(crate::audio::AudioMode::Piano, prog, log) {
                Ok(()) if crate::audio::missing_files(crate::audio::AudioMode::Piano).is_empty() => return Ok(AutoOut::Local(crate::audio::AudioMode::Piano)),
                Err(e) if is_cancel() => return Err(AutoErr::Fail(e)),
                r => {
                    say(&format!("자동: 피아노 모델을 쓸 수 없어 OST 방식으로 ({})", r.err().unwrap_or_else(|| "파일 없음".into())));
                    set_route(Some(AutoRoute::Ost));
                    crate::audio_server::transcribe_ost
                }
            }
        }
        AutoRoute::Band => crate::audio_server::transcribe_band,
        AutoRoute::Rhythm => crate::audio_server::transcribe_rhythm,
        AutoRoute::Ost | AutoRoute::Local => crate::audio_server::transcribe_ost,
    };
    match run(path, prog, log) {
        Ok(v) => Ok(AutoOut::Smf(v)),
        Err(e) if is_cancel() => Err(AutoErr::Fail(e)),
        // 내 PC 몫(소리 나누기 파일 등)이 안 되면 받아 둔 서버 결과로 노래 곡 방식 (서버에 다시 보내지 않음)
        Err(e) => song(&format!("고른 방식이 안 돼 ({})", e)),
    }
}

// ---------------------------------------------------------------- 시간 글자

/// 초 → "m:ss"
pub fn mmss(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// "m:ss" / "m:ss.s" / "초" → 초
pub fn parse_mmss(s: &str) -> Option<f64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let v = match s.split_once(':') {
        Some((m, sec)) => {
            let m: f64 = m.trim().parse().ok()?;
            let sec: f64 = sec.trim().parse().ok()?;
            if !(0.0..60.0).contains(&sec) {
                return None;
            }
            m * 60.0 + sec
        }
        None => s.parse().ok()?,
    };
    (v.is_finite() && v >= 0.0).then_some(v)
}

// ---------------------------------------------------------------- 구간 자르기

/// path 의 start..end 초만 잘라 임시 WAV(16비트, 원래 샘플레이트·스테레오)로. 곡 이름은 그대로 둔다
pub fn trim_to_wav(path: &str, start: f64, end: f64) -> Result<PathBuf, String> {
    let (lr, sr) = crate::audio::decode_file(path)?;
    let len = lr[0].len();
    let secs = len as f64 / sr as f64;
    let s = start.max(0.0);
    let e = end.min(secs);
    if !(e - s >= 1.0) {
        return Err(format!("고른 구간이 너무 짧습니다 ({} ~ {}, 곡 길이 {})", mmss(start), mmss(end), mmss(secs)));
    }
    let a = ((s * sr as f64).round() as usize).min(len);
    let b = ((e * sr as f64).round() as usize).clamp(a, len);
    let stem = std::path::Path::new(path).file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_else(|| "음원".into());
    let base = std::env::temp_dir().join("mabimml-section");
    let sub = format!("{}-{}", (s * 10.0).round() as u64, (e * 10.0).round() as u64);
    let dir = base.join(&sub);
    let out = dir.join(format!("{}.wav", stem));
    let n = (b - a) as u32;
    // 같은 곡·같은 구간을 이미 잘라 두었으면 그대로 (편곡 후보를 다시 만들 때 서버 결과·내 PC 분석 기억이 맞게: 고친 때가 바뀌지 않게)
    let src_meta = std::fs::metadata(path).ok();
    let tag = format!("{}|{:?}|{:?}", path, src_meta.as_ref().map(|m| m.len()), src_meta.as_ref().and_then(|m| m.modified().ok()));
    let tag_file = dir.join("원본.txt");
    if let Ok(m) = std::fs::metadata(&out) {
        if m.len() == 44 + n as u64 * 4 && std::fs::read_to_string(&tag_file).ok().as_deref() == Some(tag.as_str()) {
            return Ok(out);
        }
    }
    // 다른 구간·다른 곡으로 잘라 둔 것은 지운다 (한 번에 한 곡만 채보)
    if let Ok(rd) = std::fs::read_dir(&base) {
        for d in rd.flatten() {
            let _ = std::fs::remove_dir_all(d.path());
        }
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("임시 폴더를 만들지 못했습니다: {}", e))?;
    let mut w = Vec::with_capacity(44 + (b - a) * 4);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + n * 4).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes()); // PCM
    w.extend_from_slice(&2u16.to_le_bytes()); // 스테레오
    w.extend_from_slice(&sr.to_le_bytes());
    w.extend_from_slice(&(sr * 4).to_le_bytes());
    w.extend_from_slice(&4u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&(n * 4).to_le_bytes());
    for i in a..b {
        for ch in &lr {
            w.extend_from_slice(&((ch[i].clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes());
        }
    }
    std::fs::write(&out, w).map_err(|e| format!("자른 음원을 저장하지 못했습니다: {}", e))?;
    let _ = std::fs::write(&tag_file, tag);
    Ok(out)
}

// ---------------------------------------------------------------- 되풀이 찾기

/// 크로마 한 칸 간격(초)
const HOP: f64 = 0.5;
/// 비교할 때 묶는 칸 수 (4초): 한 칸씩은 같은 조의 다른 마디와도 비슷해서
const EMB: usize = 8;
/// 찾는 되풀이 길이 (초)
const MIN_T: f64 = 45.0;
const MAX_T: f64 = 300.0;
/// 묶음 유사도가 이 이상인 칸을 '같은 곳'으로
const HIT_SIM: f32 = 0.75;
/// 되풀이로 칠 조건: 같은 곳 비율, 평균 유사도가 다른 길이들(가운데값)보다 이만큼 높음
const HIT_FRAC: f64 = 0.6;
const CONTRAST: f64 = 0.2;

/// 모노 소리 → 0.5초마다 12음 크로마(평균 뺀 단위 벡터, 조용한 칸은 0)와 칸별 크기
fn chroma_frames(mono: &[f32], sr: u32) -> (Vec<[f32; 12]>, Vec<f32>) {
    // 약 11 kHz 로 거칠게 줄임 (상자 평균) — 빠르게
    let d = (sr as usize / 11025).max(1);
    let rate = sr as f64 / d as f64;
    let x: Vec<f32> = mono.chunks(d).map(|c| c.iter().sum::<f32>() / c.len() as f32).collect();
    const N: usize = 4096;
    let hop = (rate * HOP).round() as usize;
    if x.len() < N || hop == 0 {
        return (vec![], vec![]);
    }
    let frames = (x.len() - N) / hop + 1;
    let mut planner = realfft::RealFftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(N);
    let win: Vec<f32> = (0..N).map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / N as f32).cos()).collect();
    let mut buf = fft.make_input_vec();
    let mut spec = fft.make_output_vec();
    let hz = rate as f32 / N as f32;
    let pc: Vec<Option<usize>> = (0..N / 2 + 1)
        .map(|k| {
            let f = k as f32 * hz;
            if !(80.0..=2000.0).contains(&f) {
                return None;
            }
            Some(((12.0 * (f / 440.0).log2() + 69.0).round() as i64).rem_euclid(12) as usize)
        })
        .collect();
    let mut out = Vec::with_capacity(frames);
    let mut rms = Vec::with_capacity(frames);
    for f in 0..frames {
        let seg = &x[f * hop..f * hop + N];
        rms.push((seg.iter().map(|v| v * v).sum::<f32>() / N as f32).sqrt());
        for k in 0..N {
            buf[k] = seg[k] * win[k];
        }
        let _ = fft.process(&mut buf, &mut spec);
        let mut c = [0f32; 12];
        for (k, v) in spec.iter().enumerate() {
            if let Some(p) = pc[k] {
                c[p] += v.norm_sqr();
            }
        }
        let mut c2 = [0f32; 12];
        for i in 0..12 {
            c2[i] = (1.0 + c[i].sqrt()).ln();
        }
        let m = c2.iter().sum::<f32>() / 12.0;
        for v in c2.iter_mut() {
            *v -= m;
        }
        let n = c2.iter().map(|v| v * v).sum::<f32>().sqrt();
        if n > 1e-3 {
            for v in c2.iter_mut() {
                *v /= n;
            }
        } else {
            c2 = [0.0; 12];
        }
        out.push(c2);
    }
    (out, rms)
}

/// 크로마 칸들에서 되풀이 길이(칸 수)와 그 길이의 (같은 곳 비율, 평균 유사도). 뚜렷하지 않으면 None
fn find_period(ch: &[[f32; 12]]) -> Option<(usize, f64, f64)> {
    let n = ch.len();
    let lo = (MIN_T / HOP).round() as usize;
    let hi = ((MAX_T / HOP).round() as usize).min(n.saturating_sub(60 + EMB));
    if hi < lo {
        return None;
    }
    let dot = |a: &[f32; 12], b: &[f32; 12]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
    let mut scores: Vec<(usize, f64, f64)> = Vec::with_capacity(hi - lo + 1);
    let mut d = Vec::with_capacity(n);
    for lag in lo..=hi {
        d.clear();
        d.extend((0..n - lag).map(|t| dot(&ch[t], &ch[t + lag])));
        // EMB 칸씩 묶은 평균 (미끄럼 합)
        let m = d.len() - EMB + 1;
        let mut s: f32 = d[..EMB].iter().sum();
        let (mut hits, mut sum) = (0usize, 0f64);
        for t in 0..m {
            if t > 0 {
                s += d[t + EMB - 1] - d[t - 1];
            }
            let w = s / EMB as f32;
            sum += w as f64;
            if w >= HIT_SIM {
                hits += 1;
            }
        }
        scores.push((lag, hits as f64 / m as f64, sum / m as f64));
    }
    let mut means: Vec<f64> = scores.iter().map(|x| x.2).collect();
    means.sort_by(|a, b| a.total_cmp(b));
    let med = means[means.len() / 2];
    let best = scores.iter().map(|x| x.2).fold(f64::MIN, f64::max);
    let ok = |i: usize| {
        let (_, h, m) = scores[i];
        h >= HIT_FRAC && m - med >= CONTRAST && m >= best - 0.05
    };
    // 조건에 드는 가장 짧은 길이(두 바퀴·세 바퀴가 아닌 한 바퀴), 이웃보다 높은 봉우리만
    (0..scores.len())
        .find(|&i| ok(i) && (i == 0 || scores[i].2 >= scores[i - 1].2) && (i + 1 == scores.len() || scores[i].2 >= scores[i + 1].2))
        .map(|i| scores[i])
}

/// 모노 소리로 구간 추천: (시작초, 끝초, 까닭)
pub fn suggest_from_mono(mono: &[f32], sr: u32) -> (f64, f64, String) {
    let secs = mono.len() as f64 / sr as f64;
    let front = (0.0, secs.min(MAX_SECS), "반복을 찾지 못해 앞 6분".to_string());
    let (ch, rms) = chroma_frames(mono, sr);
    let Some((lag, hit, _)) = find_period(&ch) else {
        return front;
    };
    let period = lag as f64 * HOP;
    // 시작: 처음으로 소리가 뚜렷해지는 곳 (조용한 앞부분은 건너뜀)
    let mut sorted = rms.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let p95 = sorted.get(sorted.len() * 95 / 100).copied().unwrap_or(0.0);
    let first = rms.iter().position(|&r| r >= p95 * 0.1).unwrap_or(0);
    let start = (first as f64 * HOP - 0.5).max(0.0);
    let end = (start + period + 2.0).min(start + MAX_SECS).min(secs);
    (start, end, format!("곡이 {}마다 되풀이돼 한 바퀴만 골랐어요 (같은 부분 {})", mmss(period), pct(hit)))
}

/// 6분 넘는 곡이면 채보할 구간 추천 (시작초, 끝초, 까닭). 6분 이하이거나 읽지 못하면 None
pub fn suggest_section(path: &str) -> Option<(f64, f64, String)> {
    inspect(path).ok().and_then(|(_, s)| s)
}

/// 곡 길이(초)와, 6분 넘으면 추천 구간. 머리에 길이가 있으면 6분 이하일 때 풀지 않고 끝
pub fn inspect(path: &str) -> Result<(f64, Option<(f64, f64, String)>), String> {
    if let Some(secs) = crate::audio::probe_secs(path) {
        if secs <= MAX_SECS + 0.05 {
            return Ok((secs, None));
        }
    }
    let (lr, sr) = crate::audio::decode_file(path)?;
    let secs = lr[0].len() as f64 / sr as f64;
    if secs <= MAX_SECS + 0.05 {
        return Ok((secs, None));
    }
    let mono: Vec<f32> = lr[0].iter().zip(lr[1].iter()).map(|(a, b)| (a + b) * 0.5).collect();
    drop(lr);
    Ok((secs, Some(suggest_from_mono(&mono, sr))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 간단한 난수 (시험 재현용)
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) as u32
        }
    }

    /// 0.5초짜리 음(사인파 화음)을 이어 붙인 소리. pitches 는 칸마다 MIDI 음 둘
    fn tones(pitches: &[(u8, u8)], sr: u32) -> Vec<f32> {
        let per = (sr as f64 * 0.5) as usize;
        let mut out = Vec::with_capacity(pitches.len() * per);
        for &(a, b) in pitches {
            let fa = 440.0 * 2f64.powf((a as f64 - 69.0) / 12.0);
            let fb = 440.0 * 2f64.powf((b as f64 - 69.0) / 12.0);
            for _ in 0..per {
                let t = out.len() as f64 / sr as f64;
                out.push((0.3 * (2.0 * std::f64::consts::PI * fa * t).sin() + 0.2 * (2.0 * std::f64::consts::PI * fb * t).sin()) as f32);
            }
        }
        out
    }

    fn rand_pitches(r: &mut Lcg, n: usize) -> Vec<(u8, u8)> {
        (0..n).map(|_| (48 + (r.next() % 24) as u8, 60 + (r.next() % 24) as u8)).collect()
    }

    #[test]
    fn loop_period_found() {
        let sr = 8000;
        let mut r = Lcg(7);
        // 60초(120칸) 무늬를 15번 = 15분
        let pat = rand_pitches(&mut r, 120);
        let all: Vec<(u8, u8)> = (0..15).flat_map(|_| pat.iter().copied()).collect();
        let x = tones(&all, sr);
        let t0 = std::time::Instant::now();
        let (s, e, why) = suggest_from_mono(&x, sr);
        assert!(t0.elapsed().as_secs_f64() < 10.0);
        assert!((e - s - 62.0).abs() < 1.5, "구간 {}~{} {}", s, e, why);
        assert!(s < 1.0);
        assert!(why.contains("1:00"), "{}", why);
    }

    #[test]
    fn no_loop_in_random() {
        let sr = 8000;
        let mut r = Lcg(11);
        // 되풀이 없는 음 15분
        let all = rand_pitches(&mut r, 1800);
        let x = tones(&all, sr);
        let (s, e, why) = suggest_from_mono(&x, sr);
        assert_eq!((s, e), (0.0, MAX_SECS));
        assert!(why.contains("반복을 찾지 못해"));
        // 백색 잡음도
        let noise: Vec<f32> = (0..sr as usize * 600).map(|_| (r.next() as f32 / u32::MAX as f32 - 0.5) * 0.5).collect();
        let (s, e, _) = suggest_from_mono(&noise, sr);
        assert_eq!((s, e), (0.0, MAX_SECS));
    }

    #[test]
    fn trim_length() {
        let sr = 22050u32;
        let mut r = Lcg(3);
        let x = tones(&rand_pitches(&mut r, 40), sr); // 20초
        // 원본 WAV 만들기 (모노 16비트)
        let dir = std::env::temp_dir().join(format!("mabimml-trim-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("원본.wav");
        let n = x.len() as u32;
        let mut w = Vec::new();
        w.extend_from_slice(b"RIFF");
        w.extend_from_slice(&(36 + n * 2).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt ");
        w.extend_from_slice(&16u32.to_le_bytes());
        w.extend_from_slice(&1u16.to_le_bytes());
        w.extend_from_slice(&1u16.to_le_bytes());
        w.extend_from_slice(&sr.to_le_bytes());
        w.extend_from_slice(&(sr * 2).to_le_bytes());
        w.extend_from_slice(&2u16.to_le_bytes());
        w.extend_from_slice(&16u16.to_le_bytes());
        w.extend_from_slice(b"data");
        w.extend_from_slice(&(n * 2).to_le_bytes());
        for v in &x {
            w.extend_from_slice(&((v * 32767.0) as i16).to_le_bytes());
        }
        std::fs::write(&src, w).unwrap();
        let out = trim_to_wav(src.to_str().unwrap(), 5.0, 12.5).unwrap();
        assert_eq!(out.file_stem().unwrap().to_string_lossy(), "원본");
        let (lr, sr2) = crate::audio::decode_file(out.to_str().unwrap()).unwrap();
        assert_eq!(sr2, sr);
        assert!((lr[0].len() as f64 / sr as f64 - 7.5).abs() < 0.01, "{}", lr[0].len());
        // 같은 구간을 다시 자르면 새로 쓰지 않는다 (서버 결과 기억의 열쇠인 고친 때가 그대로)
        let t1 = std::fs::metadata(&out).unwrap().modified().unwrap();
        let again = trim_to_wav(src.to_str().unwrap(), 5.0, 12.5).unwrap();
        assert_eq!(again, out);
        assert_eq!(std::fs::metadata(&again).unwrap().modified().unwrap(), t1);
        // 곡보다 긴 끝은 곡 끝까지
        let out = trim_to_wav(src.to_str().unwrap(), 15.0, 100.0).unwrap();
        let (lr, _) = crate::audio::decode_file(out.to_str().unwrap()).unwrap();
        assert!((lr[0].len() as f64 / sr as f64 - 5.0).abs() < 0.01);
        assert!(trim_to_wav(src.to_str().unwrap(), 19.5, 30.0).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn time_text() {
        assert_eq!(mmss(83.4), "1:23");
        assert_eq!(parse_mmss("1:23"), Some(83.0));
        assert_eq!(parse_mmss(" 90 "), Some(90.0));
        assert_eq!(parse_mmss("2:05.5"), Some(125.5));
        assert_eq!(parse_mmss("1:75"), None);
        assert_eq!(parse_mmss("abc"), None);
    }

    /// 트랙 이름·음 수로 서버 결과 MIDI 를 만든다
    fn fake_mid(tracks: &[(&str, usize)]) -> String {
        let mut parts = Vec::new();
        for (name, n) in tracks {
            let notes = (0..*n).map(|i| crate::audio::ANote { start: i as f64 * 0.5, end: i as f64 * 0.5 + 0.4, pitch: 60 + (i % 12) as u8, vel: 90 }).collect();
            parts.push(crate::audio::Part { name: name.to_string(), notes, ..Default::default() });
        }
        let smf = crate::audio::parts_to_smf(&parts, 120.0, 4);
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for c in smf.chunks(3) {
            let v = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            for k in 0..=c.len() {
                out.push(A[(v >> (18 - 6 * k) & 63) as usize] as char);
            }
        }
        out
    }

    #[test]
    fn auto_routes() {
        use AutoRoute as R;
        let r = |bpm: f64, v: f64, b: f64, d: f64, g: f64, p: f64| {
            json!({"bpm": bpm, "transcription_mid_b64": fake_mid(&[("Vocal", 100)]), "backing": {"share": {"vocals": v, "bass": b, "drums": d, "guitar": g, "piano": p, "other": 0.2}}})
        };
        // 보컬 있음: 발라드 → 노래 곡, 밴드 → 밴드, 빠르고 드럼 셈 → 리듬게임곡
        assert_eq!(pick_route(&r(80.0, 0.4, 0.1, 0.05, 0.0, 0.2), true).route, R::Song);
        assert_eq!(pick_route(&r(128.0, 0.3, 0.12, 0.2, 0.15, 0.0), true).route, R::Band);
        let p = pick_route(&r(180.0, 0.3, 0.12, 0.2, 0.15, 0.0), true);
        assert_eq!(p.route, R::Rhythm, "{:?}", p);
        assert!(p.why.contains("보컬 있음"), "{}", p.why);
        // 기타가 거의 없는 곡은 밴드가 아님
        assert_eq!(pick_route(&r(120.0, 0.3, 0.2, 0.2, 0.01, 0.1), true).route, R::Song);
        // 보컬 없음: 피아노 독주 → 피아노, 빠른 곡 → 리듬게임곡, 그 밖 → OST
        assert_eq!(pick_route(&r(90.0, 0.0, 0.01, 0.0, 0.0, 0.85), false).route, R::Piano);
        assert_eq!(pick_route(&r(175.0, 0.0, 0.1, 0.25, 0.05, 0.1), false).route, R::Rhythm);
        assert_eq!(pick_route(&r(100.0, 0.0, 0.1, 0.1, 0.05, 0.3), false).route, R::Ost);
        // 서버 빠르기가 절반(90)으로 잡혀도 킥·스네어가 촘촘하면 리듬게임곡
        let mut fast = r(90.0, 0.0, 0.1, 0.25, 0.05, 0.1);
        let hits: Vec<Value> = (0..240).map(|i| json!([i as f64 * 0.25, if i % 2 == 0 { 36 } else { 38 }, 100])).collect();
        fast["backing"]["drums"] = json!(hits);
        assert_eq!(pick_route(&fast, false).route, R::Rhythm);
        // 소리 비율이 없으면 기본 방식
        assert_eq!(pick_route(&json!({}), true).route, R::Song);
        assert_eq!(pick_route(&json!({}), false).route, R::Ost);
        assert_eq!(pick_route(&json!({"backing": {"error": "x", "share": {"vocals": 0.0, "piano": 0.9}}}), false).route, R::Ost);
        // 고른 것과 서버가 들은 것이 크게 다르면 알림만
        assert!(vocal_mismatch(&r(100.0, 0.4, 0.1, 0.1, 0.0, 0.0), false).is_some());
        assert!(vocal_mismatch(&json!({"transcription_mid_b64": fake_mid(&[("Ins", 100)]), "backing": {"share": {"vocals": 0.0}}}), true).is_some());
        assert!(vocal_mismatch(&r(100.0, 0.4, 0.1, 0.1, 0.0, 0.0), true).is_none());
    }

    #[test]
    fn too_long_text() {
        assert!(is_too_long("곡이 너무 깁니다 (7분 00초). 고품질(서버)은 6분까지예요"));
        assert!(!is_too_long("채보 서버가 바쁩니다"));
    }
}
