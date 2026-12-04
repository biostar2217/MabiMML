//! 공지사항: 제작자가 올린 업데이트·점검 소식을 웹서버에서 받아 게시판 창에 보여 준다.
//!
//! 서버: GET https://nambebmabi.com/mabimml/feedback/notices   (헤더 X-MabiMML-Version 필수)
//!   → {"ok":true,"notices":[{"id","title","body","pinned","created_at","updated_at"}]}  고정 먼저·최신순·최대 50개
//! 주소는 의견 게시판과 같은 /mabimml/feedback 아래에 둔다(서버 Caddy 가 이 경로만 의견 서버로 보낸다).
//! 시험용으로 설정 `notices_url` 이나 환경 변수 MABIMML_NOTICES_URL 로 바꿀 수 있다.
//!
//! 안 읽은 공지: 마지막으로 본 공지 번호(가장 큰 id)와 그때 시각을 설정 파일에 둔다.
//! 그보다 큰 번호의 공지가 오면 위쪽 '공지사항' 버튼에 빨간 점을 띄운다.
//!
//! 댓글 (2026-12-04): 공지마다 사용자 댓글.
//!   GET    <notices_url>/{id}/comments        → {"ok":true,"comments":[{id,nickname,body,created_at,is_admin,mine,pending}]} 오래된 순
//!   POST   <notices_url>/{id}/comments        {nickname, body}  → {"ok":true,"id","comment":{...}}
//!   DELETE <notices_url>/{id}/comments/{cid}  내 댓글 지우기
//! 헤더 X-MabiMML-Version 과 X-MabiMML-Token(의견 게시판과 같은 이 PC 의 비밀 인증값 client_id, 서버는 해시만 저장).
//! 닉네임은 의견 보내기에서 쓰는 닉네임 설정(feedback_nickname)을 그대로 쓴다.

use std::time::Duration;

use serde_json::{json, Value};

use crate::config;

pub const NOTICES_URL: &str = "https://nambebmabi.com/mabimml/feedback/notices";
pub const CFG_URL: &str = "notices_url";
/// 마지막으로 본 공지 번호
pub const CFG_SEEN_ID: &str = "notices_seen_id";
/// 마지막으로 공지를 본 시각 (그때 가장 최근 공지의 created_at, 참고용)
pub const CFG_SEEN_AT: &str = "notices_seen_at";
pub const LOAD_ERROR: &str = "공지를 불러오지 못했어요";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Notice {
    pub id: u64,
    pub title: String,
    pub body: String,
    pub pinned: bool,
    pub created_at: String,
    pub updated_at: String,
    /// 모두에게 보이는 댓글 수 (옛 서버는 안 줌 → 0)
    pub comment_count: u64,
}

impl Notice {
    /// 고친 적이 있는지 (목록·본문에 '고침' 표시)
    pub fn edited(&self) -> bool {
        !self.updated_at.is_empty() && self.updated_at != self.created_at
    }
}

pub fn notices_url() -> String {
    if let Ok(u) = std::env::var("MABIMML_NOTICES_URL") {
        if !u.trim().is_empty() {
            return u.trim().to_string();
        }
    }
    config::load()
        .get(CFG_URL)
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| s.starts_with("https://") || s.starts_with("http://127.0.0.1") || s.starts_with("http://localhost"))
        .unwrap_or_else(|| NOTICES_URL.to_string())
}

/// 서버 응답 → 공지 목록. 모양이 이상한 글은 건너뛰고, 고정 먼저·최신(번호 큰) 먼저로 다시 줄 세운다.
pub fn parse(v: &Value) -> Option<Vec<Notice>> {
    if v.get("ok").and_then(|o| o.as_bool()) != Some(true) {
        return None;
    }
    let s = |o: &Value, k: &str| o.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let mut list: Vec<Notice> = v
        .get("notices")?
        .as_array()?
        .iter()
        .filter_map(|o| {
            let id = o.get("id")?.as_u64()?;
            let title = s(o, "title");
            if title.trim().is_empty() {
                return None;
            }
            Some(Notice {
                id,
                title,
                body: s(o, "body").replace("\r\n", "\n"),
                pinned: o.get("pinned").and_then(|p| p.as_bool()).unwrap_or(false),
                created_at: s(o, "created_at"),
                updated_at: s(o, "updated_at"),
                comment_count: o.get("comment_count").and_then(|c| c.as_u64()).unwrap_or(0),
            })
        })
        .collect();
    list.sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.id.cmp(&a.id)));
    list.truncate(50);
    Some(list)
}

