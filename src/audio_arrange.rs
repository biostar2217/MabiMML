//! 노래·밴드 곡 채보 정리: 반주를 그대로 옮기면 짧고 튀는 음투성이라(12-02 Ado: 화음 줄 16분 이하 70%,
//! 7반음 넘는 도약 41%) 박마다 코드를 찾아 단순한 줄로 다시 쓴다.
//!
//! 박 맞추기(빠르기 찾기) 뒤에 부르므로 박은 0, beat, 2·beat ... 자리에 있다.

use crate::audio::{ANote, Part};

/// 박마다 고른 코드: (근음 0~11, 단조?) 또는 None(코드 없음)
pub type Chord = Option<(u8, bool)>;

fn pcs(c: (u8, bool)) -> [u8; 3] {
    let (r, minor) = c;
    [r, (r + if minor { 3 } else { 4 }) % 12, (r + 7) % 12]
}

/// 단음 줄을 격자에 맞추고 정리: 시작·끝 반올림, 겹치면 앞 음을 자름, 너무 짧은 음 버림,
/// 같은 음 사이 짧은 빈틈은 이음
pub fn quantize_mono(notes: &[ANote], grid: f64, min_len: f64) -> Vec<ANote> {
    quantize_mono_with(notes, grid, min_len, false)
}

/// keep_short: 격자보다 짧아 0이 된 음도 한 칸 길이로 살림 (빠른 가사 멜로디용).
/// 이때 세기가 audio::REARTIC_VEL 인 음(같은 높이로 다시 부른 음절)은 앞 음과 이어 붙이지 않는다
pub fn quantize_mono_with(notes: &[ANote], grid: f64, min_len: f64, keep_short: bool) -> Vec<ANote> {
    let q = |t: f64| (t / grid).round() * grid;
    let mut v: Vec<ANote> = notes
        .iter()
        .map(|n| {
            let s = q(n.start);
            let mut e = q(n.end).max(s);
            if keep_short && e - s < grid - 1e-9 {
                e = s + grid;
            }
            ANote { start: s, end: e, ..*n }
        })
        .collect();
    v.sort_by(|a, b| a.start.total_cmp(&b.start).then(b.pitch.cmp(&a.pitch)));
    let mut out: Vec<ANote> = Vec::new();
    for n in v {
        if let Some(p) = out.last_mut() {
            if n.start < p.start + 1e-9 {
                // 같은 자리 시작: 긴 쪽 하나만
                if n.end - n.start > p.end - p.start {
                    *p = n;
                }
                continue;
            }
            if p.end > n.start {
                p.end = n.start;
            }
            // 멜로디(keep_short)에서 같은 높이로 다시 부른 음(REARTIC_VEL 표시)은 붙이지 않고 앞 음을 그 자리에서 끊는다
            let reartic = keep_short && n.vel == crate::audio::REARTIC_VEL;
            if p.pitch == n.pitch && n.start - p.end < grid - 1e-9 && !reartic {
                p.end = p.end.max(n.end);
                continue;
            }
        }
        out.push(n);
    }
    out.into_iter().filter(|n| n.end - n.start >= min_len - 1e-9).collect()
}

/// 앞뒤 음과 모두 7반음 넘게 떨어진 짧은 음(튀는 음)을 뺀다
pub fn remove_spikes(notes: &[ANote], max_len: f64) -> Vec<ANote> {
    let n = notes.len();
    (0..n)
        .filter(|&i| {
            if i == 0 || i + 1 >= n {
                return true;
            }
            let (a, b, c) = (notes[i - 1].pitch as i32, notes[i].pitch as i32, notes[i + 1].pitch as i32);
            let short = notes[i].end - notes[i].start <= max_len + 1e-9;
            !(short && (b - a).abs() > 7 && (b - c).abs() > 7)
        })
        .map(|i| notes[i])
        .collect()
}

/// 박마다 반주 음(길이·세기 가중, 베이스는 1.5배)으로 크로마를 만들고 장·단3화음 24개 중 고른다.
/// 코드가 바뀔 때마다 벌점(change_cost)을 줘서 자주 흔들리지 않게 (비터비).
pub fn detect_chords(parts: &[Part], beat: f64, n_beats: usize, change_cost: f64) -> Vec<Chord> {
    detect_chords_with(parts, beat, n_beats, change_cost, &[])
}

