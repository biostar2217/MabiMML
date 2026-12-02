//! 고품질 채보(서버): 링크나 음원을 채보 서버(57 PC, SheetSage2)에 보내 대기열에서 순서를 기다렸다가
//! 리드시트 결과(멜로디·코드, 박 격자)를 받아 MIDI 로 만든다.
//!
//! 서버 형식 (JSON): GET /api/v1/health, POST /api/v1/jobs, GET /api/v1/jobs/{id},
//! GET /api/v1/jobs/{id}/result, DELETE /api/v1/jobs/{id}. 결과는 받는 즉시 서버에서 지워진다.

use crate::audio::{ANote, Part};
use crate::progress::Progress;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

type Log<'a> = crate::audio::Log<'a>;

/// 채보 서버 주소 (앱 안에 고정 — 남븝님 지시. 시험할 때만 환경 변수 MABIMML_SS2_SERVER 로 바꿈)
pub const SERVER_URL: &str = "https://nambebmabi.com/mabimml/transcribe";

pub fn server_url() -> String {
    if let Ok(u) = std::env::var("MABIMML_SS2_SERVER") {
        if !u.trim().is_empty() {
            return u.trim().trim_end_matches('/').to_string();
        }
    }
    SERVER_URL.to_string()
}
/// 채보 서버용 PC 번호: 윈도우 MachineGuid 를 SHA-256 으로 바꾼 앞 32자 ("MabiMML-ss2-v1:" + GUID).
/// 서버는 이 번호로 PC당 하루 사용 횟수를 센다. 원래 GUID 는 보내지 않는다. 못 읽으면 설치 때 만든 임의 번호
pub fn client_id() -> String {
    use sha2::{Digest, Sha256};
    if let Some(g) = machine_guid() {
        let h = Sha256::digest(format!("MabiMML-ss2-v1:{}", g.trim().to_lowercase()).as_bytes());
        return h.iter().take(16).map(|b| format!("{:02x}", b)).collect();
    }
    let mut cfg = crate::config::load();
    if let Some(s) = cfg.get("ss2_client_id").and_then(|v| v.as_str()).filter(|s| s.len() >= 16) {
        return s.to_string();
    }
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    h.write_u32(std::process::id());
    let mut h2 = std::collections::hash_map::RandomState::new().build_hasher();
    h2.write_u64(h.finish());
    let id = format!("{:016x}{:016x}", h.finish(), h2.finish());
    cfg.insert("ss2_client_id".into(), json!(id));
    crate::config::save(&cfg);
    id
}

#[cfg(windows)]
fn machine_guid() -> Option<String> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY};
    let key: Vec<u16> = "SOFTWARE\\Microsoft\\Cryptography\0".encode_utf16().collect();
    let val: Vec<u16> = "MachineGuid\0".encode_utf16().collect();
    let mut buf = [0u16; 128];
    let mut size: u32 = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), val.as_ptr(), RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY, std::ptr::null_mut(), buf.as_mut_ptr() as *mut _, &mut size)
    };
    if r != 0 {
        return None;
    }
    let n = (size as usize / 2).saturating_sub(1).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..n]);
    if s.trim().is_empty() { None } else { Some(s) }
}

#[cfg(not(windows))]
fn machine_guid() -> Option<String> {
    None
}
/// 고품질 속도: "slow"(57 PC, 대기열) / "fast"(런포드). 설정 ss2_speed, 없으면 slow
pub fn speed() -> String {
    match crate::config::load().get("ss2_speed").and_then(|v| v.as_str()) {
        Some("fast") => "fast".into(),
        _ => "slow".into(),
    }
}

/// 오늘 남은 횟수 (서버 API v2 /api/v1/quota). 서버가 아직 v1 이면(404) 고속은 준비 중으로
#[derive(Clone, Debug, Default)]
pub struct Quota {
    pub slow: Option<(i64, i64)>,
    pub fast: Option<(i64, i64)>,
    pub fast_available: bool,
}

pub fn fetch_quota() -> Result<Quota, String> {
    let r = agent(10).get(&format!("{}/api/v1/quota", server_url())).set("X-Client-Id", &client_id()).call();
    let v: Value = match r {
        Ok(resp) => resp.into_json().map_err(|_| "남은 횟수를 읽지 못했습니다".to_string())?,
        Err(ureq::Error::Status(404, _)) => return Ok(Quota::default()),
        Err(e) => return Err(format!("남은 횟수를 확인하지 못했습니다 ({})", e.kind())),
    };
    let pair = |k: &str| {
        let o = v.get(k)?;
        Some((o.get("remaining")?.as_i64()?, o.get("limit")?.as_i64()?))
    };
    Ok(Quota {
        slow: pair("slow"),
        fast: pair("fast"),
        fast_available: v.get("fast").and_then(|f| f.get("available")).and_then(|a| a.as_bool()).unwrap_or(false),
    })
}

/// 고품질 채보 서버가 받는 가장 긴 곡 (남븝님 12-02: 6분 넘는 곡은 받지 않음)
pub const MAX_SECS: f64 = 360.0;

/// 6분 넘는 곡은 전체를 풀기 전에 거절 (파일 머리의 길이 정보로; 모르면 푼 뒤 다시 검사)
pub fn check_length(path: &str) -> Result<(), String> {
    if let Some(secs) = crate::audio::probe_secs(path) {
        if secs > MAX_SECS + 0.05 {
            return Err(too_long(secs));
        }
    }
    Ok(())
}

fn too_long(secs: f64) -> String {
    let s = secs.ceil() as u64;
    format!("곡이 너무 깁니다 ({}분 {:02}초). 고품질(서버)은 6분까지예요. 앞뒤를 잘라 6분 안으로 만들거나 내 PC 방식을 골라 주세요", s / 60, s % 60)
}

