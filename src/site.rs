//! The site on disk: sections, pages, taxonomies. Rebuilt from the files whenever asked;
//! nothing here is a second source of truth.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as MatchConfig, Matcher};
use serde::Deserialize;

use crate::doc::Doc;

/// hypomnema's own config. Local and gitignored: it names a real site path.
#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    pub site: PathBuf,
    #[serde(default = "default_port")]
    pub port: u16,
    /// Optional design surface: which files hold the site's tokens and page layout.
    #[serde(default)]
    pub design: Option<Design>,
    /// Optional publishing: the site's leak check, the commit identity, the Pages target.
    #[serde(default)]
    pub publish: Option<crate::publish::Config>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Design {
    /// A CSS file of custom properties, relative to the site root (e.g. "static/tokens.css").
    pub tokens: Option<String>,
    /// A TOML file with a `[[block]]` array (e.g. "data/home.toml").
    pub layout: Option<String>,
    /// The page that layout drives, for the preview.
    #[serde(default = "default_layout_url")]
    pub layout_url: String,
}

fn default_layout_url() -> String {
    "/".to_owned()
}

impl Design {
    /// A design file path inside the site. Refuses anything that escapes it.
    pub fn file(site: &Path, rel: &str) -> Option<PathBuf> {
        if rel.starts_with('/') || rel.split('/').any(|s| s.is_empty() || s == "." || s == "..") {
            return None;
        }
        let p = site.join(rel);
        p.canonicalize().ok()?.starts_with(site.canonicalize().ok()?).then_some(p)
    }
}

/// The site's Zola config: `zola.toml` (what `zola init` writes since 0.22), else `config.toml`.
pub fn zola_config(site: &Path) -> Option<PathBuf> {
    ["zola.toml", "config.toml"].into_iter().map(|f| site.join(f)).find(|p| p.is_file())
}

fn default_port() -> u16 {
    3400
}

impl Config {
    pub fn load() -> Result<Self> {
        let path = std::env::var_os("HYPO_CONFIG").map(PathBuf::from).unwrap_or_else(|| "hypomnema.toml".into());
        let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        let cfg: Self = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        if zola_config(&cfg.site).is_none() {
            bail!("{} doesn't look like a Zola site (no zola.toml or config.toml)", cfg.site.display());
        }
        Ok(cfg)
    }
}

#[derive(Debug, Clone)]
pub struct Site {
    pub root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    /// Directory relative to content/, "" for the root section.
    pub dir: String,
    pub title: String,
    /// New pages here are bundles (`slug/index.md`) rather than flat files (`slug.md`).
    pub bundles: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// Path relative to content/, e.g. `posts/pq-handshake/index.md`.
    pub rel: String,
    pub section: String,
    pub title: String,
    pub draft: bool,
    /// Set when the file can't be edited here (YAML, CRLF…), with the reason.
    pub unreadable: Option<String>,
}

impl Site {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn content(&self) -> PathBuf {
        self.root.join("content")
    }

