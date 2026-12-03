//! 연주용 편곡 (12-03): 채보한 멜로디·코드로 "MML 모르는 사람이 고치지 않고 바로 연주할 만한" 악보를 만든다.
//!
//! 세 AI 조사(GPT·Fable·Gemini) 공통 결론을 따른다:
//! - 반주는 원곡 타격(치는 자리·쉼)과 박자표를 따른다. 고정 4분음표 분산 화음(4/4 가정)은 쓰지 않는다.
//! - 멜로디는 항상 맨 윗소리. 반주 음은 그때 멜로디의 가장 낮은 음보다 3반음 이상 아래, 멜로디와 반음·장7도·같은 음이름이면 뺀다.
//! - 멜로디 옥타브는 곡(트랙) 전체로 정하고, 악기 음역을 벗어나는 프레이즈만 프레이즈째 옮긴다 (음 하나씩 접지 않음).
//! - 짧게 튀는 조 밖 음·외톨이 16분 음·옥타브 튐은 정리한다 (틀린 음보다 빠진 음이 낫다).
//! - 결과를 스스로 검사해 반주가 멜로디와 부딪히면 더 단순한 편곡으로 다시 만든다.
//! - 편곡 후보(깔끔하게·원곡 리듬·풍성하게)는 같은 채보 결과로 만든다 (서버 횟수는 한 번).

use crate::audio::{ANote, Part};
use crate::audio_server::Grid;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

type Log<'a> = Option<&'a (dyn Fn(&str) + Sync)>;

// ---------------------------------------------------------------- 편곡 후보 (스타일)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// 깔끔하게: 마디(4/4 는 반 마디)마다 한 번, 글자 수 적음
    Clean,
    /// 원곡 리듬: 원곡 반주가 치는 자리를 따라 (기본)
    Groove,
    /// 풍성하게: 8분 분산 화음, 박마다 베이스
    Full,
}

impl Style {
    pub const ALL: [Style; 3] = [Style::Clean, Style::Groove, Style::Full];
    pub fn key(self) -> &'static str {
        match self {
            Style::Clean => "clean",
            Style::Groove => "groove",
            Style::Full => "full",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Style::Clean => "깔끔하게",
            Style::Groove => "원곡 리듬",
            Style::Full => "풍성하게",
        }
    }
    pub fn from_key(s: &str) -> Option<Style> {
        Style::ALL.into_iter().find(|x| x.key() == s.trim())
    }
    fn to_u8(self) -> u8 {
        self as u8
    }
    fn from_u8(v: u8) -> Style {
        match v {
            0 => Style::Clean,
            2 => Style::Full,
            _ => Style::Groove,
        }
    }
}

static STYLE: AtomicU8 = AtomicU8::new(1);

/// 지금 고른 편곡 후보. 시험용: 환경 변수 MABIMML_ARRANGE_STYLE=clean|groove|full 이 먼저
pub fn style() -> Style {
    if let Some(s) = std::env::var("MABIMML_ARRANGE_STYLE").ok().and_then(|s| Style::from_key(&s)) {
        return s;
    }
    Style::from_u8(STYLE.load(Ordering::Relaxed))
}

pub fn set_style(s: Style) {
    STYLE.store(s.to_u8(), Ordering::Relaxed);
}

// ---------------------------------------------------------------- 같은 곡 다시 만들 때 내 PC 분석 재사용

type Memo = Vec<(String, Arc<dyn std::any::Any + Send + Sync>)>;
static MEMO: Mutex<Memo> = Mutex::new(Vec::new());

fn memo_key(kind: &str, path: &str) -> String {
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis()).unwrap_or(0);
    format!("{}|{}|{}|{}", kind, path, size, mtime)
}

/// 같은 음원으로 편곡 후보를 다시 만들 때 내 PC 분석(박 찾기·소리 나누기)을 다시 하지 않게 최근 결과를 기억한다 (성공한 것만, 최근 4개)
pub fn memo<T: Clone + Send + Sync + 'static>(kind: &str, path: &str, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    memo_if(kind, path, f, |_| true)
}

/// memo 와 같고, keep 이 참인 결과만 기억한다 (안쪽 일부가 실패한 결과는 다음에 다시 해 보게)
pub fn memo_if<T: Clone + Send + Sync + 'static>(kind: &str, path: &str, f: impl FnOnce() -> Result<T, String>, keep: impl Fn(&T) -> bool) -> Result<T, String> {
    let key = memo_key(kind, path);
    if let Ok(m) = MEMO.lock() {
        if let Some((_, v)) = m.iter().find(|(k, _)| *k == key) {
            if let Some(t) = v.downcast_ref::<T>() {
                return Ok(t.clone());
            }
        }
    }
    let v = f()?;
    if !keep(&v) {
        return Ok(v);
    }
    if let Ok(mut m) = MEMO.lock() {
        m.retain(|(k, _)| *k != key);
        m.push((key, Arc::new(v.clone())));
        while m.len() > 4 {
            m.remove(0);
        }
    }
    Ok(v)
}

// ---------------------------------------------------------------- 코드 구간

#[derive(Debug, Clone)]
struct Span {
    start: f64,
    end: f64,
    /// 코드 음이름들 (맨 아래 음 먼저)
    pcs: Vec<u8>,
    /// 맨 아래 음의 음이름 (자리바꿈이면 그 음: 베이스로 씀)
    bass: u8,
    vel: u8,
}