/// 올릴 소리: 서버는 24 kHz 모노로 읽으므로 그렇게 줄인 16비트 WAV (6분이면 약 17MB, 서버 한도 60MB)
fn compact_wav(path: &str) -> Result<Vec<u8>, String> {
    check_length(path)?;
    let (lr, sr) = crate::audio::decode_file(path)?;
    let secs = lr[0].len() as f64 / sr as f64;
    if secs > MAX_SECS + 0.05 {
        return Err(too_long(secs));
    }
    let mono: Vec<f32> = lr[0].iter().zip(lr[1].iter()).map(|(a, b)| (a + b) * 0.5).collect();
    let y = crate::audio::resample(&mono, sr, 24000);
    let n = y.len() as u32;
    let mut w = Vec::with_capacity(44 + y.len() * 2);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + n * 2).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes()); // PCM
    w.extend_from_slice(&1u16.to_le_bytes()); // 모노
    w.extend_from_slice(&24000u32.to_le_bytes());
    w.extend_from_slice(&48000u32.to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&(n * 2).to_le_bytes());
    for v in y {
        w.extend_from_slice(&((v.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes());
    }
    Ok(w)
}

fn agent(timeout: u64) -> ureq::Agent {
    let mut b = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(timeout))
        .user_agent(&format!("MabiMML/{}", crate::VERSION));
    if let Ok(t) = native_tls::TlsConnector::new() {
        b = b.tls_connector(Arc::new(t));
    }
    b.build()
}

/// 서버를 다시 켜는 중(502)·잠깐 몰림(503)·게이트웨이 시간 초과(504)면 몇 초 쉬고 다시 묻는다 (3번까지).
/// transport: 연결 자체가 끊긴 경우도 다시 할지 (POST 는 서버가 이미 받았을 수 있어 하지 않음)
pub fn call_retry(
    f: impl FnMut() -> Result<ureq::Response, ureq::Error>,
    prog: Option<&Arc<Progress>>,
    transport: bool,
) -> Result<ureq::Response, ureq::Error> {
    call_retry_on(f, prog, transport, &[502, 503, 504])
}

/// 작업 만들기(POST): 접수 전에 돌려주는 503 만 다시 보낸다 (502·504 는 서버가 이미 받아 횟수를 썼을 수 있음)
pub fn post_retry(f: impl FnMut() -> Result<ureq::Response, ureq::Error>, prog: Option<&Arc<Progress>>) -> Result<ureq::Response, ureq::Error> {
    call_retry_on(f, prog, false, &[503])
}

fn call_retry_on(
    mut f: impl FnMut() -> Result<ureq::Response, ureq::Error>,
    prog: Option<&Arc<Progress>>,
    transport: bool,
    codes: &[u16],
) -> Result<ureq::Response, ureq::Error> {
    const WAITS: [u64; 3] = [3, 6, 10];
    let mut k = 0;
    loop {
        let r = f();
        let again = match &r {
            Err(ureq::Error::Status(c, _)) => codes.contains(c),
            Err(ureq::Error::Transport(_)) => transport,
            _ => false,
        };
        if !again || k >= WAITS.len() {
            return r;
        }
        for _ in 0..WAITS[k] * 4 {
            std::thread::sleep(Duration::from_millis(250));
            if prog.is_some_and(|p| p.is_cancelled()) {
                return r;
            }
        }
        k += 1;
    }
}

fn read_json(r: Result<ureq::Response, ureq::Error>) -> Result<Value, String> {
    match r {
        Ok(resp) => resp.into_json::<Value>().map_err(|_| "채보 서버의 답을 읽지 못했습니다".to_string()),
        Err(ureq::Error::Status(code, resp)) => {
            let v: Value = resp.into_json().unwrap_or(Value::Null);
            let msg = v.get("error").and_then(|e| e.as_str()).map(|s| s.to_string()).unwrap_or_else(|| {
                if code == 503 { "채보 서버가 바빠요. 잠시 뒤 다시 해 보세요".to_string() } else { format!("채보 서버 오류({})", code) }
            });
            // 동시에 몰리면 503: 서버 문구가 있어도 다시 해 보라는 말을 붙인다
            let msg = if code == 503 && !msg.contains("다시") { format!("{} (잠시 뒤 다시 해 보세요)", msg) } else { msg };
            Err(msg)
        }
        Err(_) => Err("채보 서버에 연결하지 못했습니다. 서버 주소와 인터넷 연결을 확인하세요 (서버가 아직 외부 공개 전이면 같은 네트워크에서만 됩니다)".into()),
    }
}