    /// Taxonomy names declared in the site's Zola config.
    pub fn taxonomies(&self) -> Vec<String> {
        #[derive(Deserialize)]
        struct Tax {
            name: String,
        }
        #[derive(Deserialize)]
        struct Zola {
            #[serde(default)]
            taxonomies: Vec<Tax>,
        }
        zola_config(&self.root)
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| toml::from_str::<Zola>(&s).ok())
            .map(|z| z.taxonomies.into_iter().map(|t| t.name).collect())
            .unwrap_or_default()
    }

    pub fn sections(&self) -> Vec<Section> {
        let content = self.content();
        let mut out: Vec<Section> = walkdir::WalkDir::new(&content)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|e| e.file_name() == "_index.md")
            .map(|e| {
                let dir = rel_of(&content, e.path().parent().unwrap_or(&content));
                let title = std::fs::read_to_string(e.path())
                    .ok()
                    .and_then(|s| Doc::parse(&s).ok())
                    .and_then(|d| d.title().map(str::to_owned))
                    .unwrap_or_else(|| if dir.is_empty() { "home".into() } else { dir.clone() });
                let bundles = has_bundles(e.path().parent().unwrap_or(&content));
                Section { dir, title, bundles }
            })
            .collect();
        out.sort_by(|a, b| a.dir.cmp(&b.dir));
        out
    }

    pub fn pages(&self) -> Vec<Page> {
        let content = self.content();
        let mut out: Vec<Page> = walkdir::WalkDir::new(&content)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|x| x == "md") && e.file_name() != "_index.md")
            .map(|e| {
                let rel = rel_of(&content, e.path());
                let section = section_of(&rel);
                match std::fs::read_to_string(e.path()).map_err(anyhow::Error::from).and_then(|s| Doc::parse(&s)) {
                    Ok(d) => Page {
                        title: d.title().unwrap_or(&rel).to_owned(),
                        draft: d.is_draft(),
                        rel,
                        section,
                        unreadable: None,
                    },
                    Err(err) => Page { title: rel.clone(), draft: false, rel, section, unreadable: Some(err.to_string()) },
                }
            })
            .collect();
        out.sort_by(|a, b| a.rel.cmp(&b.rel));
        out
    }

    /// Resolve a content-relative path from the browser. Only `.md` files strictly
    /// inside content/; no `..`, no absolute paths, no symlinks out.
    pub fn resolve(&self, rel: &str) -> Option<PathBuf> {
        if rel.is_empty() || rel.starts_with('/') || rel.contains('\\') || !rel.ends_with(".md") {
            return None;
        }
        if rel.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..") {
            return None;
        }
        let content = self.content().canonicalize().ok()?;
        let p = content.join(rel);
        // An existing file must canonicalize inside content/ (catches symlinks out).
        match p.canonicalize() {
            Ok(real) => real.starts_with(&content).then_some(p),
            Err(_) => p.parent()?.canonicalize().ok()?.starts_with(&content).then_some(p),
        }
    }

    /// Create a new draft in `section` titled `title`. Returns its content-relative path.
    pub async fn trash_draft(&self, rel: &str) -> Result<()> {
        let path = self.resolve(rel).context("not a content file")?;
        let doc = Doc::parse(&std::fs::read_to_string(&path).context("no such page")?)?;
        if !doc.is_draft() {
            bail!("only drafts can be deleted here");
        }
        // A bundle goes whole (its images and data with it), unless it holds other pages.
        let target = match rel.strip_suffix("/index.md") {
            Some(_) => {
                let dir = path.parent().context("bundle has no directory")?.to_owned();
                let others = walkdir::WalkDir::new(&dir).into_iter().filter_map(Result::ok).any(|e| e.path() != path && e.path().extension().is_some_and(|x| x == "md"));
                if others { path.clone() } else { dir }
            }
            None => path.clone(),
        };
        tokio::task::spawn_blocking(move || trash::delete(&target)).await?.context("moving to the trash")?;
        Ok(())
    }

    pub fn create(&self, section: &str, title: &str) -> Result<String> {
        let title = title.trim();
        if title.is_empty() {
            bail!("a title, please");
        }
        let sec = self.sections().into_iter().find(|s| s.dir == section).context("no such section")?;
        let slug = slugify(title);
        if slug.is_empty() {
            bail!("the title needs at least one letter or digit");
        }
        let prefix = if sec.dir.is_empty() { String::new() } else { format!("{}/", sec.dir) };
        let rel = if sec.bundles { format!("{prefix}{slug}/index.md") } else { format!("{prefix}{slug}.md") };
        let path = self.content().join(&rel);
        if path.exists() || (sec.bundles && path.parent().is_some_and(Path::exists)) {
            bail!("{rel} already exists");
        }
        let mut front = toml_edit::DocumentMut::new();
        front.insert("title", toml_edit::value(title));
        let today: toml_edit::Datetime = jiff::Zoned::now().date().to_string().parse()?;
        front.insert("date", toml_edit::value(today));
        front.insert("draft", toml_edit::value(true));
        let doc = Doc::new(front, "\n");
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        write_atomic(&path, &doc.to_string())?;
        Ok(rel)
    }

    /// The URL path Zola gives a page, for the preview. Honours a `path` override.
    pub fn url_path(&self, rel: &str) -> String {
        if let Some(p) = self
            .resolve(rel)
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| Doc::parse(&s).ok())
            .and_then(|d| d.front.get("path").and_then(|v| v.as_str()).map(str::to_owned))
        {
            return format!("/{}/", p.trim_matches('/'));
        }
        let stem = rel.strip_suffix("/index.md").or_else(|| rel.strip_suffix(".md")).unwrap_or(rel);
        format!("/{stem}/")
    }

    /// Every term used for a taxonomy across the site, with how many pages use it.
    pub fn terms(&self, taxonomy: &str) -> Vec<(String, usize)> {
        let mut counts: std::collections::BTreeMap<String, usize> = Default::default();
        for p in self.pages() {
            let Ok(text) = std::fs::read_to_string(self.content().join(&p.rel)) else { continue };
            let Ok(d) = Doc::parse(&text) else { continue };
            let terms = d.field_text(&crate::doc::Field::Taxonomy(taxonomy.to_owned()));
            for t in terms.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                *counts.entry(t.to_owned()).or_default() += 1;
            }
        }
        let mut v: Vec<_> = counts.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v
    }

    /// Plain-text search of page bodies: (page, snippet around the first match).
    pub fn search_bodies(&self, query: &str, limit: usize) -> Vec<(Page, String)> {
        let q = query.trim().to_lowercase();
        if q.chars().count() < 3 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for p in self.pages() {
            let Ok(text) = std::fs::read_to_string(self.content().join(&p.rel)) else { continue };
            let body = Doc::parse(&text).map(|d| d.body).unwrap_or(text);
            let lower = body.to_lowercase();
            if let Some(i) = lower.find(&q) {
                out.push((p, snippet(&body, &lower, i, q.len())));
                if out.len() >= limit {
                    break;
                }
            }
        }
        out
    }

    /// Fuzzy-match pages by "title  path". Returns the hits and how long it took.
    pub fn find(&self, query: &str, limit: usize) -> (Vec<Page>, Duration) {
        let t = std::time::Instant::now();
        let pages = self.pages();
        if query.trim().is_empty() {
            return (Vec::new(), t.elapsed());
        }
        let hay: Vec<String> = pages.iter().map(|p| format!("{}  {}", p.title, p.rel)).collect();
        let mut m = Matcher::new(MatchConfig::DEFAULT);
        let hits = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart).match_list(hay.iter().enumerate().map(|(i, h)| Indexed(i, h)), &mut m);
        let out = hits.into_iter().take(limit).map(|(h, _)| pages[h.0].clone()).collect();
        (out, t.elapsed())
    }
}

