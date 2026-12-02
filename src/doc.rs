//! A Zola content file: TOML front matter between `+++` lines, then the body.
//!
//! The contract is byte-exact round trips: `Doc::parse(s)?.to_string() == s` for every
//! file we accept, and a field edit changes only that field's text. Anything we can't
//! round-trip exactly (YAML front matter, CRLF line endings, a BOM) is refused, not guessed at.

use std::fmt;

use anyhow::{Result, bail};
use toml_edit::{Array, DocumentMut, Item, Table, value};

const FENCE: &str = "+++\n";

#[derive(Debug, Clone)]
pub struct Doc {
    pub front: DocumentMut,
    pub body: String,
    /// Whether the closing `+++` ends with a newline (a file can end right after it).
    close_nl: bool,
}

impl Doc {
    /// A new document: front matter from `front` (already valid TOML), then the body.
    pub fn new(front: DocumentMut, body: &str) -> Self {
        Self { front, body: body.to_owned(), close_nl: true }
    }

    pub fn parse(s: &str) -> Result<Self> {
        if s.starts_with('\u{feff}') {
            bail!("file starts with a byte-order mark; not editable here");
        }
        if s.contains("\r\n") {
            bail!("file uses CRLF line endings; not editable here");
        }
        if s.starts_with("---") {
            bail!("YAML front matter isn't supported; use TOML (+++)");
        }
        let Some(rest) = s.strip_prefix(FENCE) else {
            bail!("no front matter: the file must start with +++");
        };
        // The closing fence is a line that is exactly `+++`.
        let close = if rest.starts_with(FENCE) {
            0
        } else {
            match rest.find("\n+++\n").or_else(|| rest.ends_with("\n+++").then(|| rest.len() - 4)) {
                Some(i) => i + 1,
                None => bail!("front matter is never closed with +++"),
            }
        };
        let front_src = &rest[..close];
        let after = &rest[close..];
        let (body, close_nl) = match after.strip_prefix(FENCE) {
            Some(b) => (b, true),
            None => (after.strip_prefix("+++").unwrap_or(after), false),
        };
        let front: DocumentMut = front_src.parse()?;
        let doc = Self { front, body: body.to_owned(), close_nl };
        // Refuse anything we wouldn't write back identically.
        if doc.to_string() != s {
            bail!("front matter doesn't round-trip exactly; not editable here");
        }
        Ok(doc)
    }

    pub fn title(&self) -> Option<&str> {
        self.front.get("title").and_then(Item::as_str)
    }

    pub fn is_draft(&self) -> bool {
        self.front.get("draft").and_then(Item::as_bool).unwrap_or(false)
    }

    /// A front-matter field as editable text: strings as-is, bools as true/false, dates
    /// as written, taxonomy arrays as "a, b, c".
    pub fn field_text(&self, key: &Field) -> String {
        let item = match key {
            Field::Taxonomy(name) => self.front.get("taxonomies").and_then(|t| t.get(name)),
            Field::Extra(name) => self.front.get("extra").and_then(|t| t.get(name)),
            other => self.front.get(other.key()),
        };
        match item {
            None => String::new(),
            Some(Item::Value(v)) => match v {
                toml_edit::Value::String(s) => s.value().clone(),
                toml_edit::Value::Boolean(b) => b.value().to_string(),
                toml_edit::Value::Datetime(d) => d.value().to_string(),
                toml_edit::Value::Array(a) => {
                    a.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>().join(", ")
                }
                other => other.to_string().trim().to_owned(),
            },
            Some(other) => other.to_string().trim().to_owned(),
        }
    }