/// 짧은 base64 해독기 (표준 알파벳, 줄바꿈·= 무시)
pub fn b64_decode(s: &str) -> Result<Vec<u8>, String> {
    let val = |c: u8| -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0;
    for &c in s.as_bytes() {
        if c == b'=' || c.is_ascii_whitespace() {
            continue;
        }
        let v = val(c).ok_or("결과 데이터가 깨졌습니다")?;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Ok(out)
}

/// 서버 결과의 박 격자: 초 → 16분음표 칸(subbeat, 분기당 4개). 결과 MIDI 는 빠르기를 고정하고
/// 첫 마디 첫 박이 마디선에 오도록 앞에 여유(lead)를 둔다.
pub struct Grid {
    pts: Vec<(f64, f64)>,
    /// 정수로 맞춘 빠르기 (MIDI 에 적는 값과 같아야 칸이 어긋나지 않는다)
    pub bpm: f64,
    lead: f64,
    pub beats_per_bar: usize,
}

const SB_PER_Q: f64 = 4.0;

impl Grid {
    pub fn from_result(res: &Value) -> Result<Grid, String> {
        let bpm = res
            .get("bpm")
            .and_then(|v| v.as_f64())
            .or_else(|| {
                let abc = res.get("abc")?.as_str()?;
                let i = abc.find("Q:1/4=")?;
                abc[i + 6..].split(|c: char| !c.is_ascii_digit()).next()?.parse::<f64>().ok()
            })
            .unwrap_or(120.0)
            .clamp(30.0, 300.0)
            .round();
        let ev: Vec<&Value> = res.get("events").and_then(|e| e.as_array()).map(|a| a.iter().collect()).unwrap_or_default();
        let mut pts: Vec<(f64, f64)> = ev.iter().filter_map(|e| Some((e.get("time")?.as_f64()?, e.get("global_subbeat")?.as_f64()?))).collect();
        pts.sort_by(|a, b| a.0.total_cmp(&b.0));
        pts.dedup_by(|a, b| (a.0 - b.0).abs() < 1e-9);
        if pts.len() < 2 {
            return Err("채보 결과에 박 정보가 없습니다".into());
        }
        // 박자표와 첫 마디 첫 박: rhythm 값의 meter, eighth_position(마디 안 8분 자리, 0 = 마디 첫 박)
        let rhythm = |e: &&Value| e.get("values").and_then(|v| v.get("rhythm")).cloned();
        let meter = ev.iter().filter_map(rhythm).find_map(|r| {
            let m = r.get("meter")?.as_array()?;
            Some((m.first()?.as_u64()? as usize, m.get(1)?.as_u64()? as usize))
        });
        let beats_per_bar = match meter {
            Some((n, 4)) if (2..=7).contains(&n) => n,
            _ => 4,
        };
        let bar = beats_per_bar as f64 * SB_PER_Q;
        // 8분 자리가 0 으로 돌아온 칸 = 마디 첫 박. 그 칸이 마디선(bar 의 배수)에 오게 lead 를 고른다
        let mut downbeat = None;
        let mut prev_pos: Option<u64> = None;
        for e in &ev {
            let (Some(r), Some(sb)) = (rhythm(e), e.get("global_subbeat").and_then(|v| v.as_f64())) else { continue };
            let Some(pos) = r.get("eighth_position").and_then(|v| v.as_u64()) else { continue };
            if pos == 0 && prev_pos.is_some_and(|p| p > 0) {
                downbeat = Some(sb);
                break;
            }
            prev_pos = Some(pos);
        }
        let lead = match downbeat {
            Some(d) => {
                let r = bar - d.rem_euclid(bar);
                if r < 1.0 { bar } else { r }
            }
            None => 2.0 * SB_PER_Q,
        };
        Ok(Grid { pts, bpm, lead, beats_per_bar })
    }

    /// 초 → subbeat (사이는 선형으로, 바깥은 끝 두 점의 기울기로)
    fn to_sb(&self, t: f64) -> f64 {
        let pts = &self.pts;
        let n = pts.len();
        if t <= pts[0].0 {
            let k = (pts[1].1 - pts[0].1) / (pts[1].0 - pts[0].0).max(1e-9);
            return pts[0].1 - (pts[0].0 - t) * k;
        }
        if t >= pts[n - 1].0 {
            let k = (pts[n - 1].1 - pts[n - 2].1) / (pts[n - 1].0 - pts[n - 2].0).max(1e-9);
            return pts[n - 1].1 + (t - pts[n - 1].0) * k;
        }
        let i = pts.partition_point(|p| p.0 <= t);
        let (a, b) = (pts[i - 1], pts[i]);
        a.1 + (t - a.0) / (b.0 - a.0).max(1e-9) * (b.1 - a.1)
    }

    /// 결과 MIDI 의 초 → 원음의 초 (snap 의 거꾸로, 음량 흐름을 찾을 때)
    pub fn to_time(&self, out_t: f64) -> f64 {
        let sb = out_t / self.q() - self.lead;
        let pts = &self.pts;
        let n = pts.len();
        let i = pts.partition_point(|p| p.1 <= sb).clamp(1, n - 1);
        let (a, b) = (pts[i - 1], pts[i]);
        a.0 + (sb - a.1) / (b.1 - a.1).max(1e-9) * (b.0 - a.0)
    }

    /// 16분음표 한 칸의 길이(초, 결과 MIDI 에서)
    pub fn q(&self) -> f64 {
        60.0 / self.bpm / SB_PER_Q
    }

    /// 원음의 초 → 결과 MIDI 의 초 (16분음표 칸에 맞춤)
    pub fn snap(&self, t: f64) -> f64 {
        (self.to_sb(t).round() + self.lead) * self.q()
    }

    /// 원음의 초 → 결과 MIDI 의 16분 칸 번호 (어긋남 phase 를 빼고 반올림)
    pub fn slot(&self, t: f64, phase: f64) -> i64 {
        (self.to_sb(t) - phase).round() as i64 + self.lead as i64
    }

    /// 칸들의 공통 어긋남 (-0.5~0.5 칸): 타격이 박보다 늘 조금 늦거나 이르면 그만큼 (원형 평균)
    pub fn phase(&self, times: &[f64]) -> f64 {
        if times.len() < 16 {
            return 0.0;
        }
        let (mut s, mut c) = (0.0f64, 0.0f64);
        for &t in times {
            let a = self.to_sb(t) * std::f64::consts::TAU;
            s += a.sin();
            c += a.cos();
        }
        s.atan2(c) / std::f64::consts::TAU
    }

    pub fn bar_slots(&self) -> i64 {
        self.beats_per_bar as i64 * SB_PER_Q as i64
    }

    /// 한 마디 길이(초, 결과 MIDI 에서)
    pub fn bar(&self) -> f64 {
        self.beats_per_bar as f64 * SB_PER_Q * self.q()
    }
}

/// 서버 결과 → (트랙들, 박 격자). 결과 MIDI 의 음을 16분음표 칸에 맞춘다. 8600 시험의 ss2_to_grid.py 와 같은 방식.
pub fn result_to_parts(res: &Value) -> Result<(Vec<Part>, Grid), String> {
    let grid = Grid::from_result(res)?;
    let mid = b64_decode(res.get("transcription_mid_b64").and_then(|v| v.as_str()).ok_or("채보 결과에 MIDI가 없습니다")?)?;
    let song = crate::midi_io::read_midi_bytes(&mid, false, false).map_err(|e| format!("채보 결과 MIDI를 읽지 못했습니다: {}", e))?;
    let ms = crate::midi_io::unit_to_ms(&song.tempos);
    let q = grid.q();
    let mut melody = Part { name: "Melody".into(), program: 73, ..Default::default() };
    let mut chords = Part { name: "Chords".into(), program: 0, ..Default::default() };
    for tr in &song.tracks {
        let is_chord = tr.name.to_lowercase().starts_with("chord");
        for n in &tr.notes {
            let s = grid.snap(ms(n.start) / 1000.0);
            let e = grid.snap(ms(n.end) / 1000.0).max(s + q);
            let a = ANote { start: s, end: e, pitch: n.pitch.clamp(0, 127) as u8, vel: (n.vel as i64).clamp(1, 127) as u8 };
            if is_chord { chords.notes.push(a) } else { melody.notes.push(a) }
        }
    }
    // 서버 멜로디는 원래 노래보다 한 옥타브 높게 나온다 (Blueming C4→C5 등, 8600 시험에서도 +12) → 한 옥타브 내려 원래 높이로
    for n in melody.notes.iter_mut() {
        n.pitch = n.pitch.saturating_sub(12).max(24);
    }
    melody.notes.sort_by(|a, b| a.start.total_cmp(&b.start).then(b.pitch.cmp(&a.pitch)));
    chords.notes.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.pitch.cmp(&b.pitch)));
    if melody.notes.is_empty() && chords.notes.is_empty() {
        return Err("채보 결과에 음이 없습니다".into());
    }
    Ok((vec![melody, chords], grid))
}

