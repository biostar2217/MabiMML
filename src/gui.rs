//! 창 화면 (egui). 파이썬판 gui.py v1.6 과 같은 기능과 배치.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{Color32, RichText, Ui};
use serde_json::{json, Value};

use crate::ai;
use crate::config;
use crate::feedback;
use crate::notices;
use crate::convert::{
    convert_song, load_song, preview_program, will_recognize, write_song_preview, write_split, ConvError, ConvResult, LoadOpts,
    Options, Score, INSTRUMENTS, INSTRUMENT_DEFAULT, PART_NAMES,
};
use crate::mml_edit;
use crate::mml_parser::{parse_part, split_clipboard};
use crate::mobile_io::{clean_part, fragments_of, has_several_parts, is_mml_text, join_fragments, read_mobile_mml, song_from_parts, split_parts};
use crate::model::Song;
use crate::omr::set_audiveris_path;
use crate::player::PianoPlayer;
use crate::sheet::{self, Sheet};
use crate::progress::{self, fmt_time, Progress, Snapshot};
use crate::ranks::{rank_order, UNLIMITED};
use crate::theme::{self, Palette};
use crate::updater;
use crate::{AUTHOR, VERSION};

pub const ROLE_LABELS: [(&str, &str); 5] = [("자동", "auto"), ("멜로디", "melody"), ("화음1", "chord1"), ("화음2", "chord2"), ("제외", "skip")];
pub const TRIPLET_LABELS: [(&str, &str); 3] = [("자동 판단", "auto"), ("사용 안 함", "off"), ("항상 셋잇단", "on")];
pub const VOLUME_LABELS: [(&str, &str); 3] = [("벨로시티 반영", "dynamic"), ("고정 볼륨", "fixed"), ("기록 안 함", "none")];
pub const FIT_LABELS: [(&str, &str); 3] = [("여러 장으로 나누기", "split"), ("앞부분만", "truncate"), ("그대로 (제한 무시)", "none")];
pub const QUALITY_PRESETS: [(&str, i64, i64); 3] = [("원곡 충실(추천)", 64, 1), ("균형", 32, 2), ("글자 수 절약", 16, 3)];
pub const QUALITY_AUTO: &str = "한 장에 자동 맞춤";
pub const QUALITY_CUSTOM: &str = "직접 설정";
pub const OPEN_EXTS: [&str; 15] = [".mid", ".midi", ".rmi", ".kar", ".musicxml", ".xml", ".mxl", ".pdf", ".png", ".jpg", ".jpeg", ".tif", ".tiff", ".bmp", ".txt"];
pub const PREVIEW_SOUNDS: [&str; 2] = ["연주 악기 따라", "피아노"];
pub const SETTINGS_VERSION: i64 = 2;
pub const GAP_LABELS: [(&str, &str); 3] = [("MIDI만", "auto"), ("항상", "on"), ("끄기", "off")];
/// 합주 인원 고르기: 자동 = 음을 빼지 않고 한 사람 한 장에 들어가는 가장 적은 인원
pub const PLAYER_CHOICES: [&str; 9] = ["자동", "1", "2", "3", "4", "5", "6", "7", "8"];
/// 합주자별 악기 고르기의 '기본' (설정의 연주 악기)
const PLAYER_INST_DEFAULT: &str = "기본";
/// 합주를 나누는 방식
pub const ENSEMBLE_BY: [&str; 2] = ["음 높이로 나누기", "원곡 악기별로"];
/// 듣기 범위
const LISTEN_PLAYER: usize = 0;
pub const SUSTAIN_LABELS: [(&str, &str); 3] = [("모든 음 늘리기", "all"), ("베이스만 늘리기", "bass"), ("끄기", "off")];
const AI_HINT: &str = "예: 조금 빠르게, 한 옥타브 낮춰서 피아노로 / 화음2가 길어 한 장에 맞춰줘";
const FILE_HINT: &str = "파일을 열거나 창에 끌어다 놓으세요";
pub const CFG_CONVERT_SPEED: &str = "convert_sec_per_k_notes";
pub const DEFAULT_CONVERT_SEC_PER_K_NOTES: f64 = 0.3;

fn lookup<'a>(table: &'a [(&'a str, &'a str)], label: &str) -> &'a str {
    table.iter().find(|x| x.0 == label).map(|x| x.1).unwrap_or(table[0].1)
}

