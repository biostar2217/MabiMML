//! 유튜브(등) 링크 → 소리 파일(m4a). yt-dlp 를 처음 쓸 때 받아 두고, 실패하면 스스로 업데이트해 다시 해 본다.
//!
//! yt-dlp 는 앱에 넣지 않는다 (유튜브가 바뀌면 자주 고쳐야 해서). 받는 곳: yt-dlp 공식 GitHub 최신 릴리스.

use crate::progress::Progress;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

type Log<'a> = crate::audio::Log<'a>;

static LAST: std::sync::Mutex<Option<(String, PathBuf)>> = std::sync::Mutex::new(None);

/// 이 링크로 마지막에 받은 파일 (화면·저장 이름에 링크 대신 씀)
pub fn last_download(url: &str) -> Option<PathBuf> {
    LAST.lock().ok()?.as_ref().filter(|(u, _)| u == url.trim()).map(|(_, p)| p.clone())
}

const YTDLP_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe";

pub fn is_link(s: &str) -> bool {
    let t = s.trim().to_ascii_lowercase();
    t.starts_with("http://") || t.starts_with("https://")
}

/// 링크가 유튜브인지 (다른 사이트도 yt-dlp 가 받을 수 있지만 안내는 유튜브 기준)
pub fn is_youtube(s: &str) -> bool {
    let t = s.trim().to_ascii_lowercase();
    ["youtube.com/", "youtu.be/", "music.youtube.com/"].iter().any(|k| t.contains(k))
}

fn tool_dir() -> PathBuf {
    crate::config::home().join(".mabimml-rs-audio")
}

fn find_ytdlp() -> Option<PathBuf> {
    crate::audio::model_dirs().into_iter().map(|d| d.join("yt-dlp.exe")).find(|p| p.is_file())
}

fn hide(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let _ = cmd;
}

fn ensure_ytdlp(log: Log) -> Result<PathBuf, String> {
    if let Some(p) = find_ytdlp() {
        return Ok(p);
    }
    if let Some(l) = log {
        l("처음 한 번 yt-dlp 받는 중 (약 18MB)");
    }
    let dir = tool_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let dst = dir.join("yt-dlp.exe");
    let tmp = dir.join("yt-dlp.exe.part");
    let mut b = ureq::AgentBuilder::new().timeout(std::time::Duration::from_secs(300)).user_agent("MabiMML");
    if let Ok(t) = native_tls::TlsConnector::new() {
        b = b.tls_connector(Arc::new(t));
    }
    let resp = b.build().get(YTDLP_URL).call().map_err(|e| format!("yt-dlp 를 받지 못했습니다: {}", e))?;
    let mut reader = resp.into_reader();
    let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
    std::io::copy(&mut reader, &mut f).map_err(|e| format!("yt-dlp 를 받지 못했습니다: {}", e))?;
    drop(f);
    std::fs::rename(&tmp, &dst).map_err(|e| e.to_string())?;
    Ok(dst)
}

/// 파일 이름에 못 쓰는 글자 바꾸기
fn safe_name(s: &str) -> String {
    let t: String = s
        .chars()
        .map(|c| if "\\/:*?\"<>|".contains(c) || c.is_control() { '_' } else { c })
        .collect();
    let t = t.trim().trim_end_matches('.').to_string();
    let t: String = t.chars().take(80).collect();
    if t.is_empty() { "youtube".into() } else { t }
}