/// 링크나 음원 파일을 서버에 보내 차례를 기다렸다가 결과(JSON)를 받는다
fn submit_and_wait(path_or_url: &str, prog: Option<&Arc<Progress>>, log: Log, backing: bool) -> Result<Value, String> {
    let want_backing = if backing { "1" } else { "0" };
    let base = server_url();
    if base.is_empty() {
        return Err("고품질 채보 서버 주소가 없습니다".into());
    }
    let say = |m: &str| {
        if let Some(l) = log {
            l(m);
        }
    };
    let ag = agent(600);
    say("고품질 채보 서버에 보내는 중");
    let cid = client_id();
    let spd = speed();
    if spd == "fast" {
        say("고속으로 보냅니다");
    }
    // 이미 대기 중인 곡이 있으면(429) 그 작업을 이어서 기다림
    let send = |r: Result<ureq::Response, ureq::Error>| -> Result<Value, String> {
        match r {
            Err(ureq::Error::Status(429, resp)) => {
                let v: Value = resp.into_json().unwrap_or(Value::Null);
                // 이미 보낸 곡(다른 곡일 수 있음)의 작업은 이어받지 않는다: 두 곡이 한 악보로 섞이던 문제
                if v.get("job_id").is_some() && v.get("error").is_none() {
                    Err("이미 채보 중인 곡이 있어요. 그 곡이 끝난 뒤 다시 해 주세요".to_string())
                } else {
                    // 하루 횟수 다 씀 등: 서버 안내 + 다시 쓸 시각
                    let mut m = v.get("error").and_then(|e| e.as_str()).unwrap_or("채보 서버가 바쁩니다. 잠시 뒤 다시 해 보세요").to_string();
                    if let Some(r) = v.get("reset_at").and_then(|e| e.as_str()) {
                        if r.len() >= 16 && !m.contains(&r[11..16]) {
                            m.push_str(&format!(" (다시 쓸 수 있는 때: {} {})", &r[5..10].replace('-', "/"), &r[11..16]));
                        }
                    }
                    Err(m)
                }
            }
            other => read_json(other),
        }
    };
    let created = if crate::audio_yt::is_link(path_or_url) {
        send(post_retry(|| ag.post(&format!("{}/api/v1/jobs", base)).set("X-Client-Id", &cid).set("X-Speed", &spd).set("X-Backing", want_backing).send_json(json!({ "url": path_or_url.trim(), "speed": spd, "backing": backing })), prog))?
    } else {
        say("음원을 줄여서 보내는 중 (24kHz 모노)");
        let bytes = compact_wav(path_or_url)?;
        if bytes.len() > 60 * 1000 * 1000 {
            return Err("음원이 너무 큽니다 (서버 한도 60MB)".into());
        }
        let stem = std::path::Path::new(path_or_url).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let name = format!("{}.wav", stem);
        // 헤더에는 ASCII 만: 이름은 퍼센트 인코딩
        let enc: String = name.bytes().map(|b| if b.is_ascii_alphanumeric() || b".-_".contains(&b) { (b as char).to_string() } else { format!("%{:02X}", b) }).collect();
        send(post_retry(|| ag.post(&format!("{}/api/v1/jobs", base)).set("Content-Type", "audio/wav").set("X-Filename", &enc).set("X-Client-Id", &cid).set("X-Speed", &spd).set("X-Backing", want_backing).send_bytes(&bytes), prog))?
    };
    if let Some(n) = created.get("remaining_today").and_then(|v| v.as_i64()) {
        say(&format!("오늘 남은 고품질 채보 횟수: {}번 (한국 시간 자정에 다시 채워져요)", n));
    }
    let id = created.get("job_id").and_then(|v| v.as_str()).ok_or("채보 서버가 작업 번호를 주지 않았습니다")?.to_string();
    let cancel = |ag: &ureq::Agent| {
        let _ = ag.delete(&format!("{}/api/v1/jobs/{}", base, id)).call();
    };
    let started = std::time::Instant::now();
    loop {
        if let Some(p) = prog {
            if p.is_cancelled() {
                cancel(&ag);
                return Err("취소했습니다".into());
            }
        }
        let st = read_json(call_retry(|| ag.get(&format!("{}/api/v1/jobs/{}", base, id)).call(), prog, true))?;
        let state = st.get("state").and_then(|v| v.as_str()).unwrap_or("");
        let pos = st.get("position").and_then(|v| v.as_i64()).unwrap_or(0);
        let eta = st.get("eta_sec").and_then(|v| v.as_f64()).unwrap_or(0.0);
        match state {
            "done" => break,
            "error" => {
                return Err(st.get("error").and_then(|v| v.as_str()).unwrap_or("채보 서버에서 처리하지 못했습니다").to_string());
            }
            _ => {
                let frac = (started.elapsed().as_secs_f64() / (started.elapsed().as_secs_f64() + eta).max(1.0)).min(0.99);
                // 저속·고속 모두 서버가 주는 대기 순번을 보여 준다
                let kind = if st.get("speed").and_then(|v| v.as_str()).unwrap_or(spd.as_str()) == "fast" { "고품질(고속)" } else { "고품질(저속)" };
                let msg = if pos > 0 {
                    format!("{} 대기 {}번째 · 약 {}분 남음", kind, pos, (eta / 60.0).ceil().max(1.0) as i64)
                } else {
                    format!("{} 채보 중 · 약 {}분 남음", kind, (eta / 60.0).ceil().max(1.0) as i64)
                };
                if let Some(p) = prog {
                    p.set(Some(frac), Some(&msg));
                }
                say(&msg);
            }
        }
        // 3초마다 묻기 (취소는 0.25초마다 살핌)
        for _ in 0..12 {
            std::thread::sleep(Duration::from_millis(250));
            if prog.is_some_and(|p| p.is_cancelled()) {
                cancel(&ag);
                return Err("취소했습니다".into());
            }
        }
        if started.elapsed() > Duration::from_secs(3 * 3600) {
            cancel(&ag);
            return Err("채보 서버가 3시간 안에 끝내지 못했습니다".into());
        }
    }
    read_json(call_retry(|| ag.get(&format!("{}/api/v1/jobs/{}/result", base, id)).call(), prog, true))
}