/// ~40 chars either side of a match, on char boundaries, newlines flattened.
fn snippet(body: &str, lower: &str, at: usize, len: usize) -> String {
    // `lower` can differ in byte length from `body` for some scripts; fall back to the start.
    if lower.len() != body.len() {
        return body.chars().take(90).collect::<String>().replace('\n', " ");
    }
    let mut a = at.saturating_sub(40);
    while !body.is_char_boundary(a) {
        a -= 1;
    }
    let mut b = (at + len + 40).min(body.len());
    while !body.is_char_boundary(b) {
        b += 1;
    }
    let mut s = body[a..b].replace('\n', " ");
    if a > 0 {
        s.insert(0, '…');
    }
    if b < body.len() {
        s.push('…');
    }
    s
}

/// A haystack entry that remembers its index, so matches map back without searching.
struct Indexed<'a>(usize, &'a String);

impl AsRef<str> for Indexed<'_> {
    fn as_ref(&self) -> &str {
        self.1
    }
}

fn rel_of(base: &Path, p: &Path) -> String {
    p.strip_prefix(base).unwrap_or(p).to_string_lossy().replace('\\', "/")
}

fn section_of(rel: &str) -> String {
    let parts: Vec<&str> = rel.split('/').collect();
    // posts/x/index.md -> posts ; posts/x.md -> posts ; x.md -> ""
    let n = if rel.ends_with("/index.md") { parts.len().saturating_sub(2) } else { parts.len().saturating_sub(1) };
    parts[..n].join("/")
}

fn has_bundles(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(Result::ok).any(|e| e.path().join("index.md").is_file()))
        .unwrap_or(false)
        || !std::fs::read_dir(dir)
            .map(|rd| rd.filter_map(Result::ok).any(|e| e.path().extension().is_some_and(|x| x == "md") && e.file_name() != "_index.md"))
            .unwrap_or(false)
}

/// Zola's own slug rules (it uses the `slug` crate), so the folder name and the URL agree.
pub fn slugify(title: &str) -> String {
    let s = slug::slugify(title);
    s.chars().take(80).collect::<String>().trim_end_matches('-').to_owned()
}