/// audio_chroma: 원음 반주 크로마(시간은 박 맞춘 뒤). 있으면 채보 음 크로마와 반반 섞는다
pub fn detect_chords_with(parts: &[Part], beat: f64, n_beats: usize, change_cost: f64, audio_chroma: &[(f64, [f32; 12])]) -> Vec<Chord> {
    let mut chroma = vec![[0f64; 12]; n_beats];
    for p in parts {
        if p.drum || p.name.starts_with("Vocal") {
            continue;
        }
        let w = if p.name.starts_with("Bass") { 1.5 } else { 1.0 };
        for n in &p.notes {
            let b0 = (n.start / beat).floor().max(0.0) as usize;
            let b1 = ((n.end / beat).ceil() as usize).min(n_beats);
            for b in b0..b1 {
                let (s, e) = (b as f64 * beat, (b + 1) as f64 * beat);
                let ov = (n.end.min(e) - n.start.max(s)).max(0.0) / beat;
                chroma[b][(n.pitch % 12) as usize] += w * ov * (n.vel as f64 / 127.0);
            }
        }
    }
    let energy: Vec<f64> = chroma.iter().map(|c| c.iter().sum()).collect();
    if !audio_chroma.is_empty() {
        let mut ac = vec![[0f64; 12]; n_beats];
        for (t, c) in audio_chroma {
            if *t < 0.0 {
                continue;
            }
            let b = (*t / beat) as usize;
            if b < n_beats {
                for k in 0..12 {
                    ac[b][k] += c[k] as f64;
                }
            }
        }
        for b in 0..n_beats {
            let sa: f64 = ac[b].iter().sum();
            let sn: f64 = chroma[b].iter().sum();
            for k in 0..12 {
                let a = if sa > 0.0 { ac[b][k] / sa } else { 0.0 };
                let n = if sn > 0.0 { chroma[b][k] / sn } else { 0.0 };
                chroma[b][k] = if sn > 0.0 && sa > 0.0 { 0.5 * a + 0.5 * n } else { a + n };
            }
        }
    }
    let mut sorted: Vec<f64> = energy.iter().cloned().filter(|e| *e > 0.0).collect();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let med = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
    // 상태 0..24 = 코드, 24 = 없음
    let chords: Vec<(u8, bool)> = (0..12u8).flat_map(|r| [(r, false), (r, true)]).collect();
    let score = |b: usize, s: usize| -> f64 {
        let c = &chroma[b];
        let e = energy[b];
        if s == 24 {
            return if e < med * 0.15 { 0.6 } else { 0.0 };
        }
        if e <= 0.0 {
            return 0.0;
        }
        let norm = c.iter().map(|x| x * x).sum::<f64>().sqrt();
        let t = pcs(chords[s]);
        let dot: f64 = t.iter().map(|&k| c[k as usize]).sum::<f64>();
        // 근음 가중
        let root = c[t[0] as usize] * 0.3;
        (dot + root) / (norm * (3.0f64.sqrt() + 0.3))
    };
    if n_beats == 0 {
        return vec![];
    }
    let ns = 25;
    let mut val: Vec<f64> = (0..ns).map(|s| score(0, s)).collect();
    let mut back = vec![0u8; n_beats * ns];
    for b in 1..n_beats {
        let (mut bi, mut bv) = (0usize, f64::MIN);
        for (s, v) in val.iter().enumerate() {
            if *v > bv {
                bv = *v;
                bi = s;
            }
        }
        let mut nv = vec![0f64; ns];
        for s in 0..ns {
            let stay = val[s];
            let (from, v) = if stay >= bv - change_cost { (s, stay) } else { (bi, bv - change_cost) };
            nv[s] = v + score(b, s);
            back[b * ns + s] = from as u8;
        }
        val = nv;
    }
    let mut st = (0..ns).max_by(|a, b| val[*a].total_cmp(&val[*b])).unwrap_or(24);
    let mut out = vec![None; n_beats];
    for b in (0..n_beats).rev() {
        out[b] = if st == 24 { None } else { Some(chords[st]) };
        if b > 0 {
            st = back[b * ns + st] as usize;
        }
    }
    // 한 박만 나온 코드는 앞(없으면 뒤) 코드에 붙임 (최소 2박)
    for b in 0..n_beats {
        let prev_same = b > 0 && out[b - 1] == out[b];
        let next_same = b + 1 < n_beats && out[b + 1] == out[b];
        if !prev_same && !next_same {
            if b > 0 {
                out[b] = out[b - 1];
            } else if b + 1 < n_beats {
                out[b] = out[b + 1];
            }
        }
    }
    out
}

fn nearest_in_range(pc: u8, prev: i32, lo: i32, hi: i32) -> u8 {
    let mut best = lo;
    let mut bd = i32::MAX;
    for m in lo..=hi {
        if (m % 12) as u8 == pc {
            let d = (m - prev).abs();
            if d < bd {
                bd = d;
                best = m;
            }
        }
    }
    best as u8
}