/// 서버 코드(블록 화음)로 한 사람 악보의 반주를 만든다: 화음은 박마다 코드 음을 차례로 짚는 분산 화음,
/// 베이스는 2박마다 근음·5음. 길게 누르기만 하던 코드보다 소리가 풍성하고 글자 수는 많이 늘지 않게.
fn accompany(chords: &[ANote], grid: &Grid) -> (Part, Part) {
    let q = grid.q();
    let beat = 4.0 * q;
    let mut notes = chords.to_vec();
    notes.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.pitch.cmp(&b.pitch)));
    let mut harmony = Part { name: "Harmony".into(), program: 0, ..Default::default() };
    let mut bass = Part { name: "Bass".into(), program: 33, ..Default::default() };
    let mut i = 0;
    while i < notes.len() {
        let mut j = i;
        while j < notes.len() && (notes[j].start - notes[i].start).abs() < q * 0.5 {
            j += 1;
        }
        let span: Vec<ANote> = notes[i..j].to_vec();
        i = j;
        let start = span[0].start;
        let end = span.iter().map(|n| n.end).fold(start, f64::max);
        let root = span[0].pitch;
        let vel = span[0].vel;
        // 위 음들(4음 코드면 맨 아래 빼고)을 G3~C5 안으로
        let mut upper: Vec<u8> = span.iter().skip(if span.len() >= 4 { 1 } else { 0 }).map(|n| n.pitch).collect();
        for p in upper.iter_mut() {
            while *p < 55 {
                *p += 12;
            }
            while *p > 72 {
                *p -= 12;
            }
        }
        upper.sort();
        upper.dedup();
        if upper.is_empty() {
            continue;
        }
        let mut b_root = root;
        while b_root > 50 {
            b_root -= 12;
        }
        while b_root < 36 {
            b_root += 12;
        }
        let mut t = start;
        while t < end - q * 0.5 {
            let b = (t / beat).round() as i64;
            let len = beat.min(end - t);
            // 박마다 아래·가운데·위·가운데 음
            let k = [0usize, 1, 2, 1][(b.rem_euclid(4)) as usize].min(upper.len() - 1);
            harmony.notes.push(ANote { start: t, end: t + len, pitch: upper[k], vel });
            if b.rem_euclid(2) == 0 {
                let p = if b.rem_euclid(4) == 2 && b_root + 7 <= 55 { b_root + 7 } else { b_root };
                bass.notes.push(ANote { start: t, end: (t + 2.0 * beat).min(end), pitch: p, vel });
            }
            t += len;
        }
    }
    (harmony, bass)
}

/// 링크나 음원 파일을 서버에 보내 결과 MIDI(SMF) 를 받는다 (멜로디·코드, 한 사람 악보용)
pub fn transcribe(path_or_url: &str, prog: Option<&Arc<Progress>>, log: Log) -> Result<Vec<u8>, String> {
    let res = submit_and_wait(path_or_url, prog, log, false)?;
    let (mut parts, grid) = result_to_parts(&res)?;
    // 블록 코드 대신 분산 화음 + 베이스 (위 성부부터 멜로디 → 화음1 → 화음2 로 배정됨)
    if parts.len() >= 2 && !parts[1].notes.is_empty() {
        let (h, b) = accompany(&parts[1].notes, &grid);
        parts.truncate(1);
        parts.push(h);
        parts.push(b);
    }
    // 곡 흐름에 따른 크기 (나눈 소리가 없어 전체 크기로), 반주는 멜로디보다 한두 단계 작게
    if let Ok((lr, sr)) = crate::audio::decode_file(path_or_url) {
        let mono: Vec<f32> = lr[0].iter().zip(lr[1].iter()).map(|(a, b)| (a + b) * 0.5).collect();
        let envs = vec![("all", crate::audio::Env::of(&mono, sr))];
        crate::audio::apply_levels(&mut parts, &envs, &|t| grid.to_time(t));
        for p in parts.iter_mut().skip(1) {
            for n in p.notes.iter_mut() {
                n.vel = ((n.vel as f64) * 0.85).round().max(51.0) as u8;
            }
        }
    }
    let n: usize = parts.iter().map(|p| p.notes.len()).sum();
    if let Some(l) = log {
        l(&format!("고품질 채보 결과 받음 (음 {}개, 빠르기 {})", n, grid.bpm));
    }
    Ok(crate::audio::parts_to_smf(&parts, grid.bpm, grid.beats_per_bar))
}

/// 코드는 길게 이어지면 악기 소리가 사라지므로 마디마다 다시 친다
fn restrike_at_bars(notes: &[ANote], bar: f64) -> Vec<ANote> {
    let mut out = Vec::with_capacity(notes.len());
    for n in notes {
        let mut s = n.start;
        loop {
            let next = ((s / bar + 1e-6).floor() + 1.0) * bar;
            if next < n.end - 1e-6 {
                out.push(ANote { start: s, end: next, ..*n });
                s = next;
            } else {
                out.push(ANote { start: s, ..*n });
                break;
            }
        }
    }
    out
}

/// 서버가 베이스·드럼도 채보해 준 경우(밴드 곡 고품질, 서버 v3 'backing'): (베이스 음, 드럼 타격, 크기 흐름)
/// 형식: {"bass": [[시작초, 끝초, 음높이, 세기], ...], "drums": [[초, GM 번호, 세기], ...], "levels": {"hop":0.5, "vocal":[...], ...}}
type Shares = Option<(f64, f64, (f64, f64, f64))>;

