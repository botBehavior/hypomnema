//! The preview: `zola build --drafts` into a fresh directory per generation, served by
//! hypomnema itself (behind the host guard). Never `zola serve`, which answers any Host
//! and would hand drafts to a DNS-rebinding page.

use std::path::{Path, PathBuf};

use tokio::sync::Mutex;

pub struct Preview {
    site: PathBuf,
    out: PathBuf,
    base_url: String,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    rev: u64,
    current: Option<PathBuf>,
    error: Option<String>,
    /// When the last build started. Anything in the site modified after this is newer than the preview.
    started: Option<std::time::SystemTime>,
}

/// What the last build produced.
#[derive(Clone, Debug)]
pub struct Built {
    pub rev: u64,
    pub error: Option<String>,
}

impl Preview {
    pub fn new(site: PathBuf, port: u16) -> std::io::Result<Self> {
        let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let out = base.join(format!("hypomnema-{port}"));
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(&out)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self { site, out, base_url: format!("http://127.0.0.1:{port}/preview"), state: Mutex::default() })
    }

    /// Build the site with drafts. Builds are serialised; a failed build keeps the last good one.
    pub async fn rebuild(&self) -> Built {
        let mut st = self.state.lock().await;
        st.rev += 1;
        st.started = Some(std::time::SystemTime::now());
        let dir = self.out.join(st.rev.to_string());
        let run = tokio::process::Command::new("zola")
            .args(["build", "--drafts", "-u", &self.base_url, "-o"])
            .arg(&dir)
            .current_dir(&self.site)
            .output()
            .await;
        match run {
            Ok(o) if o.status.success() => {
                if let Some(old) = st.current.replace(dir) {
                    let _ = tokio::fs::remove_dir_all(old).await;
                }
                st.error = None;
            }
            Ok(o) => {
                let _ = tokio::fs::remove_dir_all(&dir).await;
                st.error = Some(strip_ansi(&String::from_utf8_lossy(&o.stderr)));
            }
            Err(e) => st.error = Some(format!("couldn't run zola: {e}")),
        }
        Built { rev: st.rev, error: st.error.clone() }
    }

    /// Rebuild only if something in the site changed since the last build (an edit made
    /// outside hypomnema, a new page). Cheap: one walk of the source dirs' mtimes.
    pub async fn rebuild_if_stale(&self) -> Built {
        let started = self.state.lock().await.started;
        let stale = match started {
            None => true,
            Some(t) => newest_source(&self.site).is_some_and(|m| m > t),
        };
        if stale { self.rebuild().await } else { self.last().await }
    }

    pub async fn last(&self) -> Built {
        let st = self.state.lock().await;
        Built { rev: st.rev, error: st.error.clone() }
    }

    /// The file for a URL path under /preview, from the current build. Directories serve
    /// their index.html; nothing outside the build directory is reachable.
    pub async fn file(&self, segments: &[&str]) -> Option<(Vec<u8>, &'static str)> {
        // A trailing slash ("posts/x/") arrives as a final empty segment.
        let segments = match segments.split_last() {
            Some((&"", rest)) => rest,
            _ => segments,
        };
        if segments.iter().any(|s| s.is_empty() || *s == "." || *s == ".." || s.contains('/') || s.contains('\\')) {
            return None;
        }
        let root = self.state.lock().await.current.clone()?;
        let mut p = segments.iter().fold(root.clone(), |p, s| p.join(s));
        if p.is_dir() {
            p = p.join("index.html");
        }
        let real = p.canonicalize().ok()?;
        if !real.starts_with(root.canonicalize().ok()?) {
            return None;
        }
        let bytes = tokio::fs::read(&real).await.ok()?;
        Some((bytes, content_type(&real)))
    }
}

pub fn newest_source(site: &Path) -> Option<std::time::SystemTime> {
    let mut newest = crate::site::zola_config(site).and_then(|p| std::fs::metadata(p).ok()).and_then(|m| m.modified().ok());
    for dir in ["content", "templates", "static", "data", "sass"] {
        for e in walkdir::WalkDir::new(site.join(dir)).into_iter().filter_map(Result::ok) {
            if let Some(m) = e.metadata().ok().and_then(|m| m.modified().ok()) {
                newest = Some(newest.map_or(m, |n| n.max(m)));
            }
        }
    }
    newest
}

fn content_type(p: &Path) -> &'static str {
    match p.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "wasm" => "application/wasm",
        "xml" => "application/xml; charset=utf-8",
        "json" => "application/json",
        "txt" => "text/plain; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "webm" => "video/webm",
        "mp4" => "video/mp4",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "csv" => "text/csv; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}
