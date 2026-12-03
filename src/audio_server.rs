//! 고품질 채보(서버): 링크나 음원을 채보 서버(중간 품질 = 57 PC MuScriptor medium, 고품질 = 런포드 MuScriptor large)에 보내 대기열에서 순서를 기다렸다가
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

/// 서버 결과의 박자표 가운데 가장 길게(16분 칸 수) 쓰인 것과, 그 박자표가 처음 나온 칸
fn meter_by_span(ev: &[&Value]) -> Option<((usize, usize), f64)> {
    let mut marks: Vec<(f64, (usize, usize))> = Vec::new();
    let mut end = f64::NEG_INFINITY;
    for e in ev {
        let Some(sb) = e.get("global_subbeat").and_then(|v| v.as_f64()) else { continue };
        end = end.max(sb);
        let Some(m) = e.get("values").and_then(|v| v.get("rhythm")).and_then(|r| r.get("meter")).and_then(|m| m.as_array()) else { continue };
        if let (Some(n), Some(d)) = (m.first().and_then(|v| v.as_u64()), m.get(1).and_then(|v| v.as_u64())) {
            marks.push((sb, (n as usize, d as usize)));
        }
    }
    marks.sort_by(|a, b| a.0.total_cmp(&b.0));
    // (박자표, 쓰인 칸 수, 처음 나온 칸) — 같은 길이면 먼저 나온 것
    let mut tally: Vec<((usize, usize), f64, f64)> = Vec::new();
    for (i, &(sb, m)) in marks.iter().enumerate() {
        let next = marks.get(i + 1).map(|x| x.0).unwrap_or(end);
        let span = (next - sb).max(0.0);
        match tally.iter_mut().find(|t| t.0 == m) {
            Some(t) => t.1 += span,
            None => tally.push((m, span, sb)),
        }
    }
    tally.iter().fold(None::<&((usize, usize), f64, f64)>, |best, t| match best {
        Some(b) if b.1 >= t.1 => Some(b),
        _ => Some(t),
    })
    .map(|t| (t.0, t.2))
}

/// 서버 결과의 박 격자: 초 → 16분음표 칸(subbeat, 분기당 4개). 결과 MIDI 는 빠르기를 고정하고
/// 첫 마디 첫 박이 마디선에 오도록 앞에 여유(lead)를 둔다.
pub struct Grid {
    pts: Vec<(f64, f64)>,
    /// 정수로 맞춘 빠르기 (MIDI 에 적는 값과 같아야 칸이 어긋나지 않는다)
    pub bpm: f64,
    lead: f64,
    /// 한 마디의 큰 박 수. 6/8이면 점4분음표 두 박이다.
    pub beats_per_bar: usize,
    pub(crate) slots_per_beat: usize,
}

const SB_PER_Q: f64 = 4.0;

impl Grid {
    pub fn from_result(res: &Value) -> Result<Grid, String> {
        let bpm = res
            .get("bpm")
            .and_then(|v| v.as_f64())
            .or_else(|| {
                let abc = res.get("abc")?.as_str()?;
                let q = abc.lines().find_map(|l| l.trim().strip_prefix("Q:"));
                let (unit, value) = q.and_then(|q| q.split_once('='))
                    .or_else(|| abc.split_once("Q:1/4=").map(|(_, value)| ("1/4", value)))?;
                let quarters = match unit.trim() { "1/4" => 1.0, "3/8" => 1.5, _ => return None };
                let number = value.trim_start().split(|c: char| !c.is_ascii_digit() && c != '.').next()?;
                Some(number.parse::<f64>().ok()? * quarters)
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
        // 서버는 곡 머리(앞 무음·못갖춘마디)에 짧은 박자표(3/8·5/8·7/8 등)를 먼저 적고 곧 본 박자표로 바꾸는 일이 많다.
        // 첫 박자표만 보면 3/4 곡이 4/4 가 된다 (12-03 제보 I8d4VQEeCV4: 앞 3초 무음에 5/8, 나머지 전부 3/4)
        // → 박자표마다 이어진 칸 수를 더해 가장 길게 쓰인 것으로 정하고, 마디 첫 박도 그 박자표가 시작된 뒤에서 찾는다
        let meter = meter_by_span(&ev);
        let signature = meter.map(|m| m.0).or_else(|| {
            let abc = res.get("abc")?.as_str()?;
            let field = abc.lines().find_map(|l| l.trim().strip_prefix("M:"))?;
            let (n, d) = field.split('%').next()?.split_once('/')?;
            Some((n.trim().parse().ok()?, d.trim().parse().ok()?))
        });
        let (beats_per_bar, slots_per_beat) = match signature {
            Some((n, 4)) if (2..=7).contains(&n) => (n, 4),
            Some((n @ (6 | 9 | 12), 8)) => (n / 3, 6),
            _ => (4, 4),
        };
        let meter_from = meter.map(|m| m.1).unwrap_or(f64::NEG_INFINITY);
        let bar = (beats_per_bar * slots_per_beat) as f64;
        // 8분 자리가 0 으로 돌아온 칸 = 마디 첫 박. 그 칸이 마디선(bar 의 배수)에 오게 lead 를 고른다
        let mut downbeat = None;
        let mut first_position = None;
        let mut prev_pos: Option<u64> = None;
        for e in &ev {
            let (Some(r), Some(sb)) = (rhythm(e), e.get("global_subbeat").and_then(|v| v.as_f64())) else { continue };
            let Some(pos) = r.get("eighth_position").and_then(|v| v.as_u64()) else { continue };
            if slots_per_beat == 6 && sb >= meter_from && (pos as f64) < bar / 2.0 {
                first_position.get_or_insert(sb - 2.0 * pos as f64);
            }
            if pos == 0 && prev_pos.is_some_and(|p| p > 0) && sb >= meter_from - 1e-9 {
                downbeat = Some(sb);
                break;
            }
            prev_pos = Some(pos);
        }
        // 복합박자에서 위치 표시까지 빠졌으면 박자표가 시작된 칸(ABC 머리글은 0)을 마디선으로 둔다.
        let meter_start = (slots_per_beat == 6).then(|| meter.map_or(0.0, |m| m.1));
        let lead = match downbeat.or(first_position).or(meter_start) {
            Some(d) => {
                let r = bar - d.rem_euclid(bar);
                if r < 1.0 { bar } else { r }
            }
            None => 2.0 * SB_PER_Q,
        };
        Ok(Grid { pts, bpm, lead, beats_per_bar, slots_per_beat })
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
        (self.beats_per_bar * self.slots_per_beat) as i64
    }

    /// 한 마디 길이(초, 결과 MIDI 에서)
    pub fn bar(&self) -> f64 {
        self.bar_slots() as f64 * self.q()
    }

    fn to_smf(&self, parts: &[Part]) -> Vec<u8> {
        let beats = self.beats_per_bar as u8;
        let (num, den) = if self.slots_per_beat == 6 { (beats * 3, 8) } else { (beats, 4) };
        crate::audio::parts_to_smf_meter(parts, self.bpm, num, den)
    }
}

/// 서버 결과의 멜로디·코드 음 (원음 시각, 격자에 맞추기 전). 멜로디는 한 옥타브 내려 원래 높이로
pub fn result_raw(res: &Value) -> Result<(Vec<ANote>, Vec<ANote>), String> {
    let mid = b64_decode(res.get("transcription_mid_b64").and_then(|v| v.as_str()).ok_or("채보 결과에 MIDI가 없습니다")?)?;
    let song = crate::midi_io::read_midi_bytes(&mid, false, false).map_err(|e| format!("채보 결과 MIDI를 읽지 못했습니다: {}", e))?;
    let ms = crate::midi_io::unit_to_ms(&song.tempos);
    let (mut melody, mut chords) = (Vec::new(), Vec::new());
    for tr in &song.tracks {
        let is_chord = tr.name.to_lowercase().starts_with("chord");
        for n in &tr.notes {
            let a = ANote { start: ms(n.start) / 1000.0, end: ms(n.end) / 1000.0, pitch: n.pitch.clamp(0, 127) as u8, vel: (n.vel as i64).clamp(1, 127) as u8 };
            if is_chord {
                chords.push(a)
            } else {
                // 서버 멜로디는 원래 노래보다 한 옥타브 높게 나온다 (Blueming C4→C5 등, 8600 시험에서도 +12) → 한 옥타브 내려 원래 높이로
                melody.push(ANote { pitch: a.pitch.saturating_sub(12).max(24), ..a })
            }
        }
    }
    Ok((melody, chords))
}

/// 원음 시각의 음 → 결과 MIDI 의 16분 칸에 맞춘 음 (적어도 한 칸)
pub fn snap_notes(grid: &Grid, notes: &[ANote]) -> Vec<ANote> {
    let q = grid.q();
    notes
        .iter()
        .map(|n| {
            let s = grid.snap(n.start);
            ANote { start: s, end: grid.snap(n.end).max(s + q), ..*n }
        })
        .collect()
}

/// 서버 결과 → (트랙들, 박 격자). 결과 MIDI 의 음을 16분음표 칸에 맞춘다. 8600 시험의 ss2_to_grid.py 와 같은 방식.
pub fn result_to_parts(res: &Value) -> Result<(Vec<Part>, Grid), String> {
    result_to_parts_with(res, Grid::from_result(res)?)
}

/// 서버 결과 → 트랙들, 주어진 격자에 맞춤 (내 PC 박으로 고친 격자 등)
pub fn result_to_parts_with(res: &Value, grid: Grid) -> Result<(Vec<Part>, Grid), String> {
    let (mel_raw, chords_raw) = result_raw(res)?;
    let mut melody = Part { name: "Melody".into(), program: 73, notes: snap_notes(&grid, &mel_raw), ..Default::default() };
    let mut chords = Part { name: "Chords".into(), program: 0, notes: snap_notes(&grid, &chords_raw), ..Default::default() };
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
        say("고품질로 보냅니다");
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
                        if let (Some(day), Some(hm)) = (r.get(5..10), r.get(11..16)) {
                            if !m.contains(hm) {
                                m.push_str(&format!(" (다시 쓸 수 있는 때: {} {})", day.replace('-', "/"), hm));
                            }
                        }
                    }
                    Err(m)
                }
            }
            other => read_json(other),
        }
    };
    // 파일 받기·준비 중에 취소했으면 서버에 보내지 않는다 (하루 횟수가 쓰이지 않게)
    if prog.is_some_and(|p| p.is_cancelled()) {
        return Err("취소했습니다".into());
    }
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
        let kind = if spd == "fast" { "고품질" } else { "중간 품질" };
        say(&format!("오늘 남은 {} 채보 횟수: {}번 (한국 시간 자정에 다시 채워져요)", kind, n));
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
                let kind = if st.get("speed").and_then(|v| v.as_str()).unwrap_or(spd.as_str()) == "fast" { "고품질" } else { "중간 품질" };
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

/// 서버 결과 받기. 시험용: 환경 변수 MABIMML_SS2_CACHE=폴더 이면 곡 이름.json 으로 저장해 두고 다음부터는
/// 서버에 다시 보내지 않고 저장본을 쓴다 (대기열은 실제 사용자와 같이 쓰므로 시험 때 곡당 한 번만 보내려고)
/// 자동 방식이 곡 종류를 보려고 받은 결과를 바로 이어 부르는 채보(고품질·OST)가 다시 쓰게 기억해 둠 (마지막 하나만).
/// 열쇠는 경로·크기·고친 때, 반주(backing)까지 받은 결과는 반주 없이 묻는 쪽도 씀 → 서버에 두 번 보내지 않음
static LAST_RESULT: std::sync::Mutex<Option<(String, bool, Value)>> = std::sync::Mutex::new(None);

fn memo_key(path_or_url: &str) -> String {
    match std::fs::metadata(path_or_url) {
        Ok(m) => format!("{}|{}|{:?}", path_or_url, m.len(), m.modified().ok()),
        Err(_) => path_or_url.trim().to_string(),
    }
}