fn run_once(exe: &Path, url: &str, out_dir: &Path, prog: Option<&Arc<Progress>>, log: Log) -> Result<(String, String, PathBuf), String> {
    let mut cmd = Command::new(exe);
    cmd.arg(url)
        .args(["-f", "bestaudio[ext=m4a]/bestaudio[acodec^=mp4a]/best[ext=mp4]"])
        .args(["--no-playlist", "--playlist-items", "1", "--force-overwrites", "--newline", "--no-warnings", "--no-mtime", "--encoding", "utf-8"])
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONUTF8", "1")
        .args(["--no-simulate", "--print", "after_move:%(title)s\t%(id)s\t%(filepath)s"])
        .args(["--progress-template", "download:%(progress._percent_str)s"])
        .arg("-o")
        .arg(out_dir.join("%(id)s.%(ext)s"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| format!("yt-dlp 를 실행하지 못했습니다: {}", e))?;
    if let Some(p) = prog {
        p.add_process(child.id());
    }
    let stderr = child.stderr.take();
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(mut e) = stderr {
            use std::io::Read;
            let _ = e.read_to_string(&mut s);
        }
        s
    });
    let mut result: Option<(String, String, PathBuf)> = None;
    if let Some(out) = child.stdout.take() {
        use std::io::BufRead;
        let mut rd = std::io::BufReader::new(out);
        let mut raw = Vec::new();
        loop {
            raw.clear();
            match rd.read_until(b'\n', &mut raw) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let line = String::from_utf8_lossy(&raw).trim().to_string();
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() == 3 {
                result = Some((cols[0].to_string(), cols[1].to_string(), PathBuf::from(cols[2])));
            } else if let Some(pct) = line.strip_suffix('%').and_then(|v| v.trim().parse::<f64>().ok()) {
                if let Some(p) = prog {
                    p.set(Some(pct / 100.0), Some(&format!("유튜브에서 받는 중 {:.0}%", pct)));
                }
            }
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if let Some(p) = prog {
        p.remove_process(child.id());
    }
    let err = err_thread.join().unwrap_or_default();
    if prog.is_some_and(|p| p.is_cancelled()) {
        return Err("취소했습니다".into());
    }
    match result {
        Some(r) if status.success() && r.2.is_file() => Ok(r),
        _ => {
            let last = err.lines().filter(|l| !l.trim().is_empty()).last().unwrap_or("").to_string();
            if let Some(l) = log {
                l(&format!("받기 실패: {}", last));
            }
            Err(if last.is_empty() { "유튜브에서 소리를 받지 못했습니다".into() } else { format!("유튜브에서 소리를 받지 못했습니다: {}", last) })
        }
    }
}

/// 링크 → 받은 소리 파일 경로 (파일 이름은 영상 제목). 받은 파일은 사용자 폴더 .mabimml-rs-audio\downloads 에 둔다.
pub fn download(url: &str, prog: Option<&Arc<Progress>>, log: Log) -> Result<PathBuf, String> {
    let url = url.trim();
    if !is_link(url) {
        return Err("링크(https://...)가 아닙니다".into());
    }
    let exe = ensure_ytdlp(log)?;
    let out_dir = tool_dir().join("downloads");
    std::fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
    if let Some(l) = log {
        l("유튜브에서 소리 받는 중");
    }
    let mut last_err = String::new();
    // 일시적인 막힘(403 등)은 다시 하면 되는 경우가 많고, 계속 안 되면 yt-dlp 를 업데이트한 뒤 한 번 더
    for attempt in 0..4 {
        if attempt == 3 {
            if let Some(l) = log {
                l("yt-dlp 업데이트 중");
            }
            let mut up = Command::new(&exe);
            up.arg("-U").stdout(Stdio::null()).stderr(Stdio::null());
            hide(&mut up);
            let _ = up.status();
        }
        match run_once(&exe, url, &out_dir, prog, log) {
            Ok((title, id, path)) => {
                // 제목에 영상 ID 를 붙여 다른 영상 파일을 덮지 않게 (같은 영상이면 새로 받은 것으로 바꿈)
                let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("m4a").to_string();
                let named = out_dir.join(format!("{} [{}].{}", safe_name(&title), safe_name(&id), ext));
                let fin = if named == path {
                    path
                } else {
                    if named.is_file() {
                        let _ = std::fs::remove_file(&named);
                    }
                    if std::fs::rename(&path, &named).is_ok() { named } else { path }
                };
                if let Ok(mut g) = LAST.lock() {
                    *g = Some((url.to_string(), fin.clone()));
                }
                return Ok(fin);
            }
            Err(e) => {
                if e == "취소했습니다" {
                    return Err(e);
                }
                last_err = e;
                std::thread::sleep(std::time::Duration::from_millis(1500));
            }
        }
    }
    Err(last_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_links() {
        assert!(is_link(" https://www.youtube.com/watch?v=abc "));
        assert!(is_youtube("https://youtu.be/abc"));
        assert!(!is_link("C:\\a.mp3"));
        assert_eq!(safe_name("a/b:c?"), "a_b_c_");
    }
}
