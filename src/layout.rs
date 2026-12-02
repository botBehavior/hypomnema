//! Page layout as data: a TOML file with an ordered `[[block]]` array. Each block has a
//! `kind` and whatever fields the site's template reads. hypomnema reorders, shows/hides,
//! duplicates, removes, and edits existing fields, keeping each block's comments with it
//! and the file's leading comments where they were.

use anyhow::{Context, Result, bail};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, Value};

#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub kind: String,
    pub hidden: bool,
    /// Editable fields in file order, as (key, kind, text, note).
    pub fields: Vec<(String, FieldKind, String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    Text,
    Int,
    Float,
    Bool,
}

#[derive(Debug, Clone)]
pub enum Op {
    Move { i: usize, up: bool },
    ToggleHidden { i: usize },
    Duplicate { i: usize },
    Remove { i: usize },
    Set { i: usize, key: String, text: String },
}

fn blocks_of(doc: &DocumentMut) -> Result<&ArrayOfTables> {
    doc.get("block").and_then(Item::as_array_of_tables).context("no [[block]] array")
}

pub fn blocks(toml: &str) -> Result<Vec<Block>> {
    let doc: DocumentMut = toml.parse()?;
    Ok(blocks_of(&doc)?
        .iter()
        .map(|t| {
            let kind = t.get("kind").and_then(Item::as_str).unwrap_or("?").to_owned();
            let hidden = t.get("hidden").and_then(Item::as_bool).unwrap_or(false);
            let fields = t
                .iter()
                .filter(|(k, _)| *k != "kind" && *k != "hidden")
                .filter_map(|(k, v)| {
                    let v = v.as_value()?;
                    let (fk, text) = match v {
                        Value::String(s) => (FieldKind::Text, s.value().clone()),
                        Value::Integer(n) => (FieldKind::Int, n.value().to_string()),
                        Value::Float(f) => (FieldKind::Float, f.value().to_string()),
                        Value::Boolean(b) => (FieldKind::Bool, b.value().to_string()),
                        _ => return None,
                    };
                    let note = v.decor().suffix().and_then(|s| s.as_str()).map(|s| s.trim().trim_start_matches('#').trim().to_owned()).unwrap_or_default();
                    Some((k.to_owned(), fk, text, note))
                })
                .collect();
            Block { kind, hidden, fields }
        })
        .collect())
}

pub fn apply(toml: &str, op: &Op) -> Result<String> {
    let mut doc: DocumentMut = toml.parse()?;
    let aot = doc.get_mut("block").and_then(Item::as_array_of_tables_mut).context("no [[block]] array")?;
    let n = aot.len();
    let mut tables: Vec<Table> = aot.iter().cloned().collect();
    // The comment above each [[block]] header lives in that table's prefix. Keep prefixes
    // by position, so the file's opening comment stays at the top whatever moves.
    let prefixes: Vec<_> = tables.iter().map(|t| t.decor().prefix().cloned()).collect();
    // Display order follows each table's stored document position, not vector order.
    let positions: Vec<Option<usize>> = tables.iter().map(Table::position).collect();
    let first_pos = positions.iter().flatten().min().copied().unwrap_or(0);
    let check = |i: usize| if i < n { Ok(()) } else { bail!("no block {i}") };
    match op {
        Op::Move { i, up } => {
            check(*i)?;
            let j = if *up { i.checked_sub(1) } else { (i + 1 < n).then_some(i + 1) };
            let Some(j) = j else { return Ok(toml.to_owned()) };
            tables.swap(*i, j);
        }
        Op::ToggleHidden { i } => {
            check(*i)?;
            let t = &mut tables[*i];
            let now = t.get("hidden").and_then(Item::as_bool).unwrap_or(false);
            set_keep(t, "hidden", Value::from(!now));
        }
        Op::Duplicate { i } => {
            check(*i)?;
            let mut copy = tables[*i].clone();
            copy.decor_mut().set_prefix("\n");
            tables.insert(i + 1, copy);
        }
        Op::Remove { i } => {
            check(*i)?;
            if n == 1 {
                bail!("keep at least one block");
            }
            tables.remove(*i);
        }
        Op::Set { i, key, text } => {
            check(*i)?;
            if key == "kind" {
                bail!("a block's kind isn't editable; duplicate a block of the kind you want");
            }
            let t = &mut tables[*i];
            let old = t.get(key).and_then(Item::as_value).with_context(|| format!("block {i} has no field {key}"))?;
            let text = text.trim();
            let new = match old {
                Value::String(_) => Value::from(text),
                Value::Integer(_) => {
                    let n: i64 = text.parse().map_err(|_| anyhow::anyhow!("{key} is a whole number"))?;
                    if n < 0 {
                        bail!("{key} can't be negative");
                    }
                    Value::from(n)
                }
                Value::Float(_) => Value::from(text.parse::<f64>().map_err(|_| anyhow::anyhow!("{key} is a number"))?),
                Value::Boolean(_) => match text {
                    "true" => Value::from(true),
                    "false" => Value::from(false),
                    _ => bail!("{key} is true or false"),
                },
                _ => bail!("{key} isn't editable here"),
            };
            set_keep(t, key, new);
        }
    }
    let mut out = ArrayOfTables::new();
    for (k, mut t) in tables.into_iter().enumerate() {
        t.set_position(first_pos + k);
        match prefixes.get(k).cloned().flatten() {
            Some(p) => t.decor_mut().set_prefix(p),
            None => t.decor_mut().set_prefix("\n"),
        }
        out.push(t);
    }
    *doc.get_mut("block").context("no [[block]] array")? = Item::ArrayOfTables(out);
    Ok(doc.to_string())
}