fn base_name(path: &str) -> String {
    Path::new(path).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

fn stem(path: &str) -> String {
    Path::new(path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// 기억해 두는 설정 (파이썬판 _saved_vars 와 같은 이름과 값)
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub preview_sound: String,
    pub jabchiel: bool,
    pub volume_boost: bool,
    pub keep_original: bool,
    pub color_theme: String,
    pub instrument: String,
    pub low_limit: bool,
    pub gap_mode: String,
    pub align: bool,
    pub part_vol: [i64; 3],
    pub ensemble_fix: bool,
    pub v0_tempo: bool,
    pub sustain: String,
    pub split_players: bool,
    /// 합주 켜기와 인원 (PLAYER_CHOICES 중 하나)
    pub ensemble: bool,
    pub players: String,
    pub ensemble_by: String,
    /// 글자 수 줄이기 (n번호, c-/b+)
    pub compact: bool,
    /// 합주에서 MIDI 드럼 트랙을 드럼 세트 합주자로
    pub drums: bool,
    /// 합주자별 연주 악기 (빈 글자 = 기본)
    pub player_insts: Vec<String>,
    /// 드럼 트랙이 없으면 드럼 자동 만들기
    pub auto_drums: bool,
    /// 자동 드럼 모양
    pub drum_style: String,
    /// 악보 보기를 따로 띄운 창으로 (기본)
    pub sheet_window: bool,
    /// 드럼 글자 아끼기, 드럼 장 합치기
    pub drum_compact: bool,
    pub drum_merge: bool,
    /// 드럼 장 합칠 때 장 바꿈마다 넣을 쉼 (박)
    pub drum_merge_rest: f64,
    /// 베이스 자동 만들기 (곡마다)
    pub auto_bass: bool,
}

impl Default for Saved {
    fn default() -> Self {
        Saved {
            preview_sound: PREVIEW_SOUNDS[0].into(),
            jabchiel: true,
            volume_boost: false,
            keep_original: true,
            color_theme: theme::DEFAULT_THEME.into(),
            instrument: INSTRUMENT_DEFAULT.into(),
            low_limit: true,
            gap_mode: GAP_LABELS[0].0.into(),
            align: true,
            part_vol: [0, 0, 0],
            ensemble_fix: true,
            v0_tempo: false,
            sustain: SUSTAIN_LABELS[0].0.into(),
            split_players: false,
            ensemble: false,
            players: PLAYER_CHOICES[0].into(),
            ensemble_by: ENSEMBLE_BY[0].into(),
            compact: true,
            drums: true,
            player_insts: Vec::new(),
            auto_drums: false,
            drum_style: crate::convert::DRUM_STYLES[0].into(),
            sheet_window: true,
            drum_compact: true,
            drum_merge: false,
            drum_merge_rest: 1.0,
            auto_bass: false,
        }
    }
}

impl Saved {
    fn to_json(&self) -> Value {
        json!({
            "preview_sound": self.preview_sound, "jabchiel": self.jabchiel, "volume_boost": self.volume_boost, "keep_original": self.keep_original,
            "color_theme": self.color_theme, "instrument": self.instrument, "low_limit": self.low_limit,
            "gap_mode": self.gap_mode, "align": self.align, "part_vol0": self.part_vol[0], "part_vol1": self.part_vol[1],
            "part_vol2": self.part_vol[2], "ensemble_fix": self.ensemble_fix, "v0_tempo": self.v0_tempo,
            "sustain": self.sustain, "split_players": self.split_players,
            "ensemble": self.ensemble, "players": self.players, "ensemble_by": self.ensemble_by,
            "compact": self.compact, "drums": self.drums, "player_insts": self.player_insts,
            "auto_drums": self.auto_drums, "drum_style": self.drum_style, "sheet_window": self.sheet_window,
            "drum_compact": self.drum_compact, "drum_merge": self.drum_merge, "drum_merge_rest": self.drum_merge_rest
        })
    }

    fn restore() -> Saved {
        let cfg = config::load();
        let mut s = Saved::default();
        let saved = cfg.get("settings").and_then(|v| v.as_object()).cloned().unwrap_or_default();
        let old = cfg.get("settings_version").and_then(|v| v.as_i64()).unwrap_or(1) < SETTINGS_VERSION;
        let gs = |k: &str, ok: &dyn Fn(&str) -> bool| saved.get(k).and_then(|v| v.as_str()).filter(|v| ok(v)).map(|v| v.to_string());
        let gb = |k: &str| saved.get(k).and_then(|v| v.as_bool());
        let gi = |k: &str| saved.get(k).and_then(|v| v.as_i64()).map(|v| v.clamp(-7, 7));
        if let Some(v) = gs("preview_sound", &|v| PREVIEW_SOUNDS.contains(&v)) { s.preview_sound = v; }
        if let Some(v) = gs("color_theme", &|v| theme::THEME_NAMES.contains(&v)) { s.color_theme = v; }
        if let Some(v) = gs("instrument", &|v| INSTRUMENTS.iter().any(|i| i.0 == v)) { s.instrument = v; }
        if let Some(v) = gs("gap_mode", &|v| GAP_LABELS.iter().any(|g| g.0 == v)) { s.gap_mode = v; }
        if let Some(v) = gs("sustain", &|v| SUSTAIN_LABELS.iter().any(|g| g.0 == v)) { s.sustain = v; }
        if let Some(v) = gb("jabchiel") { s.jabchiel = v; }
        if let Some(v) = gb("volume_boost") { s.volume_boost = v; }
        if let Some(v) = gb("keep_original") { s.keep_original = v; }
        if let Some(v) = gb("low_limit") { s.low_limit = v; }
        if let Some(v) = gb("align") { s.align = v; }
        if let Some(v) = gb("split_players") { s.split_players = v; }
        // 합주 켜기·자동 드럼·합주자별 악기는 곡마다 정하는 것이라 다음 실행에 이어 쓰지 않는다
        if let Some(v) = gs("players", &|v| PLAYER_CHOICES.contains(&v)) { s.players = v; }
        if let Some(v) = gs("ensemble_by", &|v| ENSEMBLE_BY.contains(&v)) { s.ensemble_by = v; }
        if let Some(v) = gb("compact") { s.compact = v; }
        if let Some(v) = gb("drums") { s.drums = v; }
        if let Some(v) = gs("drum_style", &|v| crate::convert::DRUM_STYLES.contains(&v)) { s.drum_style = v; }
        if let Some(v) = gb("sheet_window") { s.sheet_window = v; }
        if let Some(v) = gb("drum_compact") { s.drum_compact = v; }
        if let Some(v) = gb("drum_merge") { s.drum_merge = v; }
        if let Some(v) = saved.get("drum_merge_rest").and_then(|v| v.as_f64()) { s.drum_merge_rest = v.clamp(0.0, 16.0); }
        if !old {
            if let Some(v) = gb("ensemble_fix") { s.ensemble_fix = v; }
            if let Some(v) = gb("v0_tempo") { s.v0_tempo = v; }
        }
        for k in 0..3 {
            if let Some(v) = gi(&format!("part_vol{}", k)) { s.part_vol[k] = v; }
        }
        s
    }
}

/// 기억하지 않는 변환 설정 ('초기화' 때 기본값으로)
#[derive(Clone, Debug, PartialEq)]
pub struct Other {
    pub rank: String,
    pub no_song: bool,
    pub grid: i64,
    pub triplet: String,
    pub volume: String,
    pub fixed_vol: i64,
    pub tempo_all: bool,
    pub fit: String,
    pub transpose: i64,
    pub speed: i64,
    pub fixed_bpm: i64,
    /// 앞부분 잘라 내기(초), 뒷부분 잘라 내기(초, 0=끝까지)
    pub cut_start: i64,
    pub cut_end: i64,
    /// 뺀 합주자 (원래 번호)
    pub drop_players: Vec<usize>,
    pub vol_step: i64,
    pub quality: String,
    pub re_ocr: bool,
    pub play_all: bool,
}

impl Default for Other {
    fn default() -> Self {
        Other {
            rank: "1".into(),
            no_song: true,
            grid: 64,
            triplet: TRIPLET_LABELS[0].0.into(),
            volume: VOLUME_LABELS[0].0.into(),
            fixed_vol: 10,
            tempo_all: false,
            fit: FIT_LABELS[0].0.into(),
            transpose: 0,
            speed: 100,
            fixed_bpm: 0,
            cut_start: 0,
            cut_end: 0,
            drop_players: Vec::new(),
            vol_step: 1,
            quality: QUALITY_PRESETS[0].0.into(),
            re_ocr: false,
            // 여러 장이면 처음부터 끝까지 이어 듣기 (남븝님 12-03: 1장만 듣고 곡이 잘린 줄 앎)
            play_all: true,
        }
    }
}

/// 악보에서 고른 자리
#[derive(Clone, Copy, Debug, PartialEq)]
struct EditSel {
    /// 결과의 몇 번째 장
    score: usize,
    /// 파트 (0 멜로디, 1 화음1, 2 화음2)
    part: usize,
    /// 고른 음 (그 장 그 파트에서 몇 번째). None 이면 넣을 자리만
    note: Option<usize>,
    /// 장 안의 시간 (유닛)
    t: f64,
    /// 악보 보기의 큰보표
    staff: usize,
}

/// 음 이름 (o4c, o5f# …)
fn pitch_name(p: i64) -> String {
    const N: [&str; 12] = ["c", "c#", "d", "d#", "e", "f", "f#", "g", "g#", "a", "a#", "b"];
    format!("o{}{}", p.div_euclid(12) - 1, N[p.rem_euclid(12) as usize])
}

/// 길이 이름 (4분음표, 점8분음표 …)
fn len_name(u: f64) -> String {
    for (n, name) in [(1, "온"), (2, "2분"), (4, "4분"), (8, "8분"), (16, "16분"), (32, "32분"), (64, "64분")] {
        let b = 384.0 / n as f64;
        if (u - b).abs() < 0.5 {
            return format!("{}음표", name);
        }
        if (u - b * 1.5).abs() < 0.5 {
            return format!("점{}음표", name);
        }
    }
    format!("{}박", (u / 96.0 * 100.0).round() / 100.0)
}

/// 피아노 건반을 그리고 누른 음을 돌려준다. oct: 가장 왼쪽 C 의 MML 옥타브
fn piano(ui: &mut Ui, w: f32, h: f32, oct: i64, octs: i64, mark: Option<i64>) -> Option<i64> {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::click());
    let painter = ui.painter_at(rect);
    let whites = (octs * 7) as usize;
    let ww = rect.width() / whites as f32;
    const WHITE_PC: [i64; 7] = [0, 2, 4, 5, 7, 9, 11];
    const BLACK: [(usize, i64); 5] = [(0, 1), (1, 3), (3, 6), (4, 8), (5, 10)];
    let base = (oct + 1) * 12;
    let hl = Color32::from_rgb(0xF2, 0xA1, 0x4A);
    let mut keys: Vec<(egui::Rect, i64, bool)> = Vec::new();
    for i in 0..whites {
        let pitch = base + (i / 7) as i64 * 12 + WHITE_PC[i % 7];
        let r = egui::Rect::from_min_size(egui::pos2(rect.left() + i as f32 * ww, rect.top()), egui::vec2(ww, h));
        keys.push((r, pitch, false));
    }
    for o in 0..octs as usize {
        for &(after, pc) in &BLACK {
            let x = rect.left() + (o * 7 + after + 1) as f32 * ww;
            let r = egui::Rect::from_min_size(egui::pos2(x - ww * 0.32, rect.top()), egui::vec2(ww * 0.64, h * 0.6));
            keys.push((r, base + o as i64 * 12 + pc, true));
        }
    }
    let hover = resp.hover_pos();
    let hit = |p: egui::Pos2| keys.iter().filter(|k| k.2).find(|k| k.0.contains(p)).or_else(|| keys.iter().filter(|k| !k.2).find(|k| k.0.contains(p))).map(|k| k.1);
    let hovered = hover.and_then(hit);
    for &(r, pitch, black) in keys.iter().filter(|k| !k.2).chain(keys.iter().filter(|k| k.2)) {
        let fill = if mark == Some(pitch) {
            hl
        } else if hovered == Some(pitch) {
            if black { Color32::from_gray(80) } else { Color32::from_rgb(0xFF, 0xF1, 0xDC) }
        } else if black {
            Color32::from_gray(30)
        } else {
            Color32::WHITE
        };
        painter.rect(r.shrink(0.5), 2.0, fill, egui::Stroke::new(1.0f32, Color32::from_gray(110)));
        if !black && pitch.rem_euclid(12) == 0 {
            painter.text(egui::pos2(r.center().x, r.bottom() - 3.0), egui::Align2::CENTER_BOTTOM, format!("o{}", pitch / 12 - 1), egui::FontId::proportional(10.0), Color32::from_gray(90));
        }
    }
    if hovered.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if let Some(p) = hovered {
        resp.clone().on_hover_text(pitch_name(p));
    }
    if resp.clicked() {
        return resp.interact_pointer_pos().and_then(hit);
    }
    None
}

enum LoadMsg {
    Loaded(Song),
    Converted(Box<ConvResult>),
    Failed(String),
    Cancelled,
}

struct Loading {
    path: String,
    progress: Arc<Progress>,
    rx: Receiver<LoadMsg>,
    started: Instant,
    song: Option<Song>,
    from_omr_new: bool,
}

#[derive(Clone)]
enum Dialog {
    Info(String, String),
    Error(String, String),
    ConfirmReset,
    UpdateOffer(updater::CheckResult),
}

struct Download {
    name: String,
    got: Arc<Mutex<(u64, u64)>>,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Result<PathBuf, String>>,
}

/// 피드백 게시판 창 너비와 목록 칸 (왼쪽 x, 너비)
const FB_W: f32 = 620.0;
const FB_HEAD: [&str; 7] = ["번호", "분류", "제목", "글쓴이", "날짜", "상태", "답변"];
const FB_COLS: [(f32, f32); 7] = [(8.0, 36.0), (48.0, 44.0), (98.0, 222.0), (326.0, 90.0), (422.0, 86.0), (512.0, 70.0), (584.0, 34.0)];
const FB_CENTER: [bool; 7] = [true, true, false, false, false, true, true];

/// 공지사항 창 너비, 왼쪽 목록 너비, 높이
const NT_W: f32 = 760.0;
const NT_LIST_W: f32 = 260.0;
const NT_H: f32 = 480.0;
/// 공지 본문 아래 댓글 쓰기 칸 높이
const NT_WRITE_H: f32 = 104.0;
/// 공지사항 버튼의 '새 공지' 빨간 점
const NT_DOT: Color32 = Color32::from_rgb(0xE5, 0x39, 0x35);

/// 공지 댓글 (2026-12-04): 보이는 공지 하나의 댓글과 쓰기·지우기 진행 상태
#[derive(Default)]
struct NoticeComments {
    /// 지금 목록이 어느 공지 것인지 (받는 중이면 받는 공지)
    for_id: Option<u64>,
    list: Option<Vec<notices::Comment>>,
    err: Option<String>,
    rx: Option<Receiver<(u64, Result<Vec<notices::Comment>, String>)>>,
    /// 쓰는 중인 글
    draft: String,
    send_rx: Option<Receiver<(u64, Result<notices::Comment, String>)>>,
    del_rx: Option<Receiver<(u64, Result<(), String>)>>,
    /// '지울까요?'를 묻는 댓글 번호
    confirm: Option<u64>,
    /// 쓰기 칸 아래 안내 (글, 오류인지)
    status: Option<(String, bool)>,
}

/// 공지 창에서 누른 댓글 동작
#[derive(Clone, Copy, Debug, PartialEq)]
enum CommentAct {
    Send,
    AskDelete(u64),
    CancelDelete,
    Delete(u64),
}

/// 피드백 게시판 창의 화면
#[derive(Clone, Debug, PartialEq)]
enum FbView {
    List,
    /// 글 번호(id)
    Read(String),
    Write,
}

/// 캡처 순서 (MABIMML_SHOTS=폴더 로 실행하면 자기 창을 찍고 스스로 닫는다)
struct Shots {
    dir: PathBuf,
    song: Option<String>,
    big: Option<String>,
    step: usize,
    wait_until: Instant,
    pending: Option<String>,
}

/// 6분 넘는 음원의 채보 구간 (음원·유튜브 채보 창)
#[derive(Default)]
struct SectionPick {
    /// 길이를 잰 파일 (바뀌면 다시 잼)
    file: String,
    rx: Option<Receiver<Result<(f64, Option<(f64, f64, String)>), String>>>,
    /// 곡 길이(초)
    len: Option<f64>,
    /// 추천 구간 (시작, 끝, 까닭)
    suggest: Option<(f64, f64, String)>,
    start: String,
    end: String,
    /// 채보 시작 때 load 에 넘길 구간 (한 번 쓰고 비움)
    go: Option<(f64, f64)>,
}

/// 편곡 후보 줄: 같은 채보 결과(서버 한 번)로 깔끔하게·원곡 리듬·풍성하게를 만들어 앞 20초씩 들어 보고 고른다
struct Cands {
    /// 다시 만들 때 여는 음원 (링크는 받은 파일), 채보 방식, 구간
    src: String,
    mode: crate::audio::AudioMode,
    section: Option<(f64, f64)>,
    /// 지금 화면의 곡이 쓴 후보
    current: crate::audio_play::Style,
    /// 만든 후보 (Style::ALL 순서)
    built: [Option<(Song, ConvResult)>; 3],
    /// 만드는 중: (후보, 다 되면 할 일, 받을 곳)
    busy: Option<(crate::audio_play::Style, CandThen, Receiver<Result<(Song, ConvResult), String>>)>,
    err: String,
    /// 미리 듣는 후보와 멈출 때, 듣기 전 재생 위치
    playing: Option<(crate::audio_play::Style, Instant, f64)>,
}

#[derive(Clone, Copy, PartialEq)]
enum CandThen {
    Play,
    Choose,
}

fn style_idx(s: crate::audio_play::Style) -> usize {
    crate::audio_play::Style::ALL.iter().position(|x| *x == s).unwrap_or(1)
}

pub struct App {
    pal: Palette,
    saved: Saved,
    other: Other,
    /// 음원 파일 채보 방식 (설정 파일 audio_mode 에 기억)
    audio_mode: crate::audio::AudioMode,
    /// 음원 채보 뒤 AI 다듬기 (설정 audio_ai, 기본 끔)
    audio_ai: bool,
    default_saved: Saved,
    update_on_start: bool,
    song: Option<Song>,
    path: String,
    result: Option<ConvResult>,
    roles: Vec<String>,
    score_texts: Vec<String>,
    tab: usize,
    /// 듣기 범위: 0 이 악보(세 파트), 1~3 멜로디·화음1·화음2만, 4 합주 전체
    listen: usize,
    /// 합주에서 듣기에서 뺀 합주자 (비어 있으면 모두 듣는다)
    muted: std::collections::BTreeSet<i64>,
    warnings: String,
    status: String,
    file_label: String,
    tempo_label: String,
    load_note: String,
    loading: Option<Loading>,
    live_due: Option<Instant>,
    last_fingerprint: String,
    folded: bool,
    compact: Option<bool>,
    player: PianoPlayer,
    replay: bool,
    dialogs: Vec<Dialog>,
    /// 음원 곡을 열며 바꾼 설정의 원래 값 (품질, 격자, 볼륨 단계, 볼륨, 합주, 합주 나누기, 드럼)
    audio_restore: Option<(String, i64, i64, String, bool, String, bool, String)>,
    // 음원·유튜브 채보 창
    yt_open: bool,
    yt_url: String,
    /// 채보 창 안에 보여 줄 안내 (링크·파일 없이 시작을 눌렀을 때 등)
    yt_err: String,
    /// 트랙 배정 칸을 펼쳤는지
    tracks_open: bool,
    /// AI 에게 물을 때의 곡 경로와 MML (답이 올 때 다른 곡·다른 글이면 적용하지 않는다)
    ai_for: Option<(String, Vec<String>)>,
    /// 고품질 서버 남은 횟수 (채보 창을 열 때 새로 받음)
    quota: Option<crate::audio_server::Quota>,
    quota_rx: Option<Receiver<Result<crate::audio_server::Quota, String>>>,
    /// 남은 횟수를 마지막으로 물은 때 (실패하면 창이 열려 있는 동안 다시 묻기용)
    quota_at: Option<Instant>,
    /// 남은 횟수를 마지막으로 못 받은 까닭 (화면에 보여 줘서 '준비 중'과 구분)
    quota_err: Option<String>,
    audio_file: String,
    audio_section: SectionPick,
    /// 편곡 후보 줄 (서버 방식으로 채보한 곡만)
    cands: Option<Cands>,
    /// 마지막 음원 채보 요청: (방식, 구간, 그때 편곡 후보)
    audio_req: Option<(crate::audio::AudioMode, Option<(f64, f64)>, crate::audio_play::Style)>,
    /// 고른 편곡 후보 (설정 arrange_style, 기본 원곡 리듬)
    arrange_default: crate::audio_play::Style,
    // 직접 입력 창
    direct_open: bool,
    direct_saved: Vec<Vec<String>>,
    direct_status: String,
    // AI
    ai_entry: String,
    ai_label: String,
    ai_undo: Option<serde_json::Map<String, Value>>,
    /// AI 가 MML 을 고치기 전의 결과 글 (되돌리기)
    ai_undo_texts: Option<Vec<String>>,
    // 악보에서 고치기
    edit_sel: Option<EditSel>,
    /// 음을 넣을 파트, 길이(분음표), 점
    edit_part: usize,
    edit_len: i64,
    edit_dot: bool,
    /// 고치기 전의 결과 글들 (되돌리기)
    edit_undo: Vec<(usize, usize, String, String)>,
    edit_msg: String,
    /// 편집 도구·건반 보이기
    edit_tools: bool,
    /// 건반 가장 왼쪽 옥타브
    piano_oct: i64,
    /// MML 칸 글 커서 (장, 글자 위치)
    mml_cursor: Option<(usize, usize)>,
    /// MML 칸에서 칠할 글자 범위 (장, 시작, 끝)과 그리로 스크롤할지
    mml_mark: Option<(usize, usize, usize)>,
    mml_scroll: bool,
    /// 악보 보기를 고른 자리가 있는 줄로 넘길지
    sheet_jump: bool,
    /// 악보 밑 재생 줄·편집 도구가 차지한 높이 (지난 화면에서 잼)
    tools_h: f32,
    /// 첫 화면에서 창이 모니터보다 크면 줄였는지
    size_checked: bool,
    /// AI 가 MML 을 고치기 전의 결과 악보들 (장을 지우거나 붙였을 때 함께 되돌림)
    ai_undo_scores: Option<Vec<Score>>,
    /// 설정을 바꾼 뒤 새 MML 로 AI 에게 한 번 더 물을 명령 (설정과 MML 고침을 함께 할 때)
    ai_followup: Option<String>,
    /// 마지막으로 AI 에게 보낸 명령
    ai_last_cmd: String,
    ai_rx: Option<Receiver<Result<serde_json::Map<String, Value>, String>>>,
    // 업데이트
    update_rx: Option<(Receiver<updater::CheckResult>, bool)>,
    // 의견 보내기 창
    fb_open: bool,
    fb_kind: String,
    fb_text: String,
    fb_contact: String,
    fb_attach: bool,
    fb_status: String,
    fb_rx: Option<Receiver<Result<String, String>>>,
    /// 게시판 화면: 목록 / 글 보기 / 글쓰기
    fb_view: FbView,
    fb_nick: String,
    fb_list: Option<Vec<feedback::Post>>,
    fb_list_err: Option<feedback::ListError>,
    fb_list_rx: Option<Receiver<Result<Vec<feedback::Post>, feedback::ListError>>>,
    fb_notice: String,
    fb_new_replies: usize,
    // 공지사항 창
    nt_open: bool,
    nt_list: Option<Vec<notices::Notice>>,
    nt_err: Option<String>,
    nt_rx: Option<Receiver<Result<Vec<notices::Notice>, String>>>,
    /// 오른쪽에 보이는 공지 번호
    nt_sel: Option<u64>,
    /// 위쪽 버튼 빨간 점 (안 읽은 새 공지)
    nt_unread: bool,
    /// 이번에 창을 열기 전까지 본 번호 (목록에 '새' 표시)
    nt_seen_before: u64,
    /// 공지 댓글
    nt_c: NoticeComments,
    download: Option<Download>,
    // 그림
    icon_tex: Option<egui::TextureHandle>,
    icon_theme: String,
    calendar_tex: Option<egui::TextureHandle>,
    started: Instant,
    startup_checked: bool,
    pending_files: Vec<String>,
    shots: Option<Shots>,
    log_rx: Option<Receiver<String>>,
    // 악보 보기와 재생 위치
    sheet: Option<Sheet>,
    sheet_key: String,
    sheet_view: String,
    sheet_err: String,
    sheet_label: String,
    sheet_open: bool,
    sheet_follow: bool,
    /// 악보 보기를 프로그램 오른쪽에 따로 띄운 창으로
    sheet_window: bool,
    /// 따로 띄운 창의 처음 위치 (띄울 때 한 번 정한다)
    sheet_win_pos: Option<egui::Pos2>,
    /// 따로 띄운 창의 처음 크기
    sheet_win_size: egui::Vec2,
    /// 여러 합주자를 함께 볼 때 합주자마다 큰보표를 따로 그린다
    sheet_split: bool,
    sheet_line: Option<usize>,
    /// 악보 보기에서 보고 있는 쪽
    sheet_page: usize,
    /// 멈춰 있을 때 다음 재생을 시작할 위치 (밀리초)
    seek_ms: f64,
    /// 재생 위치 바를 끄는 중인 위치
    seek_drag: Option<f64>,
    was_playing: bool,
    last_pos: f64,
    /// 재생기가 마지막으로 알려 준 위치와 그때 시각 (재생기는 음이 나올 때만 위치를 바꾸므로 그 사이를 시계로 메운다)
    pos_base: (f64, Instant),
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, files: Vec<String>) -> App {
        theme::install_fonts(&cc.egui_ctx);
        let saved = Saved::restore();
        let pal = theme::palette(&saved.color_theme);
        theme::apply(&cc.egui_ctx, &pal);
        let shots = std::env::var_os("MABIMML_SHOTS").map(|d| Shots {
            dir: PathBuf::from(d),
            song: std::env::var("MABIMML_SHOT_SONG").ok(),
            big: std::env::var("MABIMML_SHOT_BIG").ok(),
            step: 0,
            wait_until: Instant::now() + Duration::from_millis(1500),
            pending: None,
        });
        let mut app = App {
            pal,
            default_saved: Saved::default(),
            saved,
            other: Other::default(),
            audio_mode: crate::audio::AudioMode::from_key(config::load().get("audio_mode").and_then(|v| v.as_str()).unwrap_or("auto")),
            audio_ai: config::load().get("audio_ai").and_then(|v| v.as_bool()).unwrap_or(false),
            update_on_start: updater::auto_check_enabled(&config::load()),
            song: None,
            path: String::new(),
            result: None,
            roles: vec![],
            score_texts: vec![],
            tab: 0,
            listen: 0,
            muted: Default::default(),
            warnings: String::new(),
            status: String::new(),
            file_label: FILE_HINT.into(),
            tempo_label: String::new(),
            load_note: String::new(),
            loading: None,
            live_due: None,
            last_fingerprint: String::new(),
            folded: false,
            compact: None,
            player: PianoPlayer::new(),
            replay: false,
            dialogs: vec![],
            audio_restore: None,
            yt_open: false,
            yt_url: String::new(),
            yt_err: String::new(),
            tracks_open: false,
            ai_for: None,
            quota: None,
            quota_rx: None,
            quota_at: None,
            quota_err: None,
            audio_file: String::new(),
            audio_section: SectionPick::default(),
            cands: None,
            audio_req: None,
            arrange_default: crate::audio_play::Style::from_key(config::load().get("arrange_style").and_then(|v| v.as_str()).unwrap_or("groove")).unwrap_or(crate::audio_play::Style::Groove),
            direct_open: false,
            direct_saved: vec![vec![String::new()], vec![String::new()], vec![String::new()]],
            direct_status: String::new(),
            ai_entry: String::new(),
            ai_label: String::new(),
            ai_undo: None,
            ai_undo_texts: None,
            edit_sel: None,
            edit_part: 0,
            edit_len: 8,
            edit_dot: false,
            edit_undo: vec![],
            edit_msg: String::new(),
            edit_tools: false,
            piano_oct: 3,
            mml_cursor: None,
            mml_mark: None,
            mml_scroll: false,
            sheet_jump: false,
            tools_h: 0.0,
            size_checked: false,
            ai_undo_scores: None,
            ai_followup: None,
            ai_last_cmd: String::new(),
            ai_rx: None,
            update_rx: None,
            fb_open: false,
            fb_kind: feedback::KINDS[0].1.to_string(),
            fb_text: String::new(),
            fb_contact: config::load().get(feedback::CFG_CONTACT).and_then(|v| v.as_str()).unwrap_or("").to_string(),
            fb_attach: false,
            fb_status: String::new(),
            fb_rx: None,
            fb_view: FbView::List,
            fb_nick: config::load().get(feedback::CFG_NICK).and_then(|v| v.as_str()).unwrap_or("").to_string(),
            fb_list: None,
            fb_list_err: None,
            fb_list_rx: None,
            fb_notice: String::new(),
            fb_new_replies: 0,
            nt_open: false,
            nt_list: None,
            nt_err: None,
            nt_rx: None,
            nt_sel: None,
            nt_unread: false,
            nt_seen_before: 0,
            nt_c: NoticeComments::default(),
            download: None,
            icon_tex: None,
            icon_theme: String::new(),
            calendar_tex: None,
            started: Instant::now(),
            startup_checked: shots.is_some(),
            pending_files: files,
            shots,
            log_rx: None,
            sheet: None,
            sheet_key: String::new(),
            sheet_view: String::new(),
            sheet_err: String::new(),
            sheet_label: String::new(),
            sheet_open: true,
            sheet_follow: true,
            sheet_window: false,
            sheet_win_pos: None,
            sheet_win_size: egui::vec2(1200.0, 900.0),
            sheet_split: true,
            sheet_line: None,
            sheet_page: 0,
            seek_ms: 0.0,
            seek_drag: None,
            was_playing: false,
            last_pos: 0.0,
            pos_base: (-1.0, Instant::now()),
        };
        app.last_fingerprint = app.fingerprint();
        // 악보 보기를 따로 띄운 창으로 시작 (설정에 기억. 시험용 화면 찍기는 기본으로 붙여서)
        app.fb_open = std::env::var_os("MABIMML_SHOT_FEEDBACK").is_some();
        // 글을 쓴 적 있는 PC 면 켤 때 한 번 답변이 왔는지 본다 (시험용 화면 찍기 때는 묻지 않음)
        if feedback::has_client_id() && std::env::var_os("MABIMML_SHOTS").is_none() {
            app.load_board();
        }
        // 공지는 켤 때 뒤에서 한 번 받아 온다 (실패해도 다른 기능엔 영향 없음, 시험용 화면 찍기 때는 공지 시험일 때만)
        if std::env::var_os("MABIMML_SHOTS").is_none() || std::env::var_os("MABIMML_SHOT_NOTICES").is_some() {
            app.load_notices();
        }
        crate::audio_play::set_style(app.arrange_default);
        app.sheet_window = app.saved.sheet_window && (std::env::var_os("MABIMML_SHOTS").is_none() || std::env::var_os("MABIMML_SHOT_SHEETWIN").is_some());
        app
    }

    // ---------- 설정 ----------
    fn convert_options(&self) -> Options {
        let roles: BTreeMap<usize, String> =
            self.roles.iter().enumerate().map(|(i, r)| (i, lookup(&ROLE_LABELS, r).to_string())).collect();
        let o = &self.other;
        let s = &self.saved;
        Options {
            rank: o.rank.clone(),
            no_song: o.no_song,
            grid: o.grid,
            triplet: lookup(&TRIPLET_LABELS, &o.triplet).into(),
            volume_mode: lookup(&VOLUME_LABELS, &o.volume).into(),
            fixed_volume: o.fixed_vol.clamp(1, 15),
            tempo_all_parts: o.tempo_all,
            fit: lookup(&FIT_LABELS, &o.fit).into(),
            transpose: o.transpose,
            tempo_scale: o.speed.clamp(10, 400) as f64 / 100.0,
            fixed_tempo: o.fixed_bpm.clamp(0, 255),
            cut_start_sec: o.cut_start.max(0) as f64,
            drop_players: if s.ensemble { o.drop_players.clone() } else { vec![] },
            cut_end_sec: o.cut_end.max(0) as f64,
            volume_threshold: o.vol_step.clamp(1, 15),
            auto_detail: o.quality == QUALITY_AUTO,
            instrument: s.instrument.clone(),
            low_limit: s.low_limit,
            fill_gaps: lookup(&GAP_LABELS, &s.gap_mode).into(),
            align_start: s.align,
            part_volume: s.part_vol.map(|v| v.clamp(-7, 7)),
            ensemble_fix: s.ensemble_fix,
            v0_tempo: s.v0_tempo,
            sustain: lookup(&SUSTAIN_LABELS, &s.sustain).into(),
            split_players: s.split_players,
            players: if s.ensemble { s.players.parse().unwrap_or(0) } else { 1 },
            // (원곡 악기별에서도 합주자 수를 쓴다: 자동이면 필요한 만큼, 숫자면 그 인원에 맞춰 압축)
            by_instrument: s.ensemble && s.ensemble_by == ENSEMBLE_BY[1],
            ensemble: s.ensemble,
            player_instruments: if s.ensemble { s.player_insts.clone() } else { vec![] },
            auto_drums: s.ensemble && s.auto_drums,
            auto_bass: s.ensemble && s.auto_bass,
            drum_style: s.drum_style.clone(),
            drum_compact: s.drum_compact,
            drum_merge: s.drum_merge,
            drum_merge_rest: s.drum_merge_rest,
            flats: s.compact,
            n_numbers: s.compact,
            keep_original: s.keep_original,
            jabchiel: s.jabchiel,
            volume_boost: s.volume_boost,
            roles: Some(roles),
            include_drums: s.drums,
            ..Default::default()
        }
    }

    /// 변환에 쓰는 설정만 (소리·테마·악보 창 같은 화면 설정은 바꿔도 다시 변환하지 않아 고친 MML 이 남는다)
    fn fingerprint(&self) -> String {
        let s = Saved { preview_sound: String::new(), color_theme: String::new(), sheet_window: false, ..self.saved.clone() };
        format!("{:?}|{:?}|{:?}", self.other, s, self.roles).replace(&format!("re_ocr: {}", self.other.re_ocr), "")
            .replace(&format!("play_all: {}", self.other.play_all), "")
    }

    fn save_settings(&self) {
        let mut cfg = config::load();
        cfg.insert("settings".into(), self.saved.to_json());
        cfg.insert("settings_version".into(), json!(SETTINGS_VERSION));
        config::save(&cfg);
    }

    fn quality_chosen(&mut self) {
        let name = self.other.quality.clone();
        for (label, grid, step) in QUALITY_PRESETS {
            if label == name {
                self.other.grid = grid;
                self.other.vol_step = step;
            }
        }
    }

    fn detail_changed(&mut self) {
        if self.other.quality == QUALITY_AUTO {
            return;
        }
        let now = (self.other.grid, self.other.vol_step);
        let name = QUALITY_PRESETS.iter().find(|q| (q.1, q.2) == now).map(|q| q.0).unwrap_or(QUALITY_CUSTOM);
        self.other.quality = name.into();
    }

    fn nudge_pitch(&mut self, delta: Option<i64>) {
        self.replay = self.player.is_playing();
        self.other.transpose = match delta {
            None => 0,
            Some(d) => (self.other.transpose + d).clamp(-48, 48),
        };
    }

    fn pitch_text(&self) -> String {
        let v = self.other.transpose;
        let sign = if v < 0 { "-" } else { "+" };
        let (oct, semi) = (v.abs() / 12, v.abs() % 12);
        let mut w = Vec::new();
        if oct > 0 {
            w.push(format!("{}{}옥타브", sign, oct));
        }
        if semi > 0 {
            w.push(format!("{}{}반음", sign, semi));
        }
        w.join(" ")
    }

    // ---------- 불러오기 ----------
    fn open_file(&mut self) {
        let picked = rfd::FileDialog::new()
            .set_title("변환할 파일 선택")
            .add_filter("MIDI / MusicXML / 악보 PDF / MML / 음원", &["mid", "midi", "musicxml", "xml", "mxl", "pdf", "png", "jpg", "jpeg", "tif", "tiff", "bmp", "txt", "mml", "mp3", "m4a", "aac", "mp4", "wav", "flac", "ogg", "oga"])
            .add_filter("음원 (mp3·m4a·wav·flac·ogg)", &["mp3", "m4a", "aac", "mp4", "wav", "flac", "ogg", "oga"])
            .add_filter("모든 파일", &["*"])
            .pick_file();
        if let Some(p) = picked {
            self.open_path(&p.to_string_lossy());
        }
    }

    fn dropped(&mut self, files: Vec<String>) {
        let usable: Vec<&String> = files
            .iter()
            .filter(|f| {
                let e = crate::omr::ext_of(f);
                OPEN_EXTS.contains(&e.as_str()) || e == ".mml" || crate::audio::is_audio_ext(&e)
            })
            .collect();
        if usable.is_empty() {
            self.info("안내", "MIDI, MusicXML(.mxl), 악보 PDF/이미지, MML 텍스트, 음원(mp3·m4a·wav 등) 파일만 열 수 있습니다");
            return;
        }
        let first = usable[0].clone();
        self.load_note = if files.len() > 1 { format!("한 번에 한 파일만 엽니다: {}", base_name(&first)) } else { String::new() };
        self.open_path(&first);
    }

    /// 파일 열기·끌어다 놓기: 음원이면 채보 방식을 고르는 창으로, 나머지는 바로 읽기
    fn open_path(&mut self, path: &str) {
        if crate::audio::is_audio_ext(&crate::omr::ext_of(path)) {
            self.audio_file = path.to_string();
            self.yt_url.clear();
            self.yt_open = true;
            // 파일 열기·끌어 놓기로 창이 열려도 남은 횟수를 받는다 (예전엔 버튼으로 열 때만 받아 '고속 (준비 중)'으로 남음)
            self.start_quota();
        } else {
            self.load(path);
        }
    }

    fn load(&mut self, path: &str) {
        if self.loading.is_some() {
            self.status = "아직 불러오는 중입니다. 끝난 뒤 다시 여세요".into();
            return;
        }
        self.other.transpose = 0;
        self.new_song_reset(path);
        self.file_label = format!("{} 읽는 중…", base_name(path));
        self.status.clear();
        let re_ocr = self.other.re_ocr;
        let omr_new = will_recognize(path, true, re_ocr);
        let is_audio = crate::audio::is_audio_ext(&crate::omr::ext_of(path)) || crate::audio_yt::is_link(path);
        let audio_mode = self.audio_mode;
        let audio_ai = self.audio_ai;
        let audio_section = self.audio_section.go.take();
        self.cands = None;
        self.audio_req = if is_audio { Some((audio_mode, audio_section, crate::audio_play::style())) } else { None };
        let prog = if is_audio {
            Progress::new(&["음원 채보 중", "MML 만드는 중"], Some(&[90.0, 10.0]))
        } else if omr_new {
            Progress::new(&["PDF 인식 중", "악보 읽는 중", "MML 만드는 중"], Some(&[90.0, 4.0, 6.0]))
        } else {
            Progress::new(&["파일 읽는 중", "MML 만드는 중"], Some(&[25.0, 75.0]))
        };
        let (tx, rx) = channel();
        let (ltx, lrx) = channel::<String>();
        self.log_rx = Some(lrx);
        let p2 = prog.clone();
        let path2 = path.to_string();
        std::thread::spawn(move || {
            let started = Instant::now();
            let ltx = Mutex::new(ltx);
            let log = move |m: &str| {
                let _ = ltx.lock().unwrap().send(m.to_string());
            };
            let opts = LoadOpts { re_ocr, audio_mode, audio_ai, audio_section, progress: Some(p2.clone()), log: Some(&log), ..Default::default() };
            // 채보 중 패닉이 나도 창이 '읽는 중'에 멈추지 않게
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| load_song(&path2, &opts)))
                .unwrap_or_else(|_| Err(ConvError::Msg("읽는 중 내부 오류가 났습니다. 이 파일을 피드백으로 보내 주시면 고칠게요".into())));
            let msg = match r {
                Ok(song) => {
                    if p2.is_cancelled() {
                        LoadMsg::Cancelled
                    } else {
                        if !omr_new && !is_audio {
                            remember_read_speed(&path2, started.elapsed().as_secs_f64());
                        }
                        LoadMsg::Loaded(song)
                    }
                }
                Err(ConvError::Cancelled) => LoadMsg::Cancelled,
                Err(e) => {
                    if p2.is_cancelled() { LoadMsg::Cancelled } else { LoadMsg::Failed(e.to_string()) }
                }
            };
            let _ = tx.send(msg);
        });
        self.loading = Some(Loading { path: path.to_string(), progress: prog, rx, started: Instant::now(), song: None, from_omr_new: omr_new });
    }

    fn poll_loading(&mut self) {
        if let Some(lrx) = &self.log_rx {
            while let Ok(m) = lrx.try_recv() {
                self.status = m;
            }
        }
        let msg = match &self.loading {
            Some(l) => match l.rx.try_recv() {
                Ok(m) => m,
                Err(_) => return,
            },
            None => return,
        };
        match msg {
            LoadMsg::Cancelled => {
                let path = self.loading.take().unwrap().path;
                self.file_label = format!("{} (불러오기 취소함)", base_name(&path));
                self.status = "불러오기를 취소했습니다".into();
            }
            LoadMsg::Failed(e) => {
                let path = self.loading.take().unwrap().path;
                // 링크로 받은 곡이 6분을 넘어 서버가 거절: 받은 파일로 채보 창을 다시 열어 구간을 고르게
                if self.audio_mode.uses_server() && crate::audio_auto::is_too_long(&e) {
                    if let Some(f) = crate::audio_yt::last_download(&path) {
                        self.audio_file = f.to_string_lossy().into_owned();
                        self.yt_url.clear();
                        self.yt_err = "받은 곡이 6분을 넘어요. 채보할 구간을 고른 뒤 다시 시작해 주세요".into();
                        self.yt_open = true;
                        self.file_label = format!("{} (구간 고르기)", base_name(&path));
                        self.status.clear();
                        return;
                    }
                }
                self.file_label = format!("{} (읽기 실패)", base_name(&path));
                self.status.clear();
                self.error("파일 읽기 실패", &e);
            }
            LoadMsg::Loaded(song) => {
                let mut path = self.loading.as_ref().unwrap().path.clone();
                // 유튜브 링크는 받은 파일 이름(영상 제목)으로 보여 주고 저장 이름에 씀
                if let Some(f) = crate::audio_yt::last_download(&path) {
                    path = f.to_string_lossy().into_owned();
                    if let Some(l) = self.loading.as_mut() {
                        l.path = path.clone();
                    }
                }
                self.show_song(&path, song.clone());
                self.apply_audio_defaults(&path);
                self.start_cands(&path);
                // MML 만들기도 백그라운드에서 (큰 MIDI 는 오래 걸릴 수 있음)
                let opts = self.convert_options();
                let l = self.loading.as_mut().unwrap();
                let notes: usize = song.tracks.iter().map(|t| t.notes.len()).sum();
                let per_k = config::load().get(CFG_CONVERT_SPEED).and_then(|v| v.as_f64()).filter(|v| *v > 0.0).unwrap_or(DEFAULT_CONVERT_SEC_PER_K_NOTES);
                let last = l.progress.stages.len() - 1;
                l.progress.stage(last, Some((notes as f64 / 1000.0 * per_k).max(0.5)), &format!("음표 {}개", group_thousands(notes)));
                l.song = Some(song.clone());
                let (tx, rx) = channel();
                l.rx = rx;
                let p2 = l.progress.clone();
                std::thread::spawn(move || {
                    crate::convert::set_thread_progress(Some(p2.clone()));
                    let started = Instant::now();
                    let r = convert_song(&song, &opts);
                    crate::convert::set_thread_progress(None);
                    let _ = tx.send(match r {
                        Ok(res) => {
                            remember_convert_speed(notes, started.elapsed().as_secs_f64());
                            LoadMsg::Converted(Box::new(res))
                        }
                        Err(e) => LoadMsg::Failed(format!("변환 실패: {}", e)),
                    });
                });
            }
            LoadMsg::Converted(res) => {
                let l = self.loading.take().unwrap();
                if l.progress.is_cancelled() {
                    self.status = "MML 만들기를 취소했습니다. 설정을 바꾸거나 '변환'을 누르면 다시 만듭니다".into();
                    return;
                }
                if let (Some(c), Some(song)) = (self.cands.as_mut(), self.song.as_ref()) {
                    let i = style_idx(c.current);
                    if c.built[i].is_none() {
                        c.built[i] = Some((song.clone(), (*res).clone()));
                    }
                }
                self.show_result(*res);
                self.after_convert_notes();
                if let Some(song) = &self.song {
                    if !song.omr_files.is_empty() && !song.omr_reused && l.from_omr_new {
                        let files = song.omr_files.join("\n");
                        self.info(
                            "악보 인식 완료",
                            &format!("인식된 악보를 저장했습니다:\n{}\n\n악보 인식은 틀리는 음이 있을 수 있습니다. 미리듣기로 확인하고, 틀린 곳은 MuseScore 등에서 이 파일을 고친 뒤 다시 열어 변환하세요.", files),
                        );
                    }
                }
                let _ = l.started;
            }
        }
    }

    /// 새 곡을 열 때: 앞 곡에서 켠 합주(합주자·드럼·합주자별 악기)는 이어지지 않게 끈다
    fn new_song_reset(&mut self, path: &str) {
        if self.path != path {
            self.muted.clear();
            self.other.cut_start = 0;
            self.other.cut_end = 0;
            self.other.drop_players.clear();
        }
        if self.path != path && (self.saved.ensemble || self.saved.auto_drums || self.saved.auto_bass || !self.saved.player_insts.is_empty()) {
            self.saved.ensemble = false;
            self.saved.auto_drums = false;
            self.saved.auto_bass = false;
            self.saved.player_insts.clear();
            self.save_settings();
            self.load_note = "새 곡이라 합주는 꺼 두었습니다. 필요하면 왼쪽 '합주'에서 켜세요".into();
        }
    }

    fn after_convert_notes(&mut self) {
        if self.song.as_ref().map(|s| s.omr_reused).unwrap_or(false) {
            self.status += " · 기존 인식 결과 사용 (새로 하려면 설정 ▼에서 'PDF 다시 인식'을 켜고 파일을 다시 여세요)";
        }
        if !self.load_note.is_empty() {
            self.status = format!("{} · {}", self.status, self.load_note);
            self.load_note.clear();
        }
    }

    /// 곡을 받아 트랙 목록을 만든다 (변환은 따로)
    fn show_song(&mut self, path: &str, song: Song) {
        let omr = !song.omr_files.is_empty();
        if omr && !song.omr_reused {
            self.other.re_ocr = false;
        }
        self.file_label = format!(
            "{}{}",
            base_name(path),
            if song.omr_reused { "  (기존 인식 결과 사용)" } else if omr { "  (악보 인식 완료)" } else { "" }
        );
        self.path = path.to_string();
        if self.player.is_playing() {
            self.player.stop();
        }
        self.result = None;
        self.score_texts.clear();
        self.warnings.clear();
        self.edit_sel = None;
        self.edit_undo.clear();
        self.mml_mark = None;
        self.ai_undo_texts = None;
        self.ai_undo_scores = None;
        self.roles = song.tracks.iter().map(|t| if t.notes.is_empty() { "제외".into() } else { "자동".into() }).collect();
        self.song = Some(song);
        self.status.clear();
        self.last_fingerprint = self.fingerprint();
    }

    /// 붙여넣기·직접 입력: 바로 변환
    fn loaded_now(&mut self, path: &str, song: Song) {
        self.show_song(path, song);
        self.convert(false);
        self.after_convert_notes();
    }

    fn paste_mobile(&mut self) {
        let text = arboard::Clipboard::new().and_then(|mut c| c.get_text()).unwrap_or_default();
        self.paste_text(&text);
    }

    fn paste_text(&mut self, text: &str) {
        if self.loading.is_some() {
            self.info("안내", "파일을 불러오는 중이에요. 끝난 뒤 다시 붙여 넣어 주세요");
            return;
        }
        if !is_mml_text(text) {
            self.info("안내", "클립보드에 MML이 없습니다. MML을 복사한 뒤 눌러 주세요");
            return;
        }
        match read_mobile_mml(text) {
            Ok(song) => {
                self.other.transpose = 0;
                self.path.clear(); // 같은 이름이라도 새로 붙여넣은 곡: 자르기·뺀 합주자·합주를 비운다
                self.new_song_reset("붙여넣은MML.txt");
                self.loaded_now("붙여넣은MML.txt", song);
            }
            Err(e) => self.error("MML 읽기 실패", &e.to_string()),
        }
    }

    fn reset_all(&mut self) {
        self.player.stop();
        self.seek_ms = 0.0;
        self.was_playing = false;
        self.song = None;
        self.result = None;
        self.roles.clear();
        self.score_texts.clear();
        self.warnings.clear();
        let theme_name = self.saved.color_theme.clone();
        self.saved = Saved { color_theme: theme_name, ..self.default_saved.clone() };
        self.save_settings();
        self.other = Other::default();
        self.live_due = None;
        self.direct_saved = vec![vec![String::new()], vec![String::new()], vec![String::new()]];
        self.direct_status.clear();
        self.ai_entry.clear();
        self.ai_undo = None;
        self.ai_undo_texts = None;
        self.ai_label.clear();
        self.path.clear();
        self.file_label = FILE_HINT.into();
        self.tempo_label.clear();
        self.status = "초기화했습니다".into();
        self.last_fingerprint = self.fingerprint();
    }

    fn pick_audiveris(&mut self) {
        let cur = crate::omr::find_audiveris_quick();
        let mut d = rfd::FileDialog::new()
            .set_title("Audiveris 실행 파일 선택 (보통 C:\\Program Files\\Audiveris\\Audiveris.exe)")
            .add_filter("실행 파일", &["exe", "bat", "cmd"])
            .add_filter("모든 파일", &["*"]);
        if let Some(c) = cur.as_ref().and_then(|c| Path::new(c).parent().map(|p| p.to_path_buf())) {
            d = d.set_directory(c);
        }
        if let Some(p) = d.pick_file() {
            set_audiveris_path(&p.to_string_lossy());
            self.status = "Audiveris 위치를 저장했습니다".into();
        }
    }

    // ---------- 변환 ----------
    fn convert(&mut self, live: bool) {
        let song = match &self.song {
            Some(s) => s.clone(),
            None => {
                self.info("안내", "먼저 파일을 여세요");
                return;
            }
        };
        if self.loading.is_some() {
            self.status = "아직 불러오는 중입니다".into();
            return;
        }
        match convert_song(&song, &self.convert_options()) {
            Ok(r) => self.show_result(r),
            Err(e) => {
                if live {
                    self.status = "설정값을 확인하세요".into();
                } else {
                    self.error("변환 실패", &e.to_string());
                }
            }
        }
    }

    fn show_result(&mut self, res: ConvResult) {
        let stopped = self.player.is_playing();
        if stopped {
            if let Some(ms) = self.player.position_ms() {
                self.seek_ms = ms as f64;
            }
            self.was_playing = false;
            self.player.stop();
        }
        self.score_texts = res.scores.iter().map(|s| s.clipboard()).collect();
        self.tab = self.tab.min(res.scores.len().saturating_sub(1));
        // 새 결과: 악보에서 고친 자리·되돌리기는 지난 결과 것이므로 비운다
        self.edit_sel = None;
        self.edit_undo.clear();
        self.mml_cursor = None;
        self.mml_mark = None;
        self.ai_undo_texts = None;
        self.ai_undo_scores = None;
        let bpms: Vec<i64> = res.tempos.iter().map(|t| t.1).collect();
        if let (Some(lo), Some(hi)) = (bpms.iter().min(), bpms.iter().max()) {
            self.tempo_label = if lo != hi { format!("결과 템포: {}~{} BPM", lo, hi) } else { format!("결과 템포: {} BPM", lo) };
        }
        self.warnings = res.warnings.iter().map(|w| format!("• {}", w)).collect::<Vec<_>>().join("\n");
        let replay = self.replay && stopped;
        self.replay = false;
        self.status = format!("악보 {}장 생성{}", res.scores.len(), if stopped { " · 설정이 바뀌어 재생을 멈췄습니다" } else { "" });
        self.result = Some(res);
        self.last_fingerprint = self.fingerprint();
        if replay {
            self.toggle_play();
        }
        // AI 가 설정을 바꾼 뒤 MML 도 고치기로 했으면 새 MML 로 이어서 묻는다
        if let Some(cmd) = self.ai_followup.take() {
            self.ai_run_cmd(&cmd);
        }
    }

    /// 결과창의 글자를 읽어 악보로 만든다. 직접 고쳤으면 고친 내용을 쓴다.
    fn tab_score(&self, i: usize) -> Result<Score, String> {
        let res = self.result.as_ref().ok_or("먼저 파일을 여세요")?;
        let original = &res.scores[i];
        let text = self.score_texts[i].trim().to_string();
        if text == original.clipboard() {
            return Ok(Score { src: i, ..original.clone() });
        }
        let mut parts = split_clipboard(&text);
        if parts.len() > 3 {
            return Err(format!("악보 {}: 파트는 3개까지만 쓸 수 있습니다", i + 1));
        }
        while parts.len() < 3 {
            parts.push(String::new());
        }
        let mut end = 0.0f64;
        for p in &parts {
            let e = parse_part(p).map_err(|e| format!("악보 {}의 MML을 읽지 못했습니다: {}", i + 1, e))?.2;
            end = end.max(e);
        }
        Ok(Score {
            parts,
            start: original.start,
            end: original.start + end.trunc(),
            player: original.player,
            only: None,
            instrument: original.instrument.clone(),
            orig_player: original.orig_player,
            src: i,
        })
    }

    /// 합주 결과인지 (합주자 번호가 붙은 악보)
    fn is_ensemble(&self) -> bool {
        self.result.as_ref().map(|r| !r.players().is_empty()).unwrap_or(false)
    }

    fn listen_names(&self) -> Vec<String> {
        let mut v: Vec<String> = vec!["세 파트 모두".into()];
        v.extend(PART_NAMES.iter().map(|n| format!("{}만", n)));
        v
    }

    /// 듣기에 넣은 합주자들 (합주가 아니면 빈 목록)
    fn heard_players(&self) -> Vec<i64> {
        let all = self.result.as_ref().map(|r| r.players()).unwrap_or_default();
        all.into_iter().filter(|p| !self.muted.contains(p)).collect()
    }

    /// 지금 보고 있는 합주자 한 명만 듣는가 (그러면 장 단위로 듣는다)
    fn hearing_one(&self) -> bool {
        let heard = self.heard_players();
        let who = self.result.as_ref().and_then(|r| r.scores.get(self.tab)).map(|s| s.player).unwrap_or(0);
        !self.is_ensemble() || (heard.len() == 1 && heard[0] == who)
    }

    fn preview_scores(&self) -> Result<(Vec<Score>, String, String), String> {
        let count = self.score_texts.len();
        let res = self.result.as_ref().ok_or("먼저 파일을 여세요")?;
        let ensemble = self.is_ensemble();
        let listen = self.listen;
        let cur = self.tab.min(count.saturating_sub(1));
        let who = res.scores.get(cur).map(|s| s.player).unwrap_or(0);
        let only = if (1..=3).contains(&listen) { Some(listen - 1) } else { None };
        let part_tag = only.map(|k| format!(" {}", PART_NAMES[k])).unwrap_or_default();
        let player_tag = if ensemble { format!("합주자 {} ", who) } else { String::new() };
        let together = ensemble && !self.hearing_one();
        let heard = self.heard_players();
        if together && heard.is_empty() {
            return Err("들을 합주자를 하나 이상 고르세요 (악보 보기 위 '듣기')".into());
        }
        if together || (count > 1 && self.other.play_all) {
            // 여러 합주자: 고른 사람마다 처음부터 겹쳐 놓는다. 한 사람 전체: 그 사람 악보를 이어 붙인다
            let mut scores = Vec::new();
            let (mut pos, mut player) = (0.0, i64::MIN);
            for i in 0..count {
                let s = self.tab_score(i)?;
                if if together { !heard.contains(&s.player) } else { s.player != who } {
                    continue;
                }
                if s.player != player {
                    pos = 0.0;
                    player = s.player;
                }
                let length = s.end - s.start;
                scores.push(Score { start: pos, end: pos + length, only, ..s });
                pos += length;
            }
            if together {
                let all = res.players().len() == heard.len();
                let names = heard.iter().map(|p| p.to_string()).collect::<Vec<_>>().join("·");
                let label = if all { format!("합주 전체{}", part_tag) } else { format!("합주자 {} 함께{}", names, part_tag) };
                let tail = if all { "_합주전체".to_string() } else { format!("_합주자{}", heard.iter().map(|p| p.to_string()).collect::<Vec<_>>().join("_")) };
                return Ok((scores, label, format!("{}{}", tail, part_tag.replace(' ', "_"))));
            }
            let tail = if ensemble { format!("_합주자{}", who) } else { "_전체".into() };
            return Ok((scores, format!("{}전체 악보{}", player_tag, part_tag), format!("{}{}", tail, part_tag.replace(' ', "_"))));
        }
        let i = cur;
        let s = self.tab_score(i)?;
        let len = s.end - s.start;
        let (k, n) = res.sheet_number(i);
        let mut tail = if count > 1 { format!("_악보{:02}", i + 1) } else { String::new() };
        tail += &part_tag.replace(' ', "_");
        let name = if n > 1 { format!("{}악보 {}{}", player_tag, k, part_tag) } else { format!("{}악보{}", player_tag, part_tag) };
        Ok((vec![Score { start: 0.0, end: len, only, ..s }], name, tail))
    }

    fn preview_prog(&self) -> i64 {
        let per_player = self.result.as_ref().map(|r| r.scores.iter().any(|s| !s.instrument.is_empty())).unwrap_or(false);
        if self.saved.preview_sound != PREVIEW_SOUNDS[0] {
            0
        } else if per_player {
            -1 // 합주자마다 그 연주 악기 소리로
        } else {
            preview_program(&self.saved.instrument)
        }
    }

    /// 합주자 이름 (악기별 합주면 악기도)
    fn player_name(&self, pl: i64) -> String {
        let inst = self
            .result
            .as_ref()
            .and_then(|r| r.scores.iter().find(|s| s.player == pl))
            .map(|s| s.instrument.clone())
            .unwrap_or_default();
        if inst.is_empty() { format!("합주자 {}", pl) } else { format!("합주자 {} · {}", pl, inst) }
    }

    fn toggle_play(&mut self) {
        if self.player.is_playing() {
            self.player.stop();
            return;
        }
        if self.result.is_none() {
            self.info("안내", "먼저 파일을 여세요");
            return;
        }
        let (scores, label, _) = match self.preview_scores() {
            Ok(x) => x,
            Err(e) => {
                self.status = e;
                return;
            }
        };
        let shift = self.result.as_ref().unwrap().sound_shift;
        self.refresh_sheet();
        let total = self.sheet.as_ref().map(|s| s.total_ms()).unwrap_or(0.0);
        if self.seek_ms >= total - 100.0 {
            self.seek_ms = 0.0;
        }
        let from = self.seek_ms.max(0.0) as u64;
        match self.player.play_from(&scores, shift, self.preview_prog(), from) {
            Ok(skipped) => {
                self.last_pos = from as f64;
                self.pos_base = (from as f64, Instant::now());
                self.was_playing = true;
                self.sheet_line = None;
                self.status = format!("{} 재생 중{}", label, if skipped > 0 { format!(" · 범위 밖 음 {}개는 건너뜀", skipped) } else { String::new() });
            }
            Err(e) => self.error("재생 실패", &e.to_string()),
        }
    }

    // ---------- 악보 보기와 재생 위치 ----------

    /// 결과창의 글자가 바뀌었으면 악보를 다시 만든다 (고친 MML이 바로 보인다).
    fn refresh_sheet(&mut self) {
        if self.result.is_none() || self.score_texts.is_empty() {
            if self.sheet.is_some() {
                self.sheet = None;
                self.sheet_key.clear();
                self.sheet_err.clear();
            }
            return;
        }
        let together = !self.hearing_one();
        let all = (self.score_texts.len() > 1 && self.other.play_all) || together;
        let who = self.result.as_ref().and_then(|r| r.scores.get(self.tab)).map(|s| s.player).unwrap_or(0);
        let split = together && self.sheet_split;
        let view = format!(
            "{}|{}|{}|{}|{:?}",
            self.path,
            all,
            if together { 0 } else if all { who as usize } else { self.tab },
            self.listen,
            if together { self.heard_players() } else { vec![] }
        );
        let view = format!("{}|{}", view, split);
        let key = format!("{}|{}", view, self.score_texts.join("\u{1}"));
        if key == self.sheet_key {
            return;
        }
        self.sheet_key = key;
        if view != self.sheet_view {
            self.sheet_view = view;
            self.sheet_line = None;
            self.sheet_page = 0; // 다른 악보를 보면 첫 쪽부터
            if !self.player.is_playing() {
                self.seek_ms = 0.0;
            }
        }
        let bar = self
            .song
            .as_ref()
            .and_then(|s| s.timesigs.first())
            .map(|&(_, num, den)| if num > 0 && den > 0 { 384.0 * num as f64 / den as f64 } else { 384.0 })
            .unwrap_or(384.0);
        match self.preview_scores() {
            Ok((scores, label, _)) => {
                // 여러 장을 이어 볼 때 장 경계에 '악보 k'를 적는다 (합주는 모두 같은 마디에서 잘리므로 첫 합주자 기준)
                let first_player = scores.first().map(|s| s.player).unwrap_or(0);
                let mut k = 0;
                let names: Vec<String> = scores
                    .iter()
                    .map(|s| {
                        if all && s.player == first_player {
                            k += 1;
                            format!("악보 {}", k)
                        } else {
                            String::new()
                        }
                    })
                    .collect();
                let starts: Vec<(f64, String)> =
                    scores.iter().zip(names.iter()).filter(|(_, n)| !n.is_empty()).map(|(s, n)| (s.start, n.clone())).collect();
                let built = if split {
                    // 합주자마다 큰보표 하나씩
                    let mut groups: Vec<(String, Vec<Score>)> = Vec::new();
                    for sc in &scores {
                        match groups.iter_mut().find(|g| g.1.first().map(|x| x.player) == Some(sc.player)) {
                            Some(g) => g.1.push(sc.clone()),
                            None => groups.push((self.player_name(sc.player), vec![sc.clone()])),
                        }
                    }
                    Sheet::build_staves(&groups, bar).map(|mut sh| {
                        sh.starts = starts.clone();
                        sh
                    })
                } else {
                    Sheet::build(&scores, names, bar)
                };
                match built {
                    Ok(sh) => {
                        self.sheet = Some(sh);
                        self.sheet_err.clear();
                        self.sheet_label = label;
                    }
                    Err(e) => self.sheet_err = e,
                }
            }
            Err(e) => self.sheet_err = e,
        }
    }

    /// 화면에 보일 재생 위치 (밀리초)
    fn current_ms(&self) -> f64 {
        if let Some(d) = self.seek_drag {
            return d;
        }
        if self.was_playing {
            return self.last_pos;
        }
        self.seek_ms
    }

    /// 재생 위치를 옮긴다. 재생 중이면 그 자리부터 이어서 듣고, 멈춰 있으면 다음 재생을 거기서 시작한다.
    fn commit_seek(&mut self, ms: f64) {
        let ms = ms.max(0.0);
        if self.player.is_playing() {
            self.player.seek(ms as u64);
            self.last_pos = ms;
            self.pos_base = (ms, Instant::now());
        } else {
            self.seek_ms = ms;
        }
        self.sheet_line = None;
    }

    /// 재생 위치를 읽고, 곡이 끝났는지 본다.
    fn track_playback(&mut self) {
        let playing = self.player.is_playing();
        if playing {
            if let Some(ms) = self.player.position_ms() {
                let ms = ms as f64;
                if ms != self.pos_base.0 {
                    self.pos_base = (ms, Instant::now());
                }
                let total = self.player.length_ms().map(|l| l as f64).unwrap_or(f64::MAX);
                let est = (self.pos_base.0 + self.pos_base.1.elapsed().as_secs_f64() * 1000.0).min(total);
                // 재생기는 음이 날 때만 위치를 알려 주고, 그 값을 알아챈 때가 조금 늦어 새 값이 살짝 뒤로 갈 수 있다.
                // 재생선이 뒤로 튀며 줄·쪽이 왔다 갔다 하지 않도록 조금 뒤로 가는 값은 무시한다 (자리 옮기기는 commit_seek 가 직접 바꾼다)
                if est >= self.last_pos || self.last_pos - est > 1500.0 {
                    self.last_pos = est;
                }
            }
        } else if self.was_playing {
            let total = self.sheet.as_ref().map(|s| s.total_ms()).unwrap_or(0.0);
            let len = self.player.length_ms().map(|l| l as f64).unwrap_or(total);
            // 끝까지 들었으면 처음으로, 도중에 멈췄으면 그 자리에서 다시 시작
            self.seek_ms = if self.last_pos >= len.min(total).max(1.0) - 300.0 { 0.0 } else { self.last_pos };
        }
        self.was_playing = playing;
    }

    /// 악보 보기를 닫았을 때만 프로그램 아래에 재생 줄 (열려 있으면 악보 밑에 있다)
    fn seek_bar(&mut self, ctx: &egui::Context) {
        if self.sheet_open {
            return;
        }
        let p = self.pal;
        egui::TopBottomPanel::bottom("seekbar")
            .frame(egui::Frame::none().fill(p.sub).inner_margin(egui::Margin::symmetric(10.0, 6.0)).stroke(egui::Stroke::new(1.0f32, p.line)))
            .show(ctx, |ui| self.seek_row(ui));
    }

    /// 스페이스 바: 재생 / 일시정지 (글을 입력하는 중이 아닐 때)
    fn space_key(&mut self, ctx: &egui::Context) {
        if ctx.wants_keyboard_input() || !self.dialogs.is_empty() {
            return;
        }
        // 누르고 있을 때 반복되는 입력은 무시 (재생/멈춤이 계속 바뀌지 않게)
        let fresh = ctx.input(|i| {
            i.events.iter().any(|e| matches!(e, egui::Event::Key { key: egui::Key::Space, pressed: true, repeat: false, modifiers, .. } if modifiers.is_none()))
        });
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Space)) && fresh {
            if self.result.is_none() {
                self.status = "먼저 파일을 여세요".into();
                return;
            }
            self.toggle_play();
        }
    }

    /// 재생 줄: 재생 단추, 시간, 위치 막대, 마디, 악보 보기
    fn seek_row(&mut self, ui: &mut Ui) {
        let p = self.pal;
        {
            {
                ui.horizontal(|ui| {
                    let playing = self.player.is_playing();
                    let narrow = ui.available_width() < 600.0;
                    let label = match (playing, narrow) {
                        (true, false) => "■ 일시정지 (스페이스)",
                        (false, false) => "▶ 재생 (스페이스)",
                        (true, true) => "■",
                        (false, true) => "▶",
                    };
                    let what = self.play_label().trim_start_matches("▶ ").to_string();
                    if self.accent(ui, label).on_hover_text(if playing { "일시정지 (스페이스): 멈춘 자리에서 다시 들을 수 있어요".to_string() } else { format!("여기서부터 듣기 (스페이스) · {}", what) }).clicked() {
                        self.toggle_play();
                    }
                    let (total, bars) = match &self.sheet {
                        Some(sh) => (sh.total_ms(), sh.bars()),
                        None => (0.0, 0),
                    };
                    let cur = self.current_ms().clamp(0.0, total.max(0.0));
                    let bar_no = self.sheet.as_ref().map(|sh| ((sh.ms_to_unit(cur) / sh.bar).floor() as usize + 1).min(bars)).unwrap_or(0);
                    ui.label(RichText::new(format!("{} / {}", fmt_clock(cur), fmt_clock(total))).font(egui::FontId::monospace(13.0)));
                    let right_w = if narrow { 150.0 } else { 200.0 };
                    let w = (ui.available_width() - right_w).max(80.0);
                    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 22.0), egui::Sense::click_and_drag());
                    let painter = ui.painter_at(rect.expand(8.0));
                    let track = egui::Rect::from_center_size(rect.center(), egui::vec2(rect.width() - 12.0, 6.0));
                    painter.rect_filled(track, 3.0, p.panel);
                    painter.rect_stroke(track, 3.0, egui::Stroke::new(1.0f32, p.line));
                    if let Some(sh) = &self.sheet {
                        // 악보가 여러 장이면 경계에 눈금
                        if sh.starts.len() > 1 && total > 0.0 {
                            for (t, _) in sh.starts.iter().skip(1) {
                                let x = track.left() + (sh.unit_to_ms(*t) / total) as f32 * track.width();
                                painter.line_segment([egui::pos2(x, track.top() - 4.0), egui::pos2(x, track.bottom() + 4.0)], egui::Stroke::new(1.5f32, p.wine_soft));
                            }
                        }
                    }
                    let frac = if total > 0.0 { (cur / total) as f32 } else { 0.0 };
                    let kx = track.left() + frac * track.width();
                    let mut done = track;
                    done.set_right(kx);
                    painter.rect_filled(done, 3.0, p.wine);
                    let hot = resp.hovered() || resp.dragged();
                    painter.circle_filled(egui::pos2(kx, track.center().y), if hot { 8.0 } else { 7.0 }, p.wine);
                    painter.circle_filled(egui::pos2(kx, track.center().y), 3.0, Color32::WHITE);
                    if total > 0.0 {
                        let to_ms = |x: f32| (((x - track.left()) / track.width()).clamp(0.0, 1.0) as f64) * total;
                        if let Some(pos) = resp.interact_pointer_pos() {
                            let ms = to_ms(pos.x);
                            if resp.drag_stopped() || resp.clicked() {
                                self.seek_drag = None;
                                self.commit_seek(ms);
                            } else if resp.dragged() || resp.is_pointer_button_down_on() {
                                self.seek_drag = Some(ms);
                            }
                        } else if self.seek_drag.is_some() && !resp.dragged() {
                            self.seek_drag = None;
                        }
                        if let Some(h) = resp.hover_pos() {
                            let ms = to_ms(h.x);
                            let label = match &self.sheet {
                                Some(sh) => format!("{} · {}마디", fmt_clock(ms), (sh.ms_to_unit(ms) / sh.bar).floor() as usize + 1),
                                None => fmt_clock(ms),
                            };
                            resp.clone().on_hover_text_at_pointer(label);
                        }
                        if resp.dragged() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                        } else if resp.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                    }
                    ui.label(RichText::new(if bars > 0 { format!("{} / {}마디", bar_no, bars) } else { "- 마디".into() }).color(p.muted));
                });
                self.listen_row(ui);
            }
        }
    }

    /// 재생 줄 아래: 들을 합주자·파트·소리·장 이어 듣기, 악보 고치기·악보 보기 (듣기 조작을 한곳에)
    fn listen_row(&mut self, ui: &mut Ui) {
        let players = self.result.as_ref().map(|r| r.players()).unwrap_or_default();
        let who = self.result.as_ref().and_then(|r| r.scores.get(self.tab)).map(|s| s.player).unwrap_or(0);
        let (muted_before, listen_before, sound_before) = (self.muted.clone(), self.listen, self.saved.preview_sound.clone());
        ui.horizontal_wrapped(|ui| {
            if self.result.is_some() {
                ui.label("듣기");
                if !players.is_empty() {
                    for &pl in &players {
                        let mut on = !self.muted.contains(&pl);
                        if ui.checkbox(&mut on, pl.to_string()).on_hover_text(format!("{} 같이 듣기", self.player_name(pl))).changed() {
                            if on {
                                self.muted.remove(&pl);
                            } else {
                                self.muted.insert(pl);
                            }
                        }
                    }
                    if ui.small_button("모두").on_hover_text("모든 합주자를 함께 듣기").clicked() {
                        self.muted.clear();
                    }
                    if ui.small_button("보는 사람만").on_hover_text("가운데에서 고른 합주자 한 명만 듣기 (장 단위)").clicked() {
                        self.muted = players.iter().copied().filter(|&x| x != who).collect();
                    }
                }
                let names = self.listen_names();
                if self.listen >= names.len() {
                    self.listen = LISTEN_PLAYER;
                }
                wrap_if_short(ui, 120.0);
                egui::ComboBox::from_id_salt("listen").width(100.0).selected_text(names[self.listen].clone()).show_ui(ui, |ui| {
                    for (i, n) in names.iter().enumerate() {
                        ui.selectable_value(&mut self.listen, i, n.clone());
                    }
                });
                wrap_if_short(ui, 170.0);
                ui.label("소리");
                Self::combo(ui, "sound", &mut self.saved.preview_sound, &PREVIEW_SOUNDS, 110.0);
                if self.score_texts.len() > 1 {
                    ui.checkbox(&mut self.other.play_all, "장 이어 듣기").on_hover_text("여러 장일 때 장을 이어서 듣기");
                }
            }
            if self.sheet_open && self.sheet.is_some() {
                ui.checkbox(&mut self.edit_tools, RichText::new("악보 고치기").color(self.pal.wine))
                    .on_hover_text("악보에서 음표를 눌러 고르고 지우기·음 높이·길이를 바꾸거나, 빈 곳을 누르고 건반으로 음을 넣습니다");
            }
            ui.checkbox(&mut self.sheet_open, "악보 보기").on_hover_text("끄면 악보 보기를 닫고 재생 줄이 프로그램 아래로 갑니다");
        });
        if !players.is_empty() && self.heard_players().is_empty() {
            ui.label(RichText::new("들을 합주자를 하나 이상 고르세요").size(12.0).color(theme::OVER));
        }
        if self.saved.preview_sound != sound_before {
            self.save_settings();
        }
        if (self.muted != muted_before || self.listen != listen_before || self.saved.preview_sound != sound_before) && self.player.is_playing() {
            self.player.stop();
            self.toggle_play();
        }
    }

    fn sheet_panel(&mut self, ctx: &egui::Context) {
        if !self.sheet_open {
            return;
        }
        // 고른 악보(장)를 악보 보기에서 진하게
        let pick = self.result.as_ref().and_then(|r| r.scores.get(self.tab).map(|_| r.sheet_number(self.tab).0 - 1));
        if let Some(sh) = self.sheet.as_mut() {
            sh.highlight = if sh.starts.len() >= 2 { pick } else { None };
        }
        let p = self.pal;
        if self.sheet_window {
            self.sheet_viewport(ctx);
            return;
        }
        egui::SidePanel::right("sheet_v2") // 예전 판이 넓혀 저장한 폭(최대 1000)을 버리려고 이름을 바꿈
            .resizable(true)
            .default_width(540.0)
            .min_width(280.0)
            .max_width(1000.0)
            .frame(egui::Frame::none().fill(p.bg).inner_margin(egui::Margin { left: 6.0, right: 8.0, top: 6.0, bottom: 6.0 }))
            .show(ctx, |ui| self.sheet_body(ui));
    }

    /// 악보 보기를 프로그램 오른쪽에 따로 띄운 창으로 보여 준다 (크기를 마음대로 키울 수 있다)
    fn sheet_viewport(&mut self, ctx: &egui::Context) {
        let p = self.pal;
        // 처음부터 프로그램 창만큼 크게 (폭은 프로그램 창과 같게, 화면이 모자라면 나눠 쓴다)
        let main_size = ctx.input(|i| i.viewport().inner_rect.map(|r| r.size())).unwrap_or(egui::vec2(1200.0, 900.0));
        let monitor_w = ctx.input(|i| i.viewport().monitor_size.map(|m| m.x)).unwrap_or(f32::MAX);
        let sheet_w: f32 = main_size.x.min((monitor_w / 2.0).max(700.0)).max(700.0);
        if self.sheet_win_pos.is_none() {
            // 화면이 좁아 프로그램(최소 1080)과 악보 창을 나란히 둘 수 없으면 프로그램 안에 합쳐 보여 준다 (설정은 그대로)
            if monitor_w < 1080.0 + 700.0 + 12.0 {
                self.sheet_window = false;
                self.status = "화면이 좁아 악보 보기를 프로그램 안 오른쪽에 합쳐 보여 줍니다".into();
                return;
            }
            let monitor_h = ctx.input(|i| i.viewport().monitor_size.map(|m| m.y)).unwrap_or(f32::MAX);
            self.sheet_win_size = egui::vec2(sheet_w, main_size.y.max(600.0).min((monitor_h - 80.0).max(420.0)));
            // 프로그램 바로 오른쪽에 띄운다. 화면 밖으로 나가면 프로그램을 왼쪽으로 옮기고 폭을 줄여 나란히 놓는다
            let (outer, inner, monitor) = ctx.input(|i| (i.viewport().outer_rect, i.viewport().inner_rect, i.viewport().monitor_size));
            let pos = match (outer, monitor) {
                (Some(r), Some(m)) if r.right() + 4.0 + sheet_w > m.x => {
                    let main_w = (m.x - sheet_w - 12.0).max(1080.0);
                    let inner_h = inner.map(|i| i.height()).unwrap_or(r.height());
                    let top = r.top().max(0.0);
                    ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::OuterPosition(egui::pos2(0.0, top)));
                    ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::InnerSize(egui::vec2(main_w, inner_h)));
                    let outer_w = main_w + (r.width() - inner.map(|i| i.width()).unwrap_or(r.width()));
                    egui::pos2((outer_w + 4.0).min((m.x - sheet_w).max(0.0)), top)
                }
                (Some(r), _) => egui::pos2(r.right() + 4.0, r.top()),
                _ => egui::pos2(100.0, 100.0),
            };
            self.sheet_win_pos = Some(pos);
        }
        let mut b = egui::ViewportBuilder::default()
            .with_title(format!("악보 보기 - 마비노기 MML 변환기 v{}", VERSION))
            .with_inner_size(self.sheet_win_size)
            .with_min_inner_size([480.0, 420.0]);
        if let Some(pos) = self.sheet_win_pos {
            b = b.with_position(pos);
        }
        ctx.show_viewport_immediate(egui::ViewportId::from_hash_of("mabimml_sheet_window"), b, |ctx, class| {
            let frame = egui::Frame::none().fill(p.bg).inner_margin(8.0);
            if class == egui::ViewportClass::Embedded {
                // 창을 따로 띄울 수 없는 환경이면 프로그램 안의 떠 있는 창으로
                let mut open = true;
                egui::Window::new("악보 보기").open(&mut open).default_size([700.0, 800.0]).show(ctx, |ui| self.sheet_body(ui));
                if !open {
                    self.sheet_window = false;
                }
            } else {
                egui::CentralPanel::default().frame(frame).show(ctx, |ui| self.sheet_body(ui));
            }
            if ctx.input(|i| i.viewport().close_requested()) {
                self.sheet_window = false;
                self.saved.sheet_window = false;
                self.save_settings();
            }
        });
    }

    // ---------- 악보에서 고치기 ----------

    /// 장 i 의 파트 k 글 (없으면 빈 글)
    fn part_text(&self, i: usize, k: usize) -> String {
        let Some(t) = self.score_texts.get(i) else { return String::new() };
        mml_edit::part_ranges(t).get(k).map(|&(a, b)| t.chars().skip(a).take(b - a).collect()).unwrap_or_default()
    }

    /// 장 i 의 길이 (변환 결과 기준: 고쳐도 장 길이는 그대로 둔다)
    fn score_len(&self, i: usize) -> f64 {
        self.result.as_ref().and_then(|r| r.scores.get(i)).map(|s| s.end - s.start).unwrap_or(0.0)
    }

    /// 고를 길이 (유닛)
    fn edit_units(&self) -> f64 {
        384.0 / self.edit_len as f64 * if self.edit_dot { 1.5 } else { 1.0 }
    }

    /// 악보 보기에서 장 i 가 놓인 (큰보표, 시작 위치). prefer: 먼저 볼 큰보표
    fn staff_of(&self, i: usize, prefer: usize) -> Option<(usize, f64)> {
        let sh = self.sheet.as_ref()?;
        if let Some(r) = sh.ranges.get(prefer).and_then(|g| g.iter().find(|r| r.2 == i)) {
            return Some((prefer, r.0));
        }
        sh.ranges.iter().enumerate().find_map(|(st, g)| g.iter().find(|r| r.2 == i).map(|r| (st, r.0)))
    }

    /// 고른 음/자리를 MML 칸에 칠하고 그리로 스크롤, 악보도 그 줄로
    fn sync_edit_marks(&mut self) {
        self.mml_mark = None;
        self.sheet_jump = true;
        let Some(s) = self.edit_sel else { return };
        let Some(text) = self.score_texts.get(s.score) else { return };
        let Some(&(a, _)) = mml_edit::part_ranges(text).get(s.part) else { return };
        let part = self.part_text(s.score, s.part);
        if let (Some(n), Ok(p)) = (s.note, mml_edit::analyze(&part)) {
            if let Some((x, y)) = mml_edit::note_span(&p, n) {
                self.mml_mark = Some((s.score, a + x, a + y));
                self.mml_scroll = true;
            }
        }
    }

    fn select(&mut self, sel: EditSel) {
        self.edit_part = sel.part;
        self.edit_sel = Some(sel);
        // 다른 장의 음이면 그 장의 MML 을 보여 준다 (합주 전체·이어 보기).
        // 단, 장을 바꾸면 악보 보기 모양이 바뀌는 경우(한 사람만 듣는 중)는 그대로 둔다
        if self.tab != sel.score && sel.score < self.score_texts.len() {
            let (old, before) = (self.tab, self.hearing_one());
            self.tab = sel.score;
            if self.hearing_one() != before {
                self.tab = old;
            }
        }
        self.sync_edit_marks();
    }

    /// 고친 자리가 지금 악보 보기에 있고 악보를 읽을 수 있을 때만 고친다
    fn sel_ok(&mut self) -> Option<EditSel> {
        let s = self.edit_sel?;
        if !self.sheet_err.is_empty() {
            self.edit_msg = "MML에 읽을 수 없는 글자가 있어 악보에서 고칠 수 없습니다. MML 칸을 먼저 고쳐 주세요".into();
            return None;
        }
        if s.score >= self.score_texts.len() || self.staff_of(s.score, s.staff).is_none() {
            self.edit_sel = None;
            self.edit_msg = "고른 음이 지금 악보 보기에 없습니다. 악보에서 다시 눌러 주세요".into();
            return None;
        }
        Some(s)
    }

    /// 파트 글을 바꾼다 (되돌리기에 남김: 그 파트의 고치기 전/후 글)
    fn commit_part(&mut self, i: usize, k: usize, new: &str) {
        let old = self.part_text(i, k);
        self.score_texts[i] = mml_edit::replace_part(&self.score_texts[i], k, new);
        let now = self.part_text(i, k);
        self.edit_undo.push((i, k, old, now));
        if self.edit_undo.len() > 200 {
            self.edit_undo.remove(0);
        }
    }

    fn edit_undo_step(&mut self) {
        let Some((i, k, old, new)) = self.edit_undo.pop() else {
            self.edit_msg = "되돌릴 것이 없습니다".into();
            return;
        };
        // 그 뒤에 MML 을 직접(또는 AI 가) 고쳤으면 덮어쓰지 않는다
        if i >= self.score_texts.len() || self.part_text(i, k) != new {
            self.edit_undo.clear();
            self.edit_msg = "그 뒤에 MML이 바뀌어서 악보 고치기를 되돌릴 수 없습니다".into();
            return;
        }
        self.score_texts[i] = mml_edit::replace_part(&self.score_texts[i], k, &old);
        self.edit_msg = "되돌렸습니다".into();
        if let Some(s) = self.edit_sel {
            // 음 번호가 바뀌었을 수 있으니 시간으로 다시 찾는다
            let part = self.part_text(s.score, s.part);
            let note = mml_edit::analyze(&part).ok().and_then(|p| mml_edit::note_at_time(&p, s.t));
            self.edit_sel = Some(EditSel { note, ..s });
        }
        self.sync_edit_marks();
    }

    fn edit_delete(&mut self) {
        let Some(s) = self.sel_ok() else { return };
        let Some(n) = s.note else {
            self.edit_msg = "지울 음을 먼저 누르세요".into();
            return;
        };
        let part = self.part_text(s.score, s.part);
        match mml_edit::delete_note(&part, n) {
            Ok(new) => {
                self.commit_part(s.score, s.part, &new);
                self.edit_sel = Some(EditSel { note: None, ..s });
                self.edit_msg = "음을 지웠습니다 (같은 길이 쉼표로 바꿔 뒤 박자는 그대로)".into();
                self.sync_edit_marks();
            }
            Err(e) => self.edit_msg = e,
        }
    }

    /// 고른 음의 높이를 pitch 로
    fn edit_set_pitch(&mut self, pitch: i64) {
        let Some(s) = self.sel_ok() else { return };
        let Some(n) = s.note else { return };
        let part = self.part_text(s.score, s.part);
        match mml_edit::set_pitch(&part, n, pitch) {
            Ok(new) => {
                self.commit_part(s.score, s.part, &new);
                let p = pitch.clamp(mml_edit::MIN_PITCH, mml_edit::MAX_PITCH);
                self.edit_msg = format!("음 높이를 {}(으)로 바꿨습니다", pitch_name(p));
                self.note_sound(s.score, p);
                self.sync_edit_marks();
            }
            Err(e) => self.edit_msg = e,
        }
    }

    fn edit_shift(&mut self, d: i64) {
        let Some(s) = self.sel_ok() else { return };
        let Some(n) = s.note else {
            self.edit_msg = "높이를 바꿀 음을 먼저 누르세요".into();
            return;
        };
        let part = self.part_text(s.score, s.part);
        if let Some(p) = mml_edit::analyze(&part).ok().and_then(|p| p.notes.get(n).map(|x| x.pitch)) {
            self.edit_set_pitch(p + d);
        }
    }

    /// 고른 음의 길이를 지금 고른 길이로
    fn edit_set_length(&mut self) {
        let Some(s) = self.sel_ok() else { return };
        let Some(n) = s.note else {
            self.edit_msg = "길이를 바꿀 음을 먼저 누르세요".into();
            return;
        };
        let want = self.edit_units();
        let part = self.part_text(s.score, s.part);
        match mml_edit::set_length(&part, n, want) {
            Ok((new, got)) => {
                self.commit_part(s.score, s.part, &new);
                self.edit_msg = if (got - want).abs() > 0.5 {
                    format!("뒤에 쉼표가 모자라 {}까지만 늘렸습니다", len_name(got))
                } else {
                    format!("길이를 {}(으)로 바꿨습니다", len_name(got))
                };
                self.sync_edit_marks();
            }
            Err(e) => self.edit_msg = e,
        }
    }

    /// 건반: 고른 음이 있으면 그 음 높이를, 자리만 골랐으면 그 자리에 음을 넣고 다음 자리로
    fn edit_key(&mut self, pitch: i64) {
        let Some(s) = self.edit_sel else {
            self.edit_msg = "악보에서 음표나 넣을 자리를 먼저 누르세요".into();
            return;
        };
        if s.note.is_some() {
            self.edit_set_pitch(pitch);
            return;
        }
        let part = self.part_text(s.score, s.part);
        let limit = self.score_len(s.score);
        match mml_edit::insert_note(&part, s.t, pitch, self.edit_units(), limit) {
            Ok((new, _, got)) => {
                self.commit_part(s.score, s.part, &new);
                self.edit_sel = Some(EditSel { t: s.t + got, note: None, ..s });
                self.note_sound(s.score, pitch.clamp(mml_edit::MIN_PITCH, mml_edit::MAX_PITCH));
                self.edit_msg = format!("{} {} 넣음 · 이어서 건반을 누르면 다음 자리에 넣습니다", pitch_name(pitch), len_name(got));
                self.sync_edit_marks();
            }
            Err(e) => self.edit_msg = e,
        }
    }

    /// 같은 파트의 앞/뒤 음으로
    fn edit_move(&mut self, dir: i64) {
        let temp = self.edit_sel.is_none();
        if temp {
            self.edit_sel = self.sel_at_playhead();
        }
        let Some(s) = self.sel_ok() else {
            if temp {
                self.edit_sel = None;
            }
            return;
        };
        let part = self.part_text(s.score, s.part);
        let Ok(p) = mml_edit::analyze(&part) else { return };
        let next = if dir > 0 {
            p.notes.iter().position(|n| n.start > s.t + 1e-6)
        } else {
            p.notes.iter().rposition(|n| n.start < s.t - 1e-6)
        };
        if let Some(i) = next {
            self.select(EditSel { note: Some(i), t: p.notes[i].start, ..s });
            // 멈춰 있으면 재생 위치도 그 음으로 (스페이스로 거기서부터 듣기)
            if !self.player.is_playing() {
                if let (Some((_, start)), Some(sh)) = (self.staff_of(s.score, s.staff), self.sheet.as_ref()) {
                    let ms = sh.unit_to_ms(start + p.notes[i].start);
                    self.commit_seek(ms);
                }
            }
            self.note_sound(s.score, p.notes[i].pitch);
        } else if temp {
            // 그 방향에 음이 없으면 재생 위치에서 만든 임시 자리는 남기지 않는다
            self.edit_sel = None;
        }
    }

    /// 재생 위치에서 시작하는 자리 (아무것도 안 골랐을 때 화살표로 음표를 고르기 시작)
    fn sel_at_playhead(&self) -> Option<EditSel> {
        let sh = self.sheet.as_ref()?;
        let t = sh.ms_to_unit(self.current_ms());
        let cur_player = self.result.as_ref().and_then(|r| r.scores.get(self.tab)).map(|s| s.player);
        let player_of = |i: usize| self.result.as_ref().and_then(|r| r.scores.get(i)).map(|s| s.player);
        let mut found: Option<(usize, f64, usize)> = None;
        for (st, g) in sh.ranges.iter().enumerate() {
            for r in g {
                if r.0 <= t + 1e-6 && t < r.1 - 1e-6 && (found.is_none() || player_of(r.2) == cur_player) {
                    found = Some((st, r.0, r.2));
                }
            }
        }
        let (staff, start, score) = found.or_else(|| self.staff_of(self.tab, 0).map(|(st, s0)| (st, s0, self.tab)))?;
        Some(EditSel { score, part: self.edit_part, note: None, t: (t - start - 1.0).max(-1.0), staff })
    }

    /// 건반·음 높이를 바꿀 때 그 음을 짧게 들려준다
    fn note_sound(&self, score: usize, pitch: i64) {
        let Some(r) = self.result.as_ref() else { return };
        let Some(sc) = r.scores.get(score) else { return };
        // 미리듣기(preview_midi)와 같은 악기·옥타브로
        let inst = r.scores.iter().filter(|s| s.player == sc.player).map(|s| s.instrument.clone()).find(|i| !i.is_empty()).unwrap_or_default();
        if inst == crate::convert::DRUM_KIT {
            crate::player::preview_note(crate::convert::drum_preview_note(pitch), 128);
            return;
        }
        let prog = self.preview_prog();
        let per_player = prog < 0 || r.scores.iter().any(|s| !s.instrument.is_empty());
        let shift = if per_player && !inst.is_empty() { -crate::convert::instrument_shift(&inst) } else { r.sound_shift };
        let program = if prog < 0 { if inst.is_empty() { 0 } else { crate::convert::preview_program(&inst) } } else { prog };
        crate::player::preview_note(pitch + shift, program);
    }

    /// 악보를 누른 곳으로 고르기
    fn sheet_clicked(&mut self, c: sheet::Click) {
        if !self.edit_tools {
            return; // 악보 고치기를 끄면 누른 곳으로 옮기기만
        }
        if !self.sheet_err.is_empty() {
            self.edit_msg = "MML에 읽을 수 없는 글자가 있어 악보에서 고를 수 없습니다".into();
            return;
        }
        let cur_player = self.result.as_ref().and_then(|r| r.scores.get(self.tab)).map(|s| s.player);
        let player_of = |i: usize| self.result.as_ref().and_then(|r| r.scores.get(i)).map(|s| s.player);
        let Some(sh) = self.sheet.as_ref() else { return };
        if let Some((k, idx)) = c.note {
            let Some(&(src, j)) = sh.refs.get(c.staff).and_then(|r| r.get(k)).and_then(|r| r.get(idx)) else { return };
            let start = sh.ranges.get(c.staff).and_then(|g| g.iter().find(|r| r.2 == src)).map(|r| r.0).unwrap_or(0.0);
            let t = sh.staves[c.staff].1[k][idx].start - start;
            self.select(EditSel { score: src, part: k, note: Some(j), t, staff: c.staff });
            return;
        }
        // 그 시간을 덮는 장. 여러 합주자를 한 보표에 겹쳐 보면 지금 고른 합주자의 장을 먼저
        let Some(g) = sh.ranges.get(c.staff) else { return };
        let covering: Vec<&(f64, f64, usize)> = g.iter().filter(|r| r.0 <= c.t + 1e-6 && c.t < r.1 - 1e-6).collect();
        let pick = covering
            .iter()
            .find(|r| player_of(r.2) == cur_player)
            .or(covering.first())
            .copied()
            .or_else(|| g.iter().rev().find(|r| r.0 <= c.t + 1e-6));
        let Some(&(start, _, src)) = pick else { return };
        // 16분음표 칸에 맞춘다
        let t = ((c.t - start) / 24.0).floor().max(0.0) * 24.0;
        // 한 파트만 보는 중이면 그 파트에 넣는다 (안 보이는 파트를 고치지 않게)
        let k = if (1..=3).contains(&self.listen) { self.listen - 1 } else { self.edit_part };
        let part = self.part_text(src, k);
        let found = mml_edit::analyze(&part).ok().and_then(|p| mml_edit::note_at_time(&p, t).map(|n| (n, p.notes[n].start)));
        let (note, t) = match found {
            Some((n, st)) => (Some(n), st),
            None => (None, t),
        };
        let bar_no = ((c.t / sh.bar).floor() as usize) + 1;
        self.select(EditSel { score: src, part: k, note, t, staff: c.staff });
        if note.is_none() {
            self.edit_msg = format!("{} 파트 {}마디에 넣을 자리를 골랐습니다. 건반을 누르면 음이 들어갑니다", PART_NAMES[k], bar_no);
        }
    }

    /// 악보에 덧그릴 표시와 그 시간
    fn sheet_marks(&self) -> (sheet::Marks, Option<f64>) {
        let mut m = sheet::Marks::default();
        let Some(s) = self.edit_sel else { return (m, None) };
        let Some((st, start)) = self.staff_of(s.score, s.staff) else { return (m, None) };
        let t = start + s.t;
        match s.note {
            Some(n) => {
                m.selected = self
                    .sheet
                    .as_ref()
                    .and_then(|sh| sh.refs.get(st)?.get(s.part)?.iter().position(|&r| r == (s.score, n)))
                    .map(|idx| (st, s.part, idx));
            }
            None => m.caret = Some((st, t)),
        }
        (m, Some(t))
    }

    /// MML 칸 커서가 움직이면 악보에서 그 자리를 고른다
    fn mml_cursor_moved(&mut self, i: usize, ch: usize) {
        if self.mml_cursor == Some((i, ch)) {
            return;
        }
        self.mml_cursor = Some((i, ch));
        let ranges = mml_edit::part_ranges(&self.score_texts[i]);
        let Some(k) = ranges.iter().position(|&(a, b)| ch >= a && ch <= b) else { return };
        let part = self.part_text(i, k);
        let Ok(p) = mml_edit::analyze(&part) else { return };
        let (t, note) = mml_edit::locate_char(&p, ch - ranges[k].0);
        let staff = self.staff_of(i, self.edit_sel.map(|s| s.staff).unwrap_or(0)).map(|x| x.0).unwrap_or(0);
        self.edit_part = k;
        self.edit_sel = Some(EditSel { score: i, part: k, note, t: note.map(|n| p.notes[n].start).unwrap_or(t), staff });
        self.mml_mark = None;
        self.sheet_jump = true;
    }

    /// 악보 보기 단축키 (글 칸에 입력 중이 아닐 때)
    fn edit_keys(&mut self, ui: &Ui) {
        // 악보 고치기를 끈 때, 글 입력 중, 고르기 목록이 열려 있을 때는 단축키를 쓰지 않는다
        if self.sheet.is_none() || !self.edit_tools || ui.ctx().wants_keyboard_input() || ui.ctx().memory(|m| m.any_popup_open()) {
            return;
        }
        use egui::{Key, Modifiers};
        let mut act: Vec<&str> = Vec::new();
        ui.input_mut(|i| {
            if i.consume_key(Modifiers::COMMAND, Key::Z) {
                act.push("undo");
            }
            if i.consume_key(Modifiers::NONE, Key::Delete) || i.consume_key(Modifiers::NONE, Key::Backspace) {
                act.push("del");
            }
            if i.consume_key(Modifiers::SHIFT, Key::ArrowUp) {
                act.push("oct+");
            }
            if i.consume_key(Modifiers::SHIFT, Key::ArrowDown) {
                act.push("oct-");
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                act.push("up");
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                act.push("down");
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowLeft) {
                act.push("left");
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowRight) {
                act.push("right");
            }
        });
        for a in act {
            match a {
                "undo" => self.edit_undo_step(),
                "del" => self.edit_delete(),
                "oct+" => self.edit_shift(12),
                "oct-" => self.edit_shift(-12),
                "up" => self.edit_shift(1),
                "down" => self.edit_shift(-1),
                "left" => self.edit_move(-1),
                _ => self.edit_move(1),
            }
        }
    }

    /// 악보 보기 아래: 편집 도구와 피아노 건반
    fn edit_bar(&mut self, ui: &mut Ui) {
        let p = self.pal;
        // 켜고 끄는 칸은 재생 줄 아래 listen_row 에 있다
        if !self.edit_tools {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("넣을 파트");
            for (k, name) in PART_NAMES.iter().enumerate() {
                let t = RichText::new(*name).color(sheet::PART_COLORS[k]);
                if ui.selectable_label(self.edit_part == k, t).clicked() {
                    self.edit_part = k;
                    if let Some(s) = self.edit_sel {
                        if s.note.is_none() && s.part != k {
                            self.edit_sel = Some(EditSel { part: k, ..s });
                        }
                    }
                }
            }
            ui.separator();
            ui.label("길이");
            for (n, name) in [(1, "온"), (2, "2분"), (4, "4분"), (8, "8분"), (16, "16분"), (32, "32분")] {
                if ui.selectable_label(self.edit_len == n, name).clicked() {
                    self.edit_len = n;
                }
            }
            ui.checkbox(&mut self.edit_dot, "점");
        });
        let has_note = self.edit_sel.map(|s| s.note.is_some()).unwrap_or(false);
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(has_note, |ui| {
                if ui.button("지우기").on_hover_text("고른 음을 같은 길이 쉼표로 (Delete)").clicked() {
                    self.edit_delete();
                }
                if ui.button("반음 ▲").on_hover_text("↑ 키").clicked() {
                    self.edit_shift(1);
                }
                if ui.button("반음 ▼").on_hover_text("↓ 키").clicked() {
                    self.edit_shift(-1);
                }
                if ui.button("옥타브 ▲").on_hover_text("Shift + ↑").clicked() {
                    self.edit_shift(12);
                }
                if ui.button("옥타브 ▼").on_hover_text("Shift + ↓").clicked() {
                    self.edit_shift(-12);
                }
                if ui.button("고른 길이로").on_hover_text("고른 음의 길이를 위에서 고른 길이로 바꿉니다. 늘리면 뒤의 쉼표를 차지합니다").clicked() {
                    self.edit_set_length();
                }
            });
            ui.add_enabled_ui(!self.edit_undo.is_empty(), |ui| {
                if ui.button("되돌리기").on_hover_text("Ctrl + Z").clicked() {
                    self.edit_undo_step();
                }
            });
        });
        let msg = if self.edit_msg.is_empty() {
            "음표를 누르면 고르고(←→로 옮김, 스페이스로 듣기), 빈 곳을 누르면 넣을 자리가 됩니다. 건반을 누르면 그 자리에 음을 넣거나 고른 음 높이를 바꿉니다".to_string()
        } else {
            self.edit_msg.clone()
        };
        ui.label(RichText::new(msg).size(12.0).color(p.muted));
        // 피아노 건반
        let sel_pitch = self.edit_sel.and_then(|s| {
            let n = s.note?;
            let part = self.part_text(s.score, s.part);
            mml_edit::analyze(&part).ok()?.notes.get(n).map(|x| x.pitch)
        });
        let mut pressed = None;
        ui.horizontal(|ui| {
            if ui.add_enabled(self.piano_oct > 1, egui::Button::new("◀")).on_hover_text("낮은 옥타브").clicked() {
                self.piano_oct -= 1;
            }
            // ▶ 단추와 간격 자리를 남긴다 (모자라면 악보 칸이 매번 넓어진다)
            let arrow = ui.spacing().interact_size.x.max(24.0) + 2.0 * ui.spacing().button_padding.x;
            let w = (ui.available_width() - arrow - 2.0 * ui.spacing().item_spacing.x - 6.0).max(120.0);
            let octs = ((w / (7.0 * 15.0)).floor() as i64).clamp(2, 8);
            self.piano_oct = self.piano_oct.clamp(1, (9 - octs).max(1));
            pressed = piano(ui, w, 62.0, self.piano_oct, octs, sel_pitch);
            if ui.add_enabled(self.piano_oct + octs <= 8, egui::Button::new("▶")).on_hover_text("높은 옥타브").clicked() {
                self.piano_oct += 1;
            }
        });
        if let Some(pitch) = pressed {
            self.edit_key(pitch);
        }
    }

    fn sheet_body(&mut self, ui: &mut Ui) {
        let p = self.pal;
        // 안의 줄이 넓어도 악보 칸(옆 패널)이 저절로 넓어지지 않게
        ui.set_max_width(ui.available_width());
        {
            {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("악보 보기").font(theme::bold(13.0)).color(p.wine));
                    if self.sheet.is_some() {
                        ui.label(RichText::new(&self.sheet_label).color(p.muted));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = if self.sheet_window { "창 합치기" } else { "창 따로 띄우기" };
                        let tip = if self.sheet_window { "악보 보기를 프로그램 안 오른쪽으로 되돌립니다" } else { "악보 보기를 프로그램 오른쪽에 따로 띄워 크게 봅니다" };
                        if ui.button(label).on_hover_text(tip).clicked() {
                            self.sheet_window = !self.sheet_window;
                            self.saved.sheet_window = self.sheet_window;
                            self.save_settings();
                            self.sheet_win_pos = None;
                            self.sheet_line = None;
                        }
                        if ui.checkbox(&mut self.sheet_follow, "재생 위치 따라가기").changed() {
                            self.sheet_line = None; // 켜자마자 지금 위치로
                        }
                    });
                });
                ui.horizontal(|ui| {
                    for (k, name) in PART_NAMES.iter().enumerate() {
                        let (r, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                        ui.painter().circle_filled(r.center(), 4.5, sheet::PART_COLORS[k]);
                        ui.label(RichText::new(*name).size(12.0));
                        ui.add_space(4.0);
                    }
                    ui.label(RichText::new("· 악보를 누르면 그 자리로 이동하고 음표를 고릅니다").size(12.0).color(p.muted));
                });
                self.hear_row(ui);
                if !self.sheet_err.is_empty() {
                    ui.label(RichText::new(format!("고친 MML을 읽지 못해 이전 악보를 보여 줍니다: {}", self.sheet_err)).size(12.0).color(theme::OVER));
                }
                let mut clicked = None;
                let (marks, mark_t) = self.sheet_marks();
                let jump = std::mem::take(&mut self.sheet_jump);
                self.space_key(ui.ctx());
                // 아래 재생 줄·편집 도구의 높이: 지난 화면에서 잰 값 (처음엔 어림값)
                let guess = 40.0 + if self.sheet.is_none() { 0.0 } else if self.edit_tools { 170.0 } else { 30.0 };
                let tools_h = if self.tools_h > 0.0 && self.sheet.is_some() { self.tools_h } else { guess };
                let sheet_h = (ui.available_height() - tools_h).max(160.0);
                ui.allocate_ui(egui::vec2(ui.available_width(), sheet_h), |ui| {
                egui::Frame::none().fill(Color32::WHITE).stroke(egui::Stroke::new(1.0f32, p.line)).inner_margin(6.0).show(ui, |ui| {
                    ui.set_min_size(ui.available_size());
                    let Some(sh) = &self.sheet else {
                        ui.centered_and_justified(|ui| {
                            ui.label(RichText::new("파일을 열면 여기에 악보가 그려집니다").color(p.muted));
                        });
                        return;
                    };
                    if sh.is_empty() {
                        ui.label(RichText::new("음표가 없습니다").color(p.muted));
                        return;
                    }
                    let show_head = self.was_playing || self.seek_drag.is_some() || self.seek_ms > 0.0;
                    let cur = self.current_ms();
                    let head = show_head.then(|| sh.ms_to_unit(cur));
                    let follow = self.sheet_follow && show_head;
                    let line = &mut self.sheet_line;
                    let page = &mut self.sheet_page;
                    // 긴 곡은 쪽으로 나눠 그린다. 쪽 계산과 그리기에 같은 폭을 쓴다 (세로 막대 자리를 뺀 폭)
                    let w = (ui.available_width() - 16.0).max(200.0);
                    // 합주자가 많으면 보표를 세로로 줄여 한 줄(모든 합주자)이 화면에 들어가게
                    sheet::fit_scale(sh, ui.available_height() - 34.0);
                    if jump && mark_t.is_some() {
                        sheet::follow_page(sh, w, mark_t, None, page);
                    } else if follow {
                        sheet::follow_page(sh, w, head, *line, page);
                    }
                    let (npages, bars_per_page) = sheet::pages(sh, w);
                    if npages > 1 {
                        ui.horizontal(|ui| {
                            if ui.add_enabled(*page > 0, egui::Button::new("◀ 앞쪽")).clicked() {
                                *page -= 1;
                            }
                            let a = *page * bars_per_page + 1;
                            let b = ((*page + 1) * bars_per_page).min(sh.bars());
                            ui.label(RichText::new(format!("마디 {}~{} / 전체 {}마디 ({}/{}쪽)", a, b, sh.bars(), *page + 1, npages)).size(12.0).color(p.muted));
                            if ui.add_enabled(*page + 1 < npages, egui::Button::new("뒤쪽 ▶")).clicked() {
                                *page += 1;
                            }
                        });
                    }
                    egui::ScrollArea::vertical().id_salt("sheet_scroll").auto_shrink([false, false]).show(ui, |ui| {
                        let marks = sheet::Marks { scroll: jump, focus: mark_t, ..marks };
                        clicked = sheet::show(ui, sh, &p, head, if follow && !jump { Some(line) } else { None }, page, w, marks).map(|c| (c, sh.unit_to_ms(c.t)));
                    });
                });
                });
                if let Some((c, ms)) = clicked {
                    self.commit_seek(ms);
                    self.sheet_clicked(c);
                }
                let tools_top = ui.cursor().top();
                if self.result.is_some() {
                    self.seek_row(ui);
                }
                if self.sheet.is_some() {
                    self.edit_bar(ui);
                    self.edit_keys(ui);
                }
                let h = ui.cursor().top() - tools_top + 4.0;
                if (h - self.tools_h).abs() > 1.0 {
                    self.tools_h = h;
                    ui.ctx().request_repaint();
                }
            }
        }
    }

    /// 합주일 때: 여러 합주자를 같이 들으면 악보를 합주자마다 따로 볼지 (들을 합주자 고르기는 재생 줄 아래 listen_row)
    fn hear_row(&mut self, ui: &mut Ui) {
        if !self.is_ensemble() || self.heard_players().is_empty() || self.hearing_one() {
            return;
        }
        let p = self.pal;
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.sheet_split, "합주자마다 악보 따로 보기");
            let note = if self.sheet_split { "고른 합주자를 곡 처음부터 함께 들려줍니다" } else { "고른 합주자를 곡 처음부터 함께 들려줍니다 (악보는 한 보표에 겹쳐 보임)" };
            ui.label(RichText::new(note).size(12.0).color(p.muted));
        });
    }
    /// 화면 번호로 합주자를 뺀다 (설정에 원래 번호로 기억해 다시 변환해도 빠진 채로)
    fn remove_players(&mut self, shown: &[i64]) {
        self.muted.clear(); // 빼면 뒤 번호가 당겨지므로 듣기 선택은 처음부터
        let Some(res) = self.result.as_ref() else { return };
        let mut n = 0;
        for &pl in shown {
            if let Some(orig) = res.scores.iter().find(|s| s.player == pl).map(|s| if s.orig_player > 0 { s.orig_player } else { pl }) {
                if !self.other.drop_players.contains(&(orig as usize)) {
                    self.other.drop_players.push(orig as usize);
                    n += 1;
                }
            }
        }
        if n > 0 {
            self.tab = 0;
            self.status = format!("합주자 {}을(를) 뺐습니다. 다시 넣으려면 '뺀 합주자 되살리기'", shown.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(", "));
        }
    }

    /// 재생 중에 다른 악보(또는 합주자)를 누르면 바로 그 악보를 재생한다.
    /// '전체'로 이어 듣는 중이면 그 장이 시작하는 곳으로 옮긴다.
    fn tab_switched(&mut self) {
        if !self.hearing_one() {
            // 여러 합주자를 함께 듣는 중: 같은 악보를 그대로 들으며 고른 장이 시작하는 곳으로 옮긴다
            let target = self.sheet.as_ref().and_then(|sh| {
                let k = self.result.as_ref().map(|r| r.sheet_number(self.tab).0)?;
                sh.starts.get(k - 1).map(|s| sh.unit_to_ms(s.0))
            });
            if let Some(ms) = target {
                self.sheet_line = None;
                self.commit_seek(ms);
            }
            return;
        }
        let count = self.score_texts.len();
        if count > 1 && self.other.play_all {
            // 한 사람의 장을 이어 듣는 중: 고른 장이 시작하는 곳으로 옮긴다 (재생 중이면 그 자리부터 이어서)
            self.refresh_sheet();
            let target = self.sheet.as_ref().and_then(|sh| {
                let k = self.result.as_ref().map(|r| r.sheet_number(self.tab).0)?;
                sh.starts.get(k - 1).map(|s| sh.unit_to_ms(s.0))
            });
            if let Some(ms) = target {
                self.commit_seek(ms);
            }
            return;
        }
        if !self.player.is_playing() {
            return; // 멈춰 있으면 고른 악보가 새로 그려지고 처음부터 듣는다
        }
        self.player.stop();
        self.was_playing = false;
        self.refresh_sheet();
        self.seek_ms = 0.0;
        self.sheet_line = None;
        self.toggle_play();
    }

    fn play_label(&self) -> String {
        if self.player.is_playing() {
            return "■ 정지".into();
        }
        let count = self.score_texts.len();
        if !self.hearing_one() {
            format!("▶ 합주 듣기 ({}명)", self.heard_players().len())
        } else if count > 1 && self.other.play_all {
            "▶ 전체 듣기".into()
        } else if count > 1 {
            match self.result.as_ref().map(|r| r.sheet_number(self.tab.min(count - 1))) {
                Some((k, n)) if n > 1 => format!("▶ 악보 {} 듣기", k),
                _ => "▶ 듣기".into(),
            }
        } else {
            "▶ 듣기".into()
        }
    }

    fn save_preview(&mut self) {
        if self.result.is_none() {
            return;
        }
        let (scores, label, tail) = match self.preview_scores() {
            Ok(x) => x,
            Err(e) => {
                self.status = e;
                return;
            }
        };
        let name = format!("{}{}_mml.mid", stem(&self.path), tail);
        if let Some(p) = rfd::FileDialog::new().set_title(format!("미리듣기 MIDI 저장 ({})", label)).add_filter("MIDI", &["mid"]).set_file_name(&name).save_file() {
            let shift = self.result.as_ref().unwrap().sound_shift;
            match write_song_preview(&scores, &p.to_string_lossy(), shift, self.preview_prog(), false, self.song.as_ref()) {
                Ok(skipped) => {
                    self.status = format!("{} 미리듣기 MIDI를 저장했습니다{}", label, if skipped > 0 { format!(" · 범위 밖 음 {}개는 건너뜀", skipped) } else { String::new() })
                }
                Err(e) => self.error("저장 실패", &e.to_string()),
            }
        }
    }

    /// 화면에서 고친 MML(악보 고치기·MML 칸·AI)을 반영한 결과 (저장은 이것으로)
    fn edited_result(&self) -> Option<ConvResult> {
        let mut res = self.result.clone()?;
        for (s, t) in res.scores.iter_mut().zip(self.score_texts.iter()) {
            let mut parts = split_clipboard(t.trim());
            if parts.is_empty() {
                continue;
            }
            parts.resize(s.parts.len().max(parts.len()), String::new());
            s.parts = parts;
        }
        Some(res)
    }

    fn save_text(&mut self) {
        let Some(res) = self.edited_result() else { return };
        let name = format!("{}_mml.txt", stem(&self.path));
        if let Some(p) = rfd::FileDialog::new().add_filter("텍스트", &["txt"]).set_file_name(&name).save_file() {
            match crate::pyfmt::write_text(&p, res.text() + "\n") {
                Ok(_) => self.status = "결과를 저장했습니다".into(),
                Err(e) => self.error("저장 실패", &e.to_string()),
            }
        }
    }

    fn mobile_export(&mut self, ctx: &egui::Context) {
        let Some(song) = self.song.clone() else {
            self.info("안내", "먼저 파일을 여세요");
            return;
        };
        match crate::convert::mobile_export(&song, &self.convert_options()) {
            Ok(m) => {
                if let Some(first) = m.sheets.first() {
                    let t = crate::convert::MobileExport::clipboard(first);
                    self.copy(ctx, &t);
                }
                let name = format!("{}_모바일.txt", stem(&self.path));
                let saved = rfd::FileDialog::new()
                    .add_filter("텍스트", &["txt"])
                    .set_file_name(&name)
                    .save_file()
                    .map(|p| crate::pyfmt::write_text(&p, m.text() + "\n").map(|_| p));
                let n = m.sheets.len();
                let edited = self.result.as_ref().is_some_and(|r| r.scores.iter().zip(self.score_texts.iter()).any(|(s, t)| s.clipboard() != t.trim()));
                let warn = if edited { " · 모바일용은 원곡에서 새로 만들어서 악보에서 고친 내용은 들어가지 않았어요" } else { "" };
                self.status = match saved {
                    Some(Ok(p)) => format!("모바일용 {}장: 첫 장을 클립보드에 복사했고 전체는 {} 에 저장했습니다{}", n, p.display(), warn),
                    Some(Err(e)) => format!("모바일용 첫 장은 복사했지만 저장하지 못했습니다: {}{}", e, warn),
                    None => format!("모바일용 {}장 중 첫 장을 클립보드에 복사했습니다{}", n, warn),
                };
            }
            Err(e) => self.error("모바일용 내보내기 실패", &e.to_string()),
        }
    }

    fn save_split(&mut self) {
        let Some(res) = self.edited_result() else { return };
        if let Some(folder) = rfd::FileDialog::new().set_title("악보를 저장할 폴더 선택").pick_folder() {
            match write_split(&res, &folder.to_string_lossy(), &stem(&self.path)) {
                Ok(paths) => {
                    let extra: Vec<&String> = paths.iter().filter(|p| p.starts_with('(')).collect();
                    let n = paths.len() - extra.len();
                    self.status = format!("악보 {}장과 전체 파일을 저장했습니다{}", n.saturating_sub(1), extra.first().map(|e| format!(" {}", e)).unwrap_or_default());
                }
                Err(e) => self.error("저장 실패", &e.to_string()),
            }
        }
    }

    fn copy(&mut self, ctx: &egui::Context, s: &str) {
        let ok = arboard::Clipboard::new().and_then(|mut c| c.set_text(s.to_string())).is_ok();
        if !ok {
            ctx.copy_text(s.to_string());
        }
        self.status = "복사했습니다. 게임 작곡 창에서 '클립보드에서 읽기'를 누르세요".into();
    }

    // ---------- 직접 입력 ----------
    fn direct_parts(&mut self) -> Option<(Vec<String>, BTreeMap<usize, usize>)> {
        let mut parts = Vec::new();
        let mut joined = BTreeMap::new();
        for (k, pieces) in self.direct_saved.iter().enumerate() {
            let cleaned: Vec<String> = pieces.iter().map(|t| clean_part(t)).collect();
            for (j, piece) in cleaned.iter().enumerate() {
                if let Err(e) = parse_part(piece) {
                    let name = if cleaned.len() == 1 { PART_NAMES[k].to_string() } else { format!("{}-{}", PART_NAMES[k], j + 1) };
                    self.direct_status = format!("{}: {}", name, e);
                    return None;
                }
            }
            parts.push(join_fragments(&cleaned));
            joined.insert(k, cleaned.iter().filter(|x| !x.is_empty()).count());
        }
        if parts.iter().all(|p| p.is_empty()) {
            self.direct_status = "MML 내용이 없습니다".into();
            return None;
        }
        Some((parts, joined))
    }

    fn direct_convert(&mut self) {
        if self.loading.is_some() {
            self.direct_status = "파일을 불러오는 중이에요. 끝난 뒤 다시 눌러 주세요".into();
            return;
        }
        let Some((parts, joined)) = self.direct_parts() else { return };
        self.saved.keep_original = true;
        self.save_settings();
        match song_from_parts(parts, Some(joined)) {
            Ok(song) => {
                self.path.clear();
                self.new_song_reset("직접입력MML.txt");
                self.loaded_now("직접입력MML.txt", song);
                if let Some(r) = &self.result {
                    self.direct_status = format!("악보 {}장으로 나눴습니다. 메인 창의 탭에서 듣거나 저장하세요", r.scores.len());
                }
            }
            Err(e) => self.direct_status = e.to_string(),
        }
    }

    fn direct_copy_joined(&mut self, ctx: &egui::Context) {
        let Some((parts, _)) = self.direct_parts() else { return };
        let text = format!("MML@{};", parts.join(","));
        let _ = arboard::Clipboard::new().and_then(|mut c| c.set_text(text.clone())).map_err(|_| ctx.copy_text(text));
        self.direct_status = "조각을 합친 MML을 복사했습니다. 한 장 한도를 넘을 수 있으니 게임에는 나눈 악보를 넣으세요".into();
    }

    // ---------- AI ----------
    fn ai_choices(&self) -> ai::Choices {
        ai_choices_static()
    }
}

