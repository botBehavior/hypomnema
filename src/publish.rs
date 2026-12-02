//! Publishing: what changed, the site's own leak check, then commit + deploy + verify.
//!
//! The check is the site's script, not ours: it builds the public output and exits non-zero
//! if anything private is in it. hypomnema runs it, shows its findings, and refuses to
//! publish unless it passes in the same run that publishes.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    /// The site's check script, relative to the site root. Exit 0 = clean. It builds `output`.
    pub check: String,
    /// The built site, relative to the site root.
    #[serde(default = "default_output")]
    pub output: String,
    /// Who the publish commit is by, "Name <email>". Used as author AND committer, so the
    /// machine's own git identity never lands in the site's history.
    pub author: String,
    /// What happens after the commit. Without it, publishing stops at the commit.
    pub deploy: Option<Deploy>,
}

/// The deploy step: a command you choose (run from the site root), or a git push.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum Deploy {
    /// e.g. `["edgepub", "deploy", "public", "--config", "~/.config/edgepub/site.toml"]`.
    /// Exit 0 means deployed. Its output is shown as the report; a leading `~/` is expanded.
    Command { command: Vec<String> },
    /// `git push <remote> HEAD:<branch>`, for hosts that build from the repo.
    Push {
        push: String,
        #[serde(default = "default_branch")]
        branch: String,
    },
}

fn default_branch() -> String {
    "main".to_owned()
}

impl Deploy {
    pub fn describe(&self) -> String {
        match self {
            Deploy::Command { command } => command.join(" "),
            Deploy::Push { push, branch } => format!("git push {push} HEAD:{branch}"),
        }
    }
}

fn expand_home(a: &str) -> String {
    match (a.strip_prefix("~/"), std::env::var("HOME")) {
        (Some(rest), Ok(home)) => format!("{home}/{rest}"),
        _ => a.to_owned(),
    }
}

/// Run the deploy step from the site root. Returns (succeeded, combined output).
pub async fn deploy(site: &Path, d: &Deploy) -> Result<(bool, String)> {
    let (prog, args): (String, Vec<String>) = match d {
        Deploy::Command { command } => {
            let (first, rest) = command.split_first().context("deploy command is empty")?;
            (expand_home(first), rest.iter().map(|a| expand_home(a)).collect())
        }
        Deploy::Push { push, branch } => ("git".to_owned(), vec!["push".into(), push.clone(), format!("HEAD:{branch}")]),
    };
    let o = tokio::process::Command::new(&prog).args(&args).current_dir(site).output().await.with_context(|| format!("running {prog}"))?;
    let out = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    Ok((o.status.success(), out.trim_end().to_owned()))
}

fn default_output() -> String {
    "public".to_owned()
}

impl Config {
    pub fn identity(&self) -> Result<(String, String)> {
        let (name, rest) = self.author.split_once('<').context("author is \"Name <email>\"")?;
        let email = rest.strip_suffix('>').context("author is \"Name <email>\"")?;
        let (name, email) = (name.trim(), email.trim());
        if name.is_empty() || email.is_empty() || email.contains(['<', '>', '\n']) || name.contains('\n') {
            bail!("author is \"Name <email>\"");
        }
        Ok((name.to_owned(), email.to_owned()))
    }