fn parse_backing(res: &Value) -> Option<(Vec<ANote>, Vec<(f64, f64, u8)>, Option<crate::audio::Envs>, Shares)> {
    let b = res.get("backing")?;
    if b.get("error").is_some() {
        return None;
    }
    let num = |v: &Value, i: usize| v.get(i).and_then(|x| x.as_f64());
    let bass: Vec<ANote> = b
        .get("bass")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|n| {
                    let (s, e, p) = (num(n, 0)?, num(n, 1)?, num(n, 2)?);
                    let v = num(n, 3).unwrap_or(90.0);
                    (e > s && (0.0..128.0).contains(&p)).then(|| ANote { start: s, end: e, pitch: p as u8, vel: v.clamp(1.0, 127.0) as u8 })
                })
                .collect()
        })
        .unwrap_or_default();
    let hits: Vec<(f64, f64, u8)> = b
        .get("drums")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|n| {
                    let (t, p) = (num(n, 0)?, num(n, 1)? as i64);
                    let v = num(n, 2).unwrap_or(90.0);
                    // 킥·스네어·하이햇은 기본 리듬 정리에 쓰는 번호로, 탐·심벌은 그대로
                    let g = match p {
                        35 | 36 => 36,
                        37..=40 => 38,
                        42 | 44 | 46 => 42,
                        x if (27..=87).contains(&x) => x as u8,
                        _ => return None,
                    };
                    Some((t, (v / 127.0).clamp(0.0, 1.0), g))
                })
                .collect()
        })
        .unwrap_or_default();
    if bass.is_empty() && hits.is_empty() {
        return None;
    }
    let envs = b.get("levels").and_then(|l| {
        let hop = l.get("hop").and_then(|h| h.as_f64()).unwrap_or(0.5);
        let mut out: crate::audio::Envs = Vec::new();
        for k in ["vocal", "bass", "drums", "accomp", "guitar", "piano"] {
            if let Some(a) = l.get(k).and_then(|v| v.as_array()) {
                let v: Vec<f32> = a.iter().filter_map(|x| x.as_f64()).map(|x| x as f32).collect();
                if !v.is_empty() {
                    out.push((k, crate::audio::Env { hop, v }));
                }
            }
        }
        (!out.is_empty()).then_some(out)
    });
    // 서버가 잰 소리 비율 (앱의 bass_share·drum_share·반주 비율과 같은 뜻)
    let shares = b.get("share").map(|s| {
        let g = |k: &str| s.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0);
        (g("bass"), g("drums"), (g("guitar"), g("piano"), g("other")))
    });
    Some((bass, hits, envs, shares))
}

/// 같은 때 시작하는 코드 음은 위에서 3개만 (네 음 코드의 맨 아래 음은 베이스가 맡으므로 빼서 한 사람 3파트에 들게)
fn top_three(mut notes: Vec<ANote>, q: f64) -> Vec<ANote> {
    notes.sort_by(|a, b| a.start.total_cmp(&b.start).then(b.pitch.cmp(&a.pitch)));
    let mut out: Vec<ANote> = Vec::with_capacity(notes.len());
    let mut i = 0;
    while i < notes.len() {
        let mut j = i;
        while j < notes.len() && (notes[j].start - notes[i].start).abs() < q * 0.5 {
            j += 1;
        }
        out.extend_from_slice(&notes[i..j.min(i + 3)]);
        i = j;
    }
    out.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.pitch.cmp(&b.pitch)));
    out
}

/// 내 PC 에서 찾은 베이스·드럼을 서버 박 격자에 맞춘다. 같은 칸에 겹치는 음은 정리
fn snap_backing(grid: &Grid, bass: &[ANote], hits: &[(f64, f64, u8)]) -> (Vec<ANote>, Vec<ANote>, f64) {
    let q = grid.q();
    let mut b: Vec<ANote> = bass
        .iter()
        .map(|n| {
            let s = grid.snap(n.start);
            ANote { start: s, end: grid.snap(n.end).max(s + q), ..*n }
        })
        .filter(|n| n.start >= 0.0)
        .collect();
    b.sort_by(|x, y| x.start.total_cmp(&y.start));
    // 한 줄로: 같은 칸에서 시작하면 낮은 음, 앞 음은 다음 음 시작에서 끊음
    let mut line: Vec<ANote> = Vec::with_capacity(b.len());
    for n in b {
        if let Some(last) = line.last_mut() {
            if (n.start - last.start).abs() < q * 0.5 {
                if n.pitch < last.pitch {
                    *last = n;
                }
                continue;
            }
            if last.end > n.start {
                last.end = n.start;
            }
        }
        line.push(n);
    }
    let (d, steady) = drum_groove(grid, hits, false);
    (line, d, steady)
}

/// 드럼 소리는 큰데 리듬이 어수선할 때: 소리 나는 마디마다 곡의 기본 리듬만 친다
fn simple_drums(grid: &Grid, hits: &[(f64, f64, u8)]) -> Vec<ANote> {
    drum_groove(grid, hits, true).0
}

/// 드럼: 박에 늘 늦게(또는 이르게) 붙는 만큼을 빼고 16분 칸에 맞춘 뒤, 마디마다 들쭉날쭉한 킥·스네어를
/// 곡에서 가장 자주 나온 마디 리듬으로 정리한다 (필인처럼 많이 다른 마디는 그대로). 하이햇은 8분으로 고른다.
/// 돌려주는 것: (드럼 음, 기본 리듬을 따르는 마디 비율 — 낮으면 드럼이 어수선하다는 뜻)
fn drum_groove(grid: &Grid, hits: &[(f64, f64, u8)], simple: bool) -> (Vec<ANote>, f64) {
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    let q = grid.q();
    let times: Vec<f64> = hits.iter().map(|h| h.0).collect();
    let phase = grid.phase(&times);
    let bar = grid.bar_slots().max(1);
    // (칸, 악기) → 세기 (같은 칸 같은 악기는 센 것)
    let mut cell: BTreeMap<(i64, u8), f64> = BTreeMap::new();
    for &(t, w, p) in hits {
        let s = grid.slot(t, phase);
        if s < 0 {
            continue;
        }
        let e = cell.entry((s, p)).or_insert(0.0);
        *e = e.max(w);
    }
    let vel = |w: f64| (40.0 + 87.0 * w).round().clamp(1.0, 127.0) as u8;
    // 마디별 킥(36)·스네어(38) 자리
    let mut bars: BTreeMap<i64, BTreeSet<(i64, u8)>> = BTreeMap::new();
    let mut hat: BTreeMap<i64, usize> = BTreeMap::new();
    for (&(s, p), _) in &cell {
        if p == 42 {
            *hat.entry(s.div_euclid(bar)).or_default() += 1;
        } else {
            bars.entry(s.div_euclid(bar)).or_default().insert((s.rem_euclid(bar), p));
        }
    }
    let mut count: HashMap<Vec<(i64, u8)>, usize> = HashMap::new();
    for pat in bars.values().filter(|p| p.len() >= 2) {
        *count.entry(pat.iter().copied().collect()).or_default() += 1;
    }
    let common: Option<BTreeSet<(i64, u8)>> = count.into_iter().filter(|(_, n)| *n >= 3).max_by_key(|(p, n)| (*n, p.len())).map(|(p, _)| p.into_iter().collect());
    let mut out = Vec::new();
    let mut push = |s: i64, p: u8, v: u8| out.push(ANote { start: s as f64 * q, end: (s as f64 + 1.0) * q, pitch: p, vel: v });
    let all_bars: BTreeSet<i64> = bars.keys().chain(hat.keys()).copied().collect();
    let (mut steady, mut active) = (0usize, 0usize);
    for b in all_bars {
        let base = b * bar;
        let pat = bars.get(&b).cloned().unwrap_or_default();
        // 기본 리듬과 비슷하면(겹침 절반 이상) 기본 리듬으로, 아니면(필인 등) 찾은 그대로
        let use_common = common.as_ref().filter(|c| {
            if simple {
                return pat.len() >= 2;
            }
            let inter = pat.intersection(c).count();
            let uni = pat.union(c).count().max(1);
            pat.len() >= 2 && inter * 2 >= uni
        });
        if pat.len() >= 2 {
            active += 1;
            if use_common.is_some() {
                steady += 1;
            }
        }
        let chosen: Vec<(i64, u8)> = match use_common {
            Some(c) => c.iter().copied().collect(),
            None => pat.iter().copied().collect(),
        };
        for (k, p) in chosen {
            let w = cell.get(&(base + k, p)).copied().unwrap_or(0.6);
            push(base + k, p, vel(w));
        }
        // 하이햇: 마디에 넷 이상이면 8분마다 고르게, 적으면 찾은 자리만
        let nh = hat.get(&b).copied().unwrap_or(0);
        if nh >= 4 {
            for k in (0..bar).step_by(2) {
                let w = cell.get(&(base + k, 42)).copied().unwrap_or(0.4);
                push(base + k, 42, vel(w * 0.8));
            }
        } else {
            for k in 0..bar {
                if let Some(&w) = cell.get(&(base + k, 42)) {
                    push(base + k, 42, vel(w * 0.8));
                }
            }
        }
    }
    out.sort_by(|x, y| x.start.total_cmp(&y.start).then(x.pitch.cmp(&y.pitch)));
    (out, steady as f64 / active.max(1) as f64)
}