/// AI 명령에 알려 주는 설정 고르기 목록 (정해진 값이라 서버 허용 지시문 목록을 만들 때도 쓴다)
pub fn ai_choices_static() -> ai::Choices {
    {
        let mut c = ai::Choices::new();
        c.insert("instrument".into(), INSTRUMENTS.iter().map(|i| i.0.to_string()).collect());
        let mut q: Vec<String> = QUALITY_PRESETS.iter().map(|q| q.0.to_string()).collect();
        q.push(QUALITY_AUTO.into());
        c.insert("quality".into(), q);
        let r: Vec<String> = rank_order().iter().map(|s| s.to_string()).collect();
        c.insert("rank".into(), r);
        c.insert("sustain".into(), SUSTAIN_LABELS.iter().map(|x| x.0.to_string()).collect());
        c.insert("gap_mode".into(), GAP_LABELS.iter().map(|x| x.0.to_string()).collect());
        c.insert("triplet".into(), TRIPLET_LABELS.iter().map(|x| x.0.to_string()).collect());
        c.insert("volume".into(), VOLUME_LABELS.iter().map(|x| x.0.to_string()).collect());
        c.insert("fit".into(), FIT_LABELS.iter().map(|x| x.0.to_string()).collect());
        c.insert("players".into(), PLAYER_CHOICES.iter().map(|x| x.to_string()).collect());
        c.insert("ensemble_by".into(), ENSEMBLE_BY.iter().map(|x| x.to_string()).collect());
        c.insert("drum_style".into(), crate::convert::DRUM_STYLES.iter().map(|x| x.to_string()).collect());
        c
    }
}

