//! Game-file reference parsing (mod + base Victoria 3 install).
//!
//! This is the ONE place that reads Paradox *text* files rather than the binary
//! save — so it deliberately does NOT go through `nav.rs` (which is binary-only,
//! CLAUDE.md rule #2). Two independent parsers:
//!   * `parse_localization` — the `l_english:` YAML-ish name files (`key:N "Text"`).
//!   * `parse_goods` — `common/goods/*.txt` in load order, yielding each good in
//!     its canonical index order (the save stores goods as a channel *index*, and
//!     that index is exactly first-seen order across base-then-mod, `REPLACE:`d
//!     entries keeping their original slot).
//!
//! Load order everywhere is **base first, then mod** (mod overrides win).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

// ─────────────────────────── Localization ───────────────────────────

/// Parse one localization line into `(key, value)`, or `None` for headers
/// (`l_english:`), comments, and blank lines. Format: ` key:0 "Text"` where the
/// `:0` version number is optional (` key: "Text"` is also valid).
fn parse_loc_line(line: &str) -> Option<(String, String)> {
    // The UTF-8 BOM rides on the first line of each file.
    let t = line.trim_start_matches('\u{feff}').trim_start();
    if t.is_empty() || t.starts_with('#') {
        return None;
    }
    let colon = t.find(':')?;
    let key = t[..colon].trim();
    if key.is_empty() {
        return None;
    }
    // Everything after the first colon: skip the optional version number to the
    // opening quote, then read the quoted value (honoring `\"` escapes). A header
    // line like `l_english:` has no quote and falls through to `None`.
    let rest = &t[colon + 1..];
    let q = rest.find('"')?;
    let mut val = String::new();
    let mut escaped = false;
    for c in rest[q + 1..].chars() {
        if escaped {
            val.push(c);
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '"' {
            return Some((key.to_string(), val));
        } else {
            val.push(c);
        }
    }
    None // unterminated quote — ignore
}

/// Recursively collect every `*.yml` under `<root>/localization/**/english/`.
fn collect_loc_files(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().map_or(false, |e| e == "yml")
                && p.components().any(|c| c.as_os_str() == "english")
            {
                out.push(p);
            }
        }
    }
    let mut out = Vec::new();
    walk(&root.join("localization"), &mut out);
    out.sort();
    out
}

/// Build the `code -> display name` map from English localization across `roots`
/// **in order** (base first, then each mod). Later roots override earlier on
/// duplicate keys. Files that fail to read as UTF-8 are skipped.
pub fn parse_localization(roots: &[PathBuf]) -> Result<HashMap<String, String>> {
    let mut map = HashMap::new();
    for root in roots {
        for f in collect_loc_files(root) {
            let Ok(content) = fs::read_to_string(&f) else { continue };
            for line in content.lines() {
                if let Some((k, v)) = parse_loc_line(line) {
                    map.insert(k, v);
                }
            }
        }
    }
    Ok(map)
}

// ─────────────────────────────── Goods ───────────────────────────────

/// A goods definition in canonical index order. `code` is the internal id
/// (`steel`), which maps to a display name via `parse_localization`.
#[derive(Debug, Clone, PartialEq)]
pub struct GoodsDef {
    pub code: String,
    pub category: Option<String>,
    pub cost: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Num(f64),
    Str(String),
    Eq,
    Open,
    Close,
}

/// Tokenize Paradox script: identifiers, numbers, quoted strings, `= { }`.
/// `#` starts a comment to end-of-line. Identifiers keep `:` so the load-order
/// directive `REPLACE:foo` survives as one token.
fn tokenize(s: &str) -> Vec<Tok> {
    let mut toks = Vec::new();
    let mut chars = s.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c == '#' {
            for c in chars.by_ref() {
                if c == '\n' {
                    break;
                }
            }
        } else if c.is_whitespace() {
            chars.next();
        } else if c == '{' {
            toks.push(Tok::Open);
            chars.next();
        } else if c == '}' {
            toks.push(Tok::Close);
            chars.next();
        } else if c == '=' {
            toks.push(Tok::Eq);
            chars.next();
        } else if c == '"' {
            chars.next();
            let mut val = String::new();
            let mut escaped = false;
            for c in chars.by_ref() {
                if escaped {
                    val.push(c);
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    break;
                } else {
                    val.push(c);
                }
            }
            toks.push(Tok::Str(val));
        } else if c == '-' || c.is_ascii_digit() {
            let mut num = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_ascii_digit() || c == '.' || c == '-' {
                    num.push(c);
                    chars.next();
                } else {
                    break;
                }
            }
            if let Ok(n) = num.parse::<f64>() {
                toks.push(Tok::Num(n));
            }
        } else {
            // Identifier: letters/digits/_/:/./@ (`:` for REPLACE:, `@` for script vars).
            let mut id = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_alphanumeric() || matches!(c, '_' | ':' | '.' | '@') {
                    id.push(c);
                    chars.next();
                } else {
                    break;
                }
            }
            if id.is_empty() {
                chars.next(); // stray punctuation — skip
            } else {
                toks.push(Tok::Ident(id));
            }
        }
    }
    toks
}