fn agent(secs: u64) -> ureq::Agent {
    let mut b = ureq::AgentBuilder::new().timeout(Duration::from_secs(secs));
    if let Ok(t) = native_tls::TlsConnector::new() {
        b = b.tls_connector(std::sync::Arc::new(t));
    }
    b.build()
}

/// 공지 목록을 받아 온다. 실패는 모두 같은 한 문장(LOAD_ERROR)으로.
pub fn fetch(version: &str, url: &str) -> Result<Vec<Notice>, String> {
    let resp = agent(10)
        .get(url)
        .set("User-Agent", &format!("MabiMML/{}", version))
        .set("X-MabiMML-Version", version)
        .call();
    let text = match resp {
        Ok(r) => r.into_string().map_err(|_| LOAD_ERROR.to_string())?,
        Err(_) => return Err(LOAD_ERROR.into()),
    };
    let v: Value = serde_json::from_str(&text).map_err(|_| LOAD_ERROR.to_string())?;
    parse(&v).ok_or_else(|| LOAD_ERROR.to_string())
}

/// 마지막으로 본 공지 번호 (본 적 없으면 0)
pub fn seen_id() -> u64 {
    config::load().get(CFG_SEEN_ID).and_then(|v| v.as_u64()).unwrap_or(0)
}

/// 안 읽은 새 공지가 있는지: 본 번호보다 큰 공지가 있으면
pub fn has_unread(list: &[Notice], seen: u64) -> bool {
    list.iter().any(|n| n.id > seen)
}

/// 게시판을 열어 본 뒤: 가장 큰 번호와 그 공지의 시각을 기억한다
pub fn mark_seen(list: &[Notice]) {
    let Some(newest) = list.iter().max_by_key(|n| n.id) else {
        return;
    };
    if newest.id <= seen_id() {
        return;
    }
    let mut cfg = config::load();
    cfg.insert(CFG_SEEN_ID.into(), json!(newest.id));
    cfg.insert(CFG_SEEN_AT.into(), json!(newest.created_at));
    config::save(&cfg);
}

// ---------- 댓글 (2026-12-04) ----------

pub const MAX_COMMENT: usize = 300;
pub const COMMENTS_ERROR: &str = "댓글을 불러오지 못했어요";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Comment {
    pub id: u64,
    pub nickname: String,
    pub body: String,
    pub created_at: String,
    /// 제작자(관리자)가 쓴 댓글
    pub is_admin: bool,
    /// 이 PC 에서 쓴 댓글 (지우기 버튼)
    pub mine: bool,
    /// 승인 대기 (승인제일 때 나에게만 보임)
    pub pending: bool,
}

/// 공지 주소 → 그 공지의 댓글 주소
pub fn comments_url(notices_url: &str, notice: u64) -> String {
    format!("{}/{}/comments", notices_url.trim_end_matches('/'), notice)
}

fn parse_comment(o: &Value) -> Option<Comment> {
    let s = |k: &str| o.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let b = |k: &str| o.get(k).and_then(|x| x.as_bool()).unwrap_or(false);
    let body = s("body").replace("\r\n", "\n");
    if body.trim().is_empty() {
        return None;
    }
    Some(Comment {
        id: o.get("id")?.as_u64()?,
        nickname: crate::feedback::nickname(&s("nickname")),
        body,
        created_at: s("created_at"),
        is_admin: b("is_admin"),
        mine: b("mine"),
        pending: b("pending"),
    })
}

/// 서버 응답 → 댓글 목록 (오래된 순, 번호로 다시 줄 세움)
pub fn parse_comments(v: &Value) -> Option<Vec<Comment>> {
    if v.get("ok").and_then(|o| o.as_bool()) != Some(true) {
        return None;
    }
    let mut list: Vec<Comment> = v.get("comments")?.as_array()?.iter().filter_map(parse_comment).collect();
    list.sort_by_key(|c| c.id);
    Some(list)
}