impl App {
    fn ai_state(&self) -> serde_json::Map<String, Value> {
        let o = &self.other;
        let s = &self.saved;
        let v = json!({
            "speed_percent": o.speed, "fixed_bpm": o.fixed_bpm, "cut_start_sec": o.cut_start, "cut_end_sec": o.cut_end, "transpose": o.transpose, "low_limit": s.low_limit,
            "tempo_all_parts": o.tempo_all, "no_song": o.no_song, "split_players": s.split_players,
            "keep_original": s.keep_original, "ensemble_fix": s.ensemble_fix, "instrument": s.instrument,
            "quality": o.quality, "rank": o.rank, "sustain": s.sustain, "gap_mode": s.gap_mode, "triplet": o.triplet,
            "volume": o.volume, "fit": o.fit, "part_volume": s.part_vol,
            "ensemble": s.ensemble, "players": s.players, "ensemble_by": s.ensemble_by,
            "drums": s.drums, "player_instruments": s.player_insts.join(","), "auto_drums": s.auto_drums,
            "drum_compact": s.drum_compact, "drum_merge": s.drum_merge, "auto_bass": s.auto_bass,
            "drum_style": s.drum_style,
            "track_roles": self.roles.iter().enumerate().map(|(i, r)| format!("{}:{}", i + 1, r)).collect::<Vec<_>>().join(",")
        });
        v.as_object().cloned().unwrap()
    }

    fn ai_set(&mut self, values: &serde_json::Map<String, Value>) {
        for (k, v) in values {
            let (b, i, st) = (v.as_bool(), v.as_i64(), v.as_str().map(|x| x.to_string()));
            match k.as_str() {
                "speed_percent" => if let Some(i) = i { self.other.speed = i },
                "fixed_bpm" => if let Some(i) = i { self.other.fixed_bpm = i },
                "cut_start_sec" => if let Some(i) = i { self.other.cut_start = i.max(0) },
                "remove_players" => {
                    if let Some(s) = st.clone() {
                        let ps: Vec<i64> = s.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                        self.remove_players(&ps);
                    }
                }
                "restore_players" => if b == Some(true) { self.other.drop_players.clear() },
                "cut_end_sec" => if let Some(i) = i { self.other.cut_end = i.max(0) },
                "transpose" => if let Some(i) = i { self.other.transpose = i },
                "low_limit" => if let Some(b) = b { self.saved.low_limit = b },
                "tempo_all_parts" => if let Some(b) = b { self.other.tempo_all = b },
                "no_song" => if let Some(b) = b { self.other.no_song = b },
                "split_players" => if let Some(b) = b { self.saved.split_players = b },
                "keep_original" => if let Some(b) = b { self.saved.keep_original = b },
                "ensemble_fix" => if let Some(b) = b { self.saved.ensemble_fix = b },
                "instrument" => if let Some(s) = st { self.saved.instrument = s },
                "quality" => if let Some(s) = st { self.other.quality = s },
                "rank" => if let Some(s) = st { self.other.rank = s },
                "sustain" => if let Some(s) = st { self.saved.sustain = s },
                "gap_mode" => if let Some(s) = st { self.saved.gap_mode = s },
                "triplet" => if let Some(s) = st { self.other.triplet = s },
                "volume" => if let Some(s) = st { self.other.volume = s },
                "fit" => if let Some(s) = st { self.other.fit = s },
                "ensemble" => if let Some(b) = b { self.saved.ensemble = b },
                "players" => if let Some(s) = st.filter(|s| PLAYER_CHOICES.contains(&s.as_str())) { self.saved.players = s },
                "ensemble_by" => if let Some(s) = st.filter(|s| ENSEMBLE_BY.contains(&s.as_str())) { self.saved.ensemble_by = s },
                "drums" => if let Some(b) = b { self.saved.drums = b },
                "auto_drums" => if let Some(b) = b { self.saved.auto_drums = b },
                "drum_compact" => if let Some(b) = b { self.saved.drum_compact = b },
                "auto_bass" => if let Some(b) = b { self.saved.auto_bass = b },
                "drum_merge" => if let Some(b) = b { self.saved.drum_merge = b },
                "drum_style" => if let Some(s) = st.filter(|s| crate::convert::DRUM_STYLES.contains(&s.as_str())) { self.saved.drum_style = s },
                "track_roles" => {
                    if let Some(s) = st {
                        for item in s.split(',') {
                            if let Some((n, r)) = item.split_once(':') {
                                if let Ok(n) = n.trim().parse::<usize>() {
                                    if n >= 1 && n <= self.roles.len() && ROLE_LABELS.iter().any(|x| x.0 == r.trim()) {
                                        self.roles[n - 1] = r.trim().to_string();
                                    }
                                }
                            }
                        }
                    }
                }
                "player_instruments" => {
                    if let Some(s) = st {
                        self.saved.player_insts = s.split(',').take(8).map(|x| x.trim().to_string()).collect();
                    }
                }
                "part_volume" => {
                    if let Some(a) = v.as_array() {
                        for (j, x) in a.iter().take(3).enumerate() {
                            self.saved.part_vol[j] = x.as_i64().unwrap_or(0);
                        }
                    }
                }
                _ => {}
            }
        }
        if values.contains_key("quality") {
            self.quality_chosen();
        }
        self.save_settings();
    }

    fn ai_run(&mut self) {
        let command = self.ai_entry.trim().to_string();
        self.ai_run_cmd(&command);
    }

    fn ai_run_cmd(&mut self, command: &str) {
        let command = command.trim().to_string();
        if command.is_empty() {
            self.ai_label = "명령을 적어 주세요".into();
            return;
        }
        self.ai_last_cmd = command.clone();
        let relay = ai::relay_url();
        let choices = self.ai_choices();
        let info = self.ai_song_info();
        let mml = self.ai_mml();
        let body = ai::build_request(&command, &Value::Object(self.ai_state()), &info, mml.as_ref(), &choices);
        let (tx, rx) = channel();
        self.ai_rx = Some(rx);
        self.ai_for = Some((self.path.clone(), self.score_texts.clone()));
        self.ai_label = "Claude가 생각하는 중…".into();
        std::thread::spawn(move || {
            let r = ai::ask_relay(&body, VERSION, &relay).map(|d| ai::changes_to_dict(&d, &choices)).map_err(|e| e.0);
            let _ = tx.send(r);
        });
    }

    fn ai_song_info(&self) -> Value {
        let Some(song) = &self.song else { return json!({"열린 곡": "없음"}) };
        let tracks: Vec<String> = song.tracks.iter().zip(self.roles.iter()).enumerate()
            .map(|(i, (t, r))| format!("{}. {}{} ({}) 배정: {}", i + 1, t.name, if t.is_drum { " [드럼]" } else { "" }, t.describe(), r)).collect();
        let mut info = json!({"파일": base_name(&self.path), "트랙": tracks});
        if let Some(res) = &self.result {
            let sheets: Vec<Value> = res
                .scores
                .iter()
                .enumerate()
                .map(|(i, s)| json!({"장": i + 1, "합주자": s.player, "악기": s.instrument, "글자 수": s.lengths(), "한도": res.limits}))
                .collect();
            info["악보"] = json!(sheets);
            info["안내"] = json!(res.warnings);
            let t: Vec<i64> = res.tempos.iter().map(|t| t.1).take(20).collect();
            info["템포"] = json!(t);
        }
        info
    }

    fn ai_mml(&self) -> Option<Value> {
        self.result.as_ref()?;
        let mut sheets = serde_json::Map::new();
        let res = self.result.as_ref()?;
        for (i, text) in self.score_texts.iter().enumerate() {
            let t = text.trim();
            let parts = if t.is_empty() { vec![] } else { split_parts(t) };
            let mut m = serde_json::Map::new();
            if let Some(sc) = res.scores.get(i) {
                if sc.player != 0 {
                    m.insert("합주자".into(), json!(sc.player));
                }
                if !sc.instrument.is_empty() {
                    m.insert("악기".into(), json!(sc.instrument));
                }
            }
            for (k, name) in PART_NAMES.iter().enumerate() {
                m.insert(name.to_string(), json!(parts.get(k).cloned().unwrap_or_default()));
            }
            sheets.insert(format!("악보 {}", i + 1), Value::Object(m));
        }
        Some(Value::Object(sheets))
    }

    /// AI 가 고친 MML 을 결과 글에 넣는다. (고친 곳 수, 못 넣은 이유들)
    fn apply_mml_edits(&mut self, edits: &[(usize, usize, String)], edit_players: &[Option<i64>]) -> (usize, Vec<String>) {
        let before = self.score_texts.clone();
        let before_scores = self.result.as_ref().map(|r| r.scores.clone());
        let limits = self.result.as_ref().map(|r| r.limits).unwrap_or([i64::MAX; 3]);
        let mut done = 0;
        let mut problems = Vec::new();
        // 장 지우기는 뒤에서부터 (번호가 밀리지 않게)
        let mut dels: Vec<usize> = edits.iter().filter(|e| e.1 == 4).map(|e| e.0).collect();
        dels.sort();
        dels.dedup();
        for &d in dels.iter().rev() {
            if d < self.score_texts.len() && self.score_texts.len() > 1 {
                self.score_texts.remove(d);
                if let Some(res) = self.result.as_mut() {
                    if d < res.scores.len() {
                        res.scores.remove(d);
                    }
                }
                done += 1;
            } else {
                problems.push(format!("악보 {}은(는) 지울 수 없음", d + 1));
            }
        }
        self.tab = self.tab.min(self.score_texts.len().saturating_sub(1));
        for (ei, (sheet, part, mml)) in edits.iter().enumerate() {
            if *part == 4 {
                continue;
            }
            if *part == 3 {
                // 장 전체 (세 파트) 바꾸기 또는 새 장 붙이기
                let mut parts = split_clipboard(mml.trim());
                if parts.len() > 3 {
                    problems.push(format!("악보 {}: 파트가 3개를 넘음", sheet + 1));
                    continue;
                }
                while parts.len() < 3 {
                    parts.push(String::new());
                }
                if let Some((k, e)) = parts.iter().enumerate().find_map(|(k, p)| parse_part(p).err().map(|e| (k, e))) {
                    problems.push(format!("악보 {} {}: MML 오류 ({})", sheet + 1, PART_NAMES[k], e));
                    continue;
                }
                for (k, p) in parts.iter().enumerate() {
                    let len = p.chars().count() as i64;
                    if len > limits[k] {
                        problems.push(format!("악보 {} {}: 글자 수 {}이 한도 {}를 넘음", sheet + 1, PART_NAMES[k], len, limits[k]));
                    }
                }
                let text = format!("MML@{};", parts.join(","));
                if *sheet < self.score_texts.len() {
                    self.score_texts[*sheet] = text;
                    done += 1;
                } else if *sheet >= self.score_texts.len() {
                    // 새 장: 뒤에 붙인다. player 가 있으면 그 합주자(없는 번호면 새 합주자)의 다음 장으로
                    let want = edit_players.get(ei).copied().flatten();
                    if let Some(res) = self.result.as_mut() {
                        if let Some(last) = res.scores.last().cloned() {
                            let (player, start, inst) = match want {
                                Some(p) if p >= 1 => {
                                    let mine: Vec<&Score> = res.scores.iter().filter(|s| s.player == p).collect();
                                    match mine.last() {
                                        Some(m) => (p, m.end, m.instrument.clone()),
                                        None => (p, 0.0, String::new()), // 새 합주자: 곡 처음부터
                                    }
                                }
                                _ => (last.player, last.end, last.instrument.clone()),
                            };
                            // 장 길이는 파트 중 가장 긴 것 (0 이면 그 장에 음을 넣을 수 없음)
                            let len = parts.iter().filter_map(|p| parse_part(p).ok().map(|r| r.2)).fold(0.0f64, f64::max);
                            let mut sc = Score::new(parts.clone(), start, start + len.trunc());
                            sc.player = player;
                            sc.instrument = inst;
                            res.scores.push(sc);
                            self.score_texts.push(text);
                            done += 1;
                        }
                    }
                } else {
                    problems.push(format!("악보 {} 없음", sheet + 1));
                }
                continue;
            }
            let Some(text) = self.score_texts.get(*sheet).cloned() else {
                problems.push(format!("악보 {} 없음", sheet + 1));
                continue;
            };
            if let Err(e) = parse_part(mml) {
                problems.push(format!("악보 {} {}: MML 오류 ({})", sheet + 1, PART_NAMES[*part], e));
                continue;
            }
            let mut parts = split_clipboard(text.trim());
            while parts.len() < 3 {
                parts.push(String::new());
            }
            if parts[*part] == *mml {
                continue;
            }
            let len = mml.chars().count() as i64;
            if len > limits[*part] {
                problems.push(format!("악보 {} {}: 글자 수 {}이 한도 {}를 넘음", sheet + 1, PART_NAMES[*part], len, limits[*part]));
            }
            parts[*part] = mml.clone();
            while parts.len() > 1 && parts.last().map(|p| p.is_empty()).unwrap_or(false) && parts.len() > 3 {
                parts.pop();
            }
            self.score_texts[*sheet] = format!("MML@{};", parts.join(","));
            done += 1;
        }
        // 고친 장에서 파트 길이가 서로 다르면 알린다 (합주·다음 장이 어긋날 수 있음)
        let mut touched: Vec<usize> = edits.iter().map(|e| e.0).collect();
        touched.sort();
        touched.dedup();
        for i in touched {
            if let Some(text) = self.score_texts.get(i) {
                let lens: Vec<f64> = split_clipboard(text.trim()).iter().filter(|p| !p.is_empty()).filter_map(|p| parse_part(p).ok().map(|r| r.2)).collect();
                if let (Some(lo), Some(hi)) = (lens.iter().cloned().reduce(f64::min), lens.iter().cloned().reduce(f64::max)) {
                    if hi - lo > 1.0 {
                        problems.push(format!("악보 {}: 파트 길이가 서로 달라요 ({:.1}~{:.1}박) 합주가 어긋날 수 있어요", i + 1, lo / 96.0, hi / 96.0));
                    }
                }
            }
        }
        if done > 0 {
            self.ai_undo_texts = Some(before);
            self.ai_undo_scores = before_scores;
            // 장 수가 바뀌었을 수 있어 악보에서 고른 자리·되돌리기는 비운다
            self.edit_sel = None;
            self.edit_undo.clear();
            self.mml_mark = None;
            if self.player.is_playing() {
                self.player.stop();
            }
        }
        (done, problems)
    }