/// Strip the Paradox `REPLACE:` load-order directive from a definition key.
fn strip_replace(name: &str) -> &str {
    name.strip_prefix("REPLACE:").unwrap_or(name)
}

/// Scan a `{ … }` block (starting at the `Open` at `open`) for `category`/`cost`
/// at depth 1. Returns the attributes and the index just past the matching `Close`.
fn read_block(toks: &[Tok], open: usize) -> ((Option<String>, Option<f64>), usize) {
    let mut depth = 0i32;
    let mut category = None;
    let mut cost = None;
    let mut i = open;
    while i < toks.len() {
        match &toks[i] {
            Tok::Open => depth += 1,
            Tok::Close => {
                depth -= 1;
                if depth == 0 {
                    return ((category, cost), i + 1);
                }
            }
            Tok::Ident(k) if depth == 1 => {
                if k == "category" {
                    if let (Some(Tok::Eq), Some(Tok::Ident(v))) = (toks.get(i + 1), toks.get(i + 2)) {
                        category = Some(v.clone());
                    }
                } else if k == "cost" {
                    if let (Some(Tok::Eq), Some(Tok::Num(n))) = (toks.get(i + 1), toks.get(i + 2)) {
                        cost = Some(*n);
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    ((category, cost), i)
}

/// Parse goods definition text into index order. `order` holds codes in first-seen
/// order (the save's channel index); `REPLACE:`d entries update in place and keep
/// their slot. Called once per file, base-then-mod, sharing accumulators.
fn parse_goods_into(input: &str, order: &mut Vec<String>, defs: &mut HashMap<String, GoodsDef>) {
    let toks = tokenize(input);
    let mut i = 0;
    while i < toks.len() {
        // A top-level definition is `IDENT = { … }` (or `REPLACE:IDENT = { … }`).
        if let Tok::Ident(name) = &toks[i] {
            if matches!(toks.get(i + 1), Some(Tok::Eq)) && matches!(toks.get(i + 2), Some(Tok::Open))
            {
                let code = strip_replace(name).to_string();
                let ((category, cost), end) = read_block(&toks, i + 2);
                if !defs.contains_key(&code) {
                    order.push(code.clone());
                }
                let entry = defs.entry(code.clone()).or_insert_with(|| GoodsDef {
                    code: code.clone(),
                    category: None,
                    cost: None,
                });
                if category.is_some() {
                    entry.category = category;
                }
                if cost.is_some() {
                    entry.cost = cost;
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
}

/// Parse goods from in-memory file contents (load order). Exposed for tests.
pub fn parse_goods_str(inputs: &[&str]) -> Vec<GoodsDef> {
    let mut order = Vec::new();
    let mut defs = HashMap::new();
    for input in inputs {
        parse_goods_into(input, &mut order, &mut defs);
    }
    order
        .into_iter()
        .map(|c| defs.remove(&c).expect("code in order must be in defs"))
        .collect()
}

/// `common/goods/*.txt` across `roots` **in load order** (each root's files sorted).
pub fn collect_goods_files(roots: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for root in roots {
        let dir = root.join("common").join("goods");
        if !dir.is_dir() {
            continue;
        }
        let mut files: Vec<PathBuf> = fs::read_dir(&dir)
            .with_context(|| format!("reading {}", dir.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().map_or(false, |e| e == "txt"))
            .collect();
        files.sort();
        out.extend(files);
    }
    Ok(out)
}

/// Read and parse goods files (from `collect_goods_files`) into index order.
pub fn parse_goods(files: &[PathBuf]) -> Result<Vec<GoodsDef>> {
    let contents: Vec<String> = files
        .iter()
        .map(|f| fs::read_to_string(f).with_context(|| format!("reading {}", f.display())))
        .collect::<Result<_>>()?;
    let refs: Vec<&str> = contents.iter().map(String::as_str).collect();
    Ok(parse_goods_str(&refs))
}

// ─────────────────────────── Config + one-shot parse ───────────────────────────

/// `gamedata.json`: maps each campaign (its top-level `input_saves/` folder, = the
/// `dim_campaign.name`) to the mod dirs whose goods/localization define that campaign's
/// goods. Parsed base-first, then each mod in listed load order.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct GamedataConfig {
    pub base_dir: String,
    /// campaign folder -> ordered mod dirs.
    pub campaigns: HashMap<String, Vec<String>>,
}

impl GamedataConfig {
    /// Load from a JSON path; `Ok(None)` if the file is absent (goods stay unlabeled).
    pub fn load(path: &str) -> Result<Option<GamedataConfig>> {
        match fs::read_to_string(path) {
            Ok(s) => Ok(Some(serde_json::from_str(&s).with_context(|| format!("parsing {path}"))?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {path}")),
        }
    }

    /// The parse roots for a campaign folder: `base_dir` then its mods, in load order.
    /// `None` if the folder isn't configured.
    pub fn roots_for(&self, folder: &str) -> Option<Vec<PathBuf>> {
        let mods = self.campaigns.get(folder)?;
        let mut roots = vec![PathBuf::from(&self.base_dir)];
        roots.extend(mods.iter().map(PathBuf::from));
        Some(roots)
    }
}

/// Parse goods (index order) + localization for a set of roots (base-first).
pub fn parse_reference(roots: &[PathBuf]) -> Result<(Vec<GoodsDef>, HashMap<String, String>)> {
    let goods = parse_goods(&collect_goods_files(roots)?)?;
    let loc = parse_localization(roots)?;
    Ok((goods, loc))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loc_line_variants() {
        assert_eq!(
            parse_loc_line(" ammunition:0 \"Ammunition\""),
            Some(("ammunition".into(), "Ammunition".into()))
        );
        // version number is optional
        assert_eq!(
            parse_loc_line(" merchant_marine: \"Merchant Marine\""),
            Some(("merchant_marine".into(), "Merchant Marine".into()))
        );
        // header, comment, blank -> skipped
        assert_eq!(parse_loc_line("l_english:"), None);
        assert_eq!(parse_loc_line("  # a comment"), None);
        assert_eq!(parse_loc_line("   "), None);
        // BOM on the first line
        assert_eq!(parse_loc_line("\u{feff}l_english:"), None);
        // escaped inner quotes
        assert_eq!(
            parse_loc_line(" duke:0 \"the \\\"Iron\\\" Duke\""),
            Some(("duke".into(), "the \"Iron\" Duke".into()))
        );
    }

    #[test]
    fn goods_index_order_and_replace() {
        // Base defines three in order; mod REPLACEs one (keeps its slot) and
        // appends a new one (next index).
        let base = r#"
            ammunition = { cost = 50 category = military }
            grain = { cost = 20 category = staple }
            steel = { cost = 50 category = industrial }
        "#;
        let mod_file = r#"
            REPLACE:grain = { cost = 25 category = staple }
            relics = { cost = 30 category = industrial }
        "#;
        let goods = parse_goods_str(&[base, mod_file]);
        let codes: Vec<&str> = goods.iter().map(|g| g.code.as_str()).collect();
        // grain keeps index 1 (not re-appended); relics is index 3.
        assert_eq!(codes, ["ammunition", "grain", "steel", "relics"]);
        assert_eq!(goods[0].code, "ammunition"); // index 0
        // REPLACE updated the attributes in place.
        assert_eq!(goods[1].cost, Some(25.0));
        assert_eq!(goods[3].category.as_deref(), Some("industrial"));
    }

    #[test]
    fn goods_tolerates_comments_and_nested() {
        let input = r#"
            # a leading comment
            gold = {
                texture = "gfx/x.dds" # trailing comment
                cost = 100
                category = luxury
                tradeable = no
            }
        "#;
        let goods = parse_goods_str(&[input]);
        assert_eq!(goods.len(), 1);
        assert_eq!(goods[0].code, "gold");
        assert_eq!(goods[0].cost, Some(100.0));
        assert_eq!(goods[0].category.as_deref(), Some("luxury"));
    }
}