/// 밴드 곡 고품질 합주: 서버(멜로디·코드)와 내 PC(베이스·드럼 나누기)를 동시에 돌려 악기별 트랙으로 합친다.
/// path 는 내 PC 의 음원 파일 (링크는 부르는 쪽에서 먼저 받아 둔다). 서버에는 같은 파일을 보내 박이 맞게.
pub fn transcribe_band(path: &str, prog: Option<&Arc<Progress>>, log: Log) -> Result<Vec<u8>, String> {
    use crate::audio::AudioMode;
    let say = |m: &str| {
        if let Some(l) = log {
            l(m);
        }
    };
    check_length(path)?;
    crate::audio::ensure_files(AudioMode::ServerBand, prog, log)?;
    let miss = crate::audio::missing_files(AudioMode::ServerBand);
    if !miss.is_empty() {
        return Err(format!("베이스·드럼 나누기에 필요한 파일이 없습니다: {}", miss.join(", ")));
    }
    // 내 PC 몫은 따로 진행 표시를 두고(화면에는 서버 대기 상황을 보여 줌), 취소는 넘겨준다
    let local_prog = Progress::new(&["베이스·드럼"], None);
    let (server, local) = std::thread::scope(|s| {
        let lp = local_prog.clone();
        let h = s.spawn(move || crate::audio::band_backing(path, Some(&lp), log));
        let server = submit_and_wait(path, prog, log, true);
        if server.is_err() {
            local_prog.cancel();
        }
        while !h.is_finished() {
            if prog.is_some_and(|p| p.is_cancelled()) {
                local_prog.cancel();
            }
            if let Some(p) = prog {
                p.set(Some(0.99), Some("베이스·드럼 나누는 중 (내 PC)"));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let local = h.join().unwrap_or_else(|_| Err("내 PC에서 베이스·드럼을 나누다 멈췄습니다".into()));
        (server, local)
    });
    let res = server?;
    let (parts, grid) = result_to_parts(&res)?;
    // 서버가 베이스·드럼까지 채보해 줬으면(더 정확한 분리·채보) 그걸 쓰고, 크기 흐름은 서버 값 → 내 PC 값 순
    let local = match parse_backing(&res) {
        Some((bass, hits, envs, shares)) => {
            say(&format!("서버가 베이스 {}음·드럼 {}타를 채보해 줌 (내 PC 결과 대신 씀)", bass.len(), hits.len()));
            let (accomp, local_envs) = match &local {
                Ok(b) => (b.accomp, b.envs.clone()),
                Err(_) => ((0.0, 0.0, 0.0), Vec::new()),
            };
            let (bass_share, drum_share, accomp) = match shares {
                Some((b, d, a)) => (b, d, if a.0 + a.1 + a.2 > 0.0 { a } else { accomp }),
                None => (if bass.is_empty() { 0.0 } else { 1.0 }, if hits.is_empty() { 0.0 } else { 1.0 }, accomp),
            };
            Ok(crate::audio::BandBacking {
                bass_share,
                drum_share,
                bass,
                hits,
                accomp,
                envs: envs.unwrap_or(local_envs),
            })
        }
        None => local,
    };
    let mut parts = parts.into_iter();
    let mut melody = parts.next().unwrap_or_default();
    let mut chords = parts.next().unwrap_or_default();
    // 이름은 합주의 악기 고르기(instrument_for_track)가 읽는다
    melody.name = "Vocal (flute)".into();
    let raw_chords = chords.notes.clone();
    chords.notes = top_three(restrike_at_bars(&chords.notes, grid.bar()), grid.q());
    // 원곡에 베이스가 있는데 내 PC 에서 못 찾았거나 작게 잡히면 서버 코드의 근음으로 베이스를 만든다
    let chord_bass = || {
        let (_, b) = accompany(&raw_chords, &grid);
        b
    };
    let mut have_bass = false;
    // 반주 악기는 원곡 반주에서 가장 큰 소리로 (기타 → 류트, 피아노 → 피아노, 그 밖(현악·신스) → 바이올린)
    chords.name = match &local {
        Ok(b) if b.accomp.0 >= b.accomp.1 && b.accomp.0 >= b.accomp.2 && b.accomp.0 >= 0.03 => "Guitar (chords)".into(),
        Ok(b) if b.accomp.2 > b.accomp.1 && b.accomp.2 >= 0.05 => "Strings (chords)".into(),
        _ => "Piano (chords)".into(),
    };
    say(&format!("반주 악기: {}", match chords.name.as_str() { "Guitar (chords)" => "류트(원곡 기타)", "Strings (chords)" => "바이올린(원곡 현악·신스)", _ => "피아노" }));
    let mut out = vec![melody, chords];
    let band_envs = local.as_ref().ok().map(|b| b.envs.clone());
    match local {
        Ok(bk) => {
            let (bass_share, drum_share) = (bk.bass_share, bk.drum_share);
            let (bass, drums, steady) = snap_backing(&grid, &bk.bass, &bk.hits);
            // 확실히 들리는 것만 (원곡 악기 유지와 같은 기준)
            if bass.len() >= 20 && bass_share >= 0.01 {
                say(&format!("베이스: 음 {}개 (원곡 베이스, 크기 {:.0}%)", bass.len(), bass_share * 100.0));
                out.push(Part { name: "Bass".into(), program: 33, notes: bass, pedals: vec![], drum: false });
                have_bass = true;
            } else {
                say(&format!("베이스: 원곡에서 뚜렷하지 않아(크기 {:.0}%, 음 {}개) 코드 근음으로 만듦", bass_share * 100.0, bass.len()));
            }
            // 드럼은 확실하고(크기 5% 이상) 리듬이 고른(기본 리듬을 따르는 마디 35% 이상) 곡에만 넣는다
            let (drums, steady) = if drum_share >= 0.15 && steady < 0.35 {
                say(&format!("드럼: 리듬이 어수선해(고른 마디 {:.0}%) 곡의 기본 리듬으로 단순하게", steady * 100.0));
                (simple_drums(&grid, &bk.hits), 1.0)
            } else {
                (drums, steady)
            };
            if drums.len() >= 16 && drum_share >= 0.05 && steady >= 0.35 {
                say(&format!("드럼: 타격 {}개 (고른 마디 {:.0}%)", drums.len(), steady * 100.0));
                out.push(Part { name: "Drums".into(), program: 0, notes: drums, pedals: vec![], drum: true });
            } else {
                say(&format!("드럼: 소리가 작거나 리듬이 고르지 않아 뺌 (크기 {:.0}%, 고른 마디 {:.0}%)", drum_share * 100.0, steady * 100.0));
            }
        }
        Err(e) => {
            if prog.is_some_and(|p| p.is_cancelled()) {
                return Err("취소했습니다".into());
            }
            say(&format!("내 PC 소리 나누기는 건너뜀: {} (베이스는 코드 근음으로)", e));
        }
    }
    if !have_bass {
        let b = chord_bass();
        if !b.notes.is_empty() {
            out.push(b);
        }
    }
    if let Some(envs) = &band_envs {
        crate::audio::apply_levels(&mut out, envs, &|t| grid.to_time(t));
    }
    let n: usize = out.iter().map(|p| p.notes.len()).sum();
    say(&format!("밴드 곡 고품질 합주: 트랙 {}개, 음 {}개, 빠르기 {}", out.len(), n, grid.bpm));
    let smf = crate::audio::parts_to_smf(&out, grid.bpm, grid.beats_per_bar);
    if let Some(p) = std::env::var_os("MABIMML_AUDIO_DUMP") {
        let _ = std::fs::write(p, &smf);
    }
    Ok(smf)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_roundtrip() {
        assert_eq!(b64_decode("TWFu").unwrap(), b"Man");
        assert_eq!(b64_decode("TWE=").unwrap(), b"Ma");
        assert_eq!(b64_decode("TQ==").unwrap(), b"M");
    }

    #[test]
    fn backing_from_server() {
        let r = json!({"backing": {"bass": [[1.0, 1.5, 40, 100], [2.0, 1.0, 40, 100]], "drums": [[1.0, 36, 120], [1.5, 40, 90], [2.0, 46, 60], [2.5, 49, 100], [3.0, 200, 1]], "levels": {"hop": 0.5, "bass": [0.1, 0.2]}}});
        let (b, d, e, _) = parse_backing(&r).unwrap();
        assert_eq!(b.len(), 1);
        assert_eq!(d.iter().map(|x| x.2).collect::<Vec<_>>(), vec![36, 38, 42, 49]);
        assert_eq!(e.unwrap()[0].0, "bass");
        assert!(parse_backing(&json!({})).is_none());
    }

    #[test]
    fn band_chords() {
        let n = |s: f64, e: f64, p: u8| ANote { start: s, end: e, pitch: p, vel: 80 };
        // 마디(2초)를 넘는 코드는 마디마다 다시 치고, 네 음이면 위 세 음만
        let r = restrike_at_bars(&[n(1.0, 5.0, 60)], 2.0);
        assert_eq!(r.iter().map(|x| (x.start, x.end)).collect::<Vec<_>>(), vec![(1.0, 2.0), (2.0, 4.0), (4.0, 5.0)]);
        let t = top_three(vec![n(0.0, 1.0, 48), n(0.0, 1.0, 60), n(0.0, 1.0, 64), n(0.0, 1.0, 67), n(1.0, 2.0, 50)], 0.125);
        assert_eq!(t.iter().map(|x| x.pitch).collect::<Vec<_>>(), vec![60, 64, 67, 50]);
    }

    #[test]
    fn result_grid() {
        // 120 BPM, subbeat = 0.125초. 1초에 시작하는 음 → subbeat 8 → (8+8)*q
        let part = Part { name: "Vocal".into(), notes: vec![ANote { start: 1.0, end: 1.5, pitch: 72, vel: 90 }], ..Default::default() };
        let ch = Part { name: "Chords".into(), notes: vec![ANote { start: 0.0, end: 2.0, pitch: 60, vel: 80 }], ..Default::default() };
        let smf = crate::audio::parts_to_smf(&[part, ch], 120.0, 4);
        let enc = {
            const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut s = String::new();
            for c in smf.chunks(3) {
                let b = [c[0], *c.get(1).unwrap_or(&0), *c.get(2).unwrap_or(&0)];
                let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
                for k in 0..4 {
                    if k <= c.len() {
                        s.push(T[((n >> (18 - 6 * k)) & 63) as usize] as char);
                    } else {
                        s.push('=');
                    }
                }
            }
            s
        };
        let res = json!({"bpm": 120, "events": [{"time": 0.0, "global_subbeat": 0}, {"time": 4.0, "global_subbeat": 32}], "transcription_mid_b64": enc});
        let (parts, grid) = result_to_parts(&res).unwrap();
        assert_eq!(grid.bpm, 120.0);
        assert_eq!(parts[0].notes.len(), 1);
        assert!((parts[0].notes[0].start - 2.0).abs() < 1e-6, "{}", parts[0].notes[0].start);
        assert_eq!(parts[1].notes.len(), 1);
    }
}