/// 화음 줄: 코드마다 3음(멜로디와 같은 음이면 5음)을 한 음씩, 코드가 바뀌거나 한 마디(4박)가 지나면 다시 친다
pub fn harmony_line(chords: &[Chord], beat: f64, melody: &[ANote], beats_per_bar: usize) -> Vec<ANote> {
    let mut out = Vec::new();
    let mut prev = 62i32;
    let mut b = 0;
    while b < chords.len() {
        let Some(c) = chords[b] else {
            b += 1;
            continue;
        };
        let mut e = b + 1;
        // 같은 코드는 두 마디까지 끌고, 마디 첫 박에서 다시 침
        while e < chords.len() && chords[e] == chords[b] && e - b < 2 * beats_per_bar && (e % beats_per_bar != 0 || e - b < beats_per_bar) {
            e += 1;
        }
        let t = pcs(c);
        let (s, en) = (b as f64 * beat, e as f64 * beat);
        let mel_pcs: Vec<u8> = melody.iter().filter(|n| n.start < en && n.end > s).map(|n| n.pitch % 12).collect();
        // 3음 우선, 멜로디와 겹치거나 5반음 넘게 뛰면 가까운 다른 코드 음 (G3~C5)
        let third = nearest_in_range(t[1], prev, 55, 72);
        let p = if !mel_pcs.contains(&t[1]) && (third as i32 - prev).abs() <= 5 {
            third
        } else {
            t.iter()
                .filter(|pc| !mel_pcs.contains(pc))
                .map(|pc| nearest_in_range(*pc, prev, 55, 72))
                .min_by_key(|m| (*m as i32 - prev).abs())
                .unwrap_or(third)
        };
        prev = p as i32;
        out.push(ANote { start: s, end: en, pitch: p, vel: 80 });
        b = e;
    }
    out
}

/// 베이스 줄: 8분음표 격자, 8분보다 짧은 음 버림, 코드 음이 아니면 근음으로, 비어 있는 박에는 근음 4분음표
pub fn bass_line(bass: &[ANote], chords: &[Chord], beat: f64) -> Vec<ANote> {
    let eighth = beat / 2.0;
    let mut v = quantize_mono(bass, eighth, eighth);
    for i in 0..v.len() {
        let b = (v[i].start / beat).floor().max(0.0) as usize;
        if let Some(Some(c)) = chords.get(b) {
            let t = pcs(*c);
            let pc = v[i].pitch % 12;
            // 다음 음으로 1~2반음 가는 경과음은 살림
            let passing = v.get(i + 1).is_some_and(|nx| (nx.pitch as i32 - v[i].pitch as i32).abs() <= 2 && nx.start - v[i].end < eighth + 1e-9);
            if !t.contains(&pc) && !passing {
                v[i].pitch = nearest_in_range(t[0], v[i].pitch as i32, 36, 55);
            }
        }
    }
    // 비어 있는 박 채우기
    let mut fill = Vec::new();
    for (b, c) in chords.iter().enumerate() {
        let Some(c) = c else { continue };
        let (s, e) = (b as f64 * beat, (b + 1) as f64 * beat);
        if v.iter().any(|n| n.start < e - 1e-9 && n.end > s + 1e-9) {
            continue;
        }
        let prev = v.iter().rev().find(|n| n.start < s).map(|n| n.pitch as i32).unwrap_or(43);
        fill.push(ANote { start: s, end: e, pitch: nearest_in_range(c.0, prev, 36, 55), vel: 80 });
    }
    v.extend(fill);
    quantize_mono(&v, eighth, eighth)
}