fn chord_spans(chords: &[ANote], q: f64) -> Vec<Span> {
    let mut cs = chords.to_vec();
    cs.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.pitch.cmp(&b.pitch)));
    let mut out: Vec<Span> = Vec::new();
    let mut i = 0;
    while i < cs.len() {
        let mut j = i;
        while j < cs.len() && (cs[j].start - cs[i].start).abs() < q * 0.5 {
            j += 1;
        }
        let g = &cs[i..j];
        let end = g.iter().map(|n| n.end).fold(g[0].start, f64::max);
        let mut pcs: Vec<u8> = Vec::new();
        for n in g {
            if !pcs.contains(&(n.pitch % 12)) {
                pcs.push(n.pitch % 12);
            }
        }
        out.push(Span { start: g[0].start, end, pcs, bass: g[0].pitch % 12, vel: g[0].vel });
        i = j;
    }
    // 겹치면 다음 코드 시작에서 끊음
    for k in 0..out.len().saturating_sub(1) {
        let next = out[k + 1].start;
        if out[k].end > next {
            out[k].end = next;
        }
    }
    out.retain(|s| s.end > s.start + 1e-9);
    out
}

fn span_at(spans: &[Span], t: f64) -> Option<&Span> {
    let i = spans.partition_point(|s| s.start <= t + 1e-6);
    if i == 0 {
        return None;
    }
    let s = &spans[i - 1];
    (s.end > t + 1e-6).then_some(s)
}

// ---------------------------------------------------------------- 원곡 리듬 틀

/// 원곡 타격(원음 시각, 세기)을 마디 안 16분 칸으로 모아, 곡에서 되풀이되는 '치는 자리'를 고른다.
/// 고른 마디가 8개 미만이거나 칸마다 세기가 고르게 퍼져(뚜렷한 틀 없음) 있으면 None.
pub fn groove_slots(grid: &Grid, onsets: &[(f64, f64)]) -> Option<Vec<usize>> {
    let bs = grid.bar_slots().max(1) as usize;
    if onsets.len() < 32 {
        return None;
    }
    let mut w = vec![0.0f64; bs];
    let mut bars = std::collections::BTreeSet::new();
    // 타격이 박보다 늘 조금 늦거나 이르면 그만큼 빼고 칸에 모은다 (드럼 틀과 같음)
    let times: Vec<f64> = onsets.iter().map(|o| o.0).collect();
    let phase = grid.phase(&times);
    for &(t, v) in onsets {
        let s = grid.slot(t, phase);
        w[s.rem_euclid(bs as i64) as usize] += v.max(0.0);
        bars.insert(s.div_euclid(bs as i64));
    }
    if bars.len() < 8 {
        return None;
    }
    let max = w.iter().cloned().fold(0.0f64, f64::max);
    let mean = w.iter().sum::<f64>() / bs as f64;
    if max <= 0.0 || max < mean * 1.4 {
        return None;
    }
    let mut order: Vec<usize> = (0..bs).collect();
    order.sort_by(|a, b| w[*b].total_cmp(&w[*a]));
    let mut pick = vec![0usize];
    let dist = |a: usize, b: usize| {
        let d = a.abs_diff(b);
        d.min(bs - d)
    };
    for pos in order {
        if pick.len() >= 6 {
            break;
        }
        if pos != 0 && w[pos] >= 0.5 * max && pick.iter().all(|p| dist(*p, pos) >= 2) {
            pick.push(pos);
        }
    }
    pick.sort();
    (pick.len() >= 2).then_some(pick)
}

fn beat_slots(grid: &Grid, every: usize) -> Vec<usize> {
    (0..grid.beats_per_bar).step_by(every).map(|b| b * grid.slots_per_beat).collect()
}

/// 스타일별 (화음 줄 치는 자리, 베이스 치는 자리) — 마디 안 16분 칸 번호
fn strike_plan(style: Style, grid: &Grid, groove: Option<&[usize]>) -> (Vec<usize>, Vec<usize>) {
    let bpb = grid.beats_per_bar;
    let bs = grid.bar_slots() as usize;
    let half = if bpb % 2 == 0 && bpb >= 4 { vec![0, bs / 2] } else { vec![0] };
    match style {
        Style::Clean => (beat_slots(grid, if bpb % 3 == 0 { 3 } else { 2 }), vec![0]),
        Style::Groove => {
            let h = match groove {
                Some(g) if g.len() >= 2 => g.to_vec(),
                _ => beat_slots(grid, 1),
            };
            (h, half)
        }
        Style::Full => {
            let mut h: Vec<usize> = (0..bs).step_by(2).collect();
            if let Some(g) = groove {
                h.extend(g.iter().copied());
            }
            h.sort();
            h.dedup();
            (h, beat_slots(grid, 1))
        }
    }
}

// ---------------------------------------------------------------- 멜로디와 부딪히지 않는 반주 음

/// [a, b) 에 울리는 멜로디 음들
fn melody_over(melody: &[ANote], a: f64, b: f64) -> impl Iterator<Item = &ANote> {
    melody.iter().filter(move |m| m.start < b - 1e-6 && m.end > a + 1e-6)
}