/// 서버 오류 코드 → 한국어 안내
pub fn comment_error_text(code: &str) -> String {
    match code {
        "rate_limited" => "너무 자주 썼어요. 1분 뒤에 다시 써 주세요 (하루 20개까지)".into(),
        "blocked" => "이 PC는 댓글 쓰기가 막혀 있어요. 문의는 피드백 보내기로".into(),
        "too_large" => format!("댓글이 너무 길어요. {}자까지 쓸 수 있어요", MAX_COMMENT),
        "empty" => "댓글 내용을 적어 주세요".into(),
        "notice_not_found" => "지워진 공지예요. 공지 목록을 새로 고쳐 주세요".into(),
        "comment_not_found" => "이미 지워졌거나 찾지 못한 댓글이에요".into(),
        "disabled" => "댓글 쓰기가 잠시 꺼져 있어요. 나중에 다시 해 주세요".into(),
        "bad_request" => "보내는 모양이 맞지 않아요. 프로그램을 최신 버전으로 업데이트해 주세요".into(),
        "offline" => "서버에 연결하지 못했어요. 인터넷 연결을 확인해 주세요".into(),
        "not_ready" => "댓글 기능을 준비하고 있어요. 조금 뒤에 다시 열어 주세요".into(),
        _ => "서버 오류로 처리하지 못했어요. 잠시 뒤 다시 해 주세요".into(),
    }
}

/// HTTP 결과 → (상태 코드, JSON). 연결 실패는 Err("offline")
fn read_resp(resp: Result<ureq::Response, ureq::Error>) -> Result<(u16, Value), String> {
    let (code, text) = match resp {
        Ok(r) => (r.status(), r.into_string().unwrap_or_default()),
        Err(ureq::Error::Status(code, r)) => (code, r.into_string().unwrap_or_default()),
        Err(_) => return Err("offline".into()),
    };
    Ok((code, serde_json::from_str(&text).unwrap_or(Value::Null)))
}

/// 실패 응답 → 오류 코드 (서버가 error 를 안 주면 상태 코드로 짐작)
fn error_code(code: u16, v: &Value) -> String {
    v.get("error").and_then(|e| e.as_str()).map(str::to_string).unwrap_or_else(|| {
        match code {
            429 => "rate_limited",
            413 => "too_large",
            403 => "blocked",
            // 서버가 error 없이 404 면 댓글 주소 자체가 없는 것(댓글 반영 전 서버)
            404 => "not_ready",
            400 | 422 => "bad_request",
            503 => "disabled",
            _ => "server_error",
        }
        .to_string()
    })
}

fn request(method: &str, url: &str, version: &str, token: Option<&str>) -> ureq::Request {
    let mut r = agent(15)
        .request(method, url)
        .set("User-Agent", &format!("MabiMML/{}", version))
        .set("X-MabiMML-Version", version);
    if let Some(t) = token {
        r = r.set("X-MabiMML-Token", t);
    }
    r
}

/// 댓글 보내기 전 확인: 앞뒤 공백 뺀 글자 수 (300자 넘으면 Err 코드)
pub fn check_comment(body: &str) -> Result<String, &'static str> {
    let b = body.trim();
    if b.is_empty() {
        return Err("empty");
    }
    if b.chars().count() > MAX_COMMENT {
        return Err("too_large");
    }
    Ok(b.to_string())
}

/// 공지 하나의 댓글을 받아 온다. 글을 쓴 적 있는 PC 면 인증값도 보내 '내 댓글'을 표시받는다.
pub fn fetch_comments(version: &str, url: &str, notice: u64) -> Result<Vec<Comment>, String> {
    let token = crate::feedback::has_client_id().then(crate::feedback::client_id);
    let (code, v) = read_resp(request("GET", &comments_url(url, notice), version, token.as_deref()).call()).map_err(|_| COMMENTS_ERROR.to_string())?;
    if !(200..300).contains(&code) {
        return Err(match error_code(code, &v).as_str() {
            "notice_not_found" => comment_error_text("notice_not_found"),
            "not_ready" => comment_error_text("not_ready"),
            "rate_limited" => "너무 자주 새로 고쳤어요. 잠시 뒤 다시 해 주세요".into(),
            _ => COMMENTS_ERROR.into(),
        });
    }
    parse_comments(&v).ok_or_else(|| COMMENTS_ERROR.to_string())
}

/// 댓글 쓰기. 성공하면 서버가 돌려준 댓글. 오류는 한국어 문장.
pub fn post_comment(version: &str, url: &str, notice: u64, nickname: &str, body: &str) -> Result<Comment, String> {
    let body = check_comment(body).map_err(comment_error_text)?;
    let data = json!({"nickname": crate::feedback::nickname(nickname), "body": body}).to_string();
    let token = crate::feedback::client_id();
    let resp = request("POST", &comments_url(url, notice), version, Some(&token))
        .set("Content-Type", "application/json; charset=utf-8")
        .send_bytes(data.as_bytes());
    let (code, v) = read_resp(resp).map_err(|e| comment_error_text(&e))?;
    if (200..300).contains(&code) && v.get("ok").and_then(|o| o.as_bool()) == Some(true) {
        if let Some(c) = v.get("comment").and_then(parse_comment) {
            return Ok(c);
        }
    }
    Err(comment_error_text(&error_code(code, &v)))
}