    fn poll_ai(&mut self) {
        let Some(rx) = &self.ai_rx else { return };
        let Ok(r) = rx.try_recv() else { return };
        self.ai_rx = None;
        // 묻는 동안 다른 곡을 열었으면 그 곡에 적용하지 않는다
        let asked = self.ai_for.take();
        if asked.as_ref().is_some_and(|(p, _)| *p != self.path) {
            self.ai_label = "AI 답이 왔지만 그사이 다른 곡을 열어서 적용하지 않았어요".into();
            return;
        }
        let same_text = asked.as_ref().is_none_or(|(_, t)| *t == self.score_texts);
        match r {
            Err(e) => self.ai_label = e,
            Ok(data) => {
                let choices = self.ai_choices();
                let (changes, rejected) = ai::validate(&data, &choices);
                let reply = data.get("reply").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let mut edits = ai::mml_edits(&data);
                let mut note = reply;
                if !edits.is_empty() && !same_text {
                    // 묻는 사이 MML 이 바뀌었으면 옛 글 기준의 고침을 새 글에 덮어쓰지 않는다
                    edits.clear();
                    note = format!("{} (묻는 사이 MML이 바뀌어 MML 고침은 적용하지 않았어요)", note).trim().to_string();
                }
                if !changes.is_empty() {
                    self.ai_undo = Some(self.ai_state());
                    self.ai_undo_texts = None;
                    let before = self.fingerprint();
                    self.ai_set(&changes);
                    // 설정과 MML 고침을 함께 원하면: 새 MML 이 만들어진 뒤 같은 명령으로 한 번 더 묻는다
                    let wants_mml = !edits.is_empty() || data.get("reply").and_then(|v| v.as_str()).map(|r| r.contains("한 번 더")).unwrap_or(false);
                    let already = self.ai_last_cmd.contains("앞 단계에서 설정은 이미 바꿨다");
                    if wants_mml && !already && !self.ai_entry.trim().is_empty() {
                        let cmd = format!(
                            "{}\n(앞 단계에서 설정은 이미 바꿨다. 이제 새로 만들어진 MML 에서 설정으로 안 되는 부분만 mml_edits 로 고친다. changes 는 비운다)",
                            self.ai_entry.trim()
                        );
                        if self.fingerprint() == before {
                            self.ai_followup = None;
                            self.ai_run_cmd(&cmd);
                            return;
                        }
                        self.ai_followup = Some(cmd);
                        note += "  (설정을 바꿨고, 새 MML이 만들어지면 이어서 MML도 고칩니다…)";
                    }
                } else if !edits.is_empty() {
                    let (done, problems) = self.apply_mml_edits(&edits, &ai::mml_edit_players(&data));
                    if done > 0 {
                        note += &format!("  (MML {}곳을 고쳤습니다. 마음에 안 들면 '되돌리기')", done);
                    }
                    if !problems.is_empty() {
                        note += &format!("  (적용 못 함: {})", problems.join(", "));
                    }
                }
                if !rejected.is_empty() {
                    note += &format!("  (범위 밖이라 무시: {})", rejected.join(", "));
                }
                self.ai_label = if note.is_empty() { "바꿀 설정이 없습니다".into() } else { note };
            }
        }
    }

