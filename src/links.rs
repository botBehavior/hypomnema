//! The link graph, from the files: every `@/…` internal link in every body.

use std::collections::{BTreeMap, BTreeSet};

use pulldown_cmark::{Event, Parser, Tag};

use crate::doc::Doc;
use crate::site::{Page, Site};

#[derive(Debug, Default, Clone)]
pub struct Graph {
    /// page rel -> internal targets it links to (content-relative, fragment stripped)
    pub out: BTreeMap<String, BTreeSet<String>>,
    /// page rel -> pages that link to it
    pub back: BTreeMap<String, BTreeSet<String>>,
    /// (from, target) where the target file doesn't exist
    pub broken: Vec<(String, String)>,
}

/// Internal link targets in a markdown body: `@/posts/x/index.md#frag` -> `posts/x/index.md`.
pub fn internal_links(body: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for ev in Parser::new(body) {
        let dest = match ev {
            Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => dest_url,
            _ => continue,
        };
        if let Some(t) = dest.strip_prefix("@/") {
            let t = t.split('#').next().unwrap_or(t);
            if !t.is_empty() {
                out.insert(t.to_owned());
            }
        }
    }
    out
}

impl Graph {
    pub fn build(site: &Site, pages: &[Page]) -> Self {
        let content = site.content();
        let mut g = Graph::default();
        for p in pages {
            let Ok(text) = std::fs::read_to_string(content.join(&p.rel)) else { continue };
            let body = Doc::parse(&text).map(|d| d.body).unwrap_or(text);
            let targets = internal_links(&body);
            for t in &targets {
                if !content.join(t).is_file() {
                    g.broken.push((p.rel.clone(), t.clone()));
                }
                g.back.entry(t.clone()).or_default().insert(p.rel.clone());
            }
            g.out.insert(p.rel.clone(), targets);
        }
        g
    }

    /// Pages nothing links to.
    pub fn orphans<'a>(&self, pages: &'a [Page]) -> Vec<&'a Page> {
        pages.iter().filter(|p| self.back.get(&p.rel).is_none_or(BTreeSet::is_empty)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_internal_links_only() {
        let body = "see [a](@/posts/a/index.md), [frag](@/notes/b.md#part), ![img](@/posts/a/x.png),\n\
                    [ext](https://example.com), [rel](../c.md), `[[not a link]]`, and [dup](@/posts/a/index.md).\n\
                    ```\n[in code](@/nope.md)\n```\n";
        let got: Vec<_> = internal_links(body).into_iter().collect();
        assert_eq!(got, vec!["notes/b.md", "posts/a/index.md", "posts/a/x.png"]);
    }
}
