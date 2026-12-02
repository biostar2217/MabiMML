//! 공지사항: 제작자가 올린 업데이트·점검 소식을 웹서버에서 받아 게시판 창에 보여 준다.
//!
//! 서버: GET https://nambebmabi.com/mabimml/feedback/notices   (헤더 X-MabiMML-Version 필수)
//!   → {"ok":true,"notices":[{"id","title","body","pinned","created_at","updated_at"}]}  고정 먼저·최신순·최대 50개
//! 주소는 의견 게시판과 같은 /mabimml/feedback 아래에 둔다(서버 Caddy 가 이 경로만 의견 서버로 보낸다).
//! 시험용으로 설정 `notices_url` 이나 환경 변수 MABIMML_NOTICES_URL 로 바꿀 수 있다.
//!
//! 안 읽은 공지: 마지막으로 본 공지 번호(가장 큰 id)와 그때 시각을 설정 파일에 둔다.
//! 그보다 큰 번호의 공지가 오면 위쪽 '공지사항' 버튼에 빨간 점을 띄운다.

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

    /// 실제 서버(또는 시험 서버)에서 받아 보기: MABIMML_NOTICES_URL=... cargo test --lib notices::tests::live_fetch -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_fetch() {
        let r = fetch(crate::VERSION, &notices_url());
        println!("{:?}", r);
        assert!(r.is_ok());
    }
}