fn set_keep(t: &mut Table, key: &str, mut v: Value) {
    if let Some(Item::Value(old)) = t.get_mut(key) {
        *v.decor_mut() = old.decor().clone();
        *old = v;
    } else {
        t.insert(key, Item::Value(v));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: &str = "# The front page, top to bottom.\n\n[[block]]\nkind = \"hero\"\nvariant = \"wordmark\"      # wordmark | minimal\nspan = 12\nhidden = false\n\n[[block]]\nkind = \"writing\"\ntitle = \"writing\"\nlimit = 6\nspan = 12\n\n[[block]]\nkind = \"builds\"\ncolumns = 2\nspan = 12\nhidden = true\n";

    #[test]
    fn reads_blocks_fields_and_notes() {
        let b = blocks(HOME).unwrap();
        assert_eq!(b.iter().map(|b| (b.kind.as_str(), b.hidden)).collect::<Vec<_>>(), [("hero", false), ("writing", false), ("builds", true)]);
        assert_eq!(b[0].fields[0], ("variant".into(), FieldKind::Text, "wordmark".into(), "wordmark | minimal".into()));
        assert_eq!(b[1].fields[1], ("limit".into(), FieldKind::Int, "6".into(), String::new()));
    }

    #[test]
    fn untouched_round_trip_and_noop_move() {
        assert_eq!(apply(HOME, &Op::Move { i: 0, up: true }).unwrap(), HOME);
    }

    #[test]
    fn move_keeps_the_file_comment_on_top() {
        let out = apply(HOME, &Op::Move { i: 0, up: false }).unwrap();
        assert!(out.starts_with("# The front page, top to bottom.\n\n[[block]]\nkind = \"writing\""), "{out}");
        let kinds: Vec<_> = blocks(&out).unwrap().into_iter().map(|b| b.kind).collect();
        assert_eq!(kinds, ["writing", "hero", "builds"]);
        assert!(out.contains("variant = \"wordmark\"      # wordmark | minimal"), "inline notes travel with the block");
    }

    #[test]
    fn set_keeps_types_and_notes() {
        let out = apply(HOME, &Op::Set { i: 0, key: "variant".into(), text: "minimal".into() }).unwrap();
        assert!(out.contains("variant = \"minimal\"      # wordmark | minimal\n"));
        let out = apply(HOME, &Op::Set { i: 2, key: "columns".into(), text: "3".into() }).unwrap();
        assert!(out.contains("columns = 3\n"));
        assert!(apply(HOME, &Op::Set { i: 2, key: "columns".into(), text: "three".into() }).is_err());
        assert!(apply(HOME, &Op::Set { i: 2, key: "columns".into(), text: "-1".into() }).is_err());
        assert!(apply(HOME, &Op::Set { i: 1, key: "kind".into(), text: "x".into() }).is_err());
        assert!(apply(HOME, &Op::Set { i: 1, key: "nope".into(), text: "x".into() }).is_err());
    }

    #[test]
    fn move_there_and_back_is_byte_identical() {
        let there = apply(HOME, &Op::Move { i: 0, up: false }).unwrap();
        let back = apply(&there, &Op::Move { i: 1, up: true }).unwrap();
        assert_eq!(back, HOME);
    }

    #[test]
    fn toggle_duplicate_remove() {
        let out = apply(HOME, &Op::ToggleHidden { i: 2 }).unwrap();
        assert!(!blocks(&out).unwrap()[2].hidden);
        let out = apply(HOME, &Op::ToggleHidden { i: 1 }).unwrap();
        assert!(blocks(&out).unwrap()[1].hidden, "adds hidden when absent");
        let out = apply(HOME, &Op::Duplicate { i: 1 }).unwrap();
        assert_eq!(blocks(&out).unwrap().len(), 4);
        let out = apply(HOME, &Op::Remove { i: 0 }).unwrap();
        assert_eq!(blocks(&out).unwrap()[0].kind, "writing");
        assert!(out.starts_with("# The front page"), "{out}");
        assert!(apply(HOME, &Op::Remove { i: 9 }).is_err());
    }
}