/// 노래·밴드 곡 정리. melody_mode=true 면 [멜로디, 화음, 베이스] 세 줄로 다시 쓰고,
/// false(원곡 악기 유지)면 악기 줄은 두고 짧은 음·튀는 음만 정리
pub fn arrange(parts: &mut Vec<Part>, beat: f64, melody_mode: bool, beats_per_bar: usize, audio_chroma: &[(f64, [f32; 12])]) -> Vec<Chord> {
    let end = parts.iter().flat_map(|p| p.notes.iter().map(|n| n.end)).fold(0.0, f64::max);
    let n_beats = (end / beat).ceil() as usize + 1;
    let chords = detect_chords_with(parts, beat, n_beats, 0.2, audio_chroma);
    let s16 = beat / 4.0;
    let mut out: Vec<Part> = Vec::new();
    let vocal = parts.iter().find(|p| p.name.starts_with("Vocal"));
    let melody: Vec<ANote> = vocal.map(|p| quantize_mono_with(&remove_spikes(&p.notes, 0.09), s16, s16, true)).unwrap_or_default();
    if let Some(p) = vocal {
        out.push(Part { notes: melody.clone(), ..p.clone() });
    }
    if melody_mode {
        out.push(Part { name: "Harmony".into(), program: 0, notes: harmony_line(&chords, beat, &melody, beats_per_bar), pedals: vec![], drum: false });
        if let Some(b) = parts.iter().find(|p| p.name.starts_with("Bass")) {
            out.push(Part { notes: bass_line(&b.notes, &chords, beat), ..b.clone() });
        }
    } else {
        for p in parts.iter() {
            if p.name.starts_with("Vocal") {
                continue;
            }
            let notes = if p.drum {
                // 드럼은 16분음표 자리로만
                p.notes.iter().map(|n| {
                    let s = (n.start / s16).round() * s16;
                    ANote { start: s, end: s + s16, ..*n }
                }).collect()
            } else if p.name.starts_with("Bass") {
                bass_line(&p.notes, &chords, beat)
            } else {
                // 다성 악기: 16분음표 격자, 16분 미만 음 버림
                p.notes
                    .iter()
                    .filter_map(|n| {
                        let s = (n.start / s16).round() * s16;
                        let e = (n.end / s16).round() * s16;
                        (e - s >= s16 - 1e-9).then_some(ANote { start: s, end: e, ..*n })
                    })
                    .collect()
            };
            out.push(Part { notes, ..p.clone() });
        }
    }
    *parts = out;
    chords
}

// ---------------------------------------------------------------- AI 다듬기 (선택, 기본 끔)

/// 정리된 세 줄(멜로디·화음·베이스)을 16분음표 단위 글자로 만들어 Claude 에게 다듬기를 묻는 글.
/// 답은 같은 모양의 JSON. 소리는 보내지 않는다 (Claude 는 소리를 못 받음).
pub fn ai_prompt(parts: &[Part], beat: f64, bpm: f64, chords: &[Chord]) -> (String, String) {
    let s16 = beat / 4.0;
    let line = |name: &str| -> String {
        let notes = parts.iter().find(|p| p.name.starts_with(name)).map(|p| p.notes.clone()).unwrap_or_default();
        let v: Vec<String> = notes
            .iter()
            .map(|n| format!("[{},{},{}]", (n.start / s16).round() as i64, (((n.end - n.start) / s16).round() as i64).max(1), n.pitch))
            .collect();
        format!("[{}]", v.join(","))
    };
    let names = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
    let mut bars = Vec::new();
    for (k, c) in chords.chunks(4).enumerate() {
        let s: Vec<String> = c.iter().map(|x| x.map(|(r, m)| format!("{}{}", names[r as usize], if m { "m" } else { "" })).unwrap_or("-".into())).collect();
        bars.push(format!("{}:{}", k + 1, s.join(" ")));
    }
    let system = arrange_system();
    let user = format!(
        "빠르기 {} BPM, 4/4박. 마디별 코드(박마다): {}\nmelody: {}\nharmony: {}\nbass: {}",
        bpm.round(),
        bars.join(" | "),
        line("Vocal"),
        line("Harmony"),
        line("Bass")
    );
    (system, user)
}

/// 음원 채보 AI 다듬기의 지시문 (서버는 이 글과 똑같은 지시문만 받는다)
pub fn arrange_system() -> String {
    "너는 마비노기 MML 편곡가다. 음원에서 자동 채보한 곡을 연주하기 좋게 다듬는다.\n\
규칙: 줄은 melody·harmony·bass 셋, 줄마다 한 번에 한 음(단음). 음은 [시작, 길이, MIDI음높이], 단위는 16분음표 한 칸.\n\
멜로디는 원곡 노래이니 음높이와 리듬을 함부로 바꾸지 말고, 분명히 잘못 들어간 음(튀는 음, 너무 짧은 조각)만 고치거나 뺀다.\n\
harmony 는 코드 음으로 멜로디를 받쳐 주고, bass 는 근음 중심으로 리듬을 단순하게. 음역: melody 48~96, harmony 52~76, bass 36~60.\n\
곡 길이와 박은 그대로 둔다. 답은 JSON 객체 하나 {\"melody\":[...],\"harmony\":[...],\"bass\":[...]} 로만 쓴다."
        .to_string()
}