/// 내 댓글 지우기
pub fn delete_comment(version: &str, url: &str, notice: u64, comment: u64) -> Result<(), String> {
    if !crate::feedback::has_client_id() {
        return Err(comment_error_text("comment_not_found"));
    }
    let token = crate::feedback::client_id();
    let u = format!("{}/{}", comments_url(url, notice), comment);
    let (code, v) = read_resp(request("DELETE", &u, version, Some(&token)).call()).map_err(|e| comment_error_text(&e))?;
    if (200..300).contains(&code) && v.get("ok").and_then(|o| o.as_bool()) == Some(true) {
        return Ok(());
    }
    Err(comment_error_text(&error_code(code, &v)))
}

/// 본문 한 줄을 (글자, 주소인지)로 나눈다. http:// · https:// 로 시작해 공백 전까지가 주소.
/// 끝에 붙은 문장 부호( . , ) ] 따옴표 등)는 주소에서 뺀다.
pub fn link_spans(line: &str) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    let mut rest = line;
    loop {
        let at = ["https://", "http://"].iter().filter_map(|p| rest.find(p)).min();
        let Some(at) = at else {
            break;
        };
        let (before, from) = rest.split_at(at);
        let end = from.find(char::is_whitespace).unwrap_or(from.len());
        let mut url = &from[..end];
        while let Some(c) = url.chars().last() {
            if ".,;:!?)]}>'\"」』）。、".contains(c) {
                url = &url[..url.len() - c.len_utf8()];
            } else {
                break;
            }
        }
        let scheme_only = url == "https://" || url == "http://";
        if !before.is_empty() {
            out.push((before.to_string(), false));
        }
        if scheme_only {
            out.push((url.to_string(), false));
        } else {
            out.push((url.to_string(), true));
        }
        rest = &from[url.len()..];
    }
    if !rest.is_empty() {
        out.push((rest.to_string(), false));
    }
    // 이웃한 보통 글자는 한 덩어리로
    let mut merged: Vec<(String, bool)> = Vec::new();
    for (t, is_link) in out {
        match merged.last_mut() {
            Some((prev, false)) if !is_link => prev.push_str(&t),
            _ => merged.push((t, is_link)),
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_sorts_and_skips_bad() {
        let v: Value = serde_json::from_str(r#"{"ok":true,"notices":[
            {"id":2,"title":"둘째","body":"a\r\nb","pinned":false,"created_at":"2026-12-02T01:00:00Z","updated_at":"2026-12-02T01:00:00Z"},
            {"id":5,"title":"고정","body":"중요","pinned":true,"created_at":"2026-12-01T01:00:00Z","updated_at":"2026-12-03T01:00:00Z"},
            {"id":"x","title":"번호 이상"},
            {"id":9,"title":"  ","body":"제목 없음"},
            {"id":7,"title":"최신","body":"c","created_at":"2026-12-03T01:00:00Z","updated_at":"2026-12-03T01:00:00Z"}]}"#)
        .unwrap();
        let list = parse(&v).unwrap();
        assert_eq!(list.iter().map(|n| n.id).collect::<Vec<_>>(), vec![5, 7, 2]);
        assert!(list[0].pinned && list[0].edited());
        assert!(!list[1].pinned && !list[1].edited());
        assert_eq!(list[2].body, "a\nb");
        assert!(parse(&serde_json::json!({"ok": false})).is_none());
        assert!(parse(&serde_json::json!({"ok": true})).is_none());
        assert_eq!(parse(&serde_json::json!({"ok": true, "notices": []})).unwrap(), vec![]);
    }

    #[test]
    fn unread_by_id() {
        let n = |id| Notice { id, title: "t".into(), ..Default::default() };
        let list = vec![n(3), n(1)];
        assert!(has_unread(&list, 0));
        assert!(has_unread(&list, 2));
        assert!(!has_unread(&list, 3));
        assert!(!has_unread(&[], 0));
    }

    #[test]
    fn seen_is_saved_in_config() {
        let dir = std::env::temp_dir().join(format!("mabimml-notices-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let cfg = dir.join("cfg.json");
        let _ = std::fs::remove_file(&cfg);
        config::set_config_path(Some(cfg.clone()));
        let n = |id, at: &str| Notice { id, title: "t".into(), created_at: at.into(), ..Default::default() };
        assert_eq!(seen_id(), 0);
        mark_seen(&[n(4, "2026-12-03T00:00:00Z"), n(6, "2026-12-03T05:00:00Z")]);
        assert_eq!(seen_id(), 6);
        assert_eq!(config::load()[CFG_SEEN_AT], "2026-12-03T05:00:00Z");
        mark_seen(&[n(2, "x")]); // 더 작은 번호만 오면(지운 경우) 그대로
        assert_eq!(seen_id(), 6);
        config::set_config_path(None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn links_in_text() {
        assert_eq!(link_spans("그냥 글"), vec![("그냥 글".to_string(), false)]);
        assert_eq!(
            link_spans("자세한 내용: https://nambebmabi.com/a?b=1. 끝"),
            vec![("자세한 내용: ".into(), false), ("https://nambebmabi.com/a?b=1".into(), true), (". 끝".into(), false)]
        );
        assert_eq!(
            link_spans("(http://x.kr) 그리고 https://y.kr"),
            vec![("(".into(), false), ("http://x.kr".into(), true), (") 그리고 ".into(), false), ("https://y.kr".into(), true)]
        );
        assert_eq!(link_spans("https:// 만"), vec![("https:// 만".to_string(), false)]);
        assert_eq!(link_spans(""), vec![]);
    }

    #[test]
    fn parse_comments_and_count() {
        let v: Value = serde_json::from_str(r#"{"ok":true,"comments":[
            {"id":4,"nickname":"","body":"둘째\r\n줄","created_at":"2026-12-04T01:00:00Z","is_admin":false,"mine":true,"pending":true},
            {"id":2,"nickname":"제작자","body":"답변","created_at":"2026-12-04T00:00:00Z","is_admin":true,"mine":false},
            {"id":"x","body":"번호 이상"},
            {"id":5,"nickname":"a","body":"   "}]}"#)
        .unwrap();
        let list = parse_comments(&v).unwrap();
        assert_eq!(list.iter().map(|c| c.id).collect::<Vec<_>>(), vec![2, 4]);
        assert!(list[0].is_admin && !list[0].mine && !list[0].pending);
        assert_eq!(list[1].nickname, "익명");
        assert_eq!(list[1].body, "둘째\n줄");
        assert!(list[1].mine && list[1].pending);
        assert!(parse_comments(&serde_json::json!({"ok": false})).is_none());
        // 공지 목록의 댓글 수 (옛 서버는 없음 → 0)
        let n: Value = serde_json::from_str(r#"{"ok":true,"notices":[{"id":1,"title":"a","comment_count":3},{"id":2,"title":"b"}]}"#).unwrap();
        let ns = parse(&n).unwrap();
        assert_eq!((ns[0].id, ns[0].comment_count, ns[1].comment_count), (2, 0, 3));
        assert_eq!(comments_url("https://x.kr/mabimml/feedback/notices/", 7), "https://x.kr/mabimml/feedback/notices/7/comments");
    }

    #[test]
    fn comment_checks_and_errors() {
        assert_eq!(check_comment("  안녕 \n"), Ok("안녕".to_string()));
        assert_eq!(check_comment(" \n "), Err("empty"));
        assert_eq!(check_comment(&"가".repeat(300)).map(|s| s.chars().count()), Ok(300));
        assert_eq!(check_comment(&"가".repeat(301)), Err("too_large"));
        for code in ["rate_limited", "blocked", "too_large", "empty", "notice_not_found", "offline"] {
            assert_ne!(comment_error_text(code), comment_error_text("server_error"), "{}", code);
        }
        assert!(comment_error_text("too_large").contains("300"));
        assert_eq!(error_code(429, &Value::Null), "rate_limited");
        // 댓글 반영 전 서버: FastAPI 기본 404 → '준비 중', 서버가 알려 준 404 는 그대로
        assert_eq!(error_code(404, &serde_json::json!({"detail": "Not Found"})), "not_ready");
        assert_eq!(error_code(404, &serde_json::json!({"error": "notice_not_found"})), "notice_not_found");
        assert!(comment_error_text("not_ready").contains("준비"));
        assert_eq!(error_code(403, &serde_json::json!({"error": "bad_request"})), "bad_request");
    }

    /// 실제 서버(또는 시험 서버)에서 받아 보기: MABIMML_NOTICES_URL=... cargo test --lib notices::tests::live_fetch -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_fetch() {
        let r = fetch(crate::VERSION, &notices_url());
        println!("{:?}", r);
        assert!(r.is_ok());
    }
}
