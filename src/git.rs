//! Just enough git to show where the site stands.

use std::path::Path;

pub struct Status {
    pub branch: String,
    pub changed: usize,
}

pub async fn status(site: &Path) -> Option<Status> {
    let o = tokio::process::Command::new("git")
        .args(["status", "--porcelain=v1", "--branch"])
        .current_dir(site)
        .output()
        .await
        .ok()?;
    if !o.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&o.stdout);
    let mut lines = text.lines();
    let branch = lines
        .next()
        .and_then(|l| l.strip_prefix("## "))
        .map(|b| b.strip_prefix("No commits yet on ").unwrap_or(b))
        .map(|b| b.split("...").next().unwrap_or(b).to_owned())
        .unwrap_or_default();
    Some(Status { branch, changed: lines.count() })
}