/// 반주 음 p 가 [a,b) 의 멜로디와 부딪히는지: 멜로디보다 높거나 2반음 안, 같은 음이름, 반음(단2도·단9도)·장7도
fn clashes(p: u8, melody: &[ANote], a: f64, b: f64) -> bool {
    melody_over(melody, a, b).any(|m| {
        if p as i32 + 2 >= m.pitch as i32 {
            return true;
        }
        let d = (m.pitch as i32 - p as i32).rem_euclid(12);
        d == 1 || d == 11
    })
}

/// 실제로 귀에 거슬리는 거리: 멜로디와 반주 음 사이가 단2도·장7도·단9도 (두 옥타브쯤 떨어진 장7도는 괜찮다)
fn dissonant(melody_pitch: u8, p: u8) -> bool {
    matches!((melody_pitch as i32 - p as i32).abs(), 1 | 11 | 13)
}

/// 반주 음이 [a,b) 멜로디와 같은 음이름인지 (옥타브 아래 겹침은 허용하되 다른 음이 있으면 그쪽을 먼저)
fn doubles(p: u8, melody: &[ANote], a: f64, b: f64) -> bool {
    melody_over(melody, a, b).any(|m| m.pitch % 12 == p % 12)
}

/// [a,b) 에서 반주 음 p 가 처음 부딪히는 멜로디 음의 시작 (안 부딪히면 b). a 에서 이미 부딪히면 a
fn clash_free_until(p: u8, melody: &[ANote], a: f64, b: f64) -> f64 {
    let mut cut = b;
    for m in melody_over(melody, a, b) {
        if clashes(p, std::slice::from_ref(m), a, b) {
            cut = cut.min(m.start.max(a));
        }
    }
    cut
}

/// 반주가 올라갈 수 있는 맨 위 음: 그때(없으면 앞뒤 한 마디) 멜로디의 가장 낮은 음보다 3반음 아래, 멜로디가 없으면 72(C5)
fn ceiling(melody: &[ANote], a: f64, b: f64, bar: f64) -> i32 {
    let low = melody_over(melody, a, b).map(|m| m.pitch).min().or_else(|| melody_over(melody, a - bar, b + bar).map(|m| m.pitch).min());
    match low {
        Some(p) => (p as i32 - 3).min(76),
        None => 72,
    }
}

/// 코드 음이름으로 [48, top] 안의 위쪽 세 음 (오름차순)
fn voicing(pcs: &[u8], top: i32) -> Vec<u8> {
    let mut v: Vec<u8> = (48..=top.min(84)).filter(|p| pcs.contains(&((*p % 12) as u8))).map(|p| p as u8).collect();
    if v.len() > 3 {
        v.drain(..v.len() - 3);
    }
    v
}

/// 베이스 음: 음이름을 E2(40)~D#3(51) 안으로 (악기 아래 한계 40 밑은 하나씩 접혀 지그재그가 되므로 처음부터 그 위)
fn bass_pitch(pc: u8) -> u8 {
    let mut p = 36 + pc as i32;
    while p < 40 {
        p += 12;
    }
    p as u8
}