/// Write via a temp file in the same directory, then rename, so a crash never leaves half a post.
pub fn write_atomic(path: &Path, text: &str) -> Result<()> {
    let dir = path.parent().context("no parent dir")?;
    let tmp = dir.join(format!(".{}.hypomnema-tmp", path.file_name().unwrap_or_default().to_string_lossy()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_site() -> (tempdir::Dir, Site) {
        let d = tempdir::Dir::new();
        std::fs::write(d.0.join("config.toml"), "base_url = \"x\"\ntaxonomies = [{ name = \"tags\" }, { name = \"series\" }]\n").unwrap();
        for (p, s) in [
            ("content/_index.md", "+++\ntitle = \"home\"\n+++\n"),
            ("content/posts/_index.md", "+++\ntitle = \"posts\"\n+++\n"),
            ("content/posts/first/index.md", "+++\ntitle = \"First\"\ndraft = true\n+++\nhi\n"),
            ("content/notes/_index.md", "+++\ntitle = \"notes\"\n+++\n"),
            ("content/notes/a.md", "+++\ntitle = \"A note\"\n+++\n"),
            ("content/notes/yaml.md", "---\ntitle: y\n---\n"),
        ] {
            let f = d.0.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, s).unwrap();
        }
        let site = Site::new(d.0.clone());
        (d, site)
    }

    #[test]
    fn index_reads_sections_pages_and_taxonomies() {
        let (_d, s) = tmp_site();
        assert_eq!(s.taxonomies(), vec!["tags", "series"]);
        let secs = s.sections();
        assert_eq!(secs.iter().map(|x| (x.dir.as_str(), x.bundles)).collect::<Vec<_>>(), vec![("", true), ("notes", false), ("posts", true)]);
        let pages = s.pages();
        let first = pages.iter().find(|p| p.rel == "posts/first/index.md").unwrap();
        assert_eq!((first.section.as_str(), first.title.as_str(), first.draft), ("posts", "First", true));
        assert_eq!(pages.iter().find(|p| p.rel == "notes/a.md").unwrap().section, "notes");
        assert!(pages.iter().find(|p| p.rel == "notes/yaml.md").unwrap().unreadable.is_some());
    }

    #[test]
    fn resolve_refuses_escapes() {
        let (d, s) = tmp_site();
        assert!(s.resolve("posts/first/index.md").is_some());
        assert!(s.resolve("posts/first/other.md").is_some(), "a not-yet-existing file in an existing dir");
        assert!(s.resolve("posts/nope/index.md").is_none(), "parent dir must exist");
        for bad in ["../config.toml", "/etc/passwd", "posts/../../x.md", "posts//first/index.md", "./notes/a.md", "notes/a.txt", "", "notes\\a.md"] {
            assert!(s.resolve(bad).is_none(), "{bad}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc/hostname", d.0.join("content/notes/link.md")).unwrap();
            assert!(s.resolve("notes/link.md").is_none(), "symlink out of content/");
        }
    }

    #[test]
    fn create_makes_a_bundle_or_a_flat_file() {
        let (_d, s) = tmp_site();
        let p = s.create("posts", "Hello, World: part 2!").unwrap();
        assert_eq!(p, "posts/hello-world-part-2/index.md");
        let doc = Doc::parse(&std::fs::read_to_string(s.content().join(&p)).unwrap()).unwrap();
        assert_eq!(doc.title(), Some("Hello, World: part 2!"));
        assert!(doc.is_draft());
        assert_eq!(s.create("notes", "quick one").unwrap(), "notes/quick-one.md");
        assert!(s.create("posts", "hello world part 2").is_err(), "exists");
        assert!(s.create("posts", "  ").is_err());
        assert!(s.create("posts", "!!!").is_err());
        assert!(s.create("nope", "x").is_err());
    }

    #[test]
    fn url_paths_follow_zola() {
        let (_d, s) = tmp_site();
        assert_eq!(s.url_path("posts/first/index.md"), "/posts/first/");
        assert_eq!(s.url_path("notes/a.md"), "/notes/a/");
    }

    #[test]
    fn fuzzy_finds_by_title_or_path() {
        let (_d, s) = tmp_site();
        let (hits, _) = s.find("frst", 10);
        assert_eq!(hits.first().map(|p| p.rel.as_str()), Some("posts/first/index.md"));
        assert!(s.find("", 10).0.is_empty());
    }

    #[test]
    fn terms_and_body_search() {
        let (d, s) = tmp_site();
        std::fs::write(d.0.join("content/notes/a.md"), "+++\ntitle = \"A note\"\n[taxonomies]\ntags = [\"rust\", \"wasm\"]\n+++\nThe relay leaks through holepunching.\n").unwrap();
        std::fs::write(d.0.join("content/posts/first/index.md"), "+++\ntitle = \"First\"\n[taxonomies]\ntags = [\"rust\"]\n+++\nhi\n").unwrap();
        assert_eq!(s.terms("tags"), vec![("rust".to_owned(), 2), ("wasm".to_owned(), 1)]);
        let hits = s.search_bodies("HOLEPUNCH", 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0.rel, "notes/a.md");
        assert!(hits[0].1.contains("holepunching"), "{}", hits[0].1);
        assert!(s.search_bodies("hi", 5).is_empty(), "too short to search");
    }

    #[test]
    fn slugs() {
        assert_eq!(slugify("Observed, not Trusted"), "observed-not-trusted");
        assert_eq!(slugify("  --x--  "), "x");
        assert_eq!(slugify("über café"), "uber-cafe");
    }

    /// Minimal temp dir without another dependency.
    mod tempdir {
        pub struct Dir(pub std::path::PathBuf);
        impl Dir {
            pub fn new() -> Self {
                use std::sync::atomic::{AtomicU32, Ordering};
                static N: AtomicU32 = AtomicU32::new(0);
                let p = std::env::temp_dir().join(format!("hypomnema-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
                std::fs::create_dir_all(&p).unwrap();
                Self(p)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }
}