    /// Set one field from the form's text. Empty text removes the field.
    pub fn set_field(&mut self, key: &Field, text: &str) -> Result<()> {
        let text = text.trim();
        match key {
            Field::Title | Field::Description => {
                if text.is_empty() {
                    if matches!(key, Field::Title) {
                        bail!("a post needs a title");
                    }
                    self.front.remove(key.key());
                } else {
                    set_keep_decor(&mut self.front, key.key(), value(text));
                }
            }
            Field::Draft => match text {
                "true" => set_keep_decor(&mut self.front, "draft", value(true)),
                "false" | "" => {
                    self.front.remove("draft");
                }
                _ => bail!("draft is true or false"),
            },
            Field::Date => {
                if text.is_empty() {
                    self.front.remove("date");
                } else {
                    let d: toml_edit::Datetime = text.parse().map_err(|_| anyhow::anyhow!("date must be YYYY-MM-DD"))?;
                    if d.date.is_none() {
                        bail!("date must include a day: YYYY-MM-DD");
                    }
                    set_keep_decor(&mut self.front, "date", value(d));
                }
            }
            Field::Extra(name) => {
                let Some(slot) = self.front.get_mut("extra").and_then(|t| t.get_mut(name)).and_then(Item::as_value_mut) else {
                    bail!("extra.{name} doesn't exist in this file");
                };
                let mut new = match &*slot {
                    toml_edit::Value::String(_) => toml_edit::Value::from(text),
                    toml_edit::Value::Boolean(_) => match text {
                        "true" => toml_edit::Value::from(true),
                        "false" => toml_edit::Value::from(false),
                        _ => bail!("extra.{name} is true or false"),
                    },
                    toml_edit::Value::Integer(_) => toml_edit::Value::from(text.parse::<i64>().map_err(|_| anyhow::anyhow!("extra.{name} is a whole number"))?),
                    toml_edit::Value::Array(a) if a.iter().all(|v| v.is_str()) => {
                        let mut arr = Array::new();
                        for t in text.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                            arr.push(t);
                        }
                        toml_edit::Value::Array(arr)
                    }
                    _ => bail!("extra.{name} isn't editable here"),
                };
                *new.decor_mut() = slot.decor().clone();
                *slot = new;
            }
            Field::Taxonomy(name) => {
                let terms: Vec<&str> = text.split(',').map(str::trim).filter(|t| !t.is_empty()).collect();
                if terms.is_empty() {
                    if let Some(t) = self.front.get_mut("taxonomies").and_then(Item::as_table_like_mut) {
                        t.remove(name);
                        if t.is_empty() {
                            self.front.remove("taxonomies");
                        }
                    }
                } else {
                    let mut arr = Array::new();
                    for t in terms {
                        arr.push(t);
                    }
                    let tax = self.front.entry("taxonomies").or_insert_with(|| Item::Table(Table::new()));
                    let Some(tax) = tax.as_table_like_mut() else { bail!("taxonomies isn't a table") };
                    match tax.get_mut(name) {
                        Some(Item::Value(v)) => {
                            let decor = v.decor().clone();
                            *v = toml_edit::Value::Array(arr);
                            *v.decor_mut() = decor;
                        }
                        _ => {
                            tax.insert(name, value(arr));
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// Replace a value but keep the spacing and trailing comment the author wrote around it.
fn set_keep_decor(doc: &mut DocumentMut, key: &str, new: Item) {
    match (doc.get_mut(key), new) {
        (Some(Item::Value(old)), Item::Value(mut v)) => {
            *v.decor_mut() = old.decor().clone();
            *old = v;
        }
        (_, new) => {
            doc.insert(key, new);
        }
    }
}

impl fmt::Display for Doc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let close = if self.close_nl { FENCE } else { "+++" };
        write!(f, "{FENCE}{}{close}{}", self.front, self.body)
    }
}

/// The front-matter fields the form edits. Anything else in the front matter is kept as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Field {
    Title,
    Description,
    Date,
    Draft,
    Taxonomy(String),
    /// An existing key under `[extra]` (strings, string lists, bools, whole numbers).
    Extra(String),
}

impl Field {
    fn key(&self) -> &str {
        match self {
            Field::Title => "title",
            Field::Description => "description",
            Field::Date => "date",
            Field::Draft => "draft",
            Field::Taxonomy(n) | Field::Extra(n) => n,
        }
    }

    /// Parse a form key. Taxonomies must be ones the site declares.
    pub fn parse(key: &str, taxonomies: &[String]) -> Option<Self> {
        Some(match key {
            "title" => Field::Title,
            "description" => Field::Description,
            "date" => Field::Date,
            "draft" => Field::Draft,
            k if k.starts_with("extra.") => {
                let name = &k["extra.".len()..];
                let ok = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
                ok.then(|| Field::Extra(name.to_owned()))?
            }
            k => {
                let name = k.strip_prefix("taxonomies.")?;
                taxonomies.iter().any(|t| t == name).then(|| Field::Taxonomy(name.to_owned()))?
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const POST: &str = "+++\ntitle = \"untitled: pq\"\ndate = 2026-12-02\ndraft = true   # still writing\ndescription = \"\"\n[taxonomies]\ntags = [\"post-quantum\", \"tls\"]\nseries = [\"pq-handshakes\"]\n[extra]\n# evidence = \"repo@commit\"\n+++\n\nbody line\n\n## heading\n";

    #[test]
    fn round_trips_exactly() {
        let d = Doc::parse(POST).unwrap();
        assert_eq!(d.to_string(), POST);
        assert_eq!(d.title(), Some("untitled: pq"));
        assert!(d.is_draft());
        assert_eq!(d.body, "\nbody line\n\n## heading\n");
    }

    #[test]
    fn field_edit_changes_only_that_field() {
        let mut d = Doc::parse(POST).unwrap();
        d.set_field(&Field::Title, "a real title").unwrap();
        let out = d.to_string();
        let changed: Vec<_> = POST.lines().zip(out.lines()).filter(|(a, b)| a != b).collect();
        assert_eq!(changed, vec![("title = \"untitled: pq\"", "title = \"a real title\"")]);
        assert_eq!(POST.lines().count(), out.lines().count());
    }

    #[test]
    fn draft_toggle_keeps_the_comment() {
        let mut d = Doc::parse(POST).unwrap();
        d.set_field(&Field::Draft, "true").unwrap();
        assert!(d.to_string().contains("draft = true   # still writing\n"));
        d.set_field(&Field::Draft, "false").unwrap();
        assert!(!d.to_string().contains("draft"));
    }

    #[test]
    fn taxonomy_terms_from_text() {
        let mut d = Doc::parse(POST).unwrap();
        assert_eq!(d.field_text(&Field::Taxonomy("tags".into())), "post-quantum, tls");
        d.set_field(&Field::Taxonomy("tags".into()), " quic ,  iroh, ").unwrap();
        assert!(d.to_string().contains("tags = [\"quic\", \"iroh\"]\n"));
        d.set_field(&Field::Taxonomy("tags".into()), "").unwrap();
        d.set_field(&Field::Taxonomy("series".into()), "").unwrap();
        assert!(!d.to_string().contains("[taxonomies]"), "{}", d);
        assert!(d.to_string().contains("[extra]"));
    }

    #[test]
    fn dates_are_validated() {
        let mut d = Doc::parse(POST).unwrap();
        assert!(d.set_field(&Field::Date, "yesterday").is_err());
        assert!(d.set_field(&Field::Date, "12:00:00").is_err());
        d.set_field(&Field::Date, "2026-12-03").unwrap();
        assert!(d.to_string().contains("date = 2026-12-03\n"));
    }

    #[test]
    fn refuses_what_it_cannot_round_trip() {
        assert!(Doc::parse("---\ntitle: x\n---\n").is_err());
        assert!(Doc::parse("+++\r\ntitle = \"x\"\r\n+++\r\n").is_err());
        assert!(Doc::parse("\u{feff}+++\ntitle = \"x\"\n+++\n").is_err());
        assert!(Doc::parse("+++\ntitle = \"x\"\n").is_err());
        assert!(Doc::parse("no front matter\n").is_err());
    }

    #[test]
    fn edge_shapes_round_trip() {
        for s in ["+++\n+++\n", "+++\ntitle = \"x\"\n+++\n", "+++\ntitle = \"x\"\n+++", "+++\ntitle = \"x\"\n+++\n+++ not a fence\n"] {
            assert_eq!(Doc::parse(s).unwrap().to_string(), s, "{s:?}");
        }
    }

    #[test]
    fn extra_fields_edit_in_place() {
        let src = "+++\ntitle = \"oscilla\"\n[extra]\nline = \"a synth\"   # one line\nstack = [\"rust\", \"audio\"]\nlive = false\n+++\n";
        let mut d = Doc::parse(src).unwrap();
        assert_eq!(d.field_text(&Field::Extra("stack".into())), "rust, audio");
        d.set_field(&Field::Extra("line".into()), "live-codable synth").unwrap();
        d.set_field(&Field::Extra("stack".into()), "rust, rust-gpu").unwrap();
        d.set_field(&Field::Extra("live".into()), "true").unwrap();
        let out = d.to_string();
        assert!(out.contains("line = \"live-codable synth\"   # one line\n"), "{out}");
        assert!(out.contains("stack = [\"rust\", \"rust-gpu\"]\n"));
        assert!(out.contains("live = true\n"));
        assert!(d.set_field(&Field::Extra("nope".into()), "x").is_err(), "only existing keys");
        assert!(d.set_field(&Field::Extra("live".into()), "maybe").is_err());
        assert_eq!(Field::parse("extra.line", &[]), Some(Field::Extra("line".into())));
        assert_eq!(Field::parse("extra.", &[]), None);
        assert_eq!(Field::parse("extra.a.b", &[]), None);
    }

    #[test]
    fn unknown_or_undeclared_fields_are_rejected() {
        let tax = vec!["tags".to_owned()];
        assert_eq!(Field::parse("taxonomies.tags", &tax), Some(Field::Taxonomy("tags".into())));
        assert_eq!(Field::parse("taxonomies.series", &tax), None);
        assert_eq!(Field::parse("extra", &tax), None);
        assert_eq!(Field::parse("extraneous", &tax), None);
        assert_eq!(Field::parse("template", &tax), None);
    }
}

/// Every content file in a real site must round-trip byte for byte, or be refused with a
/// reason. Run with `HYPO_TEST_SITE=/path/to/site cargo test real_site`.
#[cfg(test)]
#[test]
fn real_site_round_trips() {
    let Some(site) = std::env::var_os("HYPO_TEST_SITE") else { return };
    let mut checked = 0;
    for e in walkdir::WalkDir::new(std::path::Path::new(&site).join("content")).into_iter().filter_map(Result::ok) {
        if e.path().extension().is_some_and(|x| x == "md") {
            let s = std::fs::read_to_string(e.path()).unwrap();
            if let Ok(d) = Doc::parse(&s) {
                assert_eq!(d.to_string(), s, "{}", e.path().display());
            }
            checked += 1;
        }
    }
    assert!(checked > 0, "no content files under {site:?}");
    eprintln!("round-tripped {checked} files");
}