/// 화음 줄(한 줄) + 베이스 줄(한 줄): 한 사람 악보용. melody 는 격자에 맞춘 멜로디(맨 윗소리)
pub fn arrange_lines(chords: &[ANote], melody: &[ANote], grid: &Grid, groove: Option<&[usize]>, style: Style) -> (Vec<ANote>, Vec<ANote>) {
    let q = grid.q();
    let bar = grid.bar();
    let bs = grid.bar_slots() as usize;
    let spans = chord_spans(chords, q);
    if spans.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let (hpos, bpos) = strike_plan(style, grid, groove);
    let end = spans.last().map(|s| s.end).unwrap_or(0.0);
    let nbars = (end / bar).ceil().max(0.0) as i64;
    let mut harm: Vec<ANote> = Vec::new();
    let mut bass: Vec<ANote> = Vec::new();
    for b in 0..nbars {
        let b0 = b as f64 * bar;
        // 치는 자리 + 코드가 바뀌는 자리
        let mut ht: Vec<f64> = hpos.iter().filter(|p| **p < bs).map(|p| b0 + *p as f64 * q).collect();
        let mut bt: Vec<f64> = bpos.iter().filter(|p| **p < bs).map(|p| b0 + *p as f64 * q).collect();
        for s in spans.iter().filter(|s| s.start > b0 + 1e-6 && s.start < b0 + bar - 1e-6) {
            if !ht.iter().any(|t| (t - s.start).abs() < q * 0.5) {
                ht.push(s.start);
            }
            if !bt.iter().any(|t| (t - s.start).abs() < q * 0.5) {
                bt.push(s.start);
            }
        }
        ht.sort_by(|a, b| a.total_cmp(b));
        bt.sort_by(|a, b| a.total_cmp(b));
        for (k, &t) in ht.iter().enumerate() {
            let Some(sp) = span_at(&spans, t) else { continue };
            let e = ht.get(k + 1).copied().unwrap_or(b0 + bar).min(sp.end);
            if e - t < q * 0.99 {
                continue;
            }
            let v = voicing(&sp.pcs, ceiling(melody, t, e, bar));
            if v.is_empty() {
                continue;
            }
            let n = v.len();
            // 마디 첫 자리는 아래 음, 그 뒤는 위·가운데를 오가며 (깔끔하게는 가운데 음만)
            let want = match style {
                Style::Clean => n / 2,
                Style::Groove => {
                    if k == 0 {
                        0
                    } else if k % 2 == 1 {
                        n - 1
                    } else {
                        n / 2
                    }
                }
                Style::Full => [0usize, 1, 2, 1][k % 4].min(n - 1),
            };
            // 부딪히면 가까운 다른 코드 음, 다 부딪히면 쉼
            let mut order: Vec<usize> = (0..n).collect();
            order.sort_by_key(|i| i.abs_diff(want));
            if let Some(&i) = order.iter().find(|i| !clashes(v[**i], melody, t, e) && !doubles(v[**i], melody, t, e)).or_else(|| order.iter().find(|i| !clashes(v[**i], melody, t, e))) {
                harm.push(ANote { start: t, end: e, pitch: v[i], vel: sp.vel });
            } else if let Some((p, cut)) = order.iter().map(|i| (v[*i], clash_free_until(v[*i], melody, t, e))).filter(|(_, c)| *c >= t + q * 2.0 - 1e-6).max_by(|a, b| a.1.total_cmp(&b.1)) {
                // 치는 동안 멜로디가 코드 음을 지나가면 통째로 빼지 않고, 처음 부딪히는 멜로디 음 앞에서 끊는다 (8분 이상 남을 때)
                harm.push(ANote { start: t, end: cut, pitch: p, vel: sp.vel });
            }
        }
        for (k, &t) in bt.iter().enumerate() {
            let Some(sp) = span_at(&spans, t) else { continue };
            let e = bt.get(k + 1).copied().unwrap_or(b0 + bar).min(sp.end);
            if e - t < q * 0.99 {
                continue;
            }
            // 같은 코드 안 두 번째 자리부터는 5음 (코드에 있을 때), 아니면 근음 그대로
            let same = k > 0 && span_at(&spans, bt[k - 1]).is_some_and(|p| (p.start - sp.start).abs() < 1e-9);
            let fifth = (sp.bass + 7) % 12;
            let first = if same && k % 2 == 1 && sp.pcs.contains(&fifth) { fifth } else { sp.bass };
            // 멜로디와 반음·장7도(옥타브 무시)로 부딪히면 다른 코드 음 (근음 → 5음 → 나머지), 다 부딪히면 처음 것
            let bad = |pc: u8| melody_over(melody, t, e).any(|m| dissonant(m.pitch, bass_pitch(pc)));
            let mut cands = vec![first, sp.bass];
            if sp.pcs.contains(&fifth) {
                cands.push(fifth);
            }
            cands.extend(sp.pcs.iter().copied());
            let pc = cands.iter().copied().find(|c| !bad(*c)).unwrap_or(first);
            bass.push(ANote { start: t, end: e, pitch: bass_pitch(pc), vel: sp.vel });
        }
    }
    (harm, bass)
}

