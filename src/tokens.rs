//! Design tokens: CSS custom properties, one per line, edited in place.
//!
//! The file stays the author's: only the value text of one declaration changes per edit.
//! Comments label tokens (`--pink: #ff2e88; /* the signal colour */`) and group them
//! (`/* == palette */`). A note like "0 to 0.2" sets a slider's range.

use std::ops::Range;

use anyhow::{Result, bail};

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub name: String,
    pub value: String,
    pub note: String,
    pub group: String,
    pub kind: Kind,
    span: Range<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    /// `#rrggbb`: a colour picker can edit it.
    Color,
    /// A number with a unit (px, rem, em, %, vw, vh, s, ms), or none.
    Number { value: f64, unit: String, min: f64, max: f64, step: f64 },
    Text,
}

pub fn parse(css: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut group = String::new();
    let mut offset = 0;
    for line in css.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let t = line.trim();
        if let Some(g) = t.strip_prefix("/* ==").and_then(|g| g.strip_suffix("*/")) {
            group = g.trim().to_owned();
            continue;
        }
        let Some(rest) = t.strip_prefix("--") else { continue };
        let Some((name, after)) = rest.split_once(':') else { continue };
        let Some((value, tail)) = after.split_once(';') else { continue };
        let name = name.trim();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            continue;
        }
        if out.iter().any(|x: &Token| x.name == name) {
            continue; // first declaration wins (later ones are usually media-query overrides)
        }
        let note = tail.trim().strip_prefix("/*").and_then(|n| n.strip_suffix("*/")).map(|n| n.trim().to_owned()).unwrap_or_default();
        let v = value.trim();
        // byte span of the value inside the whole file
        let colon = line.find(':').unwrap();
        let semi = colon + line[colon..].find(';').unwrap();
        let lead = line[colon + 1..semi].len() - line[colon + 1..semi].trim_start().len();
        let vstart = start + colon + 1 + lead;
        out.push(Token { name: name.to_owned(), value: v.to_owned(), kind: kind_of(v, &note), note, group: group.clone(), span: vstart..vstart + v.len() });
    }
    out
}

fn kind_of(v: &str, note: &str) -> Kind {
    if v.len() == 7 && v.starts_with('#') && v[1..].chars().all(|c| c.is_ascii_hexdigit()) {
        return Kind::Color;
    }
    let num_end = v.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-')).unwrap_or(v.len());
    let (num, unit) = v.split_at(num_end);
    let Ok(value) = num.parse::<f64>() else { return Kind::Text };
    if !matches!(unit, "" | "px" | "rem" | "em" | "%" | "vw" | "vh" | "s" | "ms") {
        return Kind::Text;
    }
    let (min, max) = range_in(note).unwrap_or_else(|| {
        let max = match unit {
            "px" => 64f64.max(value * 2.0),
            "rem" | "em" => 8f64.max(value * 2.0),
            "s" => 60f64.max(value * 2.0),
            "ms" => 2000f64.max(value * 2.0),
            "%" | "vw" | "vh" => 100.0,
            _ if value <= 1.0 => 1.0,
            _ => 10f64.max(value * 2.0),
        };
        (0.0, max)
    });
    let step = if max - min <= 1.0 { 0.01 } else if max - min <= 20.0 { 0.05 } else { 0.5 };
    Kind::Number { value, unit: unit.to_owned(), min, max, step }
}

/// "glow strength, 0 to 1" -> (0, 1)
fn range_in(note: &str) -> Option<(f64, f64)> {
    let words: Vec<&str> = note.split(|c: char| c.is_whitespace() || c == ',').filter(|w| !w.is_empty()).collect();
    words.windows(3).find_map(|w| (w[1] == "to").then(|| Some((w[0].parse().ok()?, w[2].parse().ok()?))).flatten())
}

/// Replace one token's value. Everything else in the file is untouched.
pub fn set(css: &str, name: &str, value: &str) -> Result<String> {
    let value = value.trim();
    if value.is_empty() || value.contains(['\n', ';', '{', '}', '<']) || value.contains("/*") || value.contains("*/") {
        bail!("that value can't go in a stylesheet");
    }
    let Some(tok) = parse(css).into_iter().find(|t| t.name == name) else { bail!("no token --{name}") };
    let mut out = String::with_capacity(css.len() + value.len());
    out.push_str(&css[..tok.span.start]);
    out.push_str(value);
    out.push_str(&css[tok.span.end..]);
    Ok(out)
}

/// A number from the slider plus the token's unit, as CSS text.
pub fn number_value(num: &str, unit: &str) -> Result<String> {
    let n: f64 = num.trim().parse().map_err(|_| anyhow::anyhow!("not a number"))?;
    if !n.is_finite() {
        bail!("not a number");
    }
    if !matches!(unit, "" | "px" | "rem" | "em" | "%" | "vw" | "vh" | "s" | "ms") {
        bail!("unknown unit");
    }
    let s = format!("{n}");
    Ok(format!("{s}{unit}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CSS: &str = ":root {\n  /* == palette */\n  --pink: #ff2e88;         /* the signal colour */\n  --bg:#0a0710;\n  /* == type */\n  --sans: \"Inter\", system-ui, sans-serif;\n  --text: 17px;   /* body size */\n  --glow: 0.25;   /* glow strength, 0 to 1 */\n  --drift: 24s;\n}\n@media (prefers-color-scheme: light) { :root {\n  --pink: #c4005a;\n} }\n";

    #[test]
    fn parses_tokens_groups_notes_and_kinds() {
        let t = parse(CSS);
        let names: Vec<_> = t.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["pink", "bg", "sans", "text", "glow", "drift"]);
        assert_eq!((t[0].group.as_str(), t[0].note.as_str(), &t[0].kind), ("palette", "the signal colour", &Kind::Color));
        assert_eq!(t[0].value, "#ff2e88", "first declaration wins over the media query");
        assert_eq!(t[2].kind, Kind::Text);
        assert!(matches!(t[3].kind, Kind::Number { value: 17.0, ref unit, .. } if unit == "px"));
        assert!(matches!(t[4].kind, Kind::Number { min: 0.0, max: 1.0, .. }), "range from the note");
    }

    #[test]
    fn set_changes_only_that_value() {
        let out = set(CSS, "glow", "0.4").unwrap();
        let diff: Vec<_> = CSS.lines().zip(out.lines()).filter(|(a, b)| a != b).collect();
        assert_eq!(diff, [("  --glow: 0.25;   /* glow strength, 0 to 1 */", "  --glow: 0.4;   /* glow strength, 0 to 1 */")]);
        let out = set(CSS, "bg", "#000000").unwrap();
        assert!(out.contains("  --bg:#000000;\n"));
        assert!(out.contains("--pink: #c4005a;"), "the media-query override is untouched");
    }

    #[test]
    fn set_refuses_injection_and_unknown_tokens() {
        for bad in ["red; } body { display:none", "a\nb", "x /* y", "</style>", ""] {
            assert!(set(CSS, "pink", bad).is_err(), "{bad:?}");
        }
        assert!(set(CSS, "nope", "1").is_err());
    }

    #[test]
    fn number_values() {
        assert_eq!(number_value("18", "px").unwrap(), "18px");
        assert_eq!(number_value("0.3", "").unwrap(), "0.3");
        assert!(number_value("NaN", "px").is_err());
        assert!(number_value("1", "px; color:red").is_err());
    }
}