    fn script(&self, site: &Path) -> Result<PathBuf> {
        crate::site::Design::file(site, &self.check).with_context(|| format!("no check script at {}", self.check))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    /// Two-letter porcelain code, e.g. " M", "??".
    pub code: String,
    pub path: String,
}

async fn git(site: &Path, args: &[&str]) -> Result<std::process::Output> {
    tokio::process::Command::new("git").args(args).current_dir(site).output().await.context("running git")
}

pub async fn changes(site: &Path) -> Result<Vec<Change>> {
    let o = git(site, &["status", "--porcelain=v1", "-z", "--untracked-files=all"]).await?;
    if !o.status.success() {
        bail!("git status: {}", String::from_utf8_lossy(&o.stderr));
    }
    Ok(parse_status(&String::from_utf8_lossy(&o.stdout)))
}

fn parse_status(z: &str) -> Vec<Change> {
    let mut out = Vec::new();
    let mut it = z.split('\0').filter(|s| !s.is_empty());
    while let Some(e) = it.next() {
        if e.len() < 4 {
            continue;
        }
        let code = e[..2].to_owned();
        if code.starts_with('R') || code.starts_with('C') {
            it.next(); // the old name follows a rename
        }
        out.push(Change { code, path: e[3..].to_owned() });
    }
    out
}

/// Repo paths that belong to an unconfirmed page: a draft, or one hypomnema can't read.
/// A bundle (`x/index.md`) holds back its whole directory, so its images and data stay too.
pub fn held_back(site: &crate::site::Site) -> Vec<String> {
    site.pages()
        .into_iter()
        .filter(|p| p.draft || p.unreadable.is_some())
        .map(|p| match p.rel.strip_suffix("index.md") {
            Some(dir) if dir.ends_with('/') => format!("content/{dir}"),
            _ => format!("content/{}", p.rel),
        })
        .collect()
}

/// Split changes into (going out, staying local).
pub fn split(changes: Vec<Change>, held: &[String]) -> (Vec<Change>, Vec<Change>) {
    changes.into_iter().partition(|c| !held.iter().any(|h| if h.ends_with('/') { c.path.starts_with(h.as_str()) } else { c.path == *h }))
}

/// The diff of one changed file: `git diff HEAD` for tracked files, the whole file for new ones.
pub async fn diff(site: &Path, c: &Change) -> String {
    if c.code == "??" {
        let p = site.join(&c.path);
        return match std::fs::read(&p) {
            Ok(b) if b.len() <= 64 * 1024 && std::str::from_utf8(&b).is_ok() => String::from_utf8(b).unwrap().lines().map(|l| format!("+{l}\n")).collect(),
            Ok(b) => format!("(new file, {} bytes)\n", b.len()),
            Err(e) => format!("({e})\n"),
        };
    }
    match git(site, &["diff", "--no-color", "--no-ext-diff", "HEAD", "--", &c.path]).await {
        Ok(o) => {
            let t = String::from_utf8_lossy(&o.stdout);
            // Drop the header; the hunk lines are what's worth reading.
            t.lines().skip_while(|l| !l.starts_with("@@")).map(|l| format!("{l}\n")).collect()
        }
        Err(e) => format!("({e})\n"),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub label: String,
    /// The output file it's in, relative to the output dir, if the line named one.
    pub file: Option<String>,
    pub line: Option<u32>,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct Check {
    pub passed: bool,
    pub findings: Vec<Finding>,
    pub output: String,
}

pub async fn check(site: &Path, cfg: &Config) -> Result<Check> {
    let script = cfg.script(site)?;
    let o = tokio::process::Command::new(&script).current_dir(site).output().await.with_context(|| format!("running {}", cfg.check))?;
    let output = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let findings = parse_findings(&output, &cfg.output);
    Ok(Check { passed: o.status.success(), findings, output })
}

/// `FAIL [label]` lines, each followed by grep-style `public/x/index.html:12:match` lines.
/// Other `FAIL: …` lines become findings with no file.
fn parse_findings(out: &str, output_dir: &str) -> Vec<Finding> {
    let mut v = Vec::new();
    let mut label: Option<String> = None;
    let prefix = format!("{}/", output_dir.trim_end_matches('/'));
    for l in out.lines() {
        if let Some(rest) = l.strip_prefix("FAIL [") {
            label = rest.split_once(']').map(|(a, _)| a.to_owned());
        } else if let Some(rest) = l.strip_prefix("FAIL:") {
            label = None;
            v.push(Finding { label: "fail".into(), file: None, line: None, text: rest.trim().to_owned() });
        } else if let (Some(lab), Some(rest)) = (&label, l.strip_prefix(&prefix)) {
            let mut parts = rest.splitn(3, ':');
            let file = parts.next().map(str::to_owned);
            let line = parts.next().and_then(|n| n.parse().ok());
            let text = parts.next().unwrap_or("").to_owned();
            v.push(Finding { label: lab.clone(), file, line, text });
        }
    }
    v
}

/// The site URL path an output file is served at: "posts/x/index.html" -> "/posts/x/".
pub fn url_of(output_file: &str) -> String {
    match output_file.strip_suffix("index.html") {
        Some(dir) => format!("/{dir}"),
        None => format!("/{output_file}"),
    }
}

/// Commit exactly `paths` (and nothing else, whatever else is staged) as the configured
/// identity. None if there was nothing to commit.
pub async fn commit(site: &Path, cfg: &Config, message: &str, paths: &[String]) -> Result<Option<String>> {
    let (name, email) = cfg.identity()?;
    let message = message.trim();
    if message.is_empty() {
        bail!("a commit message, please");
    }
    if paths.is_empty() {
        return Ok(None);
    }
    let mut add_args = vec!["add", "-A", "--"];
    add_args.extend(paths.iter().map(String::as_str));
    let add = git(site, &add_args).await?;
    if !add.status.success() {
        bail!("git add: {}", String::from_utf8_lossy(&add.stderr));
    }
    let user = format!("user.name={name}");
    let mail = format!("user.email={email}");
    let o = tokio::process::Command::new("git")
        .args(["-c", &user, "-c", &mail, "commit", "-q", "-m", message, "--"])
        .args(paths)
        .env("GIT_AUTHOR_NAME", &name)
        .env("GIT_AUTHOR_EMAIL", &email)
        .env("GIT_COMMITTER_NAME", &name)
        .env("GIT_COMMITTER_EMAIL", &email)
        .current_dir(site)
        .output()
        .await?;
    if !o.status.success() {
        bail!("git commit: {}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    }
    let h = git(site, &["rev-parse", "--short", "HEAD"]).await?;
    Ok(Some(String::from_utf8_lossy(&h.stdout).trim().to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_parsing() {
        let z = " M content/a.md\0?? content/new/index.md\0R  b.md\0a-old.md\0";
        let c = parse_status(z);
        assert_eq!(c.iter().map(|c| (c.code.as_str(), c.path.as_str())).collect::<Vec<_>>(), [(" M", "content/a.md"), ("??", "content/new/index.md"), ("R ", "b.md")]);
    }

    #[test]
    fn findings_from_the_check_script() {
        let out = "FAIL [ipv4]\npublic/posts/x/index.html:12:10.0.0.1\npublic/atom.xml:3:10.0.0.1\nFAIL: blocklist missing\nok\n";
        let f = parse_findings(out, "public");
        assert_eq!(f.len(), 3);
        assert_eq!((f[0].label.as_str(), f[0].file.as_deref(), f[0].line, f[0].text.as_str()), ("ipv4", Some("posts/x/index.html"), Some(12), "10.0.0.1"));
        assert_eq!(f[2].file, None);
        assert_eq!(url_of("posts/x/index.html"), "/posts/x/");
        assert_eq!(url_of("atom.xml"), "/atom.xml");
    }

    #[test]
    fn drafts_stay_local() {
        let c = |p: &str| Change { code: "??".into(), path: p.into() };
        let held = vec!["content/posts/dns/".to_owned(), "content/notes/a.md".to_owned()];
        let (out, local) = split(
            vec![c("content/posts/dns/index.md"), c("content/posts/dns/probes.csv"), c("content/notes/a.md"), c("content/notes/ab.md"), c("static/style.css"), c("content/posts/dnsx/index.md")],
            &held,
        );
        assert_eq!(out.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(), ["content/notes/ab.md", "static/style.css", "content/posts/dnsx/index.md"]);
        assert_eq!(local.len(), 3);
    }

    #[test]
    fn deploy_config_shapes() {
        #[derive(Deserialize)]
        struct T {
            deploy: Deploy,
        }
        let c: T = toml::from_str("[deploy]\ncommand = [\"edgepub\", \"deploy\", \"public\"]\n").unwrap();
        assert_eq!(c.deploy, Deploy::Command { command: vec!["edgepub".into(), "deploy".into(), "public".into()] });
        let p: T = toml::from_str("[deploy]\npush = \"origin\"\n").unwrap();
        assert_eq!(p.deploy.describe(), "git push origin HEAD:main");
    }

    #[tokio::test]
    async fn deploy_command_reports_exit_and_output() {
        let ok = Deploy::Command { command: vec!["sh".into(), "-c".into(), "echo deployed; exit 0".into()] };
        assert_eq!(deploy(Path::new("."), &ok).await.unwrap(), (true, "deployed".to_owned()));
        let bad = Deploy::Command { command: vec!["sh".into(), "-c".into(), "echo nope >&2; exit 1".into()] };
        assert_eq!(deploy(Path::new("."), &bad).await.unwrap(), (false, "nope".to_owned()));
    }

    #[test]
    fn identity() {
        let c = |a: &str| Config { check: "x".into(), output: "public".into(), author: a.into(), deploy: None };
        assert_eq!(c("bot <1+bot@users.noreply.github.com>").identity().unwrap(), ("bot".into(), "1+bot@users.noreply.github.com".into()));
        assert!(c("bot").identity().is_err());
        assert!(c("<a@b>").identity().is_err());
    }

    /// The commit carries the configured identity as author and committer, never the machine's.
    #[tokio::test]
    async fn commit_is_by_the_configured_identity() {
        let d = std::env::temp_dir().join(format!("hypo-commit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let run = |a: &[&str]| std::process::Command::new("git").args(a).current_dir(&d).output().unwrap();
        run(&["init", "-q"]);
        std::fs::write(d.join("a.md"), "x").unwrap();
        let cfg = Config { check: "x".into(), output: "public".into(), author: "Bot Person <bot@example.invalid>".into(), deploy: None };
        std::fs::write(d.join("draft.md"), "not yet").unwrap();
        let h = commit(&d, &cfg, "first", &["a.md".to_owned()]).await.unwrap();
        assert!(h.is_some());
        let files = String::from_utf8(run(&["show", "--name-only", "--format=", "HEAD"]).stdout).unwrap();
        assert_eq!(files.trim(), "a.md", "only the named paths are committed");
        let who = String::from_utf8(run(&["log", "-1", "--format=%an <%ae>|%cn <%ce>"]).stdout).unwrap();
        assert_eq!(who.trim(), "Bot Person <bot@example.invalid>|Bot Person <bot@example.invalid>");
        assert_eq!(commit(&d, &cfg, "again", &[]).await.unwrap(), None, "nothing to commit");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