    // ---------- 업데이트 ----------
    fn start_update_check(&mut self, manual: bool) {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(updater::check(VERSION));
        });
        self.update_rx = Some((rx, manual));
    }

    fn poll_update(&mut self) {
        let Some((rx, manual)) = &self.update_rx else { return };
        let manual = *manual;
        let Ok(r) = rx.try_recv() else { return };
        self.update_rx = None;
        if r.status != updater::Status::Unknown {
            updater::mark_checked();
        }
        match r.status {
            updater::Status::New => self.dialogs.push(Dialog::UpdateOffer(r)),
            updater::Status::Latest if manual => self.info("업데이트 확인", &format!("최신 버전이에요 (v{}).", VERSION)),
            updater::Status::Unknown if manual => self.info("업데이트 확인", &format!("업데이트를 확인하지 못했어요.\n{}", r.reason)),
            _ => {}
        }
    }

    fn start_download(&mut self, r: &updater::CheckResult) {
        let Some(asset) = r.asset.clone() else {
            let _ = webbrowser::open(&r.page);
            return;
        };
        let dest = std::env::temp_dir().join(format!("MabiMML_update_{}", asset.name));
        let got = Arc::new(Mutex::new((0u64, asset.size)));
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let (g2, c2) = (got.clone(), cancel.clone());
        std::thread::spawn(move || {
            let r = updater::download(&asset.url, &dest, asset.size, &|a, b| *g2.lock().unwrap() = (a, b), &c2).map(|_| dest.clone());
            if r.is_err() {
                let _ = std::fs::remove_file(&dest);
            }
            let _ = tx.send(r);
        });
        self.download = Some(Download { name: r.asset.as_ref().unwrap().name.clone(), got, cancel, rx });
    }

    // ---------- 대화상자 ----------
    fn info(&mut self, title: &str, text: &str) {
        self.dialogs.push(Dialog::Info(title.into(), text.into()));
    }
    fn error(&mut self, title: &str, text: &str) {
        self.dialogs.push(Dialog::Error(title.into(), text.into()));
    }

    // ---------- 그리기 ----------
    fn accent(&self, ui: &mut Ui, text: &str) -> egui::Response {
        let p = &self.pal;
        let b = egui::Button::new(RichText::new(text).color(Color32::WHITE).font(theme::bold(13.0)))
            .fill(p.wine)
            .stroke(egui::Stroke::new(1.0f32, p.wine_dark));
        ui.add(b)
    }

    fn banner(&mut self, ctx: &egui::Context) {
        let p = self.pal;
        egui::TopBottomPanel::top("banner")
            .exact_height(46.0)
            .frame(egui::Frame::none().fill(p.wine).inner_margin(egui::Margin::symmetric(12.0, 0.0)))
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(RichText::new("♪").font(theme::bold(22.0)).color(p.gold));
                    ui.label(RichText::new("마비노기 MML 변환기").font(theme::bold(17.0)).color(Color32::WHITE));
                    ui.add_space(8.0);
                    ui.label(RichText::new(format!("v{}  ·  MIDI, 악보, MML을 PC판 악보로", VERSION)).size(12.5).color(p.sub));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let tex = self.calendar_tex.get_or_insert_with(|| {
                            let img = theme::color_image(theme::CALENDAR_PNG).unwrap_or_else(|| egui::ColorImage::new([22, 22], Color32::WHITE));
                            ctx.load_texture("calendar", img, Default::default())
                        });
                        let r = ui
                            .add(egui::Button::image_and_text(
                                egui::Image::new((tex.id(), egui::vec2(22.0, 22.0))),
                                RichText::new(theme::CALENDAR_NAME).font(theme::bold(12.5)).color(Color32::WHITE),
                            ).frame(false))
                            .on_hover_text(theme::CALENDAR_URL)
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if r.clicked() {
                            let _ = webbrowser::open(theme::CALENDAR_URL);
                        }
                        ui.add_space(10.0);
                        let made = ui
                            .add(egui::Label::new(RichText::new(format!("제작 {}", AUTHOR)).size(12.5).color(p.sub)).sense(egui::Sense::click()))
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if made.clicked() {
                            self.info(
                                "프로그램 정보",
                                &format!("마비노기 MML 변환기 v{} (Rust판)\n\n제작: {}\n{}: {}\n\n함께 들어 있는 프로그램의 라이선스는 '라이선스' 폴더에 있습니다.", VERSION, AUTHOR, theme::CALENDAR_NAME, theme::CALENDAR_URL),
                            );
                        }
                        ui.add_space(6.0);
                        let fb_label = if self.fb_new_replies > 0 { format!("피드백 · 새 답변 {}", self.fb_new_replies) } else { "피드백 보내기".to_string() };
                        let fb_color = if self.fb_new_replies > 0 { p.gold } else { Color32::WHITE };
                        let fb = ui
                            .add(egui::Button::new(RichText::new(fb_label).font(theme::bold(12.5)).color(fb_color)).frame(false))
                            .on_hover_text("버그 제보·제안·질문을 게시판에 올리고, 내가 쓴 글의 답변을 봐요")
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if fb.clicked() {
                            self.fb_open = true;
                            self.fb_view = FbView::List;
                            self.fb_notice.clear();
                            self.load_board();
                        }
                        ui.add_space(10.0); // 빨간 점 자리
                        let nt = ui
                            .add(egui::Button::new(RichText::new("공지사항").font(theme::bold(12.5)).color(Color32::WHITE)).frame(false))
                            .on_hover_text(if self.nt_unread { "새 공지가 있어요" } else { "업데이트·점검 소식을 봐요" })
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if self.nt_unread {
                            let at = egui::pos2(nt.rect.right() + 4.0, nt.rect.top() + 6.0);
                            ui.painter().circle(at, 4.0, NT_DOT, egui::Stroke::new(1.5f32, p.wine));
                        }
                        if nt.clicked() {
                            self.open_notices();
                        }
                        ui.add_space(8.0);
                        let busy = self.update_rx.is_some() || self.download.is_some();
                        let up = ui
                            .add_enabled(
                                !busy,
                                egui::Button::new(RichText::new(if busy { "업데이트 확인 중…" } else { "업데이트" }).font(theme::bold(12.5)).color(Color32::WHITE)).frame(false),
                            )
                            .on_hover_text("새 버전이 있는지 확인하고, 있으면 바로 업데이트해요")
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if up.clicked() {
                            self.start_update_check(true);
                        }
                    });
                });
            });
        egui::TopBottomPanel::top("rule").exact_height(2.0).frame(egui::Frame::none().fill(p.gold)).show(ctx, |_| {});
    }

    fn combo(ui: &mut Ui, id: &str, value: &mut String, options: &[&str], width: f32) -> bool {
        let mut changed = false;
        egui::ComboBox::from_id_salt(id).selected_text(value.clone()).width(width).show_ui(ui, |ui| {
            for o in options {
                if ui.selectable_value(value, o.to_string(), *o).changed() {
                    changed = true;
                }
            }
        });
        changed
    }

    /// 곡을 열기 전 가운데 칸: 큰 열기 단추와 끌어 놓기 안내
    fn empty_state(&mut self, ui: &mut Ui) {
        let p = self.pal;
        let size = ui.available_size();
        egui::Frame::none().fill(p.panel).stroke(egui::Stroke::new(1.5f32, p.wine_soft)).rounding(6.0).inner_margin(16.0).show(ui, |ui| {
            ui.set_min_size(egui::vec2(size.x - 34.0, size.y - 36.0));
            ui.vertical_centered(|ui| {
                ui.add_space(((size.y - 260.0) / 2.0).max(10.0));
                ui.label(RichText::new("악보로 바꿀 곡을 여세요").font(theme::bold(18.0)));
                ui.add_space(14.0);
                // 단추 세 개를 가운데에: 폭을 재서 왼쪽 여백을 준다
                let w = 400.0f32.min(ui.available_width());
                ui.allocate_ui_with_layout(egui::vec2(w, 40.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    self.open_buttons(ui, true);
                });
                ui.add_space(14.0);
                ui.label(RichText::new("MIDI · 악보 PDF·그림 · MML · 음원(mp3·m4a·wav) 파일을\n이 칸에 끌어다 놓아도 돼요").color(p.muted));
                ui.add_space(18.0);
                ui.label(RichText::new("열면: 랭크·악기 고르기 → 듣기 → 복사해서 게임에 붙여 넣기").size(12.5).color(p.muted));
                if !self.status.is_empty() {
                    ui.add_space(18.0);
                    ui.add(egui::Label::new(RichText::new(self.status.clone()).color(p.ink)).wrap());
                }
            });
        });
    }

    /// 열기 단추 세 개 (위 줄과 곡을 열기 전 가운데 칸에서 같이 쓴다)
    fn open_buttons(&mut self, ui: &mut Ui, big: bool) {
        let sized = |t: &str| if big { RichText::new(t).size(15.0) } else { RichText::new(t) };
        let open = if big {
            ui.add(egui::Button::new(RichText::new("파일 열기…").size(15.0).color(Color32::WHITE).strong()).fill(self.pal.wine).min_size(egui::vec2(0.0, 34.0)))
        } else {
            self.accent(ui, "파일 열기…")
        };
        if open.on_hover_text("MIDI, MusicXML, 악보 PDF·그림, MML 텍스트, 음원(mp3·m4a·wav 등). 창에 끌어다 놓아도 됩니다").clicked() {
            self.open_file();
        }
        let h = if big { 34.0 } else { 0.0 };
        if ui
            .add(egui::Button::new(sized("음원·유튜브 채보…")).min_size(egui::vec2(0.0, h)))
            .on_hover_text("유튜브 링크나 음원 파일(mp3·m4a·wav 등)을 악보·MML로. 창에서 채보 방식(고품질 서버 포함)을 고릅니다")
            .clicked()
        {
            self.audio_file.clear();
            self.yt_err.clear();
            self.yt_open = true;
            self.start_quota();
        }
        let before = (self.saved.keep_original, self.saved.split_players);
        ui.menu_button(sized("MML 붙여넣기 ▼"), |ui| {
            if ui.button("클립보드에서 MML 읽기").on_hover_text("게임·모바일에서 복사한 MML을 읽어 PC판 악보로 바꿉니다").clicked() {
                self.paste_mobile();
                ui.close_menu();
            }
            if ui.button("MML 직접 입력…").clicked() {
                self.direct_open = true;
                ui.close_menu();
            }
            ui.separator();
            ui.checkbox(&mut self.saved.keep_original, "붙여넣은 MML은 원본 그대로 나누기")
                .on_hover_text("붙여넣은 3파트 MML을 편곡하지 않고 랭크 한도에 맞춰 나누기만 합니다 (조옮김만 적용)");
            ui.checkbox(&mut self.saved.split_players, "모바일 6파트 MML을 두 사람 악보로").on_hover_text("1~3파트와 4~6파트를 두 사람 PC 악보로");
        });
        if before != (self.saved.keep_original, self.saved.split_players) {
            self.save_settings();
        }
    }

    fn top_row(&mut self, ui: &mut Ui) {
        let has_song = self.song.is_some();
        ui.horizontal(|ui| {
            if has_song {
                self.open_buttons(ui, false);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.menu_button("설정 ▼", |ui| {
                    ui.horizontal(|ui| {
                        ui.label("색 테마");
                        let mut t = self.saved.color_theme.clone();
                        if Self::combo(ui, "theme", &mut t, &theme::THEME_NAMES, 80.0) {
                            self.saved.color_theme = t;
                            self.save_settings();
                        }
                    });
                    ui.separator();
                    ui.checkbox(&mut self.other.re_ocr, "PDF 다시 인식")
                        .on_hover_text("악보 PDF·그림을 열 때 예전 인식 결과를 쓰지 않고 처음부터 다시 인식합니다 (음원·MIDI에는 영향 없음)");
                    if ui.checkbox(&mut self.update_on_start, "시작할 때 업데이트 확인 (하루 한 번)").changed() {
                        updater::set_auto_check(self.update_on_start);
                    }
                    if ui.button("Audiveris 위치 설정…").on_hover_text("악보 PDF 인식에 쓰는 프로그램 위치").clicked() {
                        self.pick_audiveris();
                        ui.close_menu();
                    }
                    if ui.button("음원 채보 모델 출처·라이선스").clicked() {
                        self.info("음원 채보 모델 출처·라이선스", crate::audio::MODEL_CREDITS);
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.button("모든 설정 초기화…").clicked() {
                        self.dialogs.push(Dialog::ConfirmReset);
                        ui.close_menu();
                    }
                });
            });
        });
    }

    /// 파일 이름과 트랙 배정 요약 한 줄. '트랙 배정'을 누르면 트랙마다 역할을 고르는 칸이 펼쳐진다
    fn tracks_box(&mut self, ui: &mut Ui, height: f32) {
        let p = self.pal;
        let n = self.song.as_ref().map(|s| s.tracks.len()).unwrap_or(0);
        let manual = self.roles.iter().filter(|r| r.as_str() != ROLE_LABELS[0].0).count();
        egui::Frame::none().fill(p.panel).stroke(egui::Stroke::new(1.0f32, p.line)).rounding(4.0).inner_margin(egui::Margin::symmetric(8.0, 4.0)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let label = if self.tracks_open { "트랙 배정 ▲" } else { "트랙 배정 ▼" };
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button(label).on_hover_text("트랙마다 멜로디·화음1·화음2·제외를 직접 고릅니다").clicked() {
                        self.tracks_open = !self.tracks_open;
                    }
                    let how = if manual > 0 { format!("트랙 {}개 · 직접 배정 {}개", n, manual) } else { format!("트랙 {}개 · 자동 배정", n) };
                    ui.label(RichText::new(how).size(12.0).color(p.muted));
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(egui::Label::new(RichText::new(&self.file_label)).truncate()).on_hover_text(self.file_label.clone());
                    });
                });
            });
            self.cands_row(ui);
            if !self.tracks_open {
                return;
            }
            ui.label(RichText::new("자동: 위 성부부터 멜로디 → 화음1 → 화음2").size(12.0).color(p.muted));
            egui::ScrollArea::vertical().id_salt("tracks").max_height(height).auto_shrink([false, true]).show(ui, |ui| {
                if let Some(song) = &self.song {
                    let labels: Vec<&str> = ROLE_LABELS.iter().map(|x| x.0).collect();
                    for (i, t) in song.tracks.iter().enumerate() {
                        ui.horizontal(|ui| {
                            if i < self.roles.len() {
                                Self::combo(ui, &format!("role{}", i), &mut self.roles[i], &labels, 70.0);
                            }
                            let drum = if t.is_drum { " [드럼]" } else { "" };
                            ui.add(egui::Label::new(format!("{}. {}{} — {}", i + 1, t.name, drum, t.describe())).truncate());
                        });
                    }
                }
            });
        });
    }

    /// 왼쪽 설정 칸: 자주 쓰는 것은 펼쳐 두고, 세부 설정은 접어 둔다
    fn options_panel(&mut self, ui: &mut Ui) {
        let p = self.pal;
        let before = self.saved.clone();
        let head = |t: &str| RichText::new(t).font(theme::bold(14.0)).color(p.wine);
        // 시험용 사진: 접힌 칸도 모두 펼쳐서 찍는다
        let open_all = std::env::var_os("MABIMML_SHOT_OPEN").is_some();
        egui::ScrollArea::vertical().id_salt("options").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            // ── 기본
            egui::CollapsingHeader::new(head("기본")).id_salt("sec_basic").default_open(true).show(ui, |ui| {
                egui::Grid::new("g_basic").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                    ui.label("작곡 랭크");
                    let ranks: Vec<&str> = rank_order();
                    Self::combo(ui, "rank", &mut self.other.rank, &ranks, 80.0);
                    ui.end_row();

                    ui.label("변환 품질");
                    let mut q: Vec<&str> = QUALITY_PRESETS.iter().map(|x| x.0).collect();
                    q.push(QUALITY_AUTO);
                    let mut quality = self.other.quality.clone();
                    if Self::combo(ui, "quality", &mut quality, &q, 150.0) {
                        self.other.quality = quality;
                        self.quality_chosen();
                    }
                    ui.end_row();

                    ui.label("연주 악기");
                    let names: Vec<&str> = INSTRUMENTS.iter().map(|x| x.0).collect();
                    Self::combo(ui, "instrument", &mut self.saved.instrument, &names, 150.0);
                    ui.end_row();

                    ui.label("글자 수 넘으면");
                    Self::combo(ui, "fit", &mut self.other.fit, &FIT_LABELS.map(|x| x.0), 150.0);
                    ui.end_row();

                    ui.label("빠르기");
                    ui.horizontal(|ui| {
                        if ui.small_button("−10").clicked() {
                            self.other.speed = (self.other.speed - 10).clamp(10, 400);
                        }
                        ui.add(egui::DragValue::new(&mut self.other.speed).range(10..=400).suffix("%"));
                        if ui.small_button("+10").clicked() {
                            self.other.speed = (self.other.speed + 10).clamp(10, 400);
                        }
                    });
                    ui.end_row();

                    ui.label("음 높이");
                    ui.horizontal(|ui| {
                        if ui.small_button("−").on_hover_text("반음 내리기").clicked() {
                            self.nudge_pitch(Some(-1));
                        }
                        ui.add(egui::DragValue::new(&mut self.other.transpose).range(-48..=48).suffix(" 반음"));
                        if ui.small_button("+").on_hover_text("반음 올리기").clicked() {
                            self.nudge_pitch(Some(1));
                        }
                        if ui.small_button("원래대로").clicked() {
                            self.nudge_pitch(None);
                        }
                    });
                    ui.end_row();

                    ui.label("옥타브");
                    ui.horizontal(|ui| {
                        for (text, delta) in [("▼ 낮게", -12), ("▲ 높게", 12)] {
                            if ui.small_button(text).on_hover_text("곡 전체를 한 옥타브").clicked() {
                                self.nudge_pitch(Some(delta));
                            }
                        }
                    });
                    ui.end_row();
                });
                ui.checkbox(&mut self.saved.volume_boost, "볼륨 키우기").on_hover_text("곡 전체 소리가 작게 나올 때: 가장 센 음이 v15가 되게 모든 음의 세기를 함께 올립니다 (셈여림은 그대로)");
                ui.label(RichText::new(self.pitch_text()).size(12.0).color(p.wine));
                if !self.tempo_label.is_empty() {
                    ui.label(RichText::new(&self.tempo_label).size(12.0).color(p.muted));
                }
            });

            // ── 합주
            egui::CollapsingHeader::new(head("합주")).id_salt("sec_ensemble").default_open(true).show(ui, |ui| {
                ui.checkbox(&mut self.saved.ensemble, "합주로 나누기")
                    .on_hover_text("곡을 여러 사람이 함께 치도록 나눕니다. 합주자마다 멜로디·화음1·화음2 악보가 따로 생깁니다");
                if !self.saved.ensemble {
                    ui.label(RichText::new("켜면 합주자 수와 자동 베이스·드럼을 고를 수 있어요").size(12.0).color(p.muted));
                    return;
                }
                egui::Grid::new("g_ens").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                    ui.label("나누는 방식");
                    Self::combo(ui, "ensemble_by", &mut self.saved.ensemble_by, &ENSEMBLE_BY, 130.0)
                        ;
                    ui.end_row();
                    ui.label("합주자 수");
                    Self::combo(ui, "players", &mut self.saved.players, &PLAYER_CHOICES, 70.0);
                    ui.end_row();
                });
                let hint = if self.saved.ensemble_by == ENSEMBLE_BY[1] {
                    "원곡 트랙 악기마다 합주자를 둡니다. 인원을 정하면 악기를 합쳐 맞춥니다"
                } else {
                    "자동: 음을 빼지 않고 한 사람이 한 장에 들어가는 가장 적은 인원"
                };
                ui.add(egui::Label::new(RichText::new(hint).size(12.0).color(p.muted)).wrap());
                ui.checkbox(&mut self.saved.auto_bass, "베이스 자동으로 만들기").on_hover_text("곡 화음의 가장 낮은 음을 따라 베이스 합주자를 만듭니다");
                ui.checkbox(&mut self.saved.auto_drums, "드럼이 없으면 자동으로 만들기")
                    .on_hover_text("드럼 트랙이 없는 곡에 박자에 맞춘 드럼(킥·스네어·하이햇, 크래시와 필인)을 만듭니다");
                ui.label(RichText::new("합주자마다 악기는 가운데 '합주자' 줄에서 고릅니다. 드럼 세부 설정은 '고급 설정'에 있어요").size(12.0).color(p.muted));
            });

            // ── 고급 설정 (예전 '세부 변환'·'연주 맞춤'·드럼 세부를 한곳에)
            let sub = |ui: &mut Ui, t: &str| {
                ui.add_space(4.0);
                ui.label(RichText::new(t).font(theme::bold(12.5)).color(p.wine));
            };
            egui::CollapsingHeader::new(head("고급 설정")).id_salt("sec_adv").default_open(false).open(open_all.then_some(true)).show(ui, |ui| {
                sub(ui, "변환");
                egui::Grid::new("g_detail").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                    ui.label("양자화 격자");
                    ui.add_enabled_ui(self.other.quality != QUALITY_AUTO, |ui| {
                        let mut g = self.other.grid.to_string();
                        if Self::combo(ui, "grid", &mut g, &["8", "16", "32", "64"], 60.0) {
                            self.other.grid = g.parse().unwrap_or(64);
                            self.detail_changed();
                        }
                    });
                    ui.end_row();
                    ui.label("셋잇단");
                    Self::combo(ui, "triplet", &mut self.other.triplet, &TRIPLET_LABELS.map(|x| x.0), 110.0);
                    ui.end_row();
                    ui.label("볼륨");
                    Self::combo(ui, "volume", &mut self.other.volume, &VOLUME_LABELS.map(|x| x.0), 110.0);
                    ui.end_row();
                    if self.other.volume == VOLUME_LABELS[1].0 {
                        ui.label("고정 볼륨값");
                        ui.add(egui::DragValue::new(&mut self.other.fixed_vol).range(1..=15));
                        ui.end_row();
                    }
                    ui.label("볼륨 변화 최소");
                    ui.add_enabled_ui(self.other.quality != QUALITY_AUTO, |ui| {
                        if ui.add(egui::DragValue::new(&mut self.other.vol_step).range(1..=15)).changed() {
                            self.detail_changed();
                        }
                    });
                    ui.end_row();
                    ui.label("템포 고정");
                    ui.add(egui::DragValue::new(&mut self.other.fixed_bpm).range(0..=255).custom_formatter(|v, _| if v <= 0.0 { "원곡".into() } else { format!("{}", v as i64) }));
                    ui.end_row();
                    ui.label("페달");
                    Self::combo(ui, "sustain", &mut self.saved.sustain, &SUSTAIN_LABELS.map(|x| x.0), 120.0);
                    ui.end_row();
                    ui.label("앞 자르기");
                    ui.add(egui::DragValue::new(&mut self.other.cut_start).range(0..=7200).custom_formatter(|v, _| fmt_clock(v * 1000.0)))
                        .on_hover_text("이 시각 전은 버립니다 (그 시각이 든 마디 처음부터 남김)");
                    ui.end_row();
                    ui.label("뒤 자르기");
                    ui.add(egui::DragValue::new(&mut self.other.cut_end).range(0..=7200).custom_formatter(|v, _| if v <= 0.0 { "끝까지".into() } else { fmt_clock(v * 1000.0) }))
                        .on_hover_text("이 시각 뒤는 버립니다 (그 시각이 든 마디 끝까지 남김)");
                    ui.end_row();
                });
                ui.checkbox(&mut self.other.tempo_all, "템포를 모든 파트에 기록").on_hover_text("음 중간을 쪼개서라도 모든 파트에 템포를 적습니다");
                ui.checkbox(&mut self.other.no_song, "노래 파트 제외 한도").on_hover_text("노래 파트를 쓰지 않을 때의 글자 수 한도를 씁니다");

                sub(ui, "연주");
                ui.checkbox(&mut self.saved.low_limit, "o2e 아래 음 올리기").on_hover_text("류트 계열에서 안 나는 낮은 음을 옥타브 올립니다");
                ui.checkbox(&mut self.saved.align, "MIDI 시작을 마디선에 맞추기");
                ui.horizontal(|ui| {
                    ui.label("짧은 빈틈 메우기");
                    Self::combo(ui, "gaps", &mut self.saved.gap_mode, &GAP_LABELS.map(|x| x.0), 80.0);
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label("파트 음량").on_hover_text("-7~7");
                    for k in 0..3 {
                        ui.add(egui::DragValue::new(&mut self.saved.part_vol[k]).range(-7..=7).prefix(format!("{} ", PART_NAMES[k])));
                    }
                });
                ui.checkbox(&mut self.saved.compact, "글자 수 줄이기 (n번호, c-·b+)")
                    .on_hover_text("멀리 떨어진 한 음은 n번호로, 옥타브 경계 음은 c-·b+ 로 적어 글자를 줄입니다");
                ui.checkbox(&mut self.saved.ensemble_fix, "64비트 합주 밀림 보정");
                ui.checkbox(&mut self.saved.jabchiel, "자브키엘 악보집용")
                    .on_hover_text("여러 장일 때 장마다 세 파트 길이를 맞추고 템포를 모든 파트에 적습니다");
                // 64비트 이전 클라이언트용: 지금 게임엔 필요 없어 숨김. 예전에 켜 둔 사람만 끌 수 있게 보여 준다
                if self.saved.v0_tempo {
                    ui.checkbox(&mut self.saved.v0_tempo, "템포 앞 쉼표를 v0 음표로 (64비트 이전 클라이언트용)");
                }

                sub(ui, "드럼 (합주)");
                ui.checkbox(&mut self.saved.drums, "드럼 트랙은 드럼 합주자로").on_hover_text("MIDI 드럼 트랙을 마비노기 드럼 세트 합주자로 옮깁니다");
                ui.horizontal(|ui| {
                    ui.label("자동 반주 모양").on_hover_text("베이스·드럼을 자동으로 만들 때의 모양");
                    Self::combo(ui, "drum_style", &mut self.saved.drum_style, &crate::convert::DRUM_STYLES, 90.0);
                });
                ui.checkbox(&mut self.saved.drum_compact, "드럼 글자 아끼기")
                    .on_hover_text("고스트 스네어와 8분음표보다 잘게 친 하이햇을 빼고 볼륨을 한 가지로 적습니다");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.saved.drum_merge, "드럼 장 합치기")
                        .on_hover_text("드럼 합주자는 한도 안에서 여러 장을 한 장으로 합칩니다. 다른 합주자가 장을 바꾸는 자리에는 쉼을 넣습니다");
                    if self.saved.drum_merge {
                        ui.add(egui::DragValue::new(&mut self.saved.drum_merge_rest).range(0.0..=16.0).speed(0.25).fixed_decimals(2).prefix("쉼 ").suffix("박"))
                            .on_hover_text("다른 합주자가 다음 장을 시작하는 데 걸리는 시간만큼 드럼이 쉽니다. 게임에서 해 보고 맞추세요");
                    }
                });
            });
        });
        if self.saved != before {
            self.save_settings();
        }
    }

    fn action_bar(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        // 다시 만들기·저장·알림 한 줄 (듣기는 악보 보기 아래 재생 줄에 모았다)
        ui.horizontal(|ui| {
            if ui.button("다시 만들기").on_hover_text("지금 설정으로 악보를 처음부터 다시 만듭니다 (악보에서 직접 고친 것은 사라짐). 설정을 바꾸면 저절로 다시 만들어집니다").clicked() {
                self.convert(false);
            }
            ui.menu_button("저장 ▼", |ui| {
                if ui.button("결과 텍스트 저장…").clicked() {
                    self.save_text();
                    ui.close_menu();
                }
                if ui.button("악보별로 저장…").clicked() {
                    self.save_split();
                    ui.close_menu();
                }
                if ui.button("미리듣기 MIDI 저장…").clicked() {
                    self.save_preview();
                    ui.close_menu();
                }
                ui.separator();
                if ui.button("모바일용 저장…").on_hover_text("한 사람 6파트, 파트마다 2400자, 빈틈 메우기로 원곡에서 새로 만들어 저장합니다 (악보에서 고친 내용은 들어가지 않음). 첫 장은 클립보드에 복사").clicked() {
                    let ctx = ui.ctx().clone();
                    self.mobile_export(&ctx);
                    ui.close_menu();
                }
            });
            ui.add_space(6.0);
            ui.add(egui::Label::new(RichText::new(self.status.clone()).color(self.pal.muted)).truncate()).on_hover_text(self.status.clone());
        });        ui.horizontal(|ui| {
            ui.label("AI 명령");
            let w = ui.available_width() - 150.0;
            let r = ui.add(egui::TextEdit::singleline(&mut self.ai_entry).desired_width(w.max(100.0)).hint_text(AI_HINT));
            if r.lost_focus() && ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
                self.ai_run();
            }
            ui.add_enabled_ui(self.ai_rx.is_none(), |ui| {
                if self.accent(ui, "실행").clicked() {
                    self.ai_run();
                }
            });
            ui.add_enabled_ui(self.ai_undo.is_some() || self.ai_undo_texts.is_some(), |ui| {
                if ui.button("되돌리기").clicked() {
                    if let Some(t) = self.ai_undo_texts.take() {
                        // 장을 지우거나 붙였어도 그대로 되돌린다
                        if let (Some(res), Some(sc)) = (self.result.as_mut(), self.ai_undo_scores.take()) {
                            res.scores = sc;
                        }
                        self.score_texts = t;
                        self.tab = self.tab.min(self.score_texts.len().saturating_sub(1));
                        self.edit_sel = None;
                        self.edit_undo.clear();
                        self.mml_mark = None;
                        self.ai_label = "AI가 고친 MML을 되돌렸습니다".into();
                    } else if let Some(u) = self.ai_undo.take() {
                        self.ai_set(&u);
                        self.ai_label = "AI가 바꾼 설정을 되돌렸습니다".into();
                    }
                }
            });
        });
        // AI 답·안내 (비어 있으면 줄을 차지하지 않는다)
        if !self.ai_label.is_empty() {
            let r = ui.add(egui::Label::new(RichText::new(&self.ai_label).color(self.pal.muted)).wrap().sense(egui::Sense::click()));
            r.context_menu(|ui| {
                if ui.button("복사").clicked() {
                    let t = self.ai_label.clone();
                    self.copy(ctx, &t);
                    ui.close_menu();
                }
            });
        }
    }

    fn results(&mut self, ui: &mut Ui, ctx: &egui::Context, warn_lines: f32) {
        let p = self.pal;
        let tab_before = self.tab;
        // 안내 칸 (아래)
        // 스크롤 칸은 64 보다 작아지지 않는다 (egui 기본 최소 높이)
        let warn_h = (warn_lines * 17.0 + 8.0).max(64.0);
        let avail = ui.available_height();
        // 아래 안내 칸: 글 높이 + 테두리·여백(14) + 사이 간격(4). 그만큼을 빼고 남은 높이만 위에 쓴다
        let tabs_h = (avail - warn_h - 14.0 - 4.0 - 6.0).max(120.0);
        ui.allocate_ui(egui::vec2(ui.available_width(), tabs_h), |ui| {
            let count = self.score_texts.len();
            let res_opt = self.result.clone();
            let players = res_opt.as_ref().map(|r| r.players()).unwrap_or_default();
            let tab_button = |ui: &mut Ui, name: String, sel: bool| {
                let b = egui::Button::new(RichText::new(name).color(if sel { Color32::WHITE } else { p.ink }))
                    .fill(if sel { p.wine } else { p.hover })
                    .stroke(egui::Stroke::new(1.0f32, p.line));
                ui.add(b).clicked()
            };
            if let (Some(res), false) = (res_opt.as_ref(), players.is_empty()) {
                // 합주: 합주자를 고르고, 그 사람의 악보가 여러 장이면 장을 고른다
                let cur = self.tab.min(count.saturating_sub(1));
                let who = res.scores[cur].player;
                let (k, _) = res.sheet_number(cur);
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("합주자").font(theme::bold(13.0)));
                    for &pl in &players {
                        if tab_button(ui, self.player_name(pl), pl == who) {
                            let mine: Vec<usize> = (0..count).filter(|&j| res.scores[j].player == pl).collect();
                            self.tab = mine.get(k - 1).or(mine.first()).copied().unwrap_or(0);
                        }
                    }
                });
                // 악기·빼기는 따로 한 줄 (합주자 단추 줄 끝에 두면 콤보가 칸 밖으로 넘쳐 가운데 칸 전체가 넓어지며 잘렸음)
                ui.horizontal_wrapped(|ui| {
                    // 이 합주자의 연주 악기
                    let is_drum = res.scores.iter().any(|s| s.player == who && s.instrument == crate::convert::DRUM_KIT);
                    // 합주자를 뺐으면 번호가 당겨지므로 설정은 원래 번호로
                    let orig = res.scores.iter().find(|s| s.player == who).map(|s| if s.orig_player > 0 { s.orig_player } else { who }).unwrap_or(who);
                    if orig >= 1 && !is_drum {
                        let k = (orig - 1) as usize;
                        if self.saved.player_insts.len() <= k {
                            self.saved.player_insts.resize(k + 1, String::new());
                        }
                        let mut names: Vec<&str> = vec![PLAYER_INST_DEFAULT];
                        names.extend(INSTRUMENTS.iter().map(|x| x.0));
                        let mut v = if self.saved.player_insts[k].is_empty() { PLAYER_INST_DEFAULT.to_string() } else { self.saved.player_insts[k].clone() };
                        ui.label(format!("합주자 {} 악기", who)).on_hover_text("이 합주자가 칠 악기 (바꾸면 다시 만듭니다)");
                        if Self::combo(ui, &format!("mid_pinst{}", k), &mut v, &names, 110.0) {
                            self.saved.player_insts[k] = if v == PLAYER_INST_DEFAULT { String::new() } else { v };
                        }
                    }
                    if players.len() > 1 && ui.small_button(format!("합주자 {} 빼기", who)).on_hover_text("이 합주자를 합주에서 뺍니다 (뒤 합주자 번호는 앞으로 당겨짐)").clicked() {
                        self.remove_players(&[who]);
                    }
                    if !self.other.drop_players.is_empty() && ui.small_button("뺀 합주자 되살리기").clicked() {
                        self.other.drop_players.clear();
                        self.status = "뺀 합주자를 되살렸습니다".into();
                    }
                });
                let mine: Vec<usize> = (0..count).filter(|&j| res.scores[j].player == who).collect();
                if mine.len() > 1 {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("합주자 {}의 악보", who));
                        for (n, &j) in mine.iter().enumerate() {
                            if tab_button(ui, format!("악보 {}", n + 1), j == cur) {
                                self.tab = j;
                            }
                        }
                    });
                }
            } else {
                // 장이 많으면 여러 줄로 (긴 곡에서 뒤쪽 장 단추가 잘려 안 보이던 문제)
                ui.horizontal_wrapped(|ui| {
                    for i in 0..count {
                        if tab_button(ui, format!("악보 {}", i + 1), self.tab == i) {
                            self.tab = i;
                        }
                    }
                });
            }
            if self.tab != tab_before {
                // 다른 장을 보면 악보에서 고른 자리는 지난 장 것이므로 비운다
                self.edit_sel = None;
                self.mml_mark = None;
                self.tab_switched();
            }
            if self.score_texts.is_empty() {
                egui::Frame::none().fill(p.panel).stroke(egui::Stroke::new(1.0f32, p.line)).inner_margin(8.0).show(ui, |ui| {
                    ui.set_min_size(egui::vec2(ui.available_width(), ui.available_height() - 4.0));
                });
                return;
            }
            let i = self.tab.min(self.score_texts.len() - 1);
            let res = self.result.clone().unwrap();
            // 좁으면 글자 수 줄과 복사 단추 줄을 나눠 겹치지 않게
            let narrow = ui.available_width() < 960.0;
            let lens: Vec<i64> = split_clipboard(self.score_texts[i].trim()).iter().map(|p| p.chars().count() as i64).collect();
            if narrow {
                ui.horizontal_wrapped(|ui| {
                    for k in 0..3 {
                        let (len, lim) = (lens.get(k).copied().unwrap_or(0), res.limits[k]);
                        // 이름·숫자·막대가 한 줄에 다 들어가지 않으면 통째로 다음 줄로
                        if k > 0 && ui.available_size_before_wrap().x < length_meter_width(ui, PART_NAMES[k], len, lim) {
                            ui.end_row();
                        }
                        length_meter(ui, &p, PART_NAMES[k], len, lim);
                    }
                });
            }
            ui.horizontal_wrapped(|ui| {
                // 고친 글(직접 또는 AI)의 글자 수
                if !narrow {
                    for k in 0..3 {
                        length_meter(ui, &p, PART_NAMES[k], lens.get(k).copied().unwrap_or(0), res.limits[k]);
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center).with_main_wrap(true), |ui| {
                    if self.accent(ui, "클립보드에 복사").on_hover_text("세 파트를 MML@멜로디,화음1,화음2; 로 한꺼번에").clicked() {
                        let t = self.score_texts[i].trim().to_string();
                        self.copy(ctx, &t);
                    }
                    for k in (0..3).rev() {
                        if ui.button(format!("{} 복사", PART_NAMES[k])).on_hover_text("이 파트 MML만 복사 (게임 작곡 창의 그 칸에 붙여 넣기)").clicked() {
                            let parts = split_clipboard(self.score_texts[i].trim());
                            let t = parts.get(k).cloned().unwrap_or_default();
                            self.copy(ctx, &t);
                            let who = res.scores[i].player;
                            let whom = if who != 0 { format!("합주자 {} ", who) } else { String::new() };
                            self.status = if t.is_empty() {
                                format!("{}{} 파트는 비어 있습니다", whom, PART_NAMES[k])
                            } else {
                                format!("{}{} MML을 복사했습니다 ({}글자). 게임 작곡 창의 {} 칸에 붙여 넣으세요", whom, PART_NAMES[k], t.chars().count(), PART_NAMES[k])
                            };
                        }
                    }
                });
            });
            egui::Frame::none().fill(p.panel).stroke(egui::Stroke::new(1.0f32, p.line)).inner_margin(6.0).show(ui, |ui| {
                // 테두리 여백(6+6+2)만큼 줄여서 아래 안내 칸을 밀어내지 않게
                let mml_h = (ui.available_height() - 14.0).max(40.0);
                egui::ScrollArea::vertical().id_salt("mml").max_height(mml_h).auto_shrink([false, false]).show(ui, |ui| {
                    // 악보에서 고른 음을 칠한다
                    let mark = self.mml_mark.filter(|m| m.0 == i && m.2 > m.1).map(|m| (m.1, m.2));
                    let ink = ui.visuals().text_color();
                    let mut layouter = |ui: &Ui, text: &str, wrap: f32| {
                        let font = egui::TextStyle::Monospace.resolve(ui.style());
                        let fmt = egui::TextFormat { font_id: font, color: ink, ..Default::default() };
                        let mut job = egui::text::LayoutJob::default();
                        match mark {
                            Some((a, b)) => {
                                let byte = |c: usize| text.char_indices().nth(c).map(|x| x.0).unwrap_or(text.len());
                                let (ba, bb) = (byte(a), byte(b));
                                job.append(&text[..ba], 0.0, fmt.clone());
                                job.append(
                                    &text[ba..bb],
                                    0.0,
                                    egui::TextFormat { background: Color32::from_rgb(0xFF, 0xD3, 0x9A), color: Color32::BLACK, ..fmt.clone() },
                                );
                                job.append(&text[bb..], 0.0, fmt);
                            }
                            None => job.append(text, 0.0, fmt),
                        }
                        job.wrap.max_width = wrap;
                        ui.fonts(|f| f.layout_job(job))
                    };
                    let out = egui::TextEdit::multiline(&mut self.score_texts[i])
                        .id(egui::Id::new(("mml_text", i)))
                        .font(egui::TextStyle::Monospace)
                        .desired_width(f32::INFINITY)
                        .desired_rows(8)
                        .frame(false)
                        .layouter(&mut layouter)
                        .show(ui);
                    if out.response.changed() {
                        self.mml_mark = None;
                    }
                    if let (Some((a, _)), true) = (mark, self.mml_scroll) {
                        let r = out.galley.pos_from_ccursor(egui::text::CCursor::new(a)).translate(out.galley_pos.to_vec2());
                        ui.scroll_to_rect(r.expand(24.0), Some(egui::Align::Center));
                        self.mml_scroll = false;
                    }
                    // 글 커서를 옮기면 악보에서 그 자리를 보여 준다
                    if out.response.has_focus() {
                        if let Some(cr) = out.cursor_range {
                            self.mml_cursor_moved(i, cr.primary.ccursor.index);
                        }
                    }
                });
            });
        });
        ui.add_space(4.0);
        egui::Frame::none().stroke(egui::Stroke::new(1.0f32, p.line)).inner_margin(6.0).show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("warn").max_height(warn_h).auto_shrink([false, false]).show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(&self.warnings).size(12.5)).wrap());
            });
        });
    }

    // ---------- 공지사항 ----------
    /// 공지 목록을 뒤에서 받아 온다
    fn load_notices(&mut self) {
        if self.nt_rx.is_some() {
            return;
        }
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(notices::fetch(VERSION, &notices::notices_url()));
        });
        self.nt_rx = Some(rx);
    }

    fn poll_notices(&mut self) {
        let Some(rx) = &self.nt_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(list)) => {
                self.nt_rx = None;
                self.nt_unread = notices::has_unread(&list, notices::seen_id());
                if self.nt_sel.is_none_or(|id| !list.iter().any(|n| n.id == id)) {
                    self.nt_sel = list.first().map(|n| n.id);
                }
                self.nt_list = Some(list);
                self.nt_err = None;
            }
            Ok(Err(e)) => {
                self.nt_rx = None;
                self.nt_err = Some(e);
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.nt_rx = None;
                self.nt_err = Some(notices::LOAD_ERROR.into());
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }

    fn open_notices(&mut self) {
        self.nt_open = true;
        self.nt_seen_before = notices::seen_id();
        self.load_notices();
    }

    /// 지금 오른쪽에 보이는 공지 번호
    fn nt_current(&self) -> Option<u64> {
        let list = self.nt_list.as_ref()?;
        self.nt_sel.filter(|id| list.iter().any(|n| n.id == *id)).or_else(|| list.first().map(|n| n.id))
    }

    /// 공지 하나의 댓글을 뒤에서 받아 온다 (실패해도 다른 기능엔 영향 없음)
    fn load_comments(&mut self, id: u64) {
        if self.nt_c.rx.is_some() {
            return;
        }
        if self.nt_c.for_id != Some(id) {
            self.nt_c.list = None;
            self.nt_c.confirm = None;
            self.nt_c.status = None;
        }
        self.nt_c.for_id = Some(id);
        self.nt_c.err = None;
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send((id, notices::fetch_comments(VERSION, &notices::notices_url(), id)));
        });
        self.nt_c.rx = Some(rx);
    }

    fn poll_comments(&mut self) {
        if let Some(rx) = &self.nt_c.rx {
            match rx.try_recv() {
                Ok((id, r)) => {
                    self.nt_c.rx = None;
                    if self.nt_c.for_id == Some(id) {
                        match r {
                            Ok(list) => {
                                // 목록 칸의 댓글 수도 받은 것에 맞춘다 (승인 대기 빼고)
                                if list.len() < 200 {
                                    if let Some(n) = self.nt_list.as_mut().and_then(|l| l.iter_mut().find(|n| n.id == id)) {
                                        n.comment_count = list.iter().filter(|c| !c.pending).count() as u64;
                                    }
                                }
                                self.nt_c.list = Some(list);
                                self.nt_c.err = None;
                            }
                            Err(e) => self.nt_c.err = Some(e),
                        }
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.nt_c.rx = None;
                    self.nt_c.err = Some(notices::COMMENTS_ERROR.into());
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(rx) = &self.nt_c.send_rx {
            let got = match rx.try_recv() {
                Ok(v) => Some(v),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Some((0, Err(notices::comment_error_text("server_error")))),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
            };
            if let Some((id, r)) = got {
                self.nt_c.send_rx = None;
                match r {
                    Ok(c) => {
                        self.nt_c.draft.clear();
                        let text = if c.pending { "댓글을 올렸어요. 제작자가 확인한 뒤에 다른 사람에게 보여요" } else { "댓글을 올렸어요" };
                        self.nt_c.status = Some((text.into(), false));
                        if self.nt_c.for_id == Some(id) {
                            self.load_comments(id);
                        }
                    }
                    Err(e) => self.nt_c.status = Some((e, true)),
                }
            }
        }
        if let Some(rx) = &self.nt_c.del_rx {
            let got = match rx.try_recv() {
                Ok(v) => Some(v),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Some((0, Err(notices::comment_error_text("server_error")))),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
            };
            if let Some((id, r)) = got {
                self.nt_c.del_rx = None;
                self.nt_c.confirm = None;
                match r {
                    Ok(()) => self.nt_c.status = Some(("댓글을 지웠어요".into(), false)),
                    Err(e) => self.nt_c.status = Some((e, true)),
                }
                if self.nt_c.for_id == Some(id) {
                    self.load_comments(id);
                }
            }
        }
    }

    /// 댓글 쓰기·지우기 (네트워크는 뒤에서)
    fn comment_act(&mut self, act: CommentAct) {
        let Some(id) = self.nt_current() else {
            return;
        };
        match act {
            CommentAct::Send => {
                if self.nt_c.send_rx.is_some() {
                    return;
                }
                if let Err(code) = notices::check_comment(&self.nt_c.draft) {
                    self.nt_c.status = Some((notices::comment_error_text(code), true));
                    return;
                }
                let (nick, body) = (self.fb_nick.clone(), self.nt_c.draft.clone());
                let (tx, rx) = channel();
                std::thread::spawn(move || {
                    let _ = tx.send((id, notices::post_comment(VERSION, &notices::notices_url(), id, &nick, &body)));
                });
                self.nt_c.send_rx = Some(rx);
                self.nt_c.status = Some(("보내는 중…".into(), false));
            }
            CommentAct::AskDelete(cid) => self.nt_c.confirm = Some(cid),
            CommentAct::CancelDelete => self.nt_c.confirm = None,
            CommentAct::Delete(cid) => {
                if self.nt_c.del_rx.is_some() {
                    return;
                }
                let (tx, rx) = channel();
                std::thread::spawn(move || {
                    let _ = tx.send((id, notices::delete_comment(VERSION, &notices::notices_url(), id, cid)));
                });
                self.nt_c.del_rx = Some(rx);
                self.nt_c.status = Some(("지우는 중…".into(), false));
            }
        }
    }

    fn notices_window(&mut self, ctx: &egui::Context) {
        self.poll_notices();
        self.poll_comments();
        if self.nt_rx.is_some() || self.nt_c.rx.is_some() || self.nt_c.send_rx.is_some() || self.nt_c.del_rx.is_some() {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
        if !self.nt_open {
            return;
        }
        // 보이는 공지가 바뀌면 그 공지의 댓글을 받는다
        if let Some(cur) = self.nt_current() {
            if self.nt_c.for_id != Some(cur) && self.nt_c.rx.is_none() {
                self.load_comments(cur);
            }
        }
        // 열어 본 공지는 읽은 것으로
        if let Some(list) = &self.nt_list {
            if self.nt_unread {
                notices::mark_seen(list);
                self.nt_unread = false;
            }
        }
        let mut open = true;
        let mut pick: Option<u64> = None;
        let mut reload = false;
        let mut acts: Vec<CommentAct> = Vec::new();
        let mut draft = std::mem::take(&mut self.nt_c.draft);
        egui::Window::new("공지사항")
            .id(egui::Id::new("notice_board"))
            .open(&mut open)
            .default_pos(ctx.screen_rect().center())
            .pivot(egui::Align2::CENTER_CENTER)
            .resizable(false)
            .collapsible(false)
            .show(ctx, |ui| {
                ui.set_width(NT_W);
                self.notices_ui(ui, &mut pick, &mut reload, &mut draft, &mut acts);
            });
        self.nt_c.draft = draft;
        if let Some(id) = pick {
            self.nt_sel = Some(id);
        }
        if reload {
            self.load_notices();
            if let Some(cur) = self.nt_current() {
                self.load_comments(cur);
            }
        }
        for a in acts {
            self.comment_act(a);
        }
        if !open {
            self.nt_open = false;
        }
    }

    /// 공지 창 안: 왼쪽 목록(고정·날짜·제목), 오른쪽 본문
    fn notices_ui(&self, ui: &mut Ui, pick: &mut Option<u64>, reload: &mut bool, draft: &mut String, acts: &mut Vec<CommentAct>) {
        let p = self.pal;
        let loading = self.nt_rx.is_some();
        ui.horizontal(|ui| {
            ui.label(RichText::new("업데이트·점검 소식").size(12.5).color(p.muted));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add_enabled(!loading, egui::Button::new(if loading { "불러오는 중…" } else { "새로 고침" })).clicked() {
                    *reload = true;
                }
            });
        });
        ui.add_space(4.0);
        let center = |ui: &mut Ui, text: &str, color: Color32| {
            ui.allocate_ui(egui::vec2(NT_W, NT_H), |ui| {
                ui.set_min_size(egui::vec2(NT_W, NT_H));
                ui.centered_and_justified(|ui| {
                    ui.label(RichText::new(text).size(13.5).color(color));
                });
            });
        };
        let list = match (&self.nt_list, &self.nt_err) {
            (Some(list), _) if !list.is_empty() => list,
            (_, Some(e)) => return center(ui, e, p.muted),
            (None, None) => return center(ui, "불러오는 중…", p.muted),
            _ => return center(ui, "아직 공지가 없어요", p.muted),
        };
        let sel = self.nt_sel.and_then(|id| list.iter().find(|n| n.id == id)).or(list.first());
        ui.horizontal_top(|ui| {
            // 왼쪽 목록
            ui.allocate_ui_with_layout(egui::vec2(NT_LIST_W, NT_H), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_min_size(egui::vec2(NT_LIST_W, NT_H));
                egui::ScrollArea::vertical().id_salt("nt_list").max_height(NT_H).auto_shrink([false, false]).show(ui, |ui| {
                    let title_font = egui::FontId::proportional(13.5);
                    let bold = theme::bold(13.5);
                    let small = egui::FontId::proportional(11.5);
                    for n in list {
                        let (rect, resp) = ui.allocate_exact_size(egui::vec2(NT_LIST_W - 12.0, 46.0), egui::Sense::click());
                        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                        let painter = ui.painter();
                        let chosen = sel.is_some_and(|s| s.id == n.id);
                        if chosen {
                            painter.rect_filled(rect, 4.0, p.select);
                        } else if resp.hovered() {
                            painter.rect_filled(rect, 4.0, p.hover);
                        }
                        painter.line_segment([rect.left_bottom(), rect.right_bottom()], egui::Stroke::new(1.0f32, p.line));
                        let mut x = rect.left() + 8.0;
                        let y1 = rect.top() + 14.0;
                        if n.pinned {
                            let g = painter.text(egui::pos2(x, y1), egui::Align2::LEFT_CENTER, "고정", theme::bold(12.0), p.wine);
                            x = g.right() + 6.0;
                        }
                        if n.id > self.nt_seen_before {
                            let g = painter.text(egui::pos2(x, y1), egui::Align2::LEFT_CENTER, "새", theme::bold(12.0), NT_DOT);
                            x = g.right() + 6.0;
                        }
                        let f = if n.pinned { bold.clone() } else { title_font.clone() };
                        let t = fit_text(ui, &n.title, &f, rect.right() - x - 6.0);
                        painter.with_clip_rect(rect).text(egui::pos2(x, y1), egui::Align2::LEFT_CENTER, t, f, p.ink);
                        let date = feedback::short_time(&n.created_at);
                        let g = painter.text(egui::pos2(rect.left() + 8.0, rect.top() + 34.0), egui::Align2::LEFT_CENTER, date, small.clone(), p.muted);
                        if n.comment_count > 0 {
                            painter.text(egui::pos2(g.right() + 8.0, rect.top() + 34.0), egui::Align2::LEFT_CENTER, format!("댓글 {}", n.comment_count), small.clone(), p.wine);
                        }
                        if resp.clicked() {
                            *pick = Some(n.id);
                        }
                    }
                });
            });
            ui.separator();
            // 오른쪽 본문
            ui.allocate_ui_with_layout(egui::vec2(NT_W - NT_LIST_W - 16.0, NT_H), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_min_size(egui::vec2(NT_W - NT_LIST_W - 16.0, NT_H));
                let Some(n) = sel else {
                    return;
                };
                ui.vertical(|ui| {
                    ui.horizontal_wrapped(|ui| {
                        if n.pinned {
                            ui.label(RichText::new("[고정]").font(theme::bold(15.0)).color(p.wine));
                        }
                        ui.label(RichText::new(&n.title).font(theme::bold(15.0)).color(p.ink));
                    });
                    let mut meta = feedback::short_time(&n.created_at);
                    if n.edited() {
                        meta.push_str(&format!(" · 고침 {}", feedback::short_time(&n.updated_at)));
                    }
                    ui.label(RichText::new(meta).size(12.0).color(p.muted));
                    ui.separator();
                    egui::ScrollArea::vertical().id_salt(("nt_body", n.id)).max_height(NT_H - 64.0 - NT_WRITE_H).auto_shrink([false, false]).show(ui, |ui| {
                        for line in n.body.lines() {
                            if line.trim().is_empty() {
                                ui.add_space(8.0);
                                continue;
                            }
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 0.0;
                                for (text, is_link) in notices::link_spans(line) {
                                    if is_link {
                                        let r = ui
                                            .link(RichText::new(&text).size(13.5).color(p.wine))
                                            .on_hover_text(&text)
                                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                                        if r.clicked() {
                                            let _ = webbrowser::open(&text);
                                        }
                                    } else {
                                        ui.add(egui::Label::new(RichText::new(&text).size(13.5).color(p.ink)).wrap());
                                    }
                                }
                            });
                        }
                        ui.add_space(14.0);
                        self.comments_list_ui(ui, n, acts);
                    });
                    ui.separator();
                    self.comment_write_ui(ui, draft, acts);
                });
            });
        });
    }

    /// 공지 본문 아래: 댓글 목록 (닉네임, 제작자 표시, 시각, 내용, 내 댓글 지우기)
    fn comments_list_ui(&self, ui: &mut Ui, n: &notices::Notice, acts: &mut Vec<CommentAct>) {
        let p = self.pal;
        let c = &self.nt_c;
        let mine_list = c.list.as_ref().filter(|_| c.for_id == Some(n.id));
        let shown = mine_list.map(|l| l.iter().filter(|x| !x.pending).count() as u64).unwrap_or(n.comment_count);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
        ui.painter().line_segment([rect.left_center(), rect.right_center()], egui::Stroke::new(1.0f32, p.line));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("댓글 {}", shown)).font(theme::bold(13.5)).color(p.ink));
            if c.rx.is_some() {
                ui.label(RichText::new("불러오는 중…").size(11.5).color(p.muted));
            }
        });
        if let Some(e) = &c.err {
            ui.label(RichText::new(e).size(12.5).color(p.muted));
            return;
        }
        let Some(list) = mine_list else {
            return;
        };
        if list.is_empty() {
            ui.label(RichText::new("아직 댓글이 없어요. 첫 댓글을 남겨 보세요").size(12.5).color(p.muted));
            return;
        }
        let deleting = c.del_rx.is_some();
        for cm in list {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(RichText::new(&cm.nickname).font(theme::bold(12.5)).color(if cm.is_admin { p.wine } else { p.ink }));
                if cm.is_admin {
                    ui.label(RichText::new(" 제작자 ").font(theme::bold(11.0)).color(Color32::WHITE).background_color(p.wine));
                }
                if cm.mine {
                    ui.label(RichText::new("내 댓글").size(11.0).color(p.muted));
                }
                if cm.pending {
                    ui.label(RichText::new("승인 대기").font(theme::bold(11.0)).color(theme::WARN))
                        .on_hover_text("제작자가 확인한 뒤에 다른 사람에게 보여요");
                }
                ui.label(RichText::new(feedback::short_time(&cm.created_at)).size(11.0).color(p.muted));
                if cm.mine && !cm.is_admin {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if c.confirm == Some(cm.id) {
                            if ui.small_button("취소").clicked() {
                                acts.push(CommentAct::CancelDelete);
                            }
                            if ui.add_enabled(!deleting, egui::Button::new(RichText::new("지우기").size(11.5).color(theme::OVER)).small()).clicked() {
                                acts.push(CommentAct::Delete(cm.id));
                            }
                            ui.label(RichText::new("지울까요?").size(11.5).color(theme::OVER));
                        } else if ui.small_button("지우기").on_hover_text("내 댓글 지우기").clicked() {
                            acts.push(CommentAct::AskDelete(cm.id));
                        }
                    });
                }
            });
            ui.add(egui::Label::new(RichText::new(&cm.body).size(13.0).color(p.ink)).wrap());
        }
    }

    /// 공지 창 아래쪽: 댓글 쓰기 칸 (닉네임은 의견 보내기 닉네임, 300자 카운터, 보내기)
    fn comment_write_ui(&self, ui: &mut Ui, draft: &mut String, acts: &mut Vec<CommentAct>) {
        let p = self.pal;
        let c = &self.nt_c;
        let nick = feedback::nickname(&self.fb_nick);
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("닉네임: {}", nick)).size(11.5).color(p.muted))
                .on_hover_text("피드백 보내기에서 쓰는 닉네임이에요. 비우면 '익명'");
        });
        let sending = c.send_rx.is_some();
        ui.add(
            egui::TextEdit::multiline(draft)
                .id_salt("nt_comment_draft")
                .hint_text("공지에 댓글 쓰기")
                .desired_rows(2)
                .desired_width(f32::INFINITY)
                .char_limit(notices::MAX_COMMENT)
                .interactive(!sending),
        );
        let len = draft.trim().chars().count();
        ui.horizontal(|ui| {
            if let Some((text, is_err)) = &c.status {
                let t = fit_text(ui, text, &egui::FontId::proportional(12.0), ui.available_width() - 130.0);
                ui.label(RichText::new(t).size(12.0).color(if *is_err { theme::OVER } else { theme::OK })).on_hover_text(text);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let can = !sending && len > 0 && len <= notices::MAX_COMMENT;
                if ui.add_enabled(can, egui::Button::new(if sending { "보내는 중…" } else { "보내기" })).clicked() {
                    acts.push(CommentAct::Send);
                }
                let col = if len > notices::MAX_COMMENT { theme::OVER } else if len + 30 > notices::MAX_COMMENT { theme::WARN } else { p.muted };
                ui.label(RichText::new(format!("{}/{}", len, notices::MAX_COMMENT)).size(11.5).color(col));
            });
        });
    }

    // ---------- 피드백 게시판 ----------
    fn poll_feedback(&mut self) {
        if let Some(rx) = &self.fb_rx {
            if let Ok(r) = rx.try_recv() {
                self.fb_rx = None;
                match r {
                    Ok(id) => {
                        self.fb_text.clear();
                        self.fb_attach = false;
                        self.fb_status.clear();
                        self.fb_view = FbView::List;
                        let no = id.strip_prefix("fb_").unwrap_or(&id);
                        self.fb_notice = if no.is_empty() { "글을 올렸어요. 고맙습니다!".into() } else { format!("{}번 글을 올렸어요. 고맙습니다!", no) };
                        self.load_board();
                    }
                    Err(e) => self.fb_status = e,
                }
            }
        }
        if let Some(rx) = &self.fb_list_rx {
            if let Ok(r) = rx.try_recv() {
                self.fb_list_rx = None;
                match r {
                    Ok(items) => {
                        let total = feedback::reply_total(&items);
                        let seen = feedback::seen_replies();
                        if total < seen {
                            feedback::set_seen_replies(total); // 제작자가 답변을 지운 경우
                        }
                        self.fb_new_replies = total.saturating_sub(seen);
                        self.fb_list = Some(items);
                        self.fb_list_err = None;
                    }
                    Err(e) => self.fb_list_err = Some(e),
                }
            }
        }
    }

    /// 내가 쓴 글 목록을 서버에서 다시 받아 온다 (뒤에서)
    fn load_board(&mut self) {
        if self.fb_list_rx.is_some() {
            return;
        }
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(feedback::fetch_mine(VERSION, &feedback::feedback_url()));
        });
        self.fb_list_rx = Some(rx);
    }

    /// 글쓰기 화면의 내용을 올린다 (뒤에서)
    fn board_submit(&mut self) {
        if self.fb_rx.is_some() || self.fb_text.trim().is_empty() {
            return;
        }
        let attach = self.fb_attach && !self.score_texts.is_empty();
        let f = feedback::Feedback {
            nickname: self.fb_nick.clone(),
            kind: feedback::kind_value(&self.fb_kind).to_string(),
            message: self.fb_text.clone(),
            // 답장은 게시판 안에서 하므로 받을 곳은 보내지 않음 (서버에서 선택 항목)
            contact: String::new(),
            song: if attach { base_name(&self.path) } else { String::new() },
            mml: if attach { self.score_texts.join("\n\n") } else { String::new() },
        };
        config::set(feedback::CFG_NICK, json!(self.fb_nick.trim()));
        self.fb_status.clear();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(feedback::send(&f, VERSION, &feedback::feedback_url()));
        });
        self.fb_rx = Some(rx);
    }

    fn feedback_window(&mut self, ctx: &egui::Context) {
        self.poll_feedback();
        if self.fb_rx.is_some() || self.fb_list_rx.is_some() {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
        if !self.fb_open {
            return;
        }
        let mut open = true;
        let mut send = false;
        let mut reload = false;
        let mut go: Option<FbView> = None;
        let view = self.fb_view.clone();
        egui::Window::new("피드백 게시판")
            .id(egui::Id::new("fb_board"))
            .open(&mut open)
            .default_pos(ctx.screen_rect().center())
            .pivot(egui::Align2::CENTER_CENTER)
            .resizable(false)
            .collapsible(false)
            .show(ctx, |ui| {
                ui.set_width(FB_W);
                match &view {
                    FbView::List => self.board_list_ui(ui, &mut go, &mut reload),
                    FbView::Read(id) => self.board_read_ui(ui, id, &mut go),
                    FbView::Write => send = self.board_write_ui(ui, &mut go),
                }
            });
        if send {
            self.board_submit();
        }
        if reload {
            self.fb_notice.clear();
            self.load_board();
        }
        if let Some(v) = go {
            self.fb_notice.clear();
            if v == FbView::Write {
                self.fb_status.clear();
            }
            self.fb_view = v;
        }
        // 목록을 봤으니 새 답변 표시를 끈다
        if self.fb_view == FbView::List && self.fb_new_replies > 0 {
            if let Some(items) = &self.fb_list {
                feedback::set_seen_replies(feedback::reply_total(items));
                self.fb_new_replies = 0;
            }
        }
        if !open {
            self.fb_open = false;
        }
    }

    /// 게시판 목록: 번호 · 분류 · 제목 · 글쓴이 · 날짜 · 상태 · 답변
    fn board_list_ui(&self, ui: &mut Ui, go: &mut Option<FbView>, reload: &mut bool) {
        let p = self.pal;
        ui.horizontal(|ui| {
            ui.label(RichText::new("내가 쓴 글과 제작자 답변만 보여요 (이 PC 기준)").size(12.5).color(p.muted));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.accent(ui, "글쓰기").clicked() {
                    *go = Some(FbView::Write);
                }
                let loading = self.fb_list_rx.is_some();
                if ui.add_enabled(!loading, egui::Button::new(if loading { "불러오는 중…" } else { "새로 고침" })).clicked() {
                    *reload = true;
                }
            });
        });
        if !self.fb_notice.is_empty() {
            ui.label(RichText::new(&self.fb_notice).font(theme::bold(12.5)).color(theme::OK));
        }
        ui.add_space(4.0);
        // 머리줄
        let font = egui::FontId::proportional(13.0);
        let head = theme::bold(12.5);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(FB_W, 24.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, 4.0, p.hover);
        for (i, name) in FB_HEAD.iter().enumerate() {
            let (x, w) = FB_COLS[i];
            let at = if FB_CENTER[i] { egui::pos2(rect.left() + x + w / 2.0, rect.center().y) } else { egui::pos2(rect.left() + x, rect.center().y) };
            let align = if FB_CENTER[i] { egui::Align2::CENTER_CENTER } else { egui::Align2::LEFT_CENTER };
            ui.painter().text(at, align, *name, head.clone(), p.muted);
        }
        let empty_box = |ui: &mut Ui, text: &str, color: Color32| {
            ui.add_space(28.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(text).color(color));
            });
            ui.add_space(28.0);
        };
        let items = match (&self.fb_list, &self.fb_list_err) {
            (Some(items), _) if !items.is_empty() => items,
            (_, Some(e)) => {
                let color = if *e == feedback::ListError::NotYet { p.muted } else { theme::OVER };
                empty_box(ui, &e.text(), color);
                return;
            }
            (None, None) => {
                empty_box(ui, "불러오는 중…", p.muted);
                return;
            }
            _ => {
                empty_box(ui, "아직 쓴 글이 없어요. '글쓰기'를 눌러 첫 글을 남겨 보세요.", p.muted);
                return;
            }
        };
        egui::ScrollArea::vertical().id_salt("fb_list").max_height(360.0).auto_shrink([false, true]).show(ui, |ui| {
            for it in items {
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(FB_W, 30.0), egui::Sense::click());
                let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                let painter = ui.painter();
                if resp.hovered() {
                    painter.rect_filled(rect, 4.0, p.select);
                }
                painter.line_segment([rect.left_bottom(), rect.right_bottom()], egui::Stroke::new(1.0f32, p.line));
                let date = feedback::short_time(&it.created_at);
                let date = date.get(5..).unwrap_or(&date).to_string(); // "11-18 10:02"
                let answered = !it.replies.is_empty();
                let cells: [(String, Color32, bool); 7] = [
                    (it.number().to_string(), p.muted, false),
                    (feedback::kind_label(&it.kind).to_string(), p.wine, true),
                    (it.title(60), p.ink, false),
                    (it.nickname.clone(), p.ink, false),
                    (date, p.muted, false),
                    (it.status_label().to_string(), if answered { p.wine } else { p.muted }, answered),
                    (if answered { format!("{}개", it.replies.len()) } else { "-".into() }, if answered { p.wine } else { p.muted }, answered),
                ];
                for (i, (text, color, bold)) in cells.into_iter().enumerate() {
                    let (x, w) = FB_COLS[i];
                    let cell = egui::Rect::from_min_size(egui::pos2(rect.left() + x, rect.top()), egui::vec2(w, rect.height()));
                    let f = if bold { theme::bold(13.0) } else { font.clone() };
                    let (at, align) = if FB_CENTER[i] { (cell.center(), egui::Align2::CENTER_CENTER) } else { (cell.left_center(), egui::Align2::LEFT_CENTER) };
                    let text = fit_text(ui, &text, &f, w - 8.0);
                    painter.with_clip_rect(cell).text(at, align, text, f, color);
                }
                if resp.clicked() {
                    *go = Some(FbView::Read(it.id.clone()));
                }
            }
        });
    }

    /// 글 보기: 글 전체와 제작자 답변
    fn board_read_ui(&self, ui: &mut Ui, id: &str, go: &mut Option<FbView>) {
        let p = self.pal;
        ui.horizontal(|ui| {
            if ui.button("← 목록").clicked() {
                *go = Some(FbView::List);
            }
        });
        ui.add_space(4.0);
        let Some(it) = self.fb_list.as_ref().and_then(|l| l.iter().find(|x| x.id == id)) else {
            ui.label(RichText::new("글을 찾지 못했어요. 목록을 새로 고쳐 주세요.").color(p.muted));
            return;
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("[{}]", feedback::kind_label(&it.kind))).font(theme::bold(14.0)).color(p.wine));
            ui.label(RichText::new(it.headline(40)).font(theme::bold(14.0)).color(p.ink));
        });
        ui.horizontal(|ui| {
            let mut meta = format!("{}번 · {} · {}", it.number(), it.nickname, feedback::short_time(&it.created_at));
            if !it.song.is_empty() {
                meta.push_str(&format!(" · 곡 {}", it.song));
            }
            ui.label(RichText::new(meta).size(12.5).color(p.muted));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let done = !it.replies.is_empty();
                ui.label(RichText::new(it.status_label()).font(theme::bold(12.5)).color(if done { p.wine } else { p.muted }));
            });
        });
        ui.separator();
        egui::ScrollArea::vertical().id_salt("fb_read").max_height(380.0).auto_shrink([false, true]).show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(&it.message).size(13.5)).wrap());
            ui.add_space(10.0);
            if it.replies.is_empty() {
                egui::Frame::none().stroke(egui::Stroke::new(1.0f32, p.line)).rounding(6.0).inner_margin(10.0).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("아직 답변이 없어요. 답변이 달리면 위쪽 '피드백' 버튼에 알려 드려요.").size(12.5).color(p.muted));
                });
            }
            for r in &it.replies {
                egui::Frame::none().fill(p.hover).rounding(6.0).inner_margin(10.0).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(format!("제작자 답변 · {}", feedback::short_time(&r.created_at))).font(theme::bold(12.5)).color(p.wine));
                    ui.add(egui::Label::new(&r.message).wrap());
                });
                ui.add_space(6.0);
            }
        });
    }

    /// 글쓰기. '등록'을 눌렀으면 true.
    fn board_write_ui(&mut self, ui: &mut Ui, go: &mut Option<FbView>) -> bool {
        let p = self.pal;
        let sending = self.fb_rx.is_some();
        let has_mml = !self.score_texts.is_empty();
        let mut send = false;
        ui.horizontal(|ui| {
            if ui.add_enabled(!sending, egui::Button::new("← 목록")).clicked() {
                *go = Some(FbView::List);
            }
            ui.label(RichText::new("글쓰기").font(theme::bold(14.0)));
            ui.label(RichText::new("버그·제안·질문을 남기면 제작자가 읽고 답변해요.").size(12.5).color(p.muted));
        });
        ui.add_space(6.0);
        egui::Grid::new("fb_write").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label("닉네임");
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.fb_nick)
                        .desired_width(180.0)
                        .char_limit(feedback::MAX_NICK)
                        .hint_text(RichText::new(feedback::ANON).color(p.line)),
                );
                ui.label(RichText::new("비우면 '익명'으로 올라가요").size(12.0).color(p.muted));
            });
            ui.end_row();
            ui.label("분류");
            let labels: Vec<&str> = feedback::KINDS.iter().map(|(_, l)| *l).collect();
            Self::combo(ui, "fb_kind", &mut self.fb_kind, &labels, 100.0);
            ui.end_row();
        });
        ui.add_space(6.0);
        ui.add(
            egui::TextEdit::multiline(&mut self.fb_text)
                .desired_rows(10)
                .desired_width(f32::INFINITY)
                .char_limit(feedback::MAX_MESSAGE)
                .hint_text(RichText::new("내용 (첫 줄이 목록에 제목처럼 보여요)\n예: 이 곡을 열면 화음2가 비어 나와요").color(p.line)),
        );
        ui.add_enabled(has_mml, egui::Checkbox::new(&mut self.fb_attach, "지금 곡 이름과 MML 함께 보내기"))
            .on_hover_text("문제가 난 곡을 제작자가 그대로 볼 수 있어요");
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let can = !sending && !self.fb_text.trim().is_empty();
            let label = if sending { "올리는 중…" } else { "등록" };
            if ui.add_enabled_ui(can, |ui| self.accent(ui, label)).inner.clicked() {
                send = true;
            }
            if ui.add_enabled(!sending, egui::Button::new("취소")).clicked() {
                *go = Some(FbView::List);
            }
            ui.label(RichText::new(format!("{} / {}", self.fb_text.chars().count(), feedback::MAX_MESSAGE)).size(12.0).color(p.muted));
            if !self.fb_status.is_empty() {
                ui.label(RichText::new(&self.fb_status).color(theme::OVER));
            }
        });
        send
    }

    /// 음원 곡을 읽은 뒤에만: 32분음표 격자·볼륨 기록 안 함, 채보 방식에 맞는 합주 설정.
    /// 바꾸기 전 값은 기억해 두었다가 음원이 아닌 곡을 열면 되돌린다.
    fn apply_audio_defaults(&mut self, path: &str) {
        let is_audio = crate::audio::is_audio_ext(&crate::omr::ext_of(path)) || crate::audio_yt::is_link(path);
        if !is_audio {
            if let Some(r) = self.audio_restore.take() {
                self.other.quality = r.0;
                self.other.grid = r.1;
                self.other.vol_step = r.2;
                self.other.volume = r.3;
                self.saved.ensemble = r.4;
                self.saved.ensemble_by = r.5;
                self.saved.drums = r.6;
                self.saved.players = r.7;
            }
            return;
        }
        if self.audio_restore.is_none() {
            self.audio_restore = Some((
                self.other.quality.clone(),
                self.other.grid,
                self.other.vol_step,
                self.other.volume.clone(),
                self.saved.ensemble,
                self.saved.ensemble_by.clone(),
                self.saved.drums,
                self.saved.players.clone(),
            ));
        }
        self.other.quality = QUALITY_PRESETS[1].0.into();
        self.quality_chosen();
        // 원곡 크기 흐름으로 정한 세기를 v값으로 (12-02 남븝님: 파트·구간마다 알아서)
        self.other.volume = VOLUME_LABELS[0].0.into();
        match self.audio_mode {
            crate::audio::AudioMode::SongInst | crate::audio::AudioMode::ServerBand | crate::audio::AudioMode::ServerOst | crate::audio::AudioMode::ServerRhythm | crate::audio::AudioMode::AutoInst => {
                self.saved.ensemble = true;
                self.saved.ensemble_by = ENSEMBLE_BY[1].into();
                self.saved.drums = true;
                // 인원을 정해 두었으면 악기를 합쳐 베이스가 다른 악기에 묻히므로 음원 합주는 '자동'(악기마다 한 명)
                self.saved.players = PLAYER_CHOICES[0].into();
            }
            crate::audio::AudioMode::Song | crate::audio::AudioMode::Server | crate::audio::AudioMode::Auto => self.saved.ensemble = false,
            _ => {}
        }
    }

    /// 고품질 서버 남은 횟수를 뒤에서 받는다
    fn start_quota(&mut self) {
        if self.quota_rx.is_some() {
            return;
        }
        self.quota_at = Some(Instant::now());
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(crate::audio_server::fetch_quota());
        });
        self.quota_rx = Some(rx);
    }

    /// 음원·유튜브 채보 창: 링크나 음원 파일 + 채보 방식을 한 곳에서 고른다
    fn yt_window(&mut self, ctx: &egui::Context) {
        if !self.yt_open {
            return;
        }
        let p = self.pal;
        let mut open = true;
        let mut go = false;
        let mut pick = false;
        let mut mode = self.audio_mode;
        let mut ai = self.audio_ai;
        egui::Window::new("음원·유튜브 채보").open(&mut open).default_width(560.0).resizable(false).collapsible(false).show(ctx, |ui| {
            ui.label(RichText::new("1. 무엇을 채보할까요?").font(theme::bold(13.0)).color(p.wine));
            ui.horizontal(|ui| {
                ui.label("유튜브 링크");
                let r = ui.add(egui::TextEdit::singleline(&mut self.yt_url).desired_width(330.0).hint_text("https://www.youtube.com/watch?v=..."));
                if r.changed() && !self.yt_url.trim().is_empty() {
                    self.audio_file.clear();
                    self.yt_err.clear();
                }
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    go = true;
                }
                if ui.button("붙여넣기").clicked() {
                    if let Ok(t) = arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
                        self.yt_url = t.trim().to_string();
                        self.audio_file.clear();
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.label("또는 음원 파일");
                let name = if self.audio_file.is_empty() { "고르지 않음".to_string() } else { base_name(&self.audio_file) };
                ui.add(egui::Label::new(RichText::new(name).color(if self.audio_file.is_empty() { p.muted } else { p.ink })).truncate());
                if ui.button("파일 고르기…").clicked() {
                    pick = true;
                }
            });
            ui.add_space(6.0);
            ui.label(RichText::new("2. 채보 방식").font(theme::bold(13.0)).color(p.wine));
            use crate::audio::AudioMode as M;
            // 곡 종류부터 고르게 (이름 · 어디서 · 설명)
            let rows: [(M, &str, &str); 10] = [
                (M::Auto, "독주용 (추천)", "혼자 연주할 악보 · 멜로디·화음·베이스 한 사람 3파트로 · 피아노 독주면 피아노 모델로 · 서버를 못 쓰면 내 PC 방식 · 서버 횟수에 세요"),
                (M::AutoInst, "합주용 (추천)", "여럿이 연주할 악보 · 멜로디·반주·베이스·드럼을 악기별로 · 노래·밴드·OST·빠른 곡인지 알아서 · 서버를 못 쓰면 내 PC 방식 · 서버 횟수에 세요"),
                (M::Server, "노래 곡 · 고품질 (서버)", "멜로디·코드 악보를 깔끔하게 만들어요 · 6분까지 · 박은 내 PC에서 보정(처음 한 번 약 35MB 받음, 못 받으면 서버 박)"),
                (M::ServerBand, "밴드 곡 · 고품질 합주 (서버 + 내 PC)", "멜로디·코드는 서버, 베이스·드럼은 내 PC에서 나눠 악기별 합주로 · 고품질 횟수에 같이 세요"),
                (M::ServerOst, "OST · 고품질 합주 (서버 + 내 PC)", "보컬 없는 곡: 주선율을 악기 소리에서도 찾아 멜로디·반주·베이스 합주로 · 고품질 횟수에 같이 세요"),
                (M::ServerRhythm, "리듬게임곡 · 고품질 합주 (서버 + 내 PC)", "빠른 곡: 박·마디에 단단히 맞추고 신스 리드도 멜로디로 · 고품질 횟수에 같이 세요"),
                (M::Song, "노래 곡 · 한 사람 악보 (내 PC)", "보컬은 멜로디, 반주는 화음, 베이스 (한 사람 3파트)"),
                (M::SongInst, "밴드 곡 · 악기별 합주 (내 PC)", "보컬·기타·피아노·베이스·드럼을 악기별 합주로 (확실히 들리는 악기만)"),
                (M::Piano, "피아노 곡 (내 PC)", "피아노 전용 모델이라 가장 정확해요"),
                (M::General, "그 밖의 곡 · 빠르게 (내 PC)", "어떤 악기든 빠르게, 덜 정확"),
            ];
            // 창이 열려 있는 동안 다시 묻는다: 못 받았으면 10초, 고속이 닫혀 있으면 30초, 받았으면 2분마다
            // (예전엔 한 번 받으면 끝이라, 그때 고속이 잠깐 닫혀 있었으면 창을 다시 열 때까지 '준비 중'으로 남음)
            let again = match &self.quota {
                None => 10,
                Some(q) if !q.fast_available => 30,
                Some(_) => 120,
            };
            if self.quota_rx.is_none() && self.quota_at.map_or(true, |t| t.elapsed() >= Duration::from_secs(again)) {
                self.start_quota();
            }
            if self.quota_rx.is_some() {
                ui.ctx().request_repaint_after(Duration::from_millis(200));
            } else {
                ui.ctx().request_repaint_after(Duration::from_secs(again));
            }
            if let Some(rx) = &self.quota_rx {
                if let Ok(r) = rx.try_recv() {
                    self.quota_rx = None;
                    match r {
                        Ok(q) => {
                            self.quota = Some(q);
                            self.quota_err = None;
                        }
                        Err(e) => self.quota_err = Some(e),
                    }
                }
            }
            // 독주용/합주용만 고르면 그 안에서 알맞은 방식을 알아서 (남븝님 12-03: 보컬 있음/없음 대신)
            let (autos, manual) = rows.split_at(2);
            for &(m, name, desc) in autos {
                ui.horizontal(|ui| {
                    ui.radio_value(&mut mode, m, RichText::new(name).strong());
                    ui.label(RichText::new(desc).size(12.0).color(p.muted));
                });
            }
            ui.add_space(2.0);
            let shown = egui::CollapsingHeader::new(RichText::new("방식 직접 고르기").size(12.5).color(p.muted))
                .id_salt("yt_manual_modes")
                .default_open(!mode.is_auto())
                .show(ui, |ui| {
                    for &(m, name, desc) in manual {
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut mode, m, RichText::new(name).strong());
                            ui.label(RichText::new(desc).size(12.0).color(p.muted));
                        });
                        // 고품질 속도는 서버 방식들 바로 아래에 (남븝님 12-03: 내 PC 방식들 위로)
                        if m == M::ServerRhythm {
                            if mode.uses_server() {
                                self.speed_ui(ui);
                            }
                            // 위: 고품질(서버) 묶음 / 아래: 내 PC 방식 묶음
                            ui.add_space(2.0);
                            ui.separator();
                            ui.add_space(2.0);
                        }
                    }
                })
                .body_returned
                .is_some();
            // 접어 두었으면 속도 줄은 자동 방식 바로 아래에
            if !shown && mode.uses_server() {
                self.speed_ui(ui);
            }
            // 6분 넘는 곡: 서버 방식이면 채보할 구간을 고른다 (되풀이 곡은 한 바퀴 추천)
            if mode.uses_server() {
                self.section_ui(ui);
            }
            if mode == M::Song {
                ui.checkbox(&mut ai, "AI 다듬기 (Claude가 편곡을 한 번 더 다듬음, 시간이 더 걸림)")
                    .on_hover_text("켜면 채보한 멜로디·화음·베이스의 음(높이·시작·길이)과 코드를 AI 중계 서버로 보내 Claude가 다듬어요. 음원 소리는 보내지 않아요");
                ui.label(RichText::new("   켜면 채보한 음 정보가 AI 서버로 가요 (소리 파일은 안 감)").size(11.5).color(p.muted));
            }
            ui.add_space(4.0);
            ui.label(RichText::new("본인이 쓸 수 있는 영상·음원만 넣어 주세요. 처음 한 번은 필요한 파일을 내려받아요.").size(11.5).color(p.muted));
            if !self.yt_err.is_empty() {
                ui.label(RichText::new(&self.yt_err).color(theme::OVER));
            }
            ui.horizontal(|ui| {
                if self.accent(ui, "채보 시작").clicked() {
                    go = true;
                }
            });
        });
        if pick {
            if let Some(f) = rfd::FileDialog::new()
                .set_title("채보할 음원 파일")
                .add_filter("음원 (mp3·m4a·wav·flac·ogg)", &["mp3", "m4a", "aac", "mp4", "wav", "flac", "ogg", "oga"])
                .pick_file()
            {
                self.audio_file = f.to_string_lossy().into_owned();
                self.yt_url.clear();
                self.yt_err.clear();
            }
        }
        if mode != self.audio_mode {
            self.audio_mode = mode;
            let mut cfg = config::load();
            cfg.insert("audio_mode".into(), json!(mode.key()));
            config::save(&cfg);
        }
        if ai != self.audio_ai {
            self.audio_ai = ai;
            let mut cfg = config::load();
            cfg.insert("audio_ai".into(), json!(ai));
            config::save(&cfg);
        }
        if go {
            let url = self.yt_url.trim().to_string();
            if crate::audio_yt::is_link(&url) {
                open = false;
                self.load(&url);
            } else if !self.audio_file.is_empty() {
                match self.section_for_go(mode) {
                    Ok(sec) => {
                        open = false;
                        self.audio_section.go = sec;
                        self.yt_err.clear();
                        let f = self.audio_file.clone();
                        self.load(&f);
                    }
                    Err(e) => self.yt_err = e,
                }
            } else if url.is_empty() {
                self.yt_err = "유튜브 링크를 붙여 넣거나 음원 파일을 골라 주세요".into();
            } else {
                self.yt_err = "유튜브 링크가 아니에요. https://www.youtube.com/... 또는 https://youtu.be/... 링크를 넣어 주세요".into();
            }
        }
        self.yt_open = open;
    }
    /// 서버 채보 품질 줄: 중간 품질(57 PC, 대기열) / 고품질(런포드). 남은 횟수는 서버에서 받은 값
    fn speed_ui(&mut self, ui: &mut Ui) {
        let p = self.pal;
        // 서버 채보 품질: 중간 품질(slow, 57 PC) / 고품질(fast, 런포드). 남은 횟수는 서버에서 받은 값
        let known = self.quota.is_some();
        let q = self.quota.clone().unwrap_or_default();
        let mut spd = crate::audio_server::speed();
        let before = spd.clone();
        let count = |x: Option<(i64, i64)>| x.map(|(r, l)| format!(" · 오늘 {}/{} 남음", r, l)).unwrap_or_default();
        ui.horizontal(|ui| {
            ui.label("   서버 채보 품질");
            ui.radio_value(&mut spd, "slow".to_string(), format!("중간 품질 (차례 기다림){}", count(q.slow)));
            ui.add_enabled_ui(q.fast_available, |ui| {
                // 아직 못 받았으면 '확인 중', 서버가 닫혀 있다고 답했을 때만 '준비 중'
                let label = if q.fast_available {
                    format!("고품질{}", count(q.fast))
                } else if known {
                    "고품질 (준비 중)".to_string()
                } else {
                    "고품질 (확인 중…)".to_string()
                };
                ui.radio_value(&mut spd, "fast".to_string(), label);
            });
        });
        if !known {
            if let Some(e) = &self.quota_err {
                ui.label(RichText::new(format!("   {} · 10초 뒤 다시 확인해요", e)).size(12.0).color(p.muted));
            }
        }
        // 아직 못 받았을 땐 저장된 '고속'을 지우지 않는다 (예전엔 받기 전에 저속으로 바꿔 저장해 버림)
        if known && !q.fast_available && spd == "fast" {
            spd = "slow".into();
        }
        if spd != before {
            let mut cfg = config::load();
            cfg.insert("ss2_speed".into(), json!(spd));
            config::save(&cfg);
        }
    }

    /// 채보 창의 구간 칸: 파일이 바뀌면 뒤에서 길이를 재고(6분 넘으면 되풀이를 찾아 추천), 6분 넘을 때만 칸을 보인다
    fn section_ui(&mut self, ui: &mut Ui) {
        let p = self.pal;
        let sp = &mut self.audio_section;
        if self.audio_file.is_empty() || !self.yt_url.trim().is_empty() {
            return;
        }
        if sp.file != self.audio_file {
            *sp = SectionPick { file: self.audio_file.clone(), ..Default::default() };
            let (tx, rx) = channel();
            let f = self.audio_file.clone();
            std::thread::spawn(move || {
                let _ = tx.send(crate::audio_auto::inspect(&f));
            });
            sp.rx = Some(rx);
        }
        if let Some(rx) = &sp.rx {
            match rx.try_recv() {
                Ok(r) => {
                    sp.rx = None;
                    if let Ok((len, sug)) = r {
                        sp.len = Some(len);
                        if let Some((a, b, _)) = &sug {
                            sp.start = crate::audio_auto::mmss(*a);
                            sp.end = crate::audio_auto::mmss(*b);
                        }
                        sp.suggest = sug;
                    }
                }
                Err(_) => {
                    ui.ctx().request_repaint_after(Duration::from_millis(200));
                    ui.label(RichText::new("   곡 길이 확인 중…").size(12.0).color(p.muted));
                    return;
                }
            }
        }
        let Some(len) = sp.len.filter(|l| *l > crate::audio_server::MAX_SECS + 0.05) else { return };
        ui.add_space(2.0);
        ui.label(RichText::new(format!("곡이 {}로 6분을 넘어요. 채보할 구간 (6분까지)", crate::audio_auto::mmss(len))).font(theme::bold(13.0)).color(p.wine));
        ui.horizontal(|ui| {
            ui.label("   시작");
            ui.add(egui::TextEdit::singleline(&mut sp.start).desired_width(56.0).hint_text("0:00"));
            ui.label("~ 끝");
            ui.add(egui::TextEdit::singleline(&mut sp.end).desired_width(56.0).hint_text("6:00"));
            if let Some((a, b, _)) = &sp.suggest {
                if ui.button("추천 구간").clicked() {
                    sp.start = crate::audio_auto::mmss(*a);
                    sp.end = crate::audio_auto::mmss(*b);
                }
            }
            let (a, b) = (crate::audio_auto::parse_mmss(&sp.start), crate::audio_auto::parse_mmss(&sp.end));
            if let (Some(a), Some(b)) = (a, b) {
                ui.label(RichText::new(format!("{} 동안", crate::audio_auto::mmss((b.min(len) - a).max(0.0)))).size(12.0).color(p.muted));
            }
        });
        if let Some((_, _, why)) = &sp.suggest {
            ui.label(RichText::new(format!("   {}", why)).size(12.0).color(p.muted));
        }
    }

    /// 채보 시작 때 넘길 구간: 6분 넘는 파일을 서버 방식으로 채보할 때만, 칸이 틀리면 까닭
    fn section_for_go(&self, mode: crate::audio::AudioMode) -> Result<Option<(f64, f64)>, String> {
        let sp = &self.audio_section;
        if !mode.uses_server() || sp.file != self.audio_file {
            return Ok(None);
        }
        let Some(len) = sp.len.filter(|l| *l > crate::audio_server::MAX_SECS + 0.05) else {
            // 아직 길이를 재는 중이면 그대로 보냄 (길면 서버 방식이 거절하고 창이 다시 열림)
            return Ok(None);
        };
        let (Some(a), Some(b)) = (crate::audio_auto::parse_mmss(&sp.start), crate::audio_auto::parse_mmss(&sp.end)) else {
            return Err("구간을 1:30 처럼 분:초로 적어 주세요".into());
        };
        let b = b.min(len);
        if b - a < 5.0 {
            return Err("구간의 끝이 시작보다 5초 넘게 뒤여야 해요".into());
        }
        if b - a > crate::audio_server::MAX_SECS + 0.05 {
            return Err(format!("구간이 {}예요. 6분 안으로 줄여 주세요", crate::audio_auto::mmss(b - a)));
        }
        Ok(Some((a, b)))
    }

    // ---------- 편곡 후보 ----------

    /// 음원 채보가 끝난 뒤: 편곡 후보가 달라지는 서버 방식이면 후보 줄을 만든다 (내 PC 방식·OST·자동의 내 PC 대체는 숨김)
    fn start_cands(&mut self, path: &str) {
        use crate::audio::AudioMode as M;
        let Some((mode, section, style)) = self.audio_req.take() else { return };
        let show = match mode {
            M::Server | M::ServerBand | M::ServerRhythm => true,
            M::Auto | M::AutoInst => matches!(crate::audio_auto::last_route(), Some(crate::audio_auto::AutoRoute::Song | crate::audio_auto::AutoRoute::Band | crate::audio_auto::AutoRoute::Rhythm)),
            _ => false,
        };
        if !show || !crate::audio::is_audio_ext(&crate::omr::ext_of(path)) {
            return;
        }
        self.cands = Some(Cands { src: path.to_string(), mode, section, current: style, built: [None, None, None], busy: None, err: String::new(), playing: None });
    }

    /// 후보 만들기: 같은 음원·방식·구간으로 다시 읽는다 (서버 결과·내 PC 분석은 기억에서, 서버에 다시 보내지 않음)
    fn cand_build(&mut self, st: crate::audio_play::Style, then: CandThen) {
        if self.loading.is_some() {
            return;
        }
        let opts = self.convert_options();
        let Some(c) = self.cands.as_mut() else { return };
        if c.busy.is_some() {
            return;
        }
        c.err.clear();
        let (src, mode, section) = (c.src.clone(), c.mode, c.section);
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            crate::audio_server::set_memo_only(true);
            crate::audio_play::set_style(st);
            let lo = LoadOpts { audio_mode: mode, audio_section: section, ..Default::default() };
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| load_song(&src, &lo)))
                .unwrap_or_else(|_| Err(ConvError::Msg("편곡 후보를 만들다 내부 오류가 났습니다".into())))
                .map_err(|e| e.to_string())
                .and_then(|song| convert_song(&song, &opts).map(|res| (song, res)).map_err(|e| format!("변환 실패: {}", e)));
            let _ = tx.send(r);
        });
        c.busy = Some((st, then, rx));
    }

    /// 만든 후보 받기, 앞 20초 미리 듣기 멈추기
    fn poll_cands(&mut self, ctx: &egui::Context) {
        let Some(c) = self.cands.as_mut() else { return };
        if let Some((st, then, rx)) = &c.busy {
            ctx.request_repaint_after(Duration::from_millis(200));
            if let Ok(r) = rx.try_recv() {
                let (st, then) = (*st, *then);
                c.busy = None;
                // 전역 편곡 후보는 고른 것으로 되돌린다 (다음 채보용)
                crate::audio_play::set_style(self.arrange_default);
                match r {
                    Ok(x) => {
                        c.built[style_idx(st)] = Some(x);
                        match then {
                            CandThen::Play => self.cand_play(st),
                            CandThen::Choose => self.cand_choose(st),
                        }
                    }
                    Err(e) => c.err = format!("'{}' 후보를 만들지 못했어요: {}", st.label(), e),
                }
                return;
            }
        }
        if let Some((_, until, seek)) = c.playing {
            if Instant::now() >= until || !self.player.is_playing() {
                c.playing = None;
                self.player.stop();
                self.was_playing = false;
                self.seek_ms = seek;
            } else {
                ctx.request_repaint_after(Duration::from_millis(200));
            }
        }
    }

    /// 후보의 앞 20초만 듣기 (듣던 것은 멈춤)
    fn cand_play(&mut self, st: crate::audio_play::Style) {
        let prog = self.preview_prog();
        let Some(c) = self.cands.as_mut() else { return };
        let Some((_, res)) = &c.built[style_idx(st)] else {
            self.cand_build(st, CandThen::Play);
            return;
        };
        let (scores, shift) = (res.scores.clone(), res.sound_shift);
        let seek = c.playing.map(|x| x.2).unwrap_or(self.seek_ms);
        self.player.stop();
        self.was_playing = false;
        // 화면 찍기 시험 때는 소리를 내지 않는다
        if self.shots.is_some() {
            c.playing = Some((st, Instant::now() + Duration::from_millis(1500), seek));
            self.status = format!("'{}' 앞 20초 듣는 중 (시험: 소리 없음)", st.label());
            return;
        }
        match self.player.play_from(&scores, shift, prog, 0) {
            Ok(_) => {
                c.playing = Some((st, Instant::now() + Duration::from_secs(20), seek));
                self.status = format!("'{}' 앞 20초 듣는 중", st.label());
            }
            Err(e) => c.err = format!("재생하지 못했어요: {}", e),
        }
    }

    /// 후보를 지금 곡으로 (그 방식으로 채보한 것과 같게) + 다음에도 이 후보로
    fn cand_choose(&mut self, st: crate::audio_play::Style) {
        let Some(c) = self.cands.as_mut() else { return };
        let Some((song, _)) = c.built[style_idx(st)].clone() else {
            self.cand_build(st, CandThen::Choose);
            return;
        };
        if c.playing.is_some() {
            c.playing = None;
            self.player.stop();
            self.was_playing = false;
        }
        c.current = st;
        self.arrange_default = st;
        crate::audio_play::set_style(st);
        let mut cfg = config::load();
        cfg.insert("arrange_style".into(), json!(st.key()));
        config::save(&cfg);
        let path = self.path.clone();
        self.show_song(&path, song);
        self.convert(false);
        self.status = format!("편곡을 '{}'(으)로 바꿨어요. 다음 채보도 이 편곡으로 해요", st.label());
    }

    /// 결과 칸의 '편곡 고르기' 줄
    fn cands_row(&mut self, ui: &mut Ui) {
        let p = self.pal;
        let Some(c) = &self.cands else { return };
        let busy = c.busy.as_ref().map(|b| b.0);
        let playing = c.playing.map(|x| x.0);
        let current = c.current;
        let err = c.err.clone();
        let idle = busy.is_none() && self.loading.is_none();
        let mut act: Option<(crate::audio_play::Style, Option<CandThen>)> = None;
        ui.label(RichText::new("편곡 고르기 · 이름을 누르면 그 편곡으로 (서버 횟수 안 씀)").font(theme::bold(12.5)).color(p.wine))
            .on_hover_text("같은 채보 결과로 반주만 다르게 만들어요. 서버에 다시 보내지 않아요. 고른 편곡은 다음 채보에도 써요");
        ui.horizontal_wrapped(|ui| {
            for st in crate::audio_play::Style::ALL {
                let cur = st == current;
                let name = if cur { format!("● {}", st.label()) } else { st.label().to_string() };
                let r = ui.add_enabled(idle || cur, egui::SelectableLabel::new(cur, RichText::new(name).strong()));
                if !cur && r.on_hover_text("이걸로: 이 편곡을 지금 악보로").clicked() {
                    act = Some((st, Some(CandThen::Choose)));
                }
                if busy == Some(st) {
                    ui.spinner();
                    ui.label(RichText::new("만드는 중…").size(12.0).color(p.muted));
                } else {
                    let play_text = if playing == Some(st) { "■ 멈춤" } else { "▶ 앞 20초" };
                    if ui.add_enabled(idle, egui::Button::new(play_text).small()).clicked() {
                        act = Some((st, if playing == Some(st) { None } else { Some(CandThen::Play) }));
                    }
                }
                ui.add_space(8.0);
            }
        });
        if !err.is_empty() {
            ui.label(RichText::new(err).size(12.0).color(theme::OVER));
        }
        match act {
            Some((_, None)) => {
                if let Some(c) = self.cands.as_mut() {
                    if let Some((_, _, seek)) = c.playing.take() {
                        self.player.stop();
                        self.was_playing = false;
                        self.seek_ms = seek;
                    }
                }
            }
            Some((st, Some(CandThen::Play))) => self.cand_play(st),
            Some((st, Some(CandThen::Choose))) => self.cand_choose(st),
            None => {}
        }
    }

    fn direct_window(&mut self, ctx: &egui::Context) {
        if !self.direct_open {
            return;
        }
        let p = self.pal;
        let mut open = true;
        let mut action: Option<&str> = None;
        let mut add: Option<usize> = None;
        let mut remove: Option<(usize, usize)> = None;
        let mut split_text: Option<String> = None;
        egui::Window::new("MML 직접 입력").open(&mut open).default_size([760.0, 640.0]).resizable(true).collapsible(false).show(ctx, |ui| {
            let total: usize = self.direct_saved.iter().map(|f| f.len()).sum();
            let rows = (24 / total.max(1)).max(3);
            egui::ScrollArea::vertical().id_salt("direct").max_height(ctx.screen_rect().height() * 0.65).show(ui, |ui| {
                for k in 0..3 {
                    let n = self.direct_saved[k].len();
                    for j in 0..n {
                        ui.horizontal(|ui| {
                            let label = if n == 1 { PART_NAMES[k].to_string() } else { format!("{}-{}", PART_NAMES[k], j + 1) };
                            ui.label(RichText::new(label).font(theme::bold(13.0)).color(p.wine));
                            if ui.button("+ 칸 추가").clicked() {
                                add = Some(k);
                            }
                            if j > 0 && ui.button("칸 삭제").clicked() {
                                remove = Some((k, j));
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(format!("{}자", clean_part(&self.direct_saved[k][j]).chars().count()));
                            });
                        });
                        let r = ui.add(
                            egui::TextEdit::multiline(&mut self.direct_saved[k][j])
                                .font(egui::TextStyle::Monospace)
                                .desired_width(f32::INFINITY)
                                .desired_rows(rows),
                        );
                        if r.changed() && has_several_parts(&self.direct_saved[k][j]) {
                            split_text = Some(self.direct_saved[k][j].clone());
                        }
                    }
                }
            });
            ui.label(if self.direct_status.is_empty() {
                "한 칸에 '멜로디 : … 화음2-1 : …' 전체를 붙여넣으면 칸에 나눠 넣습니다. 나뉜 파트는 '+ 칸 추가'로 이어 붙입니다.".to_string()
            } else {
                self.direct_status.clone()
            });
            ui.horizontal(|ui| {
                if self.accent(ui, "변환해서 나누기").clicked() {
                    action = Some("convert");
                }
                if ui.button("합친 MML 복사").clicked() {
                    action = Some("copy");
                }
                if ui.button("지우기").clicked() {
                    action = Some("clear");
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("닫기").clicked() {
                        action = Some("close");
                    }
                });
            });
        });
        if let Some(text) = split_text {
            let pieces = fragments_of(&text);
            if pieces.len() <= 3 {
                self.direct_saved = (0..3).map(|k| pieces.get(k).cloned().unwrap_or_else(|| vec![String::new()])).collect();
                self.direct_status = "이름표에 맞춰 칸에 나눠 넣었습니다".into();
            } else {
                self.direct_status = "파트가 3개를 넘습니다. 4파트 이상은 '클립보드에서 MML 읽기'를 쓰세요".into();
            }
        }
        if let Some(k) = add {
            self.direct_saved[k].push(String::new());
        }
        if let Some((k, j)) = remove {
            self.direct_saved[k].remove(j);
        }
        match action {
            Some("convert") => self.direct_convert(),
            Some("copy") => self.direct_copy_joined(ctx),
            Some("clear") => {
                self.direct_saved = vec![vec![String::new()], vec![String::new()], vec![String::new()]];
                self.direct_status.clear();
            }
            Some("close") => open = false,
            _ => {}
        }
        self.direct_open = open;
    }

    fn loading_window(&mut self, ctx: &egui::Context) {
        let Some(l) = &self.loading else { return };
        if l.started.elapsed().as_secs_f64() < progress::SHOW_AFTER {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        let snap: Snapshot = l.progress.snapshot();
        let p = self.pal;
        let name = base_name(&l.path);
        let prog = l.progress.clone();
        egui::Window::new("불러오는 중")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, -40.0])
            .fixed_size([400.0, 150.0])
            .frame(egui::Frame::window(&ctx.style()).fill(p.bg).inner_margin(egui::Margin::symmetric(18.0, 14.0)))
            .show(ctx, |ui| {
                ui.label(RichText::new(name).color(p.muted));
                ui.label(RichText::new(format!("{}/{}  {}", snap.stage + 1, snap.count, snap.name)).font(theme::bold(15.0)).color(p.wine));
                ui.label(RichText::new(&snap.detail).color(p.muted));
                ui.add_space(6.0);
                let bar = match snap.overall {
                    Some(f) => egui::ProgressBar::new(f as f32),
                    None => {
                        let t = ctx.input(|i| i.time) as f32;
                        egui::ProgressBar::new((t * 0.6).fract()).animate(true)
                    }
                };
                ui.add(bar.desired_width(380.0).desired_height(16.0).fill(p.wine).rounding(3.0f32));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let mut text = format!("지난 시간 {}", fmt_time(snap.elapsed));
                    if snap.cancelling {
                        text += "  ·  취소하는 중…";
                    } else {
                        match snap.left {
                            None => text += "  ·  남은 시간 예상 계산 중",
                            Some(l) => text += &format!("  ·  남은 시간 약 {}", fmt_time(l)),
                        }
                    }
                    ui.label(text);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if let Some(f) = snap.overall {
                            ui.label(RichText::new(format!("{}%", (f * 100.0) as i64)).color(p.wine));
                        }
                    });
                });
                ui.add_space(6.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                    ui.add_enabled_ui(!snap.cancelling, |ui| {
                        if ui.button("취소").clicked() {
                            prog.cancel();
                        }
                    });
                });
            });
        ctx.request_repaint_after(Duration::from_millis(200));
    }

    fn dialogs_ui(&mut self, ctx: &egui::Context) {
        let Some(d) = self.dialogs.first().cloned() else { return };
        let p = self.pal;
        let mut close = false;
        let mut after: Option<Box<dyn FnOnce(&mut App)>> = None;
        let (title, text, err) = match &d {
            Dialog::Info(t, m) => (t.clone(), m.clone(), false),
            Dialog::Error(t, m) => (t.clone(), m.clone(), true),
            Dialog::ConfirmReset => ("초기화".into(), "불러온 곡과 결과, MML 직접 입력 칸, AI 명령을 비우고\n변환 설정을 기본값으로 되돌릴까요? (색 테마는 그대로)".into(), false),
            Dialog::UpdateOffer(r) => {
                let mut notes = r.notes.clone();
                if notes.chars().count() > 600 {
                    notes = notes.chars().take(600).collect::<String>().trim_end().to_string() + " …";
                }
                let mut t = format!("새 버전 {}가 있어요. 지금 업데이트할까요?", r.tag);
                if !notes.is_empty() {
                    t += &format!("\n\n{}", notes);
                }
                if !updater::is_frozen() {
                    t += "\n\n(개발용으로 실행 중이라 릴리스 페이지를 열어 드려요. git 으로 받았다면 'git pull' 하면 돼요.)";
                }
                ("업데이트".into(), t, false)
            }
        };
        egui::Window::new(RichText::new(&title).font(theme::bold(14.0)))
            .id(egui::Id::new("dialog"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, -30.0])
            .frame(egui::Frame::window(&ctx.style()).fill(p.bg).inner_margin(16.0))
            .show(ctx, |ui| {
                ui.set_max_width(460.0);
                ui.add(egui::Label::new(RichText::new(&text).color(if err { theme::OVER } else { p.ink })).wrap());
                ui.add_space(10.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| match &d {
                    Dialog::Info(..) | Dialog::Error(..) => {
                        if self.accent(ui, "확인").clicked() {
                            close = true;
                        }
                        if ui.button("복사").clicked() {
                            let t = text.clone();
                            after = Some(Box::new(move |a: &mut App| {
                                let _ = arboard::Clipboard::new().and_then(|mut c| c.set_text(t));
                                a.status = "안내 글을 복사했습니다".into();
                            }));
                        }
                    }
                    Dialog::ConfirmReset => {
                        if ui.button("아니요").clicked() {
                            close = true;
                        }
                        if self.accent(ui, "예").clicked() {
                            close = true;
                            after = Some(Box::new(|a: &mut App| a.reset_all()));
                        }
                    }
                    Dialog::UpdateOffer(r) => {
                        if ui.button("나중에").clicked() {
                            close = true;
                        }
                        if self.accent(ui, "업데이트").clicked() {
                            close = true;
                            let r = r.clone();
                            after = Some(Box::new(move |a: &mut App| {
                                if !updater::is_frozen() || r.asset.is_none() {
                                    let _ = webbrowser::open(&r.page);
                                } else {
                                    a.start_download(&r);
                                }
                            }));
                        }
                    }
                });
            });
        if close {
            self.dialogs.remove(0);
        }
        if let Some(f) = after {
            f(self);
        }
    }

    fn download_window(&mut self, ctx: &egui::Context) {
        let Some(d) = &self.download else { return };
        if let Ok(r) = d.rx.try_recv() {
            let cancelled = d.cancel.load(Ordering::SeqCst);
            self.download = None;
            match r {
                Ok(path) => match updater::install_and_restart(&path.to_string_lossy()) {
                    Ok(_) => {
                        self.player.stop();
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    Err(e) => self.error("업데이트", &format!("업데이트를 시작하지 못했어요.\n{}", e)),
                },
                Err(e) => {
                    if !cancelled {
                        self.error("업데이트", &format!("내려받지 못했어요.\n{}", e));
                    }
                }
            }
            return;
        }
        let (got, total) = *d.got.lock().unwrap();
        let name = d.name.clone();
        let cancel = d.cancel.clone();
        egui::Window::new("업데이트 내려받는 중").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            if total > 0 {
                ui.label(format!("{}  {:.1} / {:.1} MB", name, got as f64 / 1048576.0, total as f64 / 1048576.0));
                ui.add(egui::ProgressBar::new(got as f32 / total as f32).desired_width(320.0).fill(self.pal.wine));
            } else {
                ui.label(format!("{} 내려받는 중…", name));
            }
            if ui.button("취소").clicked() {
                cancel.store(true, Ordering::SeqCst);
            }
        });
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    fn window_icon(&mut self, ctx: &egui::Context) {
        if self.icon_theme != self.saved.color_theme {
            self.icon_theme = self.saved.color_theme.clone();
            if let Some(icon) = theme::icon_data(self.pal.icon_png) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Icon(Some(Arc::new(icon))));
            }
            let _ = &self.icon_tex;
        }
    }

    // ---------- 캡처 ----------
    fn shots_step(&mut self, ctx: &egui::Context) {
        let (step, song, big) = match &mut self.shots {
            None => return,
            Some(sh) => {
                ctx.request_repaint_after(Duration::from_millis(100));
                if sh.pending.is_some() || Instant::now() < sh.wait_until {
                    return;
                }
                sh.step += 1;
                (sh.step - 1, sh.song.clone(), sh.big.clone())
            }
        };
        let busy = self.loading.is_some();
        // (찍을 파일 이름, 기다릴 ms, 같은 단계 다시)
        let mut shot: Option<&str> = None;
        let mut wait_ms = 0u64;
        let mut again = false;
        let ensemble_shot = std::env::var_os("MABIMML_SHOT_ENSEMBLE").is_some();
        let board_shot = std::env::var("MABIMML_SHOT_FEEDBACK").is_ok_and(|v| v == "board");
        let edit_shot = std::env::var_os("MABIMML_SHOT_EDIT").is_some();
        let audio_shot = std::env::var_os("MABIMML_SHOT_AUDIO").is_some();
        let notice_shot = std::env::var_os("MABIMML_SHOT_NOTICES").is_some();
        // 공지 댓글: MABIMML_SHOT_COMMENTS=full (쓰기·도배 제한·지우기) 또는 blocked (막힌 PC 안내)
        let comment_shot = std::env::var("MABIMML_SHOT_COMMENTS").ok();
        let cs = comment_shot.as_deref();
        let c_busy = self.nt_rx.is_some() || self.nt_c.rx.is_some() || self.nt_c.send_rx.is_some() || self.nt_c.del_rx.is_some();
        let arrange_shot = std::env::var_os("MABIMML_SHOT_ARRANGE").is_some();
        let cand_busy = self.cands.as_ref().is_some_and(|c| c.busy.is_some());
        match step {
            // 시험용: 편곡 후보 줄 (MABIMML_SS2_CACHE 저장본으로, 서버에 보내지 않음) 곡 열기 → 깔끔하게 듣기 → 풍성하게 고르기
            0 if arrange_shot => {
                if let Some(s) = &song {
                    self.load(s);
                }
                wait_ms = 400;
            }
            1 if arrange_shot => {
                if busy { again = true; wait_ms = 300; } else { wait_ms = 900; }
            }
            2 if arrange_shot => shot = Some("편곡_1_후보줄.png"),
            3 if arrange_shot => {
                self.cand_play(crate::audio_play::Style::Clean);
                wait_ms = 300;
            }
            4 | 7 if arrange_shot => {
                if cand_busy { again = true; wait_ms = 300; } else { wait_ms = 600; }
            }
            5 if arrange_shot => shot = Some("편곡_2_깔끔하게_듣기.png"),
            6 if arrange_shot => {
                self.cand_choose(crate::audio_play::Style::Full);
                wait_ms = 300;
            }
            8 if arrange_shot => {
                // 후보마다 음 수·MML 글자 수를 적어 둔다 (후보가 서로 다른지 확인용)
                let mut t = String::new();
                if let Some(c) = &self.cands {
                    t.push_str(&format!("지금 후보: {}
오류: {}
", c.current.key(), c.err));
                    for (i, b) in c.built.iter().enumerate() {
                        if let Some((song, res)) = b {
                            let notes: usize = song.tracks.iter().map(|x| x.notes.len()).sum();
                            let chars: usize = res.scores.iter().map(|x| x.clipboard().chars().count()).sum();
                            t.push_str(&format!("{}: 음 {}개, MML {}자
", crate::audio_play::Style::ALL[i].key(), notes, chars));
                        }
                    }
                } else {
                    t.push_str("후보 줄 없음
");
                }
                t.push_str(&format!("상태: {}
", self.status));
                if let Some(sh) = &self.shots {
                    let _ = std::fs::create_dir_all(&sh.dir);
                    let _ = std::fs::write(sh.dir.join("편곡_결과.txt"), t);
                }
                shot = Some("편곡_3_풍성하게_고름.png");
            }
            9 if arrange_shot => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            // 시험용: 공지 댓글 (시험 서버 MABIMML_NOTICES_URL)
            0 if cs.is_some() => {
                if self.nt_rx.is_some() { again = true; }
                wait_ms = 500;
            }
            1 if cs.is_some() => {
                self.open_notices();
                wait_ms = 800;
            }
            2 if cs.is_some() => {
                // 댓글이 있는 공지를 오른쪽에
                let pick = self.nt_list.as_ref().and_then(|l| l.iter().find(|n| n.comment_count > 0).or(l.first())).map(|n| n.id);
                self.nt_sel = pick;
                wait_ms = 300;
            }
            3 | 6 | 9 | 14 if cs.is_some() => {
                if c_busy { again = true; wait_ms = 200; } else { wait_ms = 500; }
            }
            4 if cs.is_some() => {
                self.nt_c.draft = if cs == Some("blocked") { "다시 써 볼게요".into() } else { "업데이트 고마워요! 새 기능 잘 쓸게요 :)".into() };
                wait_ms = 400;
            }
            5 if cs == Some("blocked") => {
                self.comment_act(CommentAct::Send);
                wait_ms = 300;
            }
            5 if cs.is_some() => shot = Some("공지_댓글_1_목록과쓰기.png"),
            7 if cs == Some("blocked") => shot = Some("공지_댓글_7_차단된_PC.png"),
            8 if cs == Some("blocked") => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            7 if cs.is_some() => {
                self.comment_act(CommentAct::Send);
                wait_ms = 300;
            }
            8 if cs.is_some() => {
                if c_busy { again = true; wait_ms = 200; } else { shot = Some("공지_댓글_3_보냄.png"); }
            }
            10 if cs.is_some() => {
                // 1분 안에 또 쓰기 → 도배 제한 안내
                self.nt_c.draft = "하나 더 써 볼게요".into();
                self.comment_act(CommentAct::Send);
                wait_ms = 300;
            }
            11 if cs.is_some() => {
                if c_busy { again = true; wait_ms = 200; } else { shot = Some("공지_댓글_4_도배제한.png"); }
            }
            12 if cs.is_some() => {
                let mine = self.nt_c.list.as_ref().and_then(|l| l.iter().rev().find(|c| c.mine)).map(|c| c.id);
                if let Some(cid) = mine {
                    self.comment_act(CommentAct::AskDelete(cid));
                }
                wait_ms = 400;
            }
            13 if cs.is_some() => shot = Some("공지_댓글_5_지우기확인.png"),
            15 if cs.is_some() => {
                if let Some(cid) = self.nt_c.confirm {
                    self.comment_act(CommentAct::Delete(cid));
                }
                wait_ms = 300;
            }
            16 if cs.is_some() => {
                if c_busy { again = true; wait_ms = 200; } else { shot = Some("공지_댓글_6_지움.png"); }
            }
            17 if cs.is_some() => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            // 시험용: 공지사항 (시험 서버 MABIMML_NOTICES_URL, 빈 설정 MABIMML_CONFIG 로) 버튼 빨간 점 → 게시판 창
            0 if notice_shot => {
                if self.nt_rx.is_some() {
                    again = true;
                }
                wait_ms = 500;
            }
            1 if notice_shot => shot = Some("공지_1_버튼_빨간점.png"),
            2 if notice_shot => {
                self.open_notices();
                // 링크가 든 공지를 오른쪽에 (없으면 맨 위)
                let pick = self.nt_list.as_ref().and_then(|l| l.iter().find(|n| n.body.contains("http")).or(l.first())).map(|n| n.id);
                self.nt_sel = pick;
                wait_ms = 1500;
            }
            3 if notice_shot => shot = Some("공지_2_게시판_창.png"),
            4 if notice_shot => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            // 시험용: 음원·유튜브 채보 창
            0 if audio_shot => {
                self.yt_open = true;
                self.yt_url = "https://www.youtube.com/watch?v=wodpaLwL7II".into();
                self.start_quota();
                wait_ms = 2500;
            }
            1 if audio_shot => shot = Some("음원_유튜브_채보_창.png"),
            2 if audio_shot => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            // 시험용: 피드백 게시판 (가짜 서버 MABIMML_FEEDBACK_URL 로) 목록 → 글 보기 → 글쓰기 → 등록 뒤 목록
            0 if board_shot => {
                self.fb_open = true;
                self.fb_view = FbView::List;
                self.load_board();
                wait_ms = 1500;
            }
            1 if board_shot => shot = Some("피드백_1_목록.png"),
            2 if board_shot => {
                let pick = self.fb_list.as_ref().and_then(|l| l.iter().find(|x| !x.replies.is_empty()).or(l.first())).map(|x| x.id.clone());
                if let Some(id) = pick {
                    self.fb_view = FbView::Read(id);
                }
                wait_ms = 600;
            }
            3 if board_shot => shot = Some("피드백_2_글보기.png"),
            4 if board_shot => {
                self.fb_view = FbView::Write;
                self.fb_nick.clear();
                self.fb_kind = "질문".into();
                self.fb_contact.clear();
                self.fb_text = "합주 악보에서 화음 개수를 직접 정할 수 있나요?
곡마다 조금씩 다르게 하고 싶어요.".into();
                wait_ms = 600;
            }
            5 if board_shot => shot = Some("피드백_3_글쓰기.png"),
            6 if board_shot => {
                self.board_submit();
                wait_ms = 2000;
            }
            7 if board_shot => shot = Some("피드백_4_등록_뒤_목록.png"),
            8 if board_shot => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            4 if edit_shot => {
                self.edit_tools = true;
                // 시험용: 멜로디 세 번째 음을 고른다
                let part = self.part_text(0, 0);
                if let Ok(p) = mml_edit::analyze(&part) {
                    if let Some(n) = p.notes.get(30) {
                        self.select(EditSel { score: 0, part: 0, note: Some(30), t: n.start, staff: 0 });
                    }
                }
                wait_ms = 900;
            }
            5 if edit_shot => shot = Some("5_음표_고름.png"),
            6 if edit_shot => {
                // 지우고 그 자리에 건반으로 o5c 넣기, 다음 음은 반음 올리기
                self.edit_delete();
                self.edit_len = 8;
                self.edit_key(72);
                self.edit_move(1);
                self.edit_shift(1);
                wait_ms = 900;
            }
            7 if edit_shot => shot = Some("6_음_고침.png"),
            8 if edit_shot => {
                self.edit_undo_step();
                self.edit_undo_step();
                self.edit_undo_step();
                wait_ms = 900;
            }
            9 if edit_shot => shot = Some("7_되돌림.png"),
            10 if edit_shot => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            4 | 5 if ensemble_shot => {
                // 합주 화면: 합주자 2 를 고르고 멜로디만 듣기
                if step == 4 {
                    if let Some(r) = &self.result {
                        if let Some(j) = r.scores.iter().position(|s| s.player == 2) {
                            self.tab = j;
                        }
                    }
                    self.listen = 1;
                    self.muted = self.result.as_ref().map(|r| r.players()).unwrap_or_default().into_iter().filter(|&x| x != 2).collect();
                    wait_ms = 900;
                } else {
                    if let Some(sh) = &self.sheet {
                        self.seek_ms = sh.total_ms() * 0.2;
                    }
                    shot = Some("5_합주자2_멜로디만.png");
                }
            }
            6 if ensemble_shot => {
                self.listen = 0;
                self.muted.clear();
                if let Some(r) = &self.result {
                    if let Some(&last) = r.players().last() {
                        self.muted.insert(last);
                    }
                }
                wait_ms = 900;
            }
            7 if ensemble_shot => shot = Some("6_합주자_골라_듣기.png"),
            8 if ensemble_shot => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            0 => shot = Some("1_기본화면.png"),
            1 => {
                if let Some(s) = song {
                    self.load(&s);
                }
                wait_ms = 400;
            }
            2 => {
                if busy {
                    again = true;
                    wait_ms = 300;
                } else {
                    // 시험용: 여러 장을 이어서 보기
                    if std::env::var_os("MABIMML_SHOT_ALL").is_some() {
                        self.other.play_all = true;
                    }
                    // 시험용: 곡을 연 뒤 합주를 켠다 (새 곡이면 합주가 꺼지므로)
                    if std::env::var_os("MABIMML_SHOT_ENSEMBLE_ON").is_some() && !self.saved.ensemble {
                        self.saved.ensemble = true;
                        again = true;
                    }
                    wait_ms = 900;
                }
            }
            3 => {
                // 재생 위치 표시가 보이도록 곡의 1/5 쯤으로 옮겨 둔다
                let frac = std::env::var("MABIMML_SHOT_SEEK").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.2);
                if self.seek_ms <= 0.0 {
                    if let Some(sh) = &self.sheet {
                        self.seek_ms = sh.total_ms() * frac;
                        self.sheet_line = None;
                    }
                    again = true; // 악보 보기가 그 자리로 스크롤할 시간을 준다
                    wait_ms = 700;
                } else {
                    shot = Some("2_곡_불러온_화면.png");
                }
            }
            4 => {
                if let Some(b) = big {
                    self.other.re_ocr = true;
                    self.load(&b);
                }
                wait_ms = 3500;
            }
            5 => shot = Some("3_불러오는_중_창.png"),
            6 => {
                if let Some(l) = &self.loading {
                    l.progress.cancel();
                }
                wait_ms = 1500;
            }
            7 => {
                if busy {
                    again = true;
                    wait_ms = 300;
                } else {
                    self.dialogs.clear();
                    self.other.re_ocr = false;
                    self.saved.color_theme = "포도주".into();
                    if let Some(s) = song {
                        self.load(&s);
                    }
                    wait_ms = 400;
                }
            }
            8 => {
                if busy { again = true; wait_ms = 300; } else { wait_ms = 900; }
            }
            9 => shot = Some("4_포도주_테마.png"),
            _ => {
                self.saved.color_theme = theme::DEFAULT_THEME.into();
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        let sh = self.shots.as_mut().unwrap();
        if again {
            sh.step = step;
        }
        sh.wait_until = Instant::now() + Duration::from_millis(wait_ms);
        if let Some(name) = shot {
            sh.pending = Some(name.to_string());
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot);
        }
    }

    fn handle_screenshot(&mut self, ctx: &egui::Context) {
        let shot = ctx.input(|i| {
            i.events.iter().find_map(|e| if let egui::Event::Screenshot { image, .. } = e { Some(image.clone()) } else { None })
        });
        if let (Some(img), Some(sh)) = (shot, &mut self.shots) {
            if let Some(name) = sh.pending.take() {
                let _ = std::fs::create_dir_all(&sh.dir);
                let [w, h] = img.size;
                let mut buf = Vec::with_capacity(w * h * 4);
                for c in &img.pixels {
                    buf.extend_from_slice(&c.to_array());
                }
                if let Some(rgba) = image::RgbaImage::from_raw(w as u32, h as u32, buf) {
                    let _ = rgba.save(sh.dir.join(name));
                }
                sh.wait_until = Instant::now() + Duration::from_millis(300);
            }
        }
    }
}

/// 밀리초 -> 분:초
fn fmt_clock(ms: f64) -> String {
    let s = (ms / 1000.0).max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

fn group_thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn remember_read_speed(path: &str, seconds: f64) {
    let mb = std::fs::metadata(path).map(|m| m.len() as f64 / 1048576.0).unwrap_or(0.0);
    if mb < 1.0 {
        return;
    }
    let mut cfg = config::load();
    let old = cfg.get(progress::CFG_READ_SPEED).and_then(|v| v.as_f64());
    let v = progress::update_average(old, seconds / mb, 0.4);
    cfg.insert(progress::CFG_READ_SPEED.into(), json!((v * 1000.0).round() / 1000.0));
    config::save(&cfg);
}

fn remember_convert_speed(notes: usize, seconds: f64) {
    if notes < 5000 {
        return;
    }
    let mut cfg = config::load();
    let old = cfg.get(CFG_CONVERT_SPEED).and_then(|v| v.as_f64());
    let v = progress::update_average(old, seconds / notes as f64 * 1000.0, 0.4);
    cfg.insert(CFG_CONVERT_SPEED.into(), json!((v * 10000.0).round() / 10000.0));
    config::save(&cfg);
}

/// horizontal_wrapped 안에서 남은 폭이 w 보다 작으면 줄을 바꾼다 (콤보처럼 저절로 줄바꿈되지 않는 것 앞에)
fn wrap_if_short(ui: &mut Ui, w: f32) {
    if ui.available_size_before_wrap().x < w {
        ui.end_row();
    }
}

fn length_meter_text(name: &str, length: i64, limit: i64) -> String {
    if limit < UNLIMITED { format!("{} {} / {}", name, length, limit) } else { format!("{} {}", name, length) }
}

/// 글자 수 묶음(이름·숫자·막대) 하나의 폭
fn length_meter_width(ui: &Ui, name: &str, length: i64, limit: i64) -> f32 {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let text = ui.fonts(|f| f.layout_no_wrap(length_meter_text(name, length, limit), font, Color32::WHITE).size().x);
    let sp = ui.spacing().item_spacing.x;
    text + if limit < UNLIMITED { sp + 60.0 + sp + 8.0 } else { sp }
}

/// 파트별 글자 수와 작은 막대. 한도 안 초록, 90% 넘으면 주황, 넘으면 빨강.
fn length_meter(ui: &mut Ui, p: &Palette, name: &str, length: i64, limit: i64) {
    let has = limit < UNLIMITED;
    ui.label(length_meter_text(name, length, limit));
    if !has {
        return;
    }
    let ratio = if limit > 0 { length as f32 / limit as f32 } else if length == 0 { 1.0 } else { 2.0 };
    let color = if ratio <= 0.9 { theme::OK } else if ratio <= 1.0 { theme::WARN } else { theme::OVER };
    let (rect, _) = ui.allocate_exact_size(egui::vec2(60.0, 8.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 0.0, p.hover);
    let mut fill = rect;
    fill.set_width(60.0 * ratio.min(1.0));
    ui.painter().rect_filled(fill, 0.0, color);
    ui.add_space(8.0);
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 테마
        let want = theme::palette(&self.saved.color_theme);
        if want.wine != self.pal.wine {
            self.pal = want;
            theme::apply(ctx, &self.pal);
        }
        self.window_icon(ctx);
        self.handle_screenshot(ctx);
        // 시작할 때 넘겨받은 파일, 끌어다 놓은 파일
        if !self.pending_files.is_empty() && self.started.elapsed() > Duration::from_millis(100) {
            let files = std::mem::take(&mut self.pending_files);
            self.dropped(files);
        }
        let dropped: Vec<String> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.as_ref().map(|p| p.to_string_lossy().into_owned())).collect());
        if !dropped.is_empty() {
            self.dropped(dropped);
        }
        if !self.startup_checked && self.started.elapsed() > Duration::from_millis(1500) {
            self.startup_checked = true;
            if updater::due(&config::load(), updater::now()) {
                self.start_update_check(false);
            }
        }
        self.poll_loading();
        self.poll_cands(ctx);
        self.poll_ai();
        self.poll_update();
        // 설정을 바꾸면 0.3초 뒤 바로 MML에 반영
        let fp = self.fingerprint();
        if fp != self.last_fingerprint {
            self.last_fingerprint = fp;
            self.live_due = Some(Instant::now() + Duration::from_millis(300));
        }
        if let Some(t) = self.live_due {
            if Instant::now() >= t {
                self.live_due = None;
                if self.song.is_some() && self.loading.is_none() {
                    self.convert(true);
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(60));
            }
        }
        self.track_playback();
        self.refresh_sheet();
        if self.was_playing || self.seek_drag.is_some() {
            ctx.request_repaint_after(Duration::from_millis(33));
        }

        if !self.size_checked {
            let (m, r) = ctx.input(|i| (i.viewport().monitor_size, i.viewport().outer_rect));
            if let (Some(m), Some(r)) = (m, r) {
                self.size_checked = true;
                // 작은 화면(노트북·배율 큼)에서 창이 화면보다 크게 열리면 화면에 맞춘다
                if m.x > 0.0 && (r.width() > m.x + 1.0 || r.height() > m.y - 30.0) && std::env::var_os("MABIMML_SHOTS").is_none() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
                }
            }
        }
        self.space_key(ctx);
        self.banner(ctx);
        self.seek_bar(ctx);
        self.sheet_panel(ctx);
        let height = ctx.screen_rect().height();
        let compact = height < 800.0;
        self.compact = Some(compact);
        // 왼쪽: 설정 (접을 수 있음), 가운데: 파일·트랙·재생·결과
        if !self.folded {
            egui::SidePanel::left("options_v2") // 칸이 줄어 기본 폭을 줄였다 (예전 저장 폭을 버리려고 이름을 바꿈)
                .resizable(true)
                .default_width(340.0)
                .width_range(320.0..=600.0)
                .frame(egui::Frame::none().fill(self.pal.panel).inner_margin(egui::Margin { left: 10.0, right: 8.0, top: 8.0, bottom: 8.0 }).stroke(egui::Stroke::new(1.0f32, self.pal.line)))
                .show(ctx, |ui| self.options_panel(ui));
        }
        egui::CentralPanel::default().frame(egui::Frame::none().fill(self.pal.bg).inner_margin(egui::Margin::symmetric(10.0, 8.0))).show(ctx, |ui| {
            self.top_row(ui);
            ui.add_space(2.0);
            if self.song.is_none() {
                // 곡을 열기 전: 열기 단추와 끌어 놓기 안내만
                self.empty_state(ui);
                return;
            }
            self.tracks_box(ui, if compact { 60.0 } else { 110.0 });
            ui.add_space(2.0);
            self.action_bar(ui, ctx);
            self.results(ui, ctx, if compact { 2.0 } else { 3.0 });
        });
        self.direct_window(ctx);
        self.yt_window(ctx);
        self.feedback_window(ctx);
        self.notices_window(ctx);
        self.loading_window(ctx);
        self.download_window(ctx);
        self.dialogs_ui(ctx);
        self.shots_step(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.player.stop();
        if let Some(l) = &self.loading {
            l.progress.cancel();
        }
    }
}

pub fn run(files: Vec<String>) -> eframe::Result<()> {
    let saved = Saved::restore();
    let pal = theme::palette(&saved.color_theme);
    let mut vb = egui::ViewportBuilder::default()
        .with_title(format!("마비노기 MML 변환기 v{}", VERSION))
        .with_inner_size([1540.0, std::env::var("MABIMML_SHOT_HEIGHT").ok().and_then(|v| v.parse::<f32>().ok()).unwrap_or(900.0)])
        .with_min_inner_size([1080.0, 620.0])
        .with_drag_and_drop(true)
        .with_app_id("MabiMML.Converter");
    if let Some(icon) = theme::icon_data(pal.icon_png) {
        vb = vb.with_icon(Arc::new(icon));
    }
    let opts = eframe::NativeOptions { viewport: vb, persist_window: false, ..Default::default() };
    eframe::run_native("MabiMML", opts, Box::new(move |cc| Ok(Box::new(App::new(cc, files)))))
}

/// 글자를 width 안에 들어가게 자르고 넘치면 "…" 를 붙인다 (게시판 목록 칸)
fn fit_text(ui: &Ui, text: &str, font: &egui::FontId, width: f32) -> String {
    let w = |s: &str| ui.fonts(|f| f.layout_no_wrap(s.to_string(), font.clone(), Color32::WHITE).size().x);
    if w(text) <= width {
        return text.to_string();
    }
    let mut chars: Vec<char> = text.trim_end_matches('…').chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let s: String = chars.iter().collect::<String>().trim_end().to_string() + "…";
        if w(&s) <= width {
            return s;
        }
    }
    "…".into()
}