thread_local! {
    static MEMO_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 이 스레드에서는 기억해 둔 서버 결과만 쓰고 서버에 보내지 않는다 (편곡 후보 다시 만들기: 하루 횟수를 쓰지 않게)
pub fn set_memo_only(on: bool) {
    MEMO_ONLY.with(|m| m.set(on));
}

pub fn memo_only() -> bool {
    MEMO_ONLY.with(|m| m.get())
}

pub(crate) fn server_result(path_or_url: &str, prog: Option<&Arc<Progress>>, log: Log, backing: bool) -> Result<Value, String> {
    let key = memo_key(path_or_url);
    if let Some((k, had_backing, v)) = LAST_RESULT.lock().ok().and_then(|m| m.clone()) {
        if k == key && (had_backing || !backing) {
            if let Some(l) = log {
                l("방금 받은 서버 결과를 다시 씀 (서버에 다시 보내지 않음)");
            }
            return Ok(v);
        }
    }
    if MEMO_ONLY.with(|m| m.get()) {
        return Err("받아 둔 서버 결과가 없어요. 곡을 다시 채보해 주세요 (서버 횟수를 쓰지 않으려고 멈춤)".into());
    }
    let r = server_result_fetch(path_or_url, prog, log, backing);
    if let (Ok(v), Ok(mut m)) = (&r, LAST_RESULT.lock()) {
        *m = Some((key, backing, v.clone()));
    }
    r
}

fn server_result_fetch(path_or_url: &str, prog: Option<&Arc<Progress>>, log: Log, backing: bool) -> Result<Value, String> {
    let cache = std::env::var_os("MABIMML_SS2_CACHE").filter(|_| !crate::audio_yt::is_link(path_or_url));
    let Some(dir) = cache else {
        return submit_and_wait(path_or_url, prog, log, backing);
    };
    let stem = std::path::Path::new(path_or_url).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let size = std::fs::metadata(path_or_url).map(|m| m.len()).unwrap_or(0);
    let f = std::path::Path::new(&dir).join(format!("{}.{}.json", stem, size));
    if let Some(v) = std::fs::read_to_string(&f).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
        if let Some(l) = log {
            l("시험용: 저장해 둔 서버 결과를 씀");
        }
        return Ok(v);
    }
    let v = submit_and_wait(path_or_url, prog, log, backing)?;
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(&f, serde_json::to_string(&v).unwrap_or_default());
    Ok(v)
}

/// 서버 코드(블록 화음)로 반주(화음 한 줄 + 베이스 한 줄)를 만든다. 멜로디·원곡 리듬을 모를 때 쓰는 기본형:
/// 박자표대로 박마다 (3/4 는 마디당 세 번), 베이스는 E2~D#3 (12-03: 예전 4/4 고정 분산 화음·G3~C5 고정을 audio_play 로 바꿈)
fn accompany(chords: &[ANote], grid: &Grid) -> (Part, Part) {
    let (h, b) = crate::audio_play::arrange_lines(chords, &[], grid, None, crate::audio_play::Style::Groove);
    (
        Part { name: "Harmony".into(), program: 0, notes: h, ..Default::default() },
        Part { name: "Bass".into(), program: 33, notes: b, ..Default::default() },
    )
}

/// 멜로디 다듬기 (한 사람·합주 공통): 한 줄로 → 옥타브는 곡 전체·프레이즈 단위로 → 튀는 음 정리
fn play_melody(melody: &mut Vec<ANote>, chords: &[ANote], grid: &Grid, flute: bool, log: Log) {
    let q = grid.q();
    *melody = mono_line(std::mem::take(melody), q);
    let (shift, moved) = if flute {
        let (lo, hi) = crate::convert::instrument_range("플룻").unwrap();
        crate::audio_play::place_melody_with(melody, q, lo as u8, hi as u8, &[12, -12, 24, -24])
    } else {
        crate::audio_play::place_melody(melody, q, 57, 88)
    };
    let (rm, folded) = crate::audio_play::tidy_melody(melody, chords, q);
    if let Some(l) = log {
        l(&format!("멜로디 음역: 곡 전체 {:+}반음, 음역 밖 프레이즈 {}개 옮김 / 튀는 음 {}개 뺌, 옥타브 튐 {}개 접음", shift, moved, rm, folded));
    }
}