/// AI 답을 검사해서 세 줄을 바꾼다. 모양이 이상하면 바꾸지 않고 Err.
pub fn ai_apply(answer: &serde_json::Value, beat: f64, parts: &mut Vec<Part>) -> Result<(), String> {
    let s16 = beat / 4.0;
    let total16 = parts.iter().flat_map(|p| p.notes.iter().map(|n| n.end)).fold(0.0, f64::max) / s16 + 64.0;
    let read = |key: &str, lo: i64, hi: i64| -> Result<Vec<ANote>, String> {
        let arr = answer.get(key).and_then(|v| v.as_array()).ok_or(format!("AI 답에 {} 줄이 없습니다", key))?;
        let mut v = Vec::new();
        for x in arr {
            let a = x.as_array().filter(|a| a.len() == 3).ok_or("AI 답의 음 모양이 이상합니다")?;
            let (s, l, p) = (a[0].as_i64(), a[1].as_i64(), a[2].as_i64());
            let (Some(s), Some(l), Some(p)) = (s, l, p) else { return Err("AI 답의 숫자가 이상합니다".into()) };
            if s < 0 || l < 1 || (s + l) as f64 > total16 || p < lo || p > hi {
                continue; // 범위 밖 음은 버림
            }
            v.push(ANote { start: s as f64 * s16, end: (s + l) as f64 * s16, pitch: p as u8, vel: 90 });
        }
        Ok(quantize_mono(&v, s16, s16))
    };
    let mel = read("melody", 36, 108)?;
    let har = read("harmony", 36, 96)?;
    let bas = read("bass", 24, 72)?;
    // 멜로디가 원래보다 너무 줄면 믿지 않음
    let before = parts.iter().find(|p| p.name.starts_with("Vocal")).map(|p| p.notes.len()).unwrap_or(0);
    if before > 0 && mel.len() * 2 < before {
        return Err(format!("AI가 멜로디를 너무 많이 지웠습니다 ({} → {}). 원래 결과를 씁니다", before, mel.len()));
    }
    for p in parts.iter_mut() {
        if p.name.starts_with("Vocal") {
            p.notes = mel.clone();
        } else if p.name.starts_with("Harmony") {
            p.notes = har.clone();
        } else if p.name.starts_with("Bass") {
            p.notes = bas.clone();
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    fn n(s: f64, e: f64, p: u8) -> ANote {
        ANote { start: s, end: e, pitch: p, vel: 100 }
    }

    #[test]
    fn finds_c_major_and_a_minor() {
        let beat = 0.5;
        let acc = Part {
            name: "Other".into(),
            notes: vec![n(0.0, 2.0, 60), n(0.0, 2.0, 64), n(0.0, 2.0, 67), n(2.0, 4.0, 57), n(2.0, 4.0, 60), n(2.0, 4.0, 64)],
            ..Default::default()
        };
        let ch = detect_chords(&[acc], beat, 8, 0.15);
        assert_eq!(ch[0], Some((0, false)));
        assert_eq!(ch[5], Some((9, true)));
    }

    #[test]
    fn quantize_merges_and_drops() {
        let v = quantize_mono(&[n(0.01, 0.2, 60), n(0.26, 0.5, 60), n(0.5, 0.52, 70)], 0.125, 0.125);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].pitch, 60);
    }

    #[test]
    fn ai_answer_checked() {
        let mut parts = vec![
            Part { name: "Vocal".into(), notes: vec![n(0.0, 0.5, 60), n(0.5, 1.0, 62)], ..Default::default() },
            Part { name: "Harmony".into(), notes: vec![n(0.0, 1.0, 64)], ..Default::default() },
            Part { name: "Bass".into(), notes: vec![n(0.0, 1.0, 48)], ..Default::default() },
        ];
        let beat = 0.5;
        let (_, user) = ai_prompt(&parts, beat, 120.0, &[Some((0, false)), Some((0, false))]);
        assert!(user.contains("melody: [[0,4,60],[4,4,62]]"));
        let ok = serde_json::json!({"melody": [[0, 4, 60], [4, 4, 62]], "harmony": [[0, 8, 64]], "bass": [[0, 8, 48], [0, 2, 200]]});
        ai_apply(&ok, beat, &mut parts).unwrap();
        assert_eq!(parts[2].notes.len(), 1);
        let bad = serde_json::json!({"reply": "hi"});
        assert!(ai_apply(&bad, beat, &mut parts).is_err());
        let wiped = serde_json::json!({"melody": [], "harmony": [], "bass": []});
        assert!(ai_apply(&wiped, beat, &mut parts).is_err());
    }

    #[test]
    fn spikes_removed() {
        let v = remove_spikes(&[n(0.0, 0.5, 60), n(0.5, 0.6, 80), n(0.6, 1.0, 61)], 0.125);
        assert_eq!(v.len(), 2);
    }
}
