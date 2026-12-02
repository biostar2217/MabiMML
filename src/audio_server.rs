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
/// 올릴 소리: 서버는 24 kHz 모노로 읽으므로 그렇게 줄인 16비트 WAV (10분이면 약 29MB, 서버 한도 60MB)
fn compact_wav(path: &str) -> Result<Vec<u8>, String> {
    let (lr, sr) = crate::audio::decode_file(path)?;
    let secs = lr[0].len() as f64 / sr as f64;
    if secs > 600.0 {
        return Err(format!("곡이 너무 깁니다 ({:.0}분). 고품질은 10분까지예요", secs / 60.0));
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

fn read_json(r: Result<ureq::Response, ureq::Error>) -> Result<Value, String> {
    match r {
        Ok(resp) => resp.into_json::<Value>().map_err(|_| "채보 서버의 답을 읽지 못했습니다".to_string()),
        Err(ureq::Error::Status(code, resp)) => {
            let v: Value = resp.into_json().unwrap_or(Value::Null);
            let msg = v.get("error").and_then(|e| e.as_str()).map(|s| s.to_string()).unwrap_or_else(|| format!("채보 서버 오류({})", code));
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

/// 서버 결과 → (트랙들, 빠르기). events 의 (time, global_subbeat) 로 박 격자를 만들어 16분음표 칸에 맞춘다
/// (분기당 subbeat 4개, 앞에 두 박 여유). 8600 시험의 ss2_to_grid.py 와 같은 방식.
pub fn result_to_parts(res: &Value) -> Result<(Vec<Part>, f64), String> {
    let bpm = res
        .get("bpm")
        .and_then(|v| v.as_f64())
        .or_else(|| {
            let abc = res.get("abc")?.as_str()?;
            let i = abc.find("Q:1/4=")?;
            abc[i + 6..].split(|c: char| !c.is_ascii_digit()).next()?.parse::<f64>().ok()
        })
        .unwrap_or(120.0)
        .clamp(30.0, 300.0);
    let mut pts: Vec<(f64, f64)> = res
        .get("events")
        .and_then(|e| e.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|e| Some((e.get("time")?.as_f64()?, e.get("global_subbeat")?.as_f64()?)))
                .collect()
        })
        .unwrap_or_default();
    pts.sort_by(|a, b| a.0.total_cmp(&b.0));
    pts.dedup_by(|a, b| (a.0 - b.0).abs() < 1e-9);
    if pts.len() < 2 {
        return Err("채보 결과에 박 정보가 없습니다".into());
    }
    let to_sb = |t: f64| -> f64 {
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
    };
    let mid = b64_decode(res.get("transcription_mid_b64").and_then(|v| v.as_str()).ok_or("채보 결과에 MIDI가 없습니다")?)?;
    let song = crate::midi_io::read_midi_bytes(&mid, false, false).map_err(|e| format!("채보 결과 MIDI를 읽지 못했습니다: {}", e))?;
    let ms = crate::midi_io::unit_to_ms(&song.tempos);
    const SB_PER_Q: f64 = 4.0;
    let q = 60.0 / bpm / SB_PER_Q;
    let lead = 2.0 * SB_PER_Q;
    let mut melody = Part { name: "Melody".into(), program: 73, ..Default::default() };
    let mut chords = Part { name: "Chords".into(), program: 0, ..Default::default() };
    for tr in &song.tracks {
        let is_chord = tr.name.to_lowercase().starts_with("chord");
        for n in &tr.notes {
            let s = to_sb(ms(n.start) / 1000.0).round();
            let e = to_sb(ms(n.end) / 1000.0).round().max(s + 1.0);
            let a = ANote { start: (s + lead) * q, end: (e + lead) * q, pitch: n.pitch.clamp(0, 127) as u8, vel: (n.vel as i64).clamp(1, 127) as u8 };
            if is_chord { chords.notes.push(a) } else { melody.notes.push(a) }
        }
    }
    melody.notes.sort_by(|a, b| a.start.total_cmp(&b.start).then(b.pitch.cmp(&a.pitch)));
    chords.notes.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.pitch.cmp(&b.pitch)));
    if melody.notes.is_empty() && chords.notes.is_empty() {
        return Err("채보 결과에 음이 없습니다".into());
    }
    Ok((vec![melody, chords], bpm))
}

/// 링크나 음원 파일을 서버에 보내 결과 MIDI(SMF) 를 받는다
pub fn transcribe(path_or_url: &str, prog: Option<&Arc<Progress>>, log: Log) -> Result<Vec<u8>, String> {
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
    // 이미 대기 중인 곡이 있으면(429) 그 작업을 이어서 기다림
    let send = |r: Result<ureq::Response, ureq::Error>| -> Result<Value, String> {
        match r {
            Err(ureq::Error::Status(429, resp)) => {
                let v: Value = resp.into_json().unwrap_or(Value::Null);
                if v.get("job_id").is_some() {
                    say("이미 보낸 곡이 있어 그 곡의 결과를 기다립니다 (한 사람 1곡)");
                    Ok(v)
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
        send(ag.post(&format!("{}/api/v1/jobs", base)).set("X-Client-Id", &cid).send_json(json!({ "url": path_or_url.trim() })))?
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
        send(ag.post(&format!("{}/api/v1/jobs", base)).set("Content-Type", "audio/wav").set("X-Filename", &enc).set("X-Client-Id", &cid).send_bytes(&bytes))?
    };
    if let Some(n) = created.get("remaining_today").and_then(|v| v.as_i64()) {
        say(&format!("오늘 남은 고품질 채보 횟수: {}번 (한국 시간 자정에 다시 채워져요)", n));
    }
    let id = created.get("job_id").and_then(|v| v.as_str()).ok_or("채보 서버가 작업 번호를 주지 않았습니다")?.to_string();
    let cancel = |ag: &ureq::Agent| {
        let _ = ag.delete(&format!("{}/api/v1/jobs/{}", base, id)).call();
    };
    let started = std::time::Instant::now();
    let mut first_eta: Option<f64> = None;
    loop {
        if let Some(p) = prog {
            if p.is_cancelled() {
                cancel(&ag);
                return Err("취소했습니다".into());
            }
        }
        let st = read_json(ag.get(&format!("{}/api/v1/jobs/{}", base, id)).call())?;
        let state = st.get("state").and_then(|v| v.as_str()).unwrap_or("");
        let pos = st.get("position").and_then(|v| v.as_i64()).unwrap_or(0);
        let eta = st.get("eta_sec").and_then(|v| v.as_f64()).unwrap_or(0.0);
        match state {
            "done" => break,
            "error" => {
                return Err(st.get("error").and_then(|v| v.as_str()).unwrap_or("채보 서버에서 처리하지 못했습니다").to_string());
            }
            _ => {
                let first = *first_eta.get_or_insert(eta.max(1.0));
                let frac = (started.elapsed().as_secs_f64() / (started.elapsed().as_secs_f64() + eta).max(1.0)).min(0.99);
                let _ = first;
                let msg = if pos > 0 {
                    format!("고품질 채보 대기 {}번째 · 약 {}분 남음", pos, (eta / 60.0).ceil() as i64)
                } else {
                    format!("고품질 채보 중 · 약 {}분 남음", (eta / 60.0).ceil().max(1.0) as i64)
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
    let res = read_json(ag.get(&format!("{}/api/v1/jobs/{}/result", base, id)).call())?;
    let (parts, bpm) = result_to_parts(&res)?;
    let n: usize = parts.iter().map(|p| p.notes.len()).sum();
    say(&format!("고품질 채보 결과 받음 (음 {}개, 빠르기 {})", n, bpm.round()));
    Ok(crate::audio::parts_to_smf(&parts, bpm.round(), 4))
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
        let (parts, bpm) = result_to_parts(&res).unwrap();
        assert_eq!(bpm, 120.0);
        assert_eq!(parts[0].notes.len(), 1);
        assert!((parts[0].notes[0].start - 2.0).abs() < 1e-6, "{}", parts[0].notes[0].start);
        assert_eq!(parts[1].notes.len(), 1);
    }
}