/// 시험용: 환경 변수 MABIMML_AUDIO_TIMEMAP=파일 이면 결과 MIDI 시각 → 원음 시각 표를 적는다 (원곡과 겹쳐 듣기용)
fn dump_timemap(grid: &Grid, parts: &[Part]) {
    let Some(f) = std::env::var_os("MABIMML_AUDIO_TIMEMAP") else { return };
    let end = parts.iter().flat_map(|p| p.notes.iter().map(|n| n.end)).fold(0.0f64, f64::max) + 2.0;
    let mut s = String::new();
    let mut t = 0.0;
    while t <= end {
        s.push_str(&format!("{:.3} {:.4}
", t, grid.to_time(t)));
        t += 0.05;
    }
    let _ = std::fs::write(f, s);
}

/// 링크나 음원 파일을 서버에 보내 결과 MIDI(SMF) 를 받는다 (멜로디·코드, 한 사람 악보용)
/// 서버 박이 곡 안에서 흔들릴 때(12-03 시험: 120 BPM 곡이 117~127), 내 PC 에서 찾은 박·마디 격자가
/// 원곡 타격에 확실히(여백 0.05) 더 잘 맞으면 그것으로. 박이 고르지 않은 곡(루바토)·빠르기가 다른 경우는 서버 박 그대로.
/// 템포 두 배 고침은 하지 않는다 (리듬게임곡 고품질 전용)
/// 박자표(마디당 박 수)는 서버 것을 그대로 두고 박 간격·마디 첫 박 자리만 고친다 (12-03 GPT: Summer 4/4 가 2/4 로 바뀌던 것)
fn fix_grid(res: &Value, local: Option<&(Option<crate::audio::Beats>, Vec<(f64, f64)>)>, log: Log) -> Result<Grid, String> {
    let g = Grid::from_result(res)?;
    Ok(match local {
        Some((beats, onsets)) => beat_grid_with(g, beats.as_ref(), onsets, 0.05, true, log),
        None => g,
    })
}

pub fn transcribe(path_or_url: &str, prog: Option<&Arc<Progress>>, log: Log) -> Result<Vec<u8>, String> {
    // 6분 넘는 곡은 파일을 받거나 풀기 전에 거절 (머리에 길이가 있는 파일)
    if !crate::audio_yt::is_link(path_or_url) {
        check_length(path_or_url)?;
    }
    // 박 찾기 파일(처음 한 번)은 못 받아도 서버 박으로 채보한다
    if let Err(e) = crate::audio::ensure_files(crate::audio::AudioMode::Server, prog, log) {
        if prog.is_some_and(|p| p.is_cancelled()) {
            return Err(e);
        }
        if let Some(l) = log {
            l("박 찾기 파일을 받지 못해 서버 박으로 합니다");
        }
    }
    cancelled(prog)?;
    // 같은 곡으로 편곡 후보를 다시 만들 때는 박 찾기를 다시 하지 않는다
    let (server, beats) = with_local(path_or_url, prog, log, false, "박 찾는 중 (내 PC)", |p, lp, l| crate::audio_play::memo("beats", p, || crate::audio::local_beats(p, lp, l)));
    cancelled(prog)?;
    let res = server?;
    let grid = fix_grid(&res, beats.as_ref().ok(), log)?;
    let (mut parts, grid) = result_to_parts_with(&res, grid)?;
    let onsets: Vec<(f64, f64)> = beats.as_ref().map(|b| b.1.clone()).unwrap_or_default();
    let chords = parts.get(1).map(|p| p.notes.clone()).unwrap_or_default();
    play_melody(&mut parts[0].notes, &chords, &grid, false, log);
    // 반주: 원곡 치는 자리·박자표를 따르고 멜로디 아래·부딪히지 않게 (화음 한 줄 + 베이스 한 줄)
    if !chords.is_empty() {
        let want = crate::audio_play::style();
        let (h, b, used) = crate::audio_play::arrange_checked(&chords, &parts[0].notes, &grid, &onsets, want, log);
        if let Some(l) = log {
            l(&format!("편곡: {}", used.label()));
        }
        parts.truncate(1);
        parts.push(Part { name: "Harmony".into(), program: 0, notes: h, ..Default::default() });
        parts.push(Part { name: "Bass".into(), program: 33, notes: b, ..Default::default() });
    }
    // 곡 흐름에 따른 크기 (나눈 소리가 없어 전체 크기로), 반주는 멜로디보다 확실히 작게 (멜로디가 맨 위·가장 크게)
    if let Ok((lr, sr)) = crate::audio::decode_file(path_or_url) {
        let mono: Vec<f32> = lr[0].iter().zip(lr[1].iter()).map(|(a, b)| (a + b) * 0.5).collect();
        let envs = vec![("all", crate::audio::Env::of(&mono, sr))];
        crate::audio::apply_levels(&mut parts, &envs, &|t| grid.to_time(t));
    }
    crate::audio_play::keep_melody_on_top(&mut parts, 16.0);
    let n: usize = parts.iter().map(|p| p.notes.len()).sum();
    if let Some(l) = log {
        l(&format!("고품질 채보 결과 받음 (음 {}개, 빠르기 {})", n, grid.bpm));
    }
    dump_timemap(&grid, &parts);
    let smf = grid.to_smf(&parts);
    if let Some(p) = std::env::var_os("MABIMML_AUDIO_DUMP") {
        let _ = std::fs::write(p, &smf);
    }
    Ok(smf)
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
    let line = tidy_line(line, BASS_LO, BASS_HI, q);
    let (d, steady) = drum_groove(grid, hits, false);
    (line, d, steady)
}

/// 베이스 음역: o2e(40) ~ o3b(59). 더 낮은 음은 마비노기가 못 내 옥타브를 올리면서 앞뒤 음과 크게 벌어졌음
const BASS_LO: u8 = 40;
const BASS_HI: u8 = 59;

/// 옥타브 접기: 음이름은 그대로 두고 lo..=hi 안으로
fn fold_pitch(p: u8, lo: u8, hi: u8) -> u8 {
    let mut p = p as i32;
    while p < lo as i32 {
        p += 12;
    }
    while p > hi as i32 && p - 12 >= lo as i32 {
        p -= 12;
    }
    p.clamp(0, 127) as u8
}

/// 한 줄(베이스 등)을 바로 연주할 만하게: 음역 안으로 접고, 앞뒤 음과 모두 7반음 넘게 떨어진 16분 이하 음(튀는 잔음)은 빼고
/// 앞 음을 그 자리까지 늘린다. (12-03 제보 '기타리스트': 베이스 음의 55%가 16분 이하, 튀는 음 27개)
fn tidy_line(notes: Vec<ANote>, lo: u8, hi: u8, q: f64) -> Vec<ANote> {
    let mut v: Vec<ANote> = notes.into_iter().map(|n| ANote { pitch: fold_pitch(n.pitch, lo, hi), ..n }).collect();
    let mut i = 1;
    while i + 1 < v.len() {
        let (a, b, c) = (v[i - 1], v[i], v[i + 1]);
        let spike = (b.pitch as i32 - a.pitch as i32).abs() > 7 && (b.pitch as i32 - c.pitch as i32).abs() > 7 && b.end - b.start <= q * 1.01;
        if spike {
            // 붙어 있던 앞 음만 늘린다 (쉼 뒤의 음이었으면 쉼으로 둠)
            if (v[i - 1].end - b.start).abs() < q * 0.5 {
                v[i - 1].end = b.end.min(c.start);
            }
            v.remove(i);
        } else {
            i += 1;
        }
    }
    v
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



/// 서버에 보내는 동안 내 PC 분석(local)을 같이 돌린다. 내 PC 몫은 따로 진행 표시를 두고(화면에는 서버 대기 상황), 취소는 넘겨준다
fn with_local<T: Send>(
    path: &str,
    prog: Option<&Arc<Progress>>,
    log: Log,
    backing: bool,
    busy: &str,
    local: impl FnOnce(&str, Option<&Arc<Progress>>, Log) -> Result<T, String> + Send,
) -> (Result<Value, String>, Result<T, String>) {
    let local_prog = Progress::new(&["베이스·드럼"], None);
    let done = std::sync::atomic::AtomicBool::new(false);
    struct Stop<'a>(&'a std::sync::atomic::AtomicBool);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
    std::thread::scope(|s| {
        let _stop = Stop(&done);
        let lp = local_prog.clone();
        let h = s.spawn(move || local(path, Some(&lp), log));
        // 서버를 기다리는 동안에도 화면의 취소를 내 PC 몫에 바로 넘긴다
        let lp2 = local_prog.clone();
        let done_ref = &done;
        s.spawn(move || {
            while !done_ref.load(std::sync::atomic::Ordering::Relaxed) {
                if prog.is_some_and(|p| p.is_cancelled()) {
                    lp2.cancel();
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        });
        let server = server_result(path, prog, log, backing);
        if server.is_err() {
            local_prog.cancel();
        }
        while !h.is_finished() {
            if prog.is_some_and(|p| p.is_cancelled()) {
                local_prog.cancel();
            }
            if let Some(p) = prog {
                p.set(Some(0.99), Some(busy));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let local = h.join().unwrap_or_else(|_| Err("내 PC에서 베이스·드럼을 나누다 멈췄습니다".into()));
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        (server, local)
    })
}

fn cancelled(prog: Option<&Arc<Progress>>) -> Result<(), String> {
    if prog.is_some_and(|p| p.is_cancelled()) {
        return Err("취소했습니다".into());
    }
    Ok(())
}

/// 내 PC 소리 나누기에 필요한 파일 받기·확인
fn prepare_local(mode: crate::audio::AudioMode, prog: Option<&Arc<Progress>>, log: Log) -> Result<(), String> {
    crate::audio::ensure_files(mode, prog, log)?;
    let miss = crate::audio::missing_files(mode);
    if !miss.is_empty() {
        return Err(format!("베이스·드럼 나누기에 필요한 파일이 없습니다: {}", miss.join(", ")));
    }
    Ok(())
}

/// 서버가 베이스·드럼까지 채보해 줬으면(더 정확한 분리·채보) 그걸 쓰고, 크기 흐름은 서버 값 → 내 PC 값 순
fn merge_backing(res: &Value, local: Result<crate::audio::BandBacking, String>, log: Log) -> Result<crate::audio::BandBacking, String> {
    match parse_backing(res) {
        Some((bass, hits, envs, shares)) => {
            if let Some(l) = log {
                l(&format!("서버가 베이스 {}음·드럼 {}타를 채보해 줌 (내 PC 결과 대신 씀)", bass.len(), hits.len()));
            }
            let (accomp, local_envs) = match &local {
                Ok(b) => (b.accomp, b.envs.clone()),
                Err(_) => ((0.0, 0.0, 0.0), Vec::new()),
            };
            let (bass_share, drum_share, accomp) = match shares {
                Some((b, d, a)) => (b, d, if a.0 + a.1 + a.2 > 0.0 { a } else { accomp }),
                None => (if bass.is_empty() { 0.0 } else { 1.0 }, if hits.is_empty() { 0.0 } else { 1.0 }, accomp),
            };
            Ok(crate::audio::BandBacking { bass_share, drum_share, bass, hits, accomp, envs: envs.unwrap_or(local_envs) })
        }
        None => local,
    }
}

/// 반주 악기 이름: 원곡 반주에서 가장 큰 소리로 (기타 → 류트, 피아노 → 피아노, 그 밖(현악·신스) → 바이올린)
fn accomp_name(local: &Result<crate::audio::BandBacking, String>) -> String {
    match local {
        Ok(b) if b.accomp.0 >= b.accomp.1 && b.accomp.0 >= b.accomp.2 && b.accomp.0 >= 0.03 => "Guitar (chords)".into(),
        Ok(b) if b.accomp.2 > b.accomp.1 && b.accomp.2 >= 0.05 => "Strings (chords)".into(),
        _ => "Piano (chords)".into(),
    }
}

/// 한 번에 켜는 현악 화음은 각 음이 같은 세기로 지속된다. 선율과 겹치는 화음만
/// 두 갈래 중 작은 세기의 3/4 이하로 두고, 연타마다 v가 흔들리지 않게 MML 두 단계 간격으로 내린다.
fn soften_string_chords(parts: &mut [Part]) {
    const TWO_VOLUME_STEPS: u8 = 17; // MIDI 세기 127 × 2 / MML 볼륨 15
    let [lead, strings, ..] = parts else { return };
    if strings.name != "Strings (chords)" {
        return;
    }
    let melody = &lead.notes;
    // top_three는 같은 시작의 음을 모으고, play_melody는 겹치지 않는 한 줄을 만든다.
    for block in strings.notes.chunk_by_mut(|a, b| a.start == b.start) {
        if block.len() < 2 {
            continue;
        }
        let start = block[0].start;
        let end = block.iter().map(|n| n.end).fold(f64::INFINITY, f64::min);
        let first = melody.partition_point(|m| m.end <= start + 1e-6);
        let overlapping = melody[first..].iter().take_while(|m| m.start < end - 1e-6);
        let Some(lead_vel) = overlapping.map(|m| m.vel).min() else { continue };
        for n in block {
            let target = (u16::from(n.vel.min(lead_vel)) * 3 / 4) as u8;
            n.vel = if target < TWO_VOLUME_STEPS { target.max(1) } else { target / TWO_VOLUME_STEPS * TWO_VOLUME_STEPS };
        }
    }
}

/// 멜로디·코드(격자에 맞춘 것)와 베이스·드럼으로 밴드 합주 트랙을 만든다 (밴드 곡 고품질 합주·리듬게임곡).
/// envs: 크기 흐름을 따로 줄 때 (없으면 반주 정보의 것)
fn band_tracks(
    grid: &Grid,
    mut melody: Part,
    mut chords: Part,
    local: Result<crate::audio::BandBacking, String>,
    prog: Option<&Arc<Progress>>,
    log: Log,
    envs: Option<crate::audio::Envs>,
    onsets: &[(f64, f64)],
) -> Result<Vec<Part>, String> {
    let say = |m: &str| {
        if let Some(l) = log {
            l(m);
        }
    };
    // 이름은 합주의 악기 고르기(instrument_for_track)가 읽는다
    melody.name = "Vocal (flute)".into();
    let raw_chords = chords.notes.clone();
    // 멜로디는 플룻 음역(60~) 안에서 프레이즈 단위로, 반주는 원곡 치는 자리에 멜로디 아래·부딪히지 않는 코드 음 세 개까지
    play_melody(&mut melody.notes, &raw_chords, grid, true, log);
    let style = crate::audio_play::style();
    let groove = crate::audio_play::groove_slots(grid, onsets);
    chords.notes = top_three(crate::audio_play::arrange_block(&raw_chords, &melody.notes, grid, groove.as_deref(), style), grid.q());
    let au = crate::audio_play::audit(&melody.notes, &[&chords.notes], grid.bar());
    say(&format!("편곡: {} (원곡 리듬 틀 {}), 자체 검사: 멜로디 위로 {:.0}%, 반음 부딪힘 {:.0}%", style.label(), if groove.is_some() { "있음" } else { "없음" }, au.crossing * 100.0, au.clash * 100.0));
    // 원곡에 베이스가 있는데 내 PC 에서 못 찾았거나 작게 잡히면 서버 코드의 근음으로 베이스를 만든다
    let chord_bass = || {
        let (_, b) = accompany(&raw_chords, grid);
        b
    };
    let mut have_bass = false;
    chords.name = accomp_name(&local);
    say(&format!("반주 악기: {}", match chords.name.as_str() { "Guitar (chords)" => "류트(원곡 기타)", "Strings (chords)" => "바이올린(원곡 현악·신스)", _ => "피아노" }));
    let mut out = vec![melody, chords];
    let band_envs = envs.or_else(|| local.as_ref().ok().map(|b| b.envs.clone()));
    match local {
        Ok(bk) => {
            let (bass_share, drum_share) = (bk.bass_share, bk.drum_share);
            let (bass, drums, steady) = snap_backing(grid, &bk.bass, &bk.hits);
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
                (simple_drums(grid, &bk.hits), 1.0)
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
        // 원곡 베이스를 쓴 경우만: 베이스가 쉬는 구간(도입부 등)에 새어 든 소리로 생긴 음을 뺀다
        if have_bass {
            let n = crate::audio::drop_silent_bass(&mut out, envs, &|t| grid.to_time(t));
            if n > 0 {
                say(&format!("베이스: 원곡 베이스가 쉬는 구간의 음 {}개 뺌", n));
            }
        }
        crate::audio::apply_levels(&mut out, envs, &|t| grid.to_time(t));
    }
    lift_melody(&mut out);
    Ok(out)
}

/// 트랙들 → SMF (시험용 시각표·MIDI 저장 포함)
fn finish(out: &[Part], grid: &Grid, what: &str, log: Log) -> Vec<u8> {
    let n: usize = out.iter().map(|p| p.notes.len()).sum();
    if let Some(l) = log {
        l(&format!("{}: 트랙 {}개, 음 {}개, 빠르기 {}", what, out.len(), n, grid.bpm));
    }
    dump_timemap(grid, out);
    let smf = grid.to_smf(out);
    if let Some(p) = std::env::var_os("MABIMML_AUDIO_DUMP") {
        let _ = std::fs::write(p, &smf);
    }
    smf
}

/// 밴드 곡 고품질 합주: 서버(멜로디·코드)와 내 PC(베이스·드럼 나누기)를 동시에 돌려 악기별 트랙으로 합친다.
/// path 는 내 PC 의 음원 파일 (링크는 부르는 쪽에서 먼저 받아 둔다). 서버에는 같은 파일을 보내 박이 맞게.
pub fn transcribe_band(path: &str, prog: Option<&Arc<Progress>>, log: Log) -> Result<Vec<u8>, String> {
    check_length(path)?;
    prepare_local(crate::audio::AudioMode::ServerBand, prog, log)?;
    // 박 찾기와 반주 나누기는 따로: 한쪽이 실패해도 다른 쪽 결과는 쓴다
    let (server, local) = with_local(path, prog, log, true, "베이스·드럼 나누는 중 (내 PC)", |p, lp, l| {
        // 같은 곡으로 편곡 후보를 다시 만들 때는 나누기를 다시 하지 않는다
        crate::audio_play::memo_if(
            "band",
            p,
            || {
                let beats = crate::audio::local_beats(p, lp, l);
                if lp.is_some_and(|x| x.is_cancelled()) {
                    return Err("취소했습니다".to_string());
                }
                Ok((crate::audio::band_backing(p, lp, l), beats.ok()))
            },
            |r| r.0.is_ok(),
        )
    });
    cancelled(prog)?;
    let res = server?;
    let (local, beats) = match local {
        Ok((b, beats)) => (b, beats),
        Err(e) => (Err(e), None),
    };
    let grid = fix_grid(&res, beats.as_ref(), log)?;
    let (parts, grid) = result_to_parts_with(&res, grid)?;
    let local = merge_backing(&res, local, log);
    let mut parts = parts.into_iter();
    let melody = parts.next().unwrap_or_default();
    let chords = parts.next().unwrap_or_default();
    let onsets: Vec<(f64, f64)> = beats.as_ref().map(|b| b.1.clone()).unwrap_or_default();
    let mut out = band_tracks(&grid, melody, chords, local, prog, log, None, &onsets)?;
    soften_string_chords(&mut out);
    Ok(finish(&out, &grid, "밴드 곡 고품질 합주", log))
}

// ---------------------------------------------------------------- OST·리듬게임곡 고품질

/// 한 줄로: 같은 칸에서 시작하면 센 음, 앞 음은 다음 음 시작에서 끊음
fn mono_line(mut notes: Vec<ANote>, q: f64) -> Vec<ANote> {
    notes.sort_by(|a, b| a.start.total_cmp(&b.start).then(b.vel.cmp(&a.vel)));
    let mut line: Vec<ANote> = Vec::with_capacity(notes.len());
    for n in notes {
        if let Some(last) = line.last_mut() {
            if (n.start - last.start).abs() < q * 0.5 {
                continue;
            }
            if last.end > n.start {
                last.end = n.start;
            }
        }
        line.push(n);
    }
    line
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    Some(v[v.len() / 2])
}

/// [a, b) 안에서 음이 울리는 비율 (겹치는 음은 한 번만)
fn coverage(notes: &[ANote], a: f64, b: f64) -> f64 {
    let mut iv: Vec<(f64, f64)> = notes.iter().filter(|n| n.end > a && n.start < b).map(|n| (n.start.max(a), n.end.min(b))).collect();
    iv.sort_by(|x, y| x.0.total_cmp(&y.0));
    let (mut tot, mut cur) = (0.0, a);
    for (s, e) in iv {
        let s = s.max(cur);
        if e > s {
            tot += e - s;
            cur = e;
        }
    }
    tot / (b - a).max(1e-9)
}

/// 서버 멜로디가 비거나 듬성한 마디(소리는 나는데 멜로디가 1/4도 안 울림)를 내 PC 에서 찾은 선율 줄로 채운다.
/// lead 는 격자에 맞춘 한 줄. 서버 멜로디와 옥타브가 다르면 서버 쪽 높이로 맞춘다. 돌려주는 것: (채운 마디 수, 전체 마디 수)
fn fill_sparse(melody: &mut Vec<ANote>, lead: &[ANote], grid: &Grid, env: &crate::audio::Env) -> (usize, usize) {
    if lead.is_empty() {
        return (0, 0);
    }
    // 옥타브 맞추기: 같은 때 울리는 서버 음과의 차이
    let mut diffs: Vec<f64> = Vec::new();
    for l in lead {
        if let Some(m) = melody.iter().find(|m| m.start <= l.start && m.end > l.start) {
            diffs.push(l.pitch as f64 - m.pitch as f64);
        }
    }
    // 같은 때 울리는 서버 음이 충분할(8개 이상) 때만 옥타브를 맞춘다 (곡 전체 높이만으로는 옮기지 않음)
    let shift: i32 = if diffs.len() >= 8 {
        let k = (median(diffs.clone()).unwrap_or(0.0) / 12.0).round() as i32;
        let near = diffs.iter().filter(|d| (**d - 12.0 * k as f64).abs() <= 2.0).count();
        if k != 0 && near * 10 >= diffs.len() * 4 { k } else { 0 }
    } else {
        0
    };
    let lead: Vec<ANote> = lead.iter().map(|n| ANote { pitch: (n.pitch as i32 - 12 * shift).clamp(24, 108) as u8, ..*n }).collect();
    let bar = grid.bar();
    let q = grid.q();
    let end = melody.iter().chain(lead.iter()).map(|n| n.end).fold(0.0f64, f64::max);
    let nbars = (end / bar).ceil() as usize;
    let loud = env.loud().max(1e-9);
    let mut replaced: Vec<(f64, f64)> = Vec::new();
    let mut add: Vec<ANote> = Vec::new();
    for b in 0..nbars {
        let (a, e) = (b as f64 * bar, (b + 1) as f64 * bar);
        if coverage(melody, a, e) >= 0.25 || env.at(grid.to_time(a + bar * 0.5)) / loud < 0.2 {
            continue;
        }
        // 마디 안으로 자른 선율 음 (앞 마디에서 이어진 음도 마디 안 부분만)
        let cand: Vec<ANote> = lead
            .iter()
            .filter(|n| n.end > a + 1e-9 && n.start < e - 1e-9)
            .map(|n| ANote { start: n.start.max(a), end: n.end.min(e), ..*n })
            .filter(|n| n.end - n.start >= q * 0.99)
            .collect();
        if cand.is_empty() || coverage(&cand, a, e) < 0.4 {
            continue;
        }
        // 이 마디에서 시작한 서버 음은 지우고, 앞 마디에서 들어온 음은 마디선에서 끊는다
        melody.retain(|n| n.start < a - 1e-9 || n.start >= e - 1e-9);
        for n in melody.iter_mut() {
            if n.start < a - 1e-9 && n.end > a + 1e-9 {
                n.end = a;
            }
        }
        add.extend(cand);
        replaced.push((a, e));
    }
    if replaced.is_empty() {
        return (0, nbars);
    }
    melody.extend(add);
    melody.sort_by(|a, b| a.start.total_cmp(&b.start).then(b.pitch.cmp(&a.pitch)));
    // 채운 마디 안의 음만, 다음 음과 겹치면 거기서 끊음 (서버 멜로디 다른 곳은 그대로)
    for i in 0..melody.len() {
        let st = melody[i].start;
        if !replaced.iter().any(|(a, e)| st >= a - 1e-9 && st < e - 1e-9) {
            continue;
        }
        if let Some(next) = melody[i + 1..].iter().find(|n| n.start > st + 1e-9).map(|n| n.start) {
            if melody[i].end > next {
                melody[i].end = next.max(st + q);
            }
        }
    }
    (replaced.len(), nbars)
}

/// 멜로디가 반주에 묻히지 않게: 멜로디(첫 트랙) 평균 세기가 반주(둘째 트랙)보다 한 단계(8) 이상 크도록 비율로 올린다
/// (곡 흐름의 크고 작음은 그대로). 12-03 시험: 보컬 없는 곡은 보컬 갈래가 비어 멜로디가 가장 작은 세기(51)로 나왔음
fn lift_melody(out: &mut [Part]) {
    let mean = |p: &Part| p.notes.iter().map(|n| n.vel as f64).sum::<f64>() / p.notes.len().max(1) as f64;
    if out.len() < 2 || out[0].notes.is_empty() || out[1].notes.is_empty() {
        return;
    }
    let (m, mut a) = (mean(&out[0]), mean(&out[1]));
    // 반주가 너무 커서 멜로디를 올릴 자리가 없으면 반주를 낮춘다 (강약은 비율로 그대로)
    if a + 8.0 > 120.0 {
        let k = 112.0 / a;
        for n in out[1].notes.iter_mut() {
            n.vel = ((n.vel as f64) * k).round().clamp(1.0, 127.0) as u8;
        }
        a = mean(&out[1]);
    }
    let want = a + 8.0;
    if m >= want {
        return;
    }
    let k = want / m.max(1.0);
    for n in out[0].notes.iter_mut() {
        n.vel = ((n.vel as f64) * k).round().clamp(1.0, 127.0) as u8;
    }
}

/// OST 반주: 내 PC 에서 채보한 선율 악기 음 가운데 그때 코드에 맞는 음만, 멜로디와 같은 음이름이거나 멜로디보다 높은 음은 빼고,
/// 한 번에 세 음까지. 원곡의 반주 리듬(아르페지오·화음 치기)을 살린다. 너무 적으면 None (코드로 만든 반주를 씀)
fn ost_harmony(poly: &[ANote], melody: &[ANote], chords: &[ANote], grid: &Grid) -> Option<Vec<ANote>> {
    let q = grid.q();
    // 코드 구간 (시작, 끝, 음이름들)
    let mut spans: Vec<(f64, f64, Vec<u8>)> = Vec::new();
    let mut cs = chords.to_vec();
    cs.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut i = 0;
    while i < cs.len() {
        let mut j = i;
        while j < cs.len() && (cs[j].start - cs[i].start).abs() < q * 0.5 {
            j += 1;
        }
        let end = cs[i..j].iter().map(|n| n.end).fold(cs[i].start, f64::max);
        spans.push((cs[i].start, end, cs[i..j].iter().map(|n| n.pitch % 12).collect()));
        i = j;
    }
    let chord_at = |t: f64| spans.iter().find(|s| s.0 <= t + 1e-9 && s.1 > t + 1e-9).map(|s| &s.2);
    // 긴 음은 코드가 바뀌는 곳에서 나눠 조각마다 따로 본다.
    // 음은 G3~E5 안으로 접는다: 원곡 여러 악기의 음이 세 옥타브 넘게 퍼져 있어 반주가 위아래로 크게 뛰었음
    // (12-03 제보 '광화수월' OST: 반주 튀는 음 28개, 옥타브 넘는 도약 17%)
    let folded: Vec<ANote> = poly.iter().filter(|n| (43..=84).contains(&n.pitch)).map(|n| ANote { pitch: fold_pitch(n.pitch, 55, 76), ..*n }).collect();
    let mut pieces: Vec<ANote> = Vec::with_capacity(folded.len());
    for n in folded.iter() {
        let mut st = n.start;
        for sp in spans.iter().filter(|sp| sp.0 > n.start + 1e-9 && sp.0 < n.end - 1e-9) {
            pieces.push(ANote { start: st, end: sp.0, ..*n });
            st = sp.0;
        }
        pieces.push(ANote { start: st, ..*n });
    }
    let mut keep: Vec<ANote> = pieces
        .iter()
        .filter(|n| {
            let over = |m: &&ANote| m.start < n.end - 1e-9 && m.end > n.start + 1e-9;
            !melody.iter().filter(over).any(|m| m.pitch % 12 == n.pitch % 12 || n.pitch + 2 > m.pitch)
        })
        // 코드가 없는 구간(서버가 'N')은 넣지 않는다
        .filter(|n| chord_at(n.start).is_some_and(|pcs| pcs.contains(&(n.pitch % 12))))
        .copied()
        .collect();
    keep.sort_by(|a, b| a.start.total_cmp(&b.start).then(b.vel.cmp(&a.vel)));
    // 같은 칸에서 시작하는 음은 센 것 세 개, 다음 칸 묶음이 시작하면 앞 음은 끊음 (마비노기 한 파트에 들게)
    let mut groups: Vec<Vec<ANote>> = Vec::new();
    for n in keep {
        match groups.last_mut() {
            Some(g) if (n.start - g[0].start).abs() < q * 0.5 => {
                if g.len() < 3 && !g.iter().any(|x| x.pitch == n.pitch) {
                    g.push(n);
                }
            }
            _ => groups.push(vec![n]),
        }
    }
    // 단음이 붙어 이어지는데 가운데 16분음만 같은 음이름의 다른 옥타브로 튀는 경우.
    // 화음 안의 음정, 긴 도약, 쉼표와 멜로디 아래의 여유는 보존한다.
    for i in 1..groups.len().saturating_sub(1) {
        let ([a], [b], [c]) = (&groups[i - 1][..], &groups[i][..], &groups[i + 1][..]) else { continue };
        let end = b.end.min(c.start);
        if a.pitch == c.pitch && a.pitch.abs_diff(b.pitch) == 12 && end - b.start <= q * 1.01
            && a.end >= b.start - 1e-6 && end >= c.start - 1e-6
            && !melody.iter().any(|m| m.start < end - 1e-9 && m.end > b.start + 1e-9 && a.pitch + 2 > m.pitch)
        {
            groups[i][0].pitch = a.pitch;
        }
    }
    let mut out: Vec<ANote> = Vec::new();
    for k in 0..groups.len() {
        let next = groups.get(k + 1).map(|g| g[0].start);
        for n in &groups[k] {
            let mut n = *n;
            if let Some(t) = next {
                n.end = n.end.min(t);
            }
            if n.end - n.start >= q * 0.99 {
                out.push(n);
            }
        }
    }
    if out.len() < 16 {
        return None;
    }
    let mut out = restrike_at_bars(&out, grid.bar());
    out.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.pitch.cmp(&b.pitch)));
    Some(out)
}

/// OST 고품질 (서버 + 내 PC): 멜로디·코드는 서버, 서버 멜로디가 빈 마디는 내 PC 의 선율 악기에서 가장 두드러진 줄로,
/// 반주는 원곡 반주 악기의 채보 음(코드에 맞는 것), 베이스는 베이스 갈래, 드럼은 드럼 비중이 클 때만.
pub fn transcribe_ost(path: &str, prog: Option<&Arc<Progress>>, log: Log) -> Result<Vec<u8>, String> {
    let say = |m: &str| {
        if let Some(l) = log {
            l(m);
        }
    };
    check_length(path)?;
    prepare_local(crate::audio::AudioMode::ServerOst, prog, log)?;
    let (server, local) = with_local(path, prog, log, false, "선율·베이스·드럼 나누는 중 (내 PC)", |p, lp, l| crate::audio::stem_local(p, true, false, lp, l));
    cancelled(prog)?;
    let res = server?;
    let sgrid = Grid::from_result(&res)?;
    // 박이 고른 OST 는 Beat This! 박이 더 잘 맞으면 그것으로 (루바토 곡은 서버 박)
    let grid = match &local {
        Ok(l) => beat_grid(sgrid, l.beats.as_ref(), &l.onsets, 0.05, log),
        Err(_) => sgrid,
    };
    let (mel_raw, chords_raw) = result_raw(&res)?;
    let mut melody = snap_notes(&grid, &mel_raw);
    let mut chords = snap_notes(&grid, &chords_raw);
    chords.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.pitch.cmp(&b.pitch)));
    let local = match local {
        Ok(l) => Some(l),
        Err(e) => {
            if prog.is_some_and(|p| p.is_cancelled()) {
                return Err("취소했습니다".into());
            }
            say(&format!("내 PC 소리 나누기는 건너뜀: {} (서버 멜로디·코드로만)", e));
            None
        }
    };
    if let Some(l) = &local {
        let lead = mono_line(snap_notes(&grid, &crate::audio::lead_line(&l.poly, 55, l.min_len)), grid.q());
        // 시험용: 찾은 선율 줄을 따로 저장
        if let Some(p) = std::env::var_os("MABIMML_LEAD_DUMP") {
            let _ = std::fs::write(p, grid.to_smf(&[Part { name: "Lead".into(), notes: lead.clone(), ..Default::default() }]));
        }
        let (n, of) = fill_sparse(&mut melody, &lead, &grid, &l.poly_env);
        say(&format!("멜로디: 서버 멜로디가 빈 마디 {}/{}개를 원곡 선율 악기에서 찾은 줄로 채움", n, of));
    }
    if melody.is_empty() && chords.is_empty() {
        return Err("채보 결과에 음이 없습니다".into());
    }
    let (chord_harm, chord_bass) = accompany(&chords, &grid);
    let harm_notes = match &local {
        Some(l) => match ost_harmony(&snap_notes(&grid, &l.poly), &melody, &chords, &grid) {
            Some(mut h) => {
                // 원곡 반주 음이 하나도 남지 않은 마디(코드는 있음)는 코드로 만든 반주로 채운다
                let bar = grid.bar();
                let mut filled = 0;
                let nb = (chord_harm.notes.iter().map(|n| n.end).fold(0.0f64, f64::max) / bar).ceil() as usize;
                for b in 0..nb {
                    let (a, e) = (b as f64 * bar, (b + 1) as f64 * bar);
                    if h.iter().any(|n| n.start >= a - 1e-9 && n.start < e - 1e-9) {
                        continue;
                    }
                    let fill: Vec<ANote> = chord_harm.notes.iter().filter(|n| n.start >= a - 1e-9 && n.start < e - 1e-9).copied().collect();
                    if !fill.is_empty() {
                        filled += 1;
                        h.extend(fill);
                    }
                }
                h.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.pitch.cmp(&b.pitch)));
                say(&format!("반주: 원곡 반주 악기에서 코드에 맞는 음 {}개 (반주 음이 없는 {}마디는 코드로)", h.len(), filled));
                h
            }
            None => {
                say("반주: 원곡 반주 음이 적어 코드로 만듦");
                chord_harm.notes
            }
        },
        None => chord_harm.notes,
    };
    let band: Result<crate::audio::BandBacking, String> = local.as_ref().map(|l| l.band.clone()).ok_or_else(String::new);
    let mut out = vec![
        Part { name: "Melody (flute)".into(), program: 73, notes: melody, ..Default::default() },
        Part { name: accomp_name(&band), program: 0, notes: harm_notes, ..Default::default() },
    ];
    let mut have_bass = false;
    if let Some(l) = &local {
        let (bass, drums, steady) = snap_backing(&grid, &l.band.bass, &l.band.hits);
        if bass.len() >= 20 && l.band.bass_share >= 0.01 {
            say(&format!("베이스: 음 {}개 (원곡 베이스, 크기 {:.0}%)", bass.len(), l.band.bass_share * 100.0));
            out.push(Part { name: "Bass".into(), program: 33, notes: bass, ..Default::default() });
            have_bass = true;
        }
        // 관현악 타악기는 대개 어수선하므로 드럼이 크고(12% 이상) 리듬이 고를 때만
        if drums.len() >= 16 && l.band.drum_share >= 0.12 && steady >= 0.5 {
            say(&format!("드럼: 타격 {}개 (크기 {:.0}%, 고른 마디 {:.0}%)", drums.len(), l.band.drum_share * 100.0, steady * 100.0));
            out.push(Part { name: "Drums".into(), program: 0, notes: drums, drum: true, ..Default::default() });
        } else {
            say(&format!("드럼: 뺌 (크기 {:.0}%, 고른 마디 {:.0}%)", l.band.drum_share * 100.0, steady * 100.0));
        }
    }
    if !have_bass && !chord_bass.notes.is_empty() {
        say("베이스: 원곡에서 뚜렷하지 않아 코드 근음으로 만듦");
        out.push(chord_bass);
    }
    // 크기 흐름: 멜로디는 선율 악기 전체 소리로 (보컬 갈래는 OST 에서 거의 비어 있음)
    if let Some(l) = &local {
        let mut envs = l.band.envs.clone();
        envs.retain(|(k, _)| *k != "vocal");
        envs.push(("vocal", l.poly_env.clone()));
        // 원곡 베이스를 쓴 경우만: 베이스가 쉬는 구간(도입부 등)에 새어 든 소리로 생긴 음을 뺀다
        if have_bass {
            let n = crate::audio::drop_silent_bass(&mut out, &envs, &|t| grid.to_time(t));
            if n > 0 {
                say(&format!("베이스: 원곡 베이스가 쉬는 구간의 음 {}개 뺌", n));
            }
        }
        crate::audio::apply_levels(&mut out, &envs, &|t| grid.to_time(t));
    }
    lift_melody(&mut out);
    Ok(finish(&out, &grid, "OST 고품질", log))
}

impl Grid {
    /// 원곡 타격이 이 격자의 8분 칸에 얼마나 붙는지 (세기 가중 평균 합성 벡터 길이, 1 = 딱 맞음, 0 = 무관)
    /// (모임 정도 0~1, 어긋남 -0.5~0.5 칸(8분 기준)). 모임 정도가 높아도 어긋남이 크면 칸 사이에 붙은 것
    pub fn coherence(&self, on: &[(f64, f64)]) -> (f64, f64) {
        let (mut s, mut c, mut w) = (0.0f64, 0.0f64, 0.0f64);
        for &(t, v) in on {
            let a = self.to_sb(t) / 2.0 * std::f64::consts::TAU;
            s += v * a.sin();
            c += v * a.cos();
            w += v;
        }
        if w <= 0.0 {
            return (0.0, 0.0);
        }
        ((s * s + c * c).sqrt() / w, s.atan2(c) / std::f64::consts::TAU)
    }

    /// 서버가 빠르기를 절반으로 잡았을 때: 칸을 두 배로 (서버의 16분 칸이 실제 8분이었으므로)
    pub fn doubled(&self) -> Grid {
        let bar = self.bar_slots() as f64;
        let mut lead = (self.lead * 2.0).rem_euclid(bar);
        if lead < 1.0 {
            lead += bar;
        }
        let mut g = Grid { pts: self.pts.iter().map(|p| (p.0, p.1 * 2.0)).collect(), bpm: (self.bpm * 2.0).min(300.0), lead, ..*self };
        g.keep_intro();
        g
    }

    /// 원음 0초가 결과에서 0초 앞(음수)으로 가지 않게 앞 여유를 온 마디씩 늘린다 (첫 박이 늦게 잡혀도 도입부 음을 잃지 않게)
    fn keep_intro(&mut self) {
        let bar = self.bar_slots() as f64;
        let mut k = 0;
        while self.to_sb(0.0).round() + self.lead < 0.0 && k < 1000 {
            self.lead += bar;
            k += 1;
        }
    }

    /// Beat This! 박으로 만든 격자: 박마다 4칸, 빠진 박(또는 절반 빠르기로 잡힌 박 사이)은 period 간격으로 채운다.
    /// 박 간격이 고르지 않으면 None
    pub fn from_beats(beats: &[f64], downbeats: &[f64], period: f64, fallback_bpb: usize) -> Option<Grid> {
        Self::from_beats_meter(beats, downbeats, period, fallback_bpb, false)
    }

    /// keep_meter: 마디당 박 수는 fallback_bpb 로 고정 (마디 첫 박 자리만 내 PC 박으로)
    pub fn from_beats_meter(beats: &[f64], downbeats: &[f64], period: f64, fallback_bpb: usize, keep_meter: bool) -> Option<Grid> {
        Self::from_pulses(beats, downbeats, period, fallback_bpb, keep_meter, 4)
    }

    fn from_pulses(beats: &[f64], downbeats: &[f64], period: f64, fallback_bpb: usize, keep_meter: bool, slots_per_beat: usize) -> Option<Grid> {
        if !(period > 0.0 && period.is_finite()) {
            return None;
        }
        // 유한값만, 오름차순, 박 길이 절반보다 가까운 이중 검출은 하나로
        let mut bs: Vec<f64> = beats.iter().copied().filter(|t| t.is_finite()).collect();
        bs.sort_by(|a, b| a.total_cmp(b));
        let mut clean: Vec<f64> = Vec::with_capacity(bs.len());
        for t in bs {
            if clean.last().is_some_and(|l| t - l < period * 0.5) {
                continue;
            }
            clean.push(t);
        }
        let beats = &clean[..];
        if beats.len() < 16 {
            return None;
        }
        let mut pts = vec![(beats[0], 0.0)];
        let mut devs = Vec::new();
        let mut k = 0i64;
        for w in beats.windows(2) {
            let g = w[1] - w[0];
            let n = (g / period).round().max(1.0) as i64;
            devs.push((g / n as f64 / period - 1.0).abs());
            for j in 1..=n {
                pts.push((w[0] + g * j as f64 / n as f64, ((k + j) * slots_per_beat as i64) as f64));
            }
            k += n;
        }
        if median(devs)? > 0.06 {
            return None;
        }
        let (t0, t1) = (pts[0].0, pts[pts.len() - 1].0);
        let beat = (t1 - t0) / (k as f64).max(1.0);
        let bpm = (60.0 / beat * slots_per_beat as f64 / SB_PER_Q).round().clamp(30.0, 300.0);
        // 마디: 마디 첫 박 사이 박 수(3 또는 4), 첫 박들이 가장 많이 오는 자리를 마디선에
        // 마디 첫 박은 가장 가까운 박 자리(박 길이 1/4 안)로
        let sb_of = |d: f64| pts.iter().min_by(|a, b| (a.0 - d).abs().total_cmp(&(b.0 - d).abs())).filter(|p| (p.0 - d).abs() < period * 0.25).map(|p| p.1);
        let mut dsb: Vec<f64> = downbeats.iter().filter(|d| d.is_finite()).filter_map(|d| sb_of(*d)).collect();
        dsb.dedup();
        if slots_per_beat == 6 && dsb.len() < 4 {
            return None; // 큰 박만으로는 마디의 어느 박인지 모른다. 서버 마디선을 보존한다.
        }
        let mut cnt = [0usize; 13];
        for w in dsb.windows(2) {
            let d = ((w[1] - w[0]) / slots_per_beat as f64).round() as usize;
            if d < 13 {
                cnt[d] += 1;
            }
        }
        // 마디당 박 수: 2~7 가운데 가장 많은 것, 근거가 약하면(3번 미만) 서버 박자표
        let (best, n) = (2..=7usize).map(|b| (b, cnt[b])).max_by_key(|x| (x.1, x.0 == 4)).unwrap_or((4, 0));
        let beats_per_bar = if n >= 3 && !keep_meter { best } else { fallback_bpb.clamp(2, 7) };
        let bar = (beats_per_bar * slots_per_beat) as f64;
        let mut votes = vec![0usize; bar as usize];
        for d in &dsb {
            votes[d.rem_euclid(bar) as usize] += 1;
        }
        let lead = if dsb.len() >= 4 {
            let r = (0..votes.len()).max_by_key(|i| votes[*i]).unwrap_or(0) as f64;
            let l = bar - r;
            if l < 1.0 { bar } else { l }
        } else {
            2.0 * SB_PER_Q
        };
        let mut g = Grid { pts, bpm, lead, beats_per_bar, slots_per_beat };
        g.keep_intro();
        Some(g)
    }
}

/// 리듬게임곡: 서버 박 격자가 절반 빠르기로 잡혔으면 두 배로 고치고(Beat This! 박 간격, 없으면 음 시작 밀도로 판단),
/// Beat This! 박이 고르면 그 박·마디 첫 박에 맞춘 격자를 쓴다
fn rhythm_grid(server: Grid, local: &crate::audio::StemLocal, log: Log) -> Grid {
    // 4분음표의 반 박 밀도로 빠르기를 두 배로 하는 추정은 점4분 박에 적용하지 않는다.
    if server.slots_per_beat == 6 {
        return beat_grid(server, local.beats.as_ref(), &local.onsets, 0.0, log);
    }
    let say = |m: &str| {
        if let Some(l) = log {
            l(m);
        }
    };
    let sp = 60.0 / server.bpm;
    let ibi = local.beats.as_ref().filter(|b| b.beats.len() >= 16).and_then(|b| median(b.beats.windows(2).map(|w| w[1] - w[0]).collect()));
    let ratio = ibi.map(|i| sp / i);
    // 음 시작이 박 사이(반 박 자리)에도 박 자리만큼 많으면 박이 실제로는 두 배 빠르다
    let (mut on, mut half) = (0.0, 0.0);
    for &(t, w) in &local.onsets {
        let ph = (server.to_sb(t) / SB_PER_Q).rem_euclid(1.0);
        if !(0.125..=0.875).contains(&ph) {
            on += w;
        } else if (ph - 0.5).abs() < 0.125 {
            half += w;
        }
    }
    let dense = if on > 0.0 { half / on } else { 0.0 };
    // 두 추정(서버·내 PC 박)이 같으면 반 박 밀도만으로는 두 배로 하지 않는다 (8분 반주 곡을 잘못 두 배로 하지 않게).
    // 두 배가 MML 빠르기 한도(255) 가까이 넘으면 하지 않음
    let double = server.bpm * 2.0 <= 250.0
        && match ratio {
            Some(r) => (1.8..=2.25).contains(&r),
            None => server.bpm <= 120.0 && dense >= 0.6 && local.onsets.len() >= 32,
        };
    let g = if double {
        say(&format!(
            "빠르기: 서버가 {} 로 절반을 잡아 {} 로 고침 (박 간격 비 {}, 반 박 자리 음 {:.0}%)",
            server.bpm,
            (server.bpm * 2.0).min(300.0),
            ratio.map(|r| format!("{:.2}", r)).unwrap_or_else(|| "-".into()),
            dense * 100.0
        ));
        server.doubled()
    } else {
        say(&format!("빠르기: 서버 {} 그대로 (박 간격 비 {}, 반 박 자리 음 {:.0}%)", server.bpm, ratio.map(|r| format!("{:.2}", r)).unwrap_or_else(|| "-".into()), dense * 100.0));
        server
    };
    beat_grid(g, local.beats.as_ref(), &local.onsets, 0.0, log)
}

/// Beat This! 박으로 만든 격자가 서버 격자보다 원곡 타격에 잘 붙으면(8분 칸 맞음 정도가 margin 넘게 높으면) 그것을 쓴다.
/// 서버 박은 곡 안에서 빠르기가 조금씩 흔들려(12-03 OST 시험: 120 BPM 곡이 117~127) 음이 칸에서 밀리는 일이 있다.
/// 빠르기가 서버와 5% 넘게 다르거나 박이 고르지 않으면(루바토) 서버 격자 그대로.
fn beat_grid(g: Grid, beats: Option<&crate::audio::Beats>, onsets: &[(f64, f64)], margin: f64, log: Log) -> Grid {
    beat_grid_with(g, beats, onsets, margin, false, log)
}

/// keep_meter: 서버 박자표를 그대로 씀 (기존 고품질 두 방식)
/// Beat This! 박으로 고친 뒤(또는 못 고쳤으면 서버 박), 곡 전체가 한 빠르기로 고르게 가는 곡이면 고른 박 격자가 더 잘 맞는지 본다 (steady_grid)
fn beat_grid_with(g: Grid, beats: Option<&crate::audio::Beats>, onsets: &[(f64, f64)], margin: f64, keep_meter: bool, log: Log) -> Grid {
    let g = beat_this_grid(g, beats, onsets, margin, keep_meter, log);
    match steady_grid(&g, onsets) {
        Some((sg, exact, (cs, cg))) => {
            if let Some(l) = log {
                l(&format!("박: 곡 전체가 고른 빠르기 {:.1} 로 원곡 타격에 더 잘 맞아 그 박으로 맞춤 (16분 맞음 {:.2} → {:.2}, 앞 박 빠르기 {})", exact, cg, cs, g.bpm));
            }
            sg
        }
        None => g,
    }
}

/// 16분 칸에 원곡 타격이 모이는 정도 (세기 가중 합성 벡터 길이, 0~1)
fn coherence16(g: &Grid, on: &[(f64, f64)]) -> f64 {
    let (mut s, mut c, mut w) = (0.0f64, 0.0f64, 0.0f64);
    for &(t, v) in on {
        let a = g.to_sb(t) * std::f64::consts::TAU;
        s += v * a.sin();
        c += v * a.cos();
        w += v;
    }
    if w <= 0.0 { 0.0 } else { (s * s + c * c).sqrt() / w }
}

/// 곡 전체를 한 빠르기로 고르게 나눈 박 격자 (서버 박이 곡 중간부터 흔들릴 때).
/// 12-03 제보 I8d4VQEeCV4: 서버 빠르기 값은 120, 서버 박은 앞 50초 111 이다가 뒤로 118~131 로 흔들림(실제 곡은 111 고정) →
/// 7% 빨리 연주되고 뒤쪽 음이 칸에서 밀림. Beat This! 박도 엇박 많은 곡이라 111↔220 으로 흔들려(고르지 않음) 못 씀.
/// 서버 박의 평균 빠르기 ±15% 에서 원곡 타격이 16분 칸에 가장 잘 모이는 빠르기·자리를 찾고,
/// 곡 전체 모임이 지금 격자보다 0.15 넘게 높고(0.5 이상), 20초 구간의 3/4 이상에서 지금 격자보다 못하지 않을 때만 쓴다
/// (루바토·중간에 빠르기가 바뀌는 곡은 그대로). 박자표는 그대로, 마디선은 지금 격자의 마디선과 가장 많이 맞는 자리.
/// 돌려줌: (격자, 찾은 빠르기, (고른 격자 모임, 지금 격자 모임))
fn steady_grid(g: &Grid, on: &[(f64, f64)]) -> Option<(Grid, f64, (f64, f64))> {
    if on.len() < 64 {
        return None;
    }
    let (t_first, t_last) = (g.pts.first()?.0, g.pts.last()?.0);
    let (sb_first, sb_last) = (g.pts.first()?.1, g.pts.last()?.1);
    if t_last - t_first < 20.0 || sb_last <= sb_first {
        return None;
    }
    let mean_bpm = (sb_last - sb_first) / (t_last - t_first) * 60.0 / SB_PER_Q;
    let tw: f64 = on.iter().map(|o| o.1).sum();
    if !(mean_bpm.is_finite() && tw > 0.0) {
        return None;
    }
    // 빠르기 찾기: 0.01 BPM 간격 (150초 곡에서 16분 칸 0.1 안쪽 밀림)
    let (lo, hi) = ((mean_bpm * 0.85).max(30.0), (mean_bpm * 1.15).min(300.0));
    let mut best = (0.0f64, 0.0f64, 0.0f64); // (모임, 빠르기, 자리)
    let mut bpm = lo;
    while bpm <= hi {
        let k = bpm / 60.0 * SB_PER_Q;
        let (mut s, mut c) = (0.0f64, 0.0f64);
        for &(t, v) in on {
            let a = t * k * std::f64::consts::TAU;
            s += v * a.sin();
            c += v * a.cos();
        }
        let m = (s * s + c * c).sqrt() / tw;
        if m > best.0 {
            best = (m, bpm, s.atan2(c) / std::f64::consts::TAU);
        }
        bpm += 0.01;
    }
    let (cs, exact, ph) = best;
    // 찾는 범위 끝에 걸리면 진짜 빠르기는 범위 밖일 수 있으니 쓰지 않음
    if exact - lo < 0.05 || hi - exact < 0.05 {
        return None;
    }
    let k = exact / 60.0 * SB_PER_Q;
    let t_end = t_last.max(on.last().map(|o| o.0).unwrap_or(0.0)) + 10.0;
    let mut sg = Grid { pts: vec![(0.0, -ph), (t_end, t_end * k - ph)], bpm: exact.round().clamp(30.0, 300.0), lead: 0.0, ..*g };
    let cg = coherence16(g, on);
    if !(cs >= 0.5 && cs > cg + 0.15) {
        return None;
    }
    // 20초 구간마다: 타격 16개 넘는 구간의 3/4 이상에서 고른 격자가 지금 격자보다 못하지 않아야
    let (mut ok, mut all) = (0usize, 0usize);
    let mut a = 0.0;
    while a < t_end {
        let w: Vec<(f64, f64)> = on.iter().copied().filter(|o| o.0 >= a && o.0 < a + 20.0).collect();
        if w.len() >= 16 {
            all += 1;
            if coherence16(&sg, &w) >= coherence16(g, &w) - 0.05 {
                ok += 1;
            }
        }
        a += 20.0;
    }
    if all == 0 || ok * 4 < all * 3 {
        return None;
    }
    // 마디선: 지금 격자의 마디선 시각들이 고른 격자에서 가장 많이 떨어지는 마디 안 자리
    let bar = g.bar_slots() as usize;
    let mut votes = vec![0usize; bar];
    let mut j = 0usize;
    loop {
        let t = g.to_time(j as f64 * g.bar());
        if t > t_last || j > 100_000 {
            break;
        }
        if t >= t_first {
            votes[(sg.to_sb(t).round() as i64).rem_euclid(bar as i64) as usize] += 1;
        }
        j += 1;
    }
    let r = (0..bar).max_by_key(|i| (votes[*i], std::cmp::Reverse(*i))).unwrap_or(0) as f64;
    let l = bar as f64 - r;
    sg.lead = if l < 1.0 { bar as f64 } else { l };
    sg.keep_intro();
    Some((sg, exact, (cs, cg)))
}

/// Beat This! 박 격자로 바꿀지 (예전 beat_grid_with)
fn beat_this_grid(g: Grid, beats: Option<&crate::audio::Beats>, onsets: &[(f64, f64)], margin: f64, keep_meter: bool, log: Log) -> Grid {
    let say = |m: &str| {
        if let Some(l) = log {
            l(m);
        }
    };
    let Some(b) = beats else { return g };
    let period = g.q() * g.slots_per_beat as f64;
    let Some(bg) = Grid::from_pulses(&b.beats, &b.downbeats, period, g.beats_per_bar, keep_meter || g.slots_per_beat == 6, g.slots_per_beat) else {
        say("박: 내 PC에서 찾은 박이 고르지 않아 서버 박을 씀");
        return g;
    };
    if (bg.bpm / g.bpm - 1.0).abs() >= 0.05 {
        say(&format!("박: 내 PC에서 찾은 박 빠르기({})가 서버({})와 달라 서버 박을 씀", bg.bpm, g.bpm));
        return g;
    }
    if onsets.len() < 16 {
        return g;
    }
    // 모임 정도로 비교하되, 서버 격자도 잘 모여 있으면(0.3 이상) 두 격자에서의 어긋남이 비슷해야(1/4 칸 안) 바꾼다:
    // 타격 찾기의 늦음은 두 격자에 똑같이 들어가므로, 어긋남 차이가 크면 내 PC 박이 칸 사이에 붙은 것
    let ((cs, ps), (cb, pb)) = (g.coherence(onsets), bg.coherence(onsets));
    let dphase = ((pb - ps + 0.5).rem_euclid(1.0) - 0.5).abs();
    if cb > cs + margin && (cs < 0.3 || dphase < 0.25) {
        say(&format!("박: 내 PC에서 찾은 박·마디 첫 박에 맞춤 (빠르기 {}, {}박자, 박 맞음 {:.2} → {:.2})", bg.bpm, bg.beats_per_bar, cs, cb));
        bg
    } else {
        say(&format!("박: 고칠 근거가 모자라 서버 박 그대로 (박 맞음 서버 {:.2}, 내 PC {:.2})", cs, cb));
        g
    }
}

/// 리듬게임곡 고품질 (서버 + 내 PC): 밴드 곡 고품질 합주 바탕 + 박·마디에 단단히 맞추기(절반 빠르기 고침, 16분 격자),
/// 서버 멜로디가 빈 마디(보컬 없는 구간의 신스 리드)는 내 PC 의 선율 악기에서 찾은 줄로.
pub fn transcribe_rhythm(path: &str, prog: Option<&Arc<Progress>>, log: Log) -> Result<Vec<u8>, String> {
    let say = |m: &str| {
        if let Some(l) = log {
            l(m);
        }
    };
    check_length(path)?;
    prepare_local(crate::audio::AudioMode::ServerRhythm, prog, log)?;
    let (server, local) = with_local(path, prog, log, true, "박·선율·베이스·드럼 나누는 중 (내 PC)", |p, lp, l| crate::audio_play::memo("rhythm", p, || crate::audio::stem_local(p, true, true, lp, l).map(Arc::new)));
    cancelled(prog)?;
    let res = server?;
    let sgrid = Grid::from_result(&res)?;
    let (local, band) = match local {
        Ok(l) => {
            let band = Ok(l.band.clone());
            (Some(l), band)
        }
        Err(e) => (None, Err(e)),
    };
    let grid = match &local {
        Some(l) => rhythm_grid(sgrid, l, log),
        None => sgrid,
    };
    let (mel_raw, chords_raw) = result_raw(&res)?;
    let mut melody = snap_notes(&grid, &mel_raw);
    if let Some(l) = &local {
        let lead = mono_line(snap_notes(&grid, &crate::audio::lead_line(&l.poly, 55, l.min_len)), grid.q());
        // 시험용: 찾은 선율 줄을 따로 저장
        if let Some(p) = std::env::var_os("MABIMML_LEAD_DUMP") {
            let _ = std::fs::write(p, grid.to_smf(&[Part { name: "Lead".into(), notes: lead.clone(), ..Default::default() }]));
        }
        let (n, of) = fill_sparse(&mut melody, &lead, &grid, &l.poly_env);
        say(&format!("멜로디: 서버 멜로디가 빈 마디 {}/{}개를 신스 리드 등 선율 악기에서 찾은 줄로 채움", n, of));
    }
    let mut chords = snap_notes(&grid, &chords_raw);
    chords.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.pitch.cmp(&b.pitch)));
    if melody.is_empty() && chords.is_empty() {
        return Err("채보 결과에 음이 없습니다".into());
    }
    let band = merge_backing(&res, band, log);
    // 크기 흐름: 내 PC 에서 나눈 소리로 (서버 levels 와 섞으면 크기 기준이 달라짐), 멜로디는 선율 악기 전체 소리로
    // (보컬 없는 구간의 신스 리드도 들리게)
    let envs = local.as_ref().map(|l| {
        let mut e = l.band.envs.clone();
        e.retain(|(k, _)| *k != "vocal");
        e.push(("vocal", l.poly_env.clone()));
        e
    });
    let onsets: Vec<(f64, f64)> = local.as_ref().map(|l| l.onsets.clone()).unwrap_or_default();
    let mut out = band_tracks(&grid, Part { notes: melody, ..Default::default() }, Part { notes: chords, ..Default::default() }, band, prog, log, envs, &onsets)?;
    lift_melody(&mut out);
    soften_string_chords(&mut out);
    Ok(finish(&out, &grid, "리듬게임곡 고품질", log))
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
    fn string_chords_follow_the_overlapping_lead() {
        let n = |start, end, pitch, vel| ANote { start, end, pitch, vel };
        let mel = vec![n(1.0, 1.5, 72, 100), n(1.5, 2.0, 71, 68), n(3.5, 4.5, 74, 80)];
        let ch = vec![
            n(0.0, 1.0, 60, 90), n(0.0, 1.0, 64, 90), // 끝에서 선율과 맞닿음
            n(1.0, 2.0, 57, 90), n(1.0, 2.0, 60, 90), n(1.0, 2.0, 64, 90),
            n(3.0, 4.0, 60, 90), n(3.0, 3.5, 64, 90), // 선율이 들어올 때는 단음
            n(4.0, 4.5, 67, 90),
        ];
        let mut parts = [Part { notes: mel, ..Default::default() }, Part { name: "Piano (chords)".into(), notes: ch, ..Default::default() }];
        soften_string_chords(&mut parts);
        assert!(parts[1].notes.iter().all(|n| n.vel == 90));
        parts[1].name = "Strings (chords)".into();
        soften_string_chords(&mut parts);
        assert_eq!(parts[1].notes.iter().map(|n| n.vel).collect::<Vec<_>>(), [90, 90, 51, 51, 51, 90, 90, 90]);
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
    #[test]
    fn meter_from_longest_span() {
        // 12-03 제보 I8d4VQEeCV4 모양: 앞 무음에 5/8 (칸 0~10), 나머지 3/4 (마디 12칸). 첫 박자표가 아니라 3/4 로
        let rh = |sb: f64, pos: u64, meter: Option<[u64; 2]>| {
            let mut r = json!({"eighth_position": pos});
            if let Some(m) = meter {
                r["meter"] = json!(m);
            }
            json!({"time": sb * 0.135, "global_subbeat": sb, "values": {"rhythm": r}})
        };
        let mut ev = vec![rh(0.0, 0, Some([5, 8])), rh(2.0, 1, None), rh(4.0, 2, None), rh(6.0, 3, None), rh(8.0, 4, None), rh(10.0, 0, Some([3, 4]))];
        for k in 0..40 {
            let s = 10.0 + 2.0 * (k + 1) as f64;
            ev.push(rh(s, ((k + 1) % 6) as u64, None));
        }
        let g = Grid::from_result(&json!({"bpm": 111, "events": ev})).unwrap();
        assert_eq!(g.beats_per_bar, 3);
        // 칸 22(3/4 의 둘째 마디 첫 박)가 마디선에
        assert_eq!((22.0 + g.lead).rem_euclid(12.0), 0.0, "lead {}", g.lead);
        // 4/4 곡 머리에 3/8 이 잠깐 붙은 경우(던바튼·커비)는 그대로 4/4
        let mut ev2 = vec![rh(0.0, 0, Some([3, 8])), rh(2.0, 1, None), rh(4.0, 2, None), rh(6.0, 0, Some([4, 4]))];
        for k in 0..40 {
            ev2.push(rh(6.0 + 2.0 * (k + 1) as f64, ((k + 1) % 8) as u64, None));
        }
        assert_eq!(Grid::from_result(&json!({"bpm": 120, "events": ev2})).unwrap().beats_per_bar, 4);
    }

    #[test]
    fn compound_grid_and_accompaniment() {
        for n in [6, 9, 12] {
            let events = json!([
                {"time": 0.0, "global_subbeat": 0, "values": {"rhythm": {"meter": [n, 8], "eighth_position": n - 1}}},
                {"time": 0.25, "global_subbeat": 2, "values": {"rhythm": {"eighth_position": 0}}}
            ]);
            let grid = Grid::from_result(&json!({"bpm": 120, "events": events})).unwrap();
            assert_eq!(grid.bar_slots(), n * 2);
            assert_eq!(grid.slot(0.25, 0.0) % grid.bar_slots(), 0);
            let chord = ANote { start: 0.0, end: 2.0 * grid.bar(), pitch: 60, vel: 80 };
            let (h, _) = accompany(&[chord], &grid);
            let starts: Vec<_> = h.notes.iter().map(|a| (a.start / grid.q()).round() as i64).collect();
            assert_eq!(starts, (0..2 * grid.bar_slots()).step_by(6).collect::<Vec<_>>());
            let smf = grid.to_smf(&[h]);
            let song = crate::midi_io::read_midi_bytes(&smf, false, false).unwrap();
            assert_eq!(song.timesigs, [(0.0, n, 8)]);
            assert_eq!(song.tempos, [(0.0, 120.0)]);
        }
    }

    #[test]
    fn compound_abc_and_local_dotted_beats() {
        let events = json!([
            {"time": 0.0, "global_subbeat": 0, "values": {"rhythm": {"eighth_position": 2}}},
            {"time": 0.25, "global_subbeat": 2}
        ]);
        let g = Grid::from_result(&json!({"abc": "M:6/8\nQ:3/8=80", "events": events})).unwrap();
        assert_eq!((g.bpm, g.bar_slots(), g.slot(0.0, 0.0) % 12), (120.0, 12, 4));
        let bare = json!([{"time": 0.0, "global_subbeat": 0}, {"time": 0.25, "global_subbeat": 2}]);
        let g = Grid::from_result(&json!({"abc": "M:6/8", "events": bare})).unwrap();
        assert_eq!(g.slot(0.0, 0.0) % 12, 0);
        let beats: Vec<_> = (0..32).map(|i| i as f64 * 0.75).collect();
        let down: Vec<_> = beats.iter().copied().step_by(2).collect();
        let local = Grid::from_pulses(&beats, &down, 0.75, 2, true, 6).unwrap();
        assert_eq!((local.bpm, local.bar_slots()), (120.0, 12));
        assert_eq!(local.slot(0.75, 0.0) % 12, 6);
        assert!(Grid::from_pulses(&beats, &[], 0.75, 2, true, 6).is_none());
    }

    #[test]
    fn flute_keeps_intervals_in_a_low_phrase() {
        let q = grid120().q();
        let note = |s: i32, len: i32, pitch| ANote { start: s as f64 * q, end: (s + len) as f64 * q, pitch, vel: 80 };
        // 가운데 음을 정하는 긴 프레이즈, 쉼, 16분 이웃음과 긴 도약이 있는 낮은 프레이즈.
        let mut melody = vec![note(0, 64, 68), note(72, 2, 49), note(74, 1, 47), note(75, 2, 49), note(77, 8, 68)];
        play_melody(&mut melody, &[], &grid120(), true, None);
        assert_eq!(melody.iter().map(|n| n.pitch).collect::<Vec<_>>(), [68, 73, 71, 73, 92]);
        assert_eq!((melody[2].end - melody[2].start, melody[4].end - melody[4].start), (q, 8.0 * q));
    }

    #[test]
    fn steady_grid_fixes_drifting_server_beats() {
        // 실제 곡: 111 BPM 고정, 16분 칸에 타격 (엇박 섞음). 서버 박: 앞 50초는 111, 뒤로는 125 로 잘못 흔들림
        let q = 60.0 / 111.0 / 4.0;
        let on: Vec<(f64, f64)> = (0..1100).filter(|i| i % 3 != 1).map(|i| (3.0 + i as f64 * q, if i % 4 == 0 { 1.0 } else { 0.5 })).collect();
        let mut pts = vec![];
        let mut sb = 0.0;
        let mut t = 0.0;
        while t < 150.0 {
            pts.push((t, sb));
            let bpm = if t < 50.0 { 111.0 } else { 125.0 };
            t += 0.5;
            sb += 0.5 * bpm / 15.0;
        }
        let g = Grid { pts, bpm: 120.0, lead: 4.0, beats_per_bar: 3, slots_per_beat: 4 };
        let (sg, exact, (cs, cg)) = steady_grid(&g, &on).expect("고른 격자를 써야 함");
        assert!((exact - 111.0).abs() < 0.05, "{}", exact);
        assert_eq!(sg.bpm, 111.0);
        assert_eq!(sg.beats_per_bar, 3);
        assert!(cs > 0.9 && cg < cs - 0.15, "{} {}", cs, cg);
        // 서버 박이 맞는 곡(같은 111 고정)은 그대로
        let good = Grid { pts: vec![(0.0, 0.0), (150.0, 150.0 * 111.0 / 15.0)], bpm: 111.0, lead: 4.0, beats_per_bar: 4, slots_per_beat: 4 };
        assert!(steady_grid(&good, &on).is_none());
        // 중간에 실제로 빠르기가 바뀌는 곡(앞 111, 뒤 125)에서 서버 박이 그걸 따라가면 그대로
        let mut on2: Vec<(f64, f64)> = Vec::new();
        let mut t = 3.0;
        while t < 150.0 {
            on2.push((t, 1.0));
            t += 60.0 / if t < 75.0 { 111.0 } else { 125.0 } / 4.0;
        }
        let mut pts2 = vec![];
        let (mut t, mut sb) = (0.0, 0.0);
        while t < 151.0 {
            pts2.push((t, sb));
            sb += 0.25 * (if t < 75.0 { 111.0 } else { 125.0 }) / 15.0;
            t += 0.25;
        }
        let follow = Grid { pts: pts2, bpm: 118.0, lead: 4.0, beats_per_bar: 4, slots_per_beat: 4 };
        assert!(steady_grid(&follow, &on2).is_none());
    }

    #[test]
    fn silent_bass_dropped() {
        // 베이스 갈래: 앞 10초 거의 무음(-60dB), 뒤 10초 큼. 앞쪽 음만 빠지고 멜로디는 그대로
        let sr = 1000u32;
        let x: Vec<f32> = (0..20 * sr).map(|i| if i < 10 * sr { 0.0001 } else { 0.1 } * if i % 2 == 0 { 1.0 } else { -1.0 }).collect();
        let env = crate::audio::Env::of(&x, sr);
        let n = |s: f64| ANote { start: s, end: s + 0.5, pitch: 40, vel: 90 };
        let mut parts = vec![
            Part { name: "Melody (flute)".into(), notes: vec![n(1.0), n(15.0)], ..Default::default() },
            Part { name: "Bass".into(), notes: vec![n(1.0), n(3.0), n(15.0), n(18.0)], ..Default::default() },
        ];
        let dropped = crate::audio::drop_silent_bass(&mut parts, &[("bass", env)], &|t| t);
        assert_eq!(dropped, 2);
        assert_eq!(parts[0].notes.len(), 2);
        assert_eq!(parts[1].notes.iter().map(|n| n.start).collect::<Vec<_>>(), vec![15.0, 18.0]);
    }

    fn grid120() -> Grid {
        // 120 BPM, 16분 칸 = 0.125초, 첫 마디 첫 박 0초
        Grid { pts: vec![(0.0, 0.0), (100.0, 800.0)], bpm: 120.0, lead: 16.0, beats_per_bar: 4, slots_per_beat: 4 }
    }

    #[test]
    fn half_tempo_doubled() {
        // 서버가 90 으로 잡은 180 곡: 두 배 격자에서 0.0833초(실제 16분) 음이 칸 하나 차이로 갈라져야
        let g = Grid { pts: vec![(0.0, 0.0), (60.0, 360.0)], bpm: 90.0, lead: 16.0, beats_per_bar: 4, slots_per_beat: 4 };
        let d = g.doubled();
        assert_eq!(d.bpm, 180.0);
        let q = d.q();
        assert!((q - 60.0 / 180.0 / 4.0).abs() < 1e-9);
        let a = d.snap(1.0);
        let b = d.snap(1.0 + 60.0 / 180.0 / 4.0);
        assert!(((b - a) / q - 1.0).abs() < 1e-6, "{} {}", a, b);
        assert!(d.lead >= 1.0 && d.lead <= 16.0);
    }

    #[test]
    fn grid_from_beats() {
        // 0.5초 박(120 BPM), 중간 박 하나 빠짐 → 간격으로 채움. 마디 첫 박은 0·2·4·6초
        let mut beats: Vec<f64> = (0..40).map(|i| i as f64 * 0.5 + 0.2).collect();
        beats.remove(10);
        let down: Vec<f64> = (0..10).map(|i| i as f64 * 2.0 + 0.2).collect();
        let g = Grid::from_beats(&beats, &down, 0.5, 4).unwrap();
        assert_eq!(g.bpm, 120.0);
        assert_eq!(g.beats_per_bar, 4);
        // 박 위 음은 칸에 딱, 마디 첫 박은 마디선에
        let bar = g.bar();
        let t = g.snap(2.2);
        assert!((t / bar - (t / bar).round()).abs() < 1e-6, "{} {}", t, bar);
        // 들쭉날쭉한 박은 None
        let rubato: Vec<f64> = (0..30).map(|i| i as f64 * 0.5 + if i % 2 == 0 { 0.0 } else { 0.12 }).collect();
        assert!(Grid::from_beats(&rubato, &[], 0.5, 4).is_none());
    }

    #[test]
    fn coherence_prefers_matching_grid() {
        let g = grid120();
        let on: Vec<(f64, f64)> = (0..64).map(|i| (i as f64 * 0.25, 1.0)).collect();
        let off: Vec<(f64, f64)> = (0..64).map(|i| (i as f64 * 0.25 + 0.125, 1.0)).collect();
        let (r, ph) = g.coherence(&on);
        assert!(r > 0.99 && ph.abs() < 1e-6);
        // 늘 16분 하나(8분 칸의 정확히 가운데) 밀린 타격: 모임은 1 이지만 어긋남 0.5 로 알 수 있음
        let (r, ph) = g.coherence(&off);
        assert!(r > 0.99 && (ph.abs() - 0.5).abs() < 1e-6, "{} {}", r, ph);
        assert_eq!(g.coherence(&[]), (0.0, 0.0));
    }

    #[test]
    fn sparse_bars_filled_from_lead() {
        let g = grid120();
        let n = |s: f64, e: f64, p: u8| ANote { start: s, end: e, pitch: p, vel: 80 };
        // 마디(2초) 0·1 은 서버 멜로디 있음, 마디 2 는 비었음. 선율 줄은 한 옥타브 위에서 계속
        let mut mel = vec![n(0.0, 1.0, 60), n(1.0, 2.0, 62), n(2.0, 3.0, 64), n(3.0, 4.0, 65), n(4.0, 4.25, 67)];
        let lead: Vec<ANote> = (0..12).map(|i| n(i as f64 * 0.5, i as f64 * 0.5 + 0.5, 72 + (i % 3) as u8)).collect();
        let env = crate::audio::Env { hop: 0.5, v: vec![1.0; 20] };
        let (k, of) = fill_sparse(&mut mel, &lead, &g, &env);
        assert_eq!((k, of), (1, 3));
        let bar2: Vec<&ANote> = mel.iter().filter(|x| x.start >= 4.0).collect();
        assert_eq!(bar2.len(), 4);
        // 서버 높이로 한 옥타브 내림
        assert!(bar2.iter().all(|x| x.pitch < 72));
    }

    #[test]
    fn melody_lifted_over_accomp() {
        let n = |v: u8| ANote { start: 0.0, end: 1.0, pitch: 60, vel: v };
        let mut out = vec![Part { notes: vec![n(51), n(60)], ..Default::default() }, Part { notes: vec![n(90), n(90)], ..Default::default() }];
        lift_melody(&mut out);
        let m = out[0].notes.iter().map(|x| x.vel as f64).sum::<f64>() / 2.0;
        assert!(m >= 97.0, "{}", m);
        assert!(out[0].notes[0].vel < out[0].notes[1].vel);
    }

    #[test]
    fn ost_harmony_keeps_chord_tones_under_melody() {
        let g = grid120();
        let n = |s: f64, e: f64, p: u8| ANote { start: s, end: e, pitch: p, vel: 80 };
        let chords = vec![n(0.0, 8.0, 48), n(0.0, 8.0, 52), n(0.0, 8.0, 55)]; // C
        let melody = vec![n(0.0, 8.0, 72)];
        let mut poly = Vec::new();
        for i in 0..32 {
            let t = i as f64 * 0.25;
            poly.push(n(t, t + 0.25, 60)); // C (멜로디와 같은 음이름 → 빠짐)
            poly.push(n(t, t + 0.25, 64)); // E 남음
            poly.push(n(t, t + 0.25, 66)); // F# 코드 밖 → 빠짐
            poly.push(n(t, t + 0.25, 79)); // 멜로디보다 높은 G → G3~E5 로 접혀 67 로 남음
            poly.push(n(t, t + 0.25, 55)); // G 남음
            poly.push(n(t, t + 0.25, 43)); // 낮은 G → 55 로 접혀 같은 음과 겹침 (한 번만)
        }
        let h = ost_harmony(&poly, &melody, &chords, &g).unwrap();
        assert!(h.iter().all(|x| x.pitch == 64 || x.pitch == 55 || x.pitch == 67));
        assert_eq!(h.len(), 96);
    }

    #[test]
    fn ost_octave_spike_in_a_single_voice() {
        let grid = grid120();
        let note = |slot: i32, len: i32, pitch| ANote { start: slot as f64 * grid.q(), end: (slot + len) as f64 * grid.q(), pitch, vel: 80 };
        let chords = [note(0, 24, 57), note(0, 24, 64)];
        let mut poly: Vec<_> = (0..20).map(|i| note(i, 1, if [2, 6, 10].contains(&i) { 57 } else { 69 })).collect();
        poly.push(note(6, 1, 64)); // 화음은 그대로
        let h = ost_harmony(&poly, &[note(10, 1, 65)], &chords, &grid).unwrap();
        let pitches = |i| h.iter().filter(|n| n.start == i as f64 * grid.q()).map(|n| n.pitch).collect::<Vec<_>>();
        assert_eq!(pitches(2), [69]);
        assert_eq!(pitches(6), [57, 64]);
        assert_eq!(pitches(10), [57]); // 올리면 멜로디보다 높아짐
    }

    #[test]
    fn bass_line_folded_and_despiked() {
        let n = |s: f64, e: f64, p: u8| ANote { start: s, end: e, pitch: p, vel: 80 };
        // 0.125초 = 16분 (120 BPM). 가운데 높은 음은 튀는 잔음, 25(C#1)는 접혀 37 → 49
        let v = tidy_line(vec![n(0.0, 0.5, 43), n(0.5, 0.625, 55), n(0.625, 1.0, 43), n(1.0, 1.5, 25)], BASS_LO, BASS_HI, 0.125);
        assert_eq!(v.iter().map(|x| x.pitch).collect::<Vec<_>>(), vec![43, 43, 49]);
        assert!((v[0].end - 0.625).abs() < 1e-9);
        // 긴 음은 도약이 커도 남김
        let w = tidy_line(vec![n(0.0, 0.5, 43), n(0.5, 1.0, 55), n(1.0, 1.5, 43)], BASS_LO, BASS_HI, 0.125);
        assert_eq!(w.len(), 3);
    }

    #[test]
    fn new_modes_count_as_server() {
        use crate::audio::AudioMode as M;
        for m in [M::ServerOst, M::ServerRhythm] {
            assert!(m.uses_server());
            assert_eq!(M::from_key(m.key()), m);
            assert!(!m.label().to_lowercase().contains("sheetsage"));
        }
    }

}