/// 합주의 반주 악기(한 트랙에 세 음까지)용: 치는 자리마다 멜로디 아래·부딪히지 않는 코드 음 세 개까지
pub fn arrange_block(chords: &[ANote], melody: &[ANote], grid: &Grid, groove: Option<&[usize]>, style: Style) -> Vec<ANote> {
    let q = grid.q();
    let bar = grid.bar();
    let bs = grid.bar_slots() as usize;
    let spans = chord_spans(chords, q);
    // 블록 화음: 깔끔하게 = 마디 첫 박, 원곡 리듬 = 틀의 강한 자리 네 곳까지, 풍성하게 = 박마다 + 틀
    let hpos: Vec<usize> = match style {
        Style::Clean => vec![0],
        Style::Groove => strike_plan(Style::Groove, grid, groove).0.into_iter().take(4).collect(),
        Style::Full => {
            let mut v = beat_slots(grid, 1);
            if let Some(g) = groove {
                v.extend(g.iter().copied());
            }
            v.sort();
            v.dedup();
            v
        }
    };
    let end = spans.last().map(|s| s.end).unwrap_or(0.0);
    let nbars = (end / bar).ceil().max(0.0) as i64;
    let mut out = Vec::new();
    for b in 0..nbars {
        let b0 = b as f64 * bar;
        let mut ht: Vec<f64> = hpos.iter().filter(|p| **p < bs).map(|p| b0 + *p as f64 * q).collect();
        for s in spans.iter().filter(|s| s.start > b0 + 1e-6 && s.start < b0 + bar - 1e-6) {
            if !ht.iter().any(|t| (t - s.start).abs() < q * 0.5) {
                ht.push(s.start);
            }
        }
        ht.sort_by(|a, b| a.total_cmp(b));
        for (k, &t) in ht.iter().enumerate() {
            let Some(sp) = span_at(&spans, t) else { continue };
            let e = ht.get(k + 1).copied().unwrap_or(b0 + bar).min(sp.end);
            if e - t < q * 0.99 {
                continue;
            }
            for p in voicing(&sp.pcs, ceiling(melody, t, e, bar)) {
                // 부딪히는 멜로디 음 앞에서 끊음 (8분 이상 남을 때), 처음부터 부딪히면 뺌
                let cut = clash_free_until(p, melody, t, e);
                if cut >= t + q * 2.0 - 1e-6 || (cut >= e - 1e-6 && e - t >= q * 0.99) {
                    out.push(ANote { start: t, end: cut, pitch: p, vel: sp.vel });
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------- 멜로디 음역·정리

/// 멜로디 옥타브: 곡 전체(가운데 음)가 G4 언저리(62~74)에 오게 한 번에 옮기고, 그래도 [lo, hi] 를 벗어나는 프레이즈(1박 넘는 쉼으로 나뉨)만
/// 프레이즈째 한 옥타브 옮긴다. 음 하나씩 접으면 선율이 꺾여 '음치'처럼 들린다. 돌려주는 것: (전체 이동 반음, 옮긴 프레이즈 수)
pub fn place_melody(melody: &mut [ANote], q: f64, lo: u8, hi: u8) -> (i32, usize) {
    place_melody_with(melody, q, lo, hi, &[12, -12])
}

pub(crate) fn place_melody_with(melody: &mut [ANote], q: f64, lo: u8, hi: u8, shifts: &[i32]) -> (i32, usize) {
    if melody.is_empty() {
        return (0, 0);
    }
    // 길이로 가중한 가운데 음
    let mut w: Vec<(u8, f64)> = melody.iter().map(|n| (n.pitch, (n.end - n.start).max(1e-3))).collect();
    w.sort_by_key(|x| x.0);
    let tot: f64 = w.iter().map(|x| x.1).sum();
    let mut acc = 0.0;
    let mut med = w[w.len() / 2].0 as f64;
    for (p, d) in &w {
        acc += d;
        if acc >= tot * 0.5 {
            med = *p as f64;
            break;
        }
    }
    let shift = (((68.0 - med) / 12.0).round() as i32) * 12;
    for n in melody.iter_mut() {
        n.pitch = (n.pitch as i32 + shift).clamp(0, 127) as u8;
    }
    // 프레이즈 나누기
    let mut idx: Vec<usize> = (0..melody.len()).collect();
    idx.sort_by(|a, b| melody[*a].start.total_cmp(&melody[*b].start));
    let mut phrases: Vec<Vec<usize>> = Vec::new();
    let mut last_end = f64::NEG_INFINITY;
    for i in idx {
        if melody[i].start - last_end > q * 4.0 + 1e-6 || phrases.is_empty() {
            phrases.push(Vec::new());
        }
        last_end = last_end.max(melody[i].end);
        phrases.last_mut().unwrap().push(i);
    }
    let out_of = |ps: &[u8], k: i32| ps.iter().filter(|p| {
        let v = **p as i32 + k;
        v < lo as i32 || v > hi as i32
    }).count();
    let mut moved = 0;
    for pi in 0..phrases.len() {
        let ph = &phrases[pi];
        let ps: Vec<u8> = ph.iter().map(|i| melody[*i].pitch).collect();
        let base = out_of(&ps, 0);
        if base == 0 {
            continue;
        }
        // 앞뒤 프레이즈와 잇는 음정이 새로 9반음 넘게 벌어지면 벌점 (반음 하행이 11반음 상행이 되는 것 등)
        let first = melody[ph[0]].pitch as i32;
        let last = melody[*ph.last().unwrap()].pitch as i32;
        let prev = pi.checked_sub(1).map(|j| melody[*phrases[j].last().unwrap()].pitch as i32);
        let next = phrases.get(pi + 1).map(|p| melody[p[0]].pitch as i32);
        let jumps = |k: i32| {
            let mut c = 0;
            if let Some(p) = prev {
                if (first + k - p).abs() > 9 && (first - p).abs() <= 9 {
                    c += 1;
                }
            }
            if let Some(n) = next {
                if (n - last - k).abs() > 9 && (n - last).abs() <= 9 {
                    c += 1;
                }
            }
            c
        };
        // 두 옥타브를 옮겨야 전부 들어가는 낮은 프레이즈도 있다. 한 옥타브만 올리면
        // 남은 저음만 악기 변환에서 다시 올라가 이웃한 음의 순서가 뒤집힌다.
        let best = shifts.iter().copied()
            .filter(|k| k.abs() == 12 || out_of(&ps, *k) == 0)
            .map(|k| (out_of(&ps, k) + 2 * jumps(k), k)).min_by_key(|x| x.0);
        if let Some((c, k)) = best {
            if c < base {
                for i in ph {
                    melody[*i].pitch = (melody[*i].pitch as i32 + k).clamp(0, 127) as u8;
                }
                moved += 1;
            }
        }
    }
    (shift, moved)
}

/// 크룸한슬 조성 윤곽으로 조를 고른다 → 그 조의 음이름들 (단조는 자연 단음계 + 이끈음)
fn key_scale(notes: &[ANote], chords: &[ANote]) -> Vec<u8> {
    const MAJ: [f64; 12] = [6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88];
    const MIN: [f64; 12] = [6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17];
    let mut h = [0f64; 12];
    for n in notes.iter().chain(chords.iter()) {
        h[(n.pitch % 12) as usize] += (n.end - n.start).max(0.0);
    }
    if h.iter().sum::<f64>() <= 0.0 {
        return (0..12).collect();
    }
    let corr = |prof: &[f64; 12], k: usize| -> f64 {
        let mx = h.iter().sum::<f64>() / 12.0;
        let my = prof.iter().sum::<f64>() / 12.0;
        let (mut sxy, mut sxx, mut syy) = (0.0, 0.0, 0.0);
        for i in 0..12 {
            let x = h[(i + k) % 12] - mx;
            let y = prof[i] - my;
            sxy += x * y;
            sxx += x * x;
            syy += y * y;
        }
        sxy / (sxx * syy).sqrt().max(1e-12)
    };
    let mut best = (f64::MIN, 0usize, true);
    for k in 0..12 {
        let a = corr(&MAJ, k);
        if a > best.0 {
            best = (a, k, true);
        }
        let b = corr(&MIN, k);
        if b > best.0 {
            best = (b, k, false);
        }
    }
    let steps: &[u8] = if best.2 { &[0, 2, 4, 5, 7, 9, 11] } else { &[0, 2, 3, 5, 7, 8, 10, 11] };
    steps.iter().map(|s| ((*s as usize + best.1) % 12) as u8).collect()
}

/// 연주용 정리 (한 줄 멜로디): 조 밖이고 코드 음도 아닌 8분 이하 음이 앞뒤 모두 3반음 넘게 뛰면 빼고 앞 음을 늘림,
/// 앞뒤가 비슷한데 혼자 한 옥타브 튀는 짧은 음은 접고, 앞뒤로 8분 넘게 빈 외톨이 16분 음은 뺀다. 돌려주는 것: (뺀 음, 접은 음)
pub fn tidy_melody(melody: &mut Vec<ANote>, chords: &[ANote], q: f64) -> (usize, usize) {
    if melody.len() < 3 {
        return (0, 0);
    }
    melody.sort_by(|a, b| a.start.total_cmp(&b.start));
    let scale = key_scale(melody, chords);
    let spans = chord_spans(chords, q);
    let (mut removed, mut folded) = (0, 0);
    // 옥타브 튐 접기
    for i in 1..melody.len() - 1 {
        let (a, b, c) = (melody[i - 1].pitch as i32, melody[i].pitch as i32, melody[i + 1].pitch as i32);
        let short = melody[i].end - melody[i].start <= q * 2.0 + 1e-6;
        let near = melody[i].start - melody[i - 1].end <= q * 0.5 + 1e-6 && melody[i + 1].start - melody[i].end <= q * 0.5 + 1e-6;
        if short && near && (b - a).abs() >= 10 && (b - c).abs() >= 10 && (a - c).abs() <= 4 {
            let k = if b > a { -12 } else { 12 };
            melody[i].pitch = (b + k).clamp(0, 127) as u8;
            folded += 1;
        }
    }
    let mut keep = vec![true; melody.len()];
    for i in 0..melody.len() {
        let n = melody[i];
        let dur = n.end - n.start;
        let gap_before = if i > 0 { n.start - melody[i - 1].end } else { f64::INFINITY };
        let gap_after = if i + 1 < melody.len() { melody[i + 1].start - n.end } else { f64::INFINITY };
        // 외톨이 16분 (첫 음·끝 음은 그대로)
        if i > 0 && i + 1 < melody.len() && dur <= q * 1.01 && gap_before >= q * 2.0 - 1e-6 && gap_after >= q * 2.0 - 1e-6 {
            keep[i] = false;
            continue;
        }
        if i == 0 || i + 1 == melody.len() || dur > q * 2.0 + 1e-6 {
            continue;
        }
        let pc = n.pitch % 12;
        let in_chord = span_at(&spans, n.start).is_some_and(|s| s.pcs.contains(&pc));
        if scale.contains(&pc) || in_chord {
            continue;
        }
        let (a, c) = (melody[i - 1].pitch as i32, melody[i + 1].pitch as i32);
        if (n.pitch as i32 - a).abs() > 3 && (n.pitch as i32 - c).abs() > 3 {
            keep[i] = false;
        }
    }
    let mut out: Vec<ANote> = Vec::with_capacity(melody.len());
    for (i, n) in melody.iter().enumerate() {
        if keep[i] {
            out.push(*n);
        } else {
            removed += 1;
            // 바로 붙어 있던 앞 음을 이 음 끝까지 늘림
            if let Some(last) = out.last_mut() {
                if n.start - last.end <= q * 0.5 + 1e-6 {
                    last.end = last.end.max(n.end);
                }
            }
        }
    }
    // 너무 많이 지우게 되면(1/10 넘게) 조 판단이 틀린 것으로 보고 빼지 않는다 (옥타브 접기만)
    if removed * 10 > melody.len().max(20) || out.is_empty() {
        return (0, folded);
    }
    *melody = out;
    (removed, folded)
}

// ---------------------------------------------------------------- 결과 검사

#[derive(Debug, Clone, Copy, Default)]
pub struct Audit {
    /// 반주 음 가운데 멜로디보다 높거나 같은 것의 비율
    pub crossing: f64,
    /// 반주 음 가운데 멜로디와 반음·장7도로 부딪히는 것의 비율
    pub clash: f64,
    /// 첫 음~끝 음 사이 마디 가운데 멜로디가 하나도 없는 마디 비율
    pub empty_bars: f64,
    /// 멜로디 평균 세기 - 반주 평균 세기 (음수면 묻힘)
    pub lead_margin: f64,
}

pub fn audit(melody: &[ANote], accomp: &[&[ANote]], bar: f64) -> Audit {
    let mut a = Audit::default();
    let acc: Vec<&ANote> = accomp.iter().flat_map(|p| p.iter()).collect();
    if !acc.is_empty() {
        let mut cross = 0;
        let mut clash = 0;
        for n in &acc {
            let over: Vec<&ANote> = melody_over(melody, n.start, n.end).collect();
            if over.iter().any(|m| m.pitch <= n.pitch) {
                cross += 1;
            }
            if over.iter().any(|m| dissonant(m.pitch, n.pitch)) {
                clash += 1;
            }
        }
        a.crossing = cross as f64 / acc.len() as f64;
        a.clash = clash as f64 / acc.len() as f64;
        let mv = melody.iter().map(|n| n.vel as f64).sum::<f64>() / melody.len().max(1) as f64;
        let av = acc.iter().map(|n| n.vel as f64).sum::<f64>() / acc.len() as f64;
        a.lead_margin = mv - av;
    }
    if !melody.is_empty() && bar > 0.0 {
        let s = melody.iter().map(|n| n.start).fold(f64::INFINITY, f64::min);
        let e = melody.iter().map(|n| n.end).fold(0.0f64, f64::max);
        let (b0, b1) = ((s / bar).floor() as i64, (e / bar).ceil() as i64);
        let n = (b1 - b0).max(1);
        let empty = (b0..b1).filter(|b| {
            let (x, y) = (*b as f64 * bar, (*b + 1) as f64 * bar);
            !melody.iter().any(|m| m.start < y - 1e-6 && m.end > x + 1e-6)
        }).count();
        a.empty_bars = empty as f64 / n as f64;
    }
    a
}

/// 한 사람 악보 반주 만들기 + 자체 검사: 반주가 멜로디와 부딪히거나(5% 넘게) 위로 올라가면 한 단계 단순한 편곡으로 다시.
/// 돌려주는 것: (화음 줄, 베이스 줄, 실제로 쓴 스타일)
pub fn arrange_checked(chords: &[ANote], melody: &[ANote], grid: &Grid, onsets: &[(f64, f64)], want: Style, log: Log) -> (Vec<ANote>, Vec<ANote>, Style) {
    let say = |m: &str| {
        if let Some(l) = log {
            l(m);
        }
    };
    let groove = groove_slots(grid, onsets);
    match &groove {
        Some(g) => say(&format!("반주 리듬: 원곡에서 되풀이되는 치는 자리 {}곳 (마디 {}칸 중 {:?})", g.len(), grid.bar_slots(), g)),
        None => say("반주 리듬: 원곡 타격에 뚜렷한 틀이 없어 박자표대로"),
    }
    let mut style = want;
    loop {
        let (h, b) = arrange_lines(chords, melody, grid, groove.as_deref(), style);
        let au = audit(melody, &[&h, &b], grid.bar());
        say(&format!(
            "자체 검사({}): 반주 {}음, 멜로디 위로 {:.0}%, 반음 부딪힘 {:.0}%, 멜로디 빈 마디 {:.0}%",
            style.label(),
            h.len(),
            au.crossing * 100.0,
            au.clash * 100.0,
            au.empty_bars * 100.0
        ));
        let bad = au.crossing > 0.05 || au.clash > 0.05;
        let next = match style {
            Style::Full => Some(Style::Groove),
            Style::Groove => Some(Style::Clean),
            Style::Clean => None,
        };
        match (bad, next) {
            (true, Some(n)) => {
                say(&format!("자체 검사: 반주가 멜로디와 부딪혀 '{}'로 다시 만듦", n.label()));
                style = n;
            }
            _ => {
                if au.empty_bars > 0.4 {
                    say("자체 검사: 멜로디가 빈 마디가 많습니다 (노래 없는 곡이면 '자동'이나 'OST 고품질'이 더 낫습니다)");
                }
                return (h, b, style);
            }
        }
    }
}

/// 멜로디가 반주에 묻히지 않게 세기를 맞춘다: 반주(멜로디 뒤 트랙들) 평균이 멜로디 평균보다 margin 이상 작게.
/// 반주를 낮추는 쪽으로 (멜로디의 곡 흐름 크기는 그대로)
pub fn keep_melody_on_top(parts: &mut [Part], margin: f64) {
    if parts.len() < 2 || parts[0].notes.is_empty() {
        return;
    }
    let m = parts[0].notes.iter().map(|n| n.vel as f64).sum::<f64>() / parts[0].notes.len() as f64;
    for p in parts.iter_mut().skip(1).filter(|p| !p.drum && !p.notes.is_empty()) {
        let a = p.notes.iter().map(|n| n.vel as f64).sum::<f64>() / p.notes.len() as f64;
        let want = (m - margin).max(40.0);
        if a > want {
            let k = want / a;
            for n in p.notes.iter_mut() {
                n.vel = ((n.vel as f64) * k).round().clamp(1.0, 127.0) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(s: f64, e: f64, p: u8) -> ANote {
        ANote { start: s, end: e, pitch: p, vel: 90 }
    }

    fn grid(bpb: usize) -> Grid {
        Grid::from_beats(&(0..400).map(|i| i as f64 * 0.5).collect::<Vec<_>>(), &(0..100).map(|i| i as f64 * 0.5 * bpb as f64).collect::<Vec<_>>(), 0.5, bpb).unwrap()
    }

    /// C 코드·G 코드를 마디마다 (격자에 맞춘 시각)
    fn chords(g: &Grid, bars: usize) -> Vec<ANote> {
        let bar = g.bar();
        let mut v = Vec::new();
        for b in 0..bars {
            let (s, e) = (b as f64 * bar, (b + 1) as f64 * bar);
            let c: [u8; 3] = if b % 2 == 0 { [48, 52, 55] } else { [43, 47, 50] };
            for p in c {
                v.push(n(s, e, p));
            }
        }
        v
    }

    #[test]
    fn harmony_stays_under_melody_and_avoids_clashes() {
        let g = grid(4);
        let bar = g.bar();
        let ch = chords(&g, 8);
        // 낮은 남성 멜로디 (G3~D4 언저리)
        let mel: Vec<ANote> = (0..32).map(|i| n(i as f64 * bar / 4.0, (i + 1) as f64 * bar / 4.0, [57u8, 59, 60, 62][i % 4])).collect();
        for st in Style::ALL {
            let (h, b) = arrange_lines(&ch, &mel, &g, None, st);
            assert!(!b.is_empty());
            let au = audit(&mel, &[&h], bar);
            assert_eq!(au.crossing, 0.0, "{:?}", st);
            assert_eq!(au.clash, 0.0, "{:?}", st);
            assert!(b.iter().all(|x| x.pitch >= 40 && x.pitch <= 51));
        }
    }

    #[test]
    fn three_four_follows_bars() {
        let g = grid(3);
        let ch = chords(&g, 6);
        let (h, _) = arrange_lines(&ch, &[], &g, None, Style::Groove);
        // 3/4: 마디마다 세 번 (박마다), 첫 박은 마디선에
        let bar = g.bar();
        for b in 0..6 {
            let in_bar = h.iter().filter(|x| x.start >= b as f64 * bar - 1e-6 && x.start < (b + 1) as f64 * bar - 1e-6).count();
            assert_eq!(in_bar, 3);
        }
        assert!(h.iter().any(|x| (x.start / bar - (x.start / bar).round()).abs() < 1e-6));
    }

    #[test]
    fn groove_from_offbeat_pattern() {
        let g = grid(4);
        // 원곡: 마디마다 1박, 2박 뒤 8분(엇박), 4박에 센 타격
        let bar_src = 2.0;
        let mut on = Vec::new();
        for b in 0..16 {
            let t0 = b as f64 * bar_src;
            for (off, w) in [(0.0, 1.0), (0.75, 0.9), (1.5, 0.8)] {
                on.push((t0 + off, w));
            }
            on.push((t0 + 0.25, 0.1));
        }
        let gs = groove_slots(&g, &on).expect("틀");
        assert!(gs.contains(&0));
        assert!(gs.len() >= 3, "{:?}", gs);
    }

    #[test]
    fn melody_octave_by_track_and_phrase() {
        // 한 옥타브 높게 나온 멜로디 (C6 언저리) → 가운데가 62~74 로
        let mut m: Vec<ANote> = (0..8).map(|i| n(i as f64 * 0.25, (i + 1) as f64 * 0.25, 84 + (i % 3) as u8)).collect();
        let (shift, _) = place_melody(&mut m, 0.125, 60, 88);
        assert_eq!(shift, -12);
        assert!(m.iter().all(|x| (72..=74).contains(&x.pitch)));
        // 낮은 프레이즈 하나(쉼 뒤)만 음역(60) 아래 → 그 프레이즈만 통째로 올림, 앞 프레이즈 음 간격은 그대로
        let mut m2: Vec<ANote> = (0..6).map(|i| n(i as f64 * 0.25, (i + 1) as f64 * 0.25, 67 + i as u8)).collect();
        m2.extend((0..4).map(|i| n(5.0 + i as f64 * 0.25, 5.0 + (i + 1) as f64 * 0.25, [55u8, 57, 59, 61][i])));
        let (_, moved) = place_melody(&mut m2, 0.125, 60, 88);
        assert_eq!(moved, 1);
        let tail: Vec<u8> = m2[6..].iter().map(|x| x.pitch).collect();
        assert_eq!(tail, vec![67, 69, 71, 73]);
    }

    #[test]
    fn tidy_removes_out_of_key_spike() {
        let q = 0.125;
        let ch = vec![n(0.0, 4.0, 48), n(0.0, 4.0, 52), n(0.0, 4.0, 55)];
        // C 장조 선율 가운데 F# 16분 (앞뒤 큰 도약)
        let mut m = vec![n(0.0, 0.5, 64), n(0.5, 0.625, 70), n(0.625, 1.0, 64), n(1.0, 1.5, 62), n(1.5, 2.0, 60), n(2.0, 2.5, 67)];
        m[1].pitch = 70; // A#: 조 밖, 코드 밖
        let (rm, _) = tidy_melody(&mut m, &ch, q);
        assert_eq!(rm, 1);
        assert_eq!(m.len(), 5);
        assert!((m[0].end - 0.625).abs() < 1e-9);
    }

    #[test]
    fn style_keys_roundtrip() {
        for s in Style::ALL {
            assert_eq!(Style::from_key(s.key()), Some(s));
        }
    }
}
