//! victoria3-etl — Victoria 3 autosaves -> SQLite.
//!
//! Subcommands:
//!   load  [count]        Parallel extract + load all (or first `count`) saves.
//!   query                Run sanity-check analytics against analysis.db.
//!   smoke   [save]       Enumerate a gamestate's top-level keys.
//!   explore [save]       Dump the first country's fields (discovery).
//!   gdp     [save]       Show a country's GDP trend-channel layout (discovery).
//!   dump <path...>       Dump the first entry under an object path (discovery).
//!
//! Discovery subcommands default to `input_saves/autosave_1/gamestate`.

mod dashboard;
mod db;
mod extract;
mod flavor;
mod gamefiles;
mod nav;
mod tokens;

use std::time::Instant;

use anyhow::{Context, Result};
use jomini::binary::{Token, TokenReader, TokenResolver};
use jomini::common::{DateHour, PdsDate};

const DEFAULT_SAVE: &str = "input_saves/campaign_1/autosave_1/gamestate";
const TOKENS_PATH: &str = "tokens.json";
const GAMEDATA_CONFIG: &str = "gamedata.json";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("smoke");
    let save = args.get(1).cloned().unwrap_or_else(|| DEFAULT_SAVE.to_string());

    match cmd {
        "smoke" => smoke(&save),
        "explore" => explore_country(&save),
        "gdp" => probe_gdp(&save),
        // dump <path...>  e.g. `dump building_manager database`
        "dump" => dump_db(DEFAULT_SAVE, &args[1..]),
        // tree <path...>  recursively dump the first substantial entry under a path
        "tree" => tree_db(DEFAULT_SAVE, &args[1..]),
        // find <needle> [topkey]  recursively report paths of keys containing needle
        "find" => find_keys(
            DEFAULT_SAVE,
            args.get(1).map(String::as_str).unwrap_or("country"),
            args.get(2).map(String::as_str),
        ),
        // cfield <field>  dump a named field of the first country
        "cfield" => probe_country_field(DEFAULT_SAVE, args.get(1).map(String::as_str).unwrap_or("states")),
        // scan <manager> <wanted_key>  find first DB entry containing wanted_key
        "scan" => scan_for_key(
            DEFAULT_SAVE,
            args.get(1).map(String::as_str).unwrap_or("state_region_manager"),
            args.get(2).map(String::as_str).unwrap_or("country"),
        ),
        // distinct <manager> <field>  tally distinct scalar values of a field
        "distinct" => distinct_values(
            DEFAULT_SAVE,
            args.get(1).map(String::as_str).unwrap_or("new_combat_unit_manager"),
            args.get(2).map(String::as_str).unwrap_or("type"),
        ),
        // nfield <manager> <field>  dump a named field of the first DB entry
        "nfield" => probe_field(
            DEFAULT_SAVE,
            args.get(1).map(String::as_str).unwrap_or("building_manager"),
            args.get(2).map(String::as_str).unwrap_or("owners"),
        ),
        // gentokens [binary] [text] [out]  derive tokens.json by aligning a
        // binary save against the same save in plaintext (melt-alignment).
        "gentokens" => gen_tokens(
            args.get(1).map(String::as_str).unwrap_or("tokens/_gamestate.bin"),
            args.get(2).map(String::as_str).unwrap_or("tokens/_text_body.txt"),
            args.get(3).map(String::as_str).unwrap_or("tokens.json"),
        ),
        // `load [count]` — count omitted loads all saves.
        "load" => load(args.get(1).and_then(|s| s.parse::<usize>().ok())),
        "query" => db::Db::open(DB_PATH)?.verify(),
        // sql "<SELECT ...>"  run a read-only query against analysis.db (verification aid)
        "sql" => run_sql(args.get(1).map(String::as_str).unwrap_or("SELECT 1")),
        // popstrata [save]  fill dim_pop_type (pop_type -> strata) from one save
        "popstrata" => populate_pop_strata(&save),
        // gamedata <mod_dir> <base_dir>  populate dim_goods/dim_loc from game files
        "gamedata" => run_gamedata(),
        // dashboard [port]  serve the analytics dashboard (default port 8787)
        "dashboard" => {
            let port = args.get(1).and_then(|s| s.parse::<u16>().ok()).unwrap_or(8787);
            dashboard::serve(DB_PATH, port)
        }
        other => {
            eprintln!("unknown subcommand '{other}'. use: smoke | explore | gdp | dump | load | query");
            std::process::exit(2);
        }
    }
}

fn probe_country_field(save: &str, field: &str) -> Result<()> {
    probe_field(save, "country_manager", field)
}

/// `gamedata` — (re)derive campaign-scoped goods/loc for campaigns already in the DB,
/// from `gamedata.json` (campaign folder → mod dirs). `load` does this automatically
/// as each campaign is first ingested; run this to refresh labels without a reload.
fn run_gamedata() -> Result<()> {
    let cfg = gamefiles::GamedataConfig::load(GAMEDATA_CONFIG)?.with_context(|| {
        format!("{GAMEDATA_CONFIG} not found — create it: {{ base_dir, campaigns: {{ \"<folder>\": [\"<mod dir>\"] }} }}")
    })?;
    let mut db = db::Db::open(DB_PATH)?;
    println!("applying {GAMEDATA_CONFIG} to existing campaigns:");
    db.apply_gamedata_config(&cfg)?;
    Ok(())
}

/// Discovery: tally distinct scalar values of `field` across `manager.database`.
fn distinct_values(save: &str, manager: &str, field: &str) -> Result<()> {
    let resolver = tokens::load(TOKENS_PATH)?;
    let data = std::fs::read(save).with_context(|| format!("reading {save}"))?;
    let mut r = TokenReader::from_slice(&data);
    nav::enter(&mut r, &resolver, manager)?;
    nav::enter(&mut r, &resolver, "database")?;

    let mut counts: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
    let mut entries = 0u64;
    while let Some((_id, val)) = nav::next_entry(&mut r, &resolver)? {
        let nav::Val::Object = val else { continue };
        entries += 1;
        while let Some((k, v)) = nav::next_entry(&mut r, &resolver)? {
            match v {
                nav::Val::Scalar(s, _) if k == field => *counts.entry(s).or_insert(0) += 1,
                nav::Val::Object => r.skip_container()?,
                nav::Val::Scalar(..) => {}
            }
        }
    }
    let mut sorted: Vec<_> = counts.into_iter().collect();
    sorted.sort_by(|a, b| b.1.cmp(&a.1));
    println!("{manager}.database: {entries} entries, distinct `{field}` values:");
    for (v, c) in sorted.iter().take(40) {
        println!("  {c:>7}  {v}");
    }
    Ok(())
}

/// Discovery: scan `manager.database` for the first entry that has a field named
/// `wanted`, and dump that entry's immediate field names + scalar samples.
fn scan_for_key(save: &str, manager: &str, wanted: &str) -> Result<()> {
    let resolver = tokens::load(TOKENS_PATH)?;
    let data = std::fs::read(save).with_context(|| format!("reading {save}"))?;
    let mut r = TokenReader::from_slice(&data);
    nav::enter(&mut r, &resolver, manager)?;
    nav::enter(&mut r, &resolver, "database")?;

    let mut scanned = 0u64;
    while let Some((id, val)) = nav::next_entry(&mut r, &resolver)? {
        let nav::Val::Object = val else { continue };
        scanned += 1;
        let mut fields: Vec<String> = Vec::new();
        let mut hit = false;
        while let Some((k, v)) = nav::next_entry(&mut r, &resolver)? {
            if k == wanted {
                hit = true;
            }
            match v {
                nav::Val::Scalar(s, ty) => fields.push(format!("  {k:<24} {ty:<8} = {s}")),
                nav::Val::Object => {
                    r.skip_container()?;
                    fields.push(format!("  {k:<24} object/array"));
                }
            }
        }
        if hit {
            println!("found `{wanted}` in {manager}.database id={id} (after scanning {scanned} entries):");
            for f in &fields {
                println!("{f}");
            }
            return Ok(());
        }
    }
    anyhow::bail!("no entry with key `{wanted}` after scanning {scanned} entries in {manager}");
}

/// Discovery: navigate to the first substantial entry of `manager.database` and
/// dump the structure of one named field (object or raw-token/array shape).
fn probe_field(save: &str, manager: &str, field: &str) -> Result<()> {
    let resolver = tokens::load(TOKENS_PATH)?;
    let data = std::fs::read(save).with_context(|| format!("reading {save}"))?;
    let mut r = TokenReader::from_slice(&data);
    nav::enter(&mut r, &resolver, manager)?;
    nav::enter(&mut r, &resolver, "database")?;

    while let Some((cid, val)) = nav::next_entry(&mut r, &resolver)? {
        let nav::Val::Object = val else { continue };
        let mut field_count = 0;
        while let Some((k, v)) = nav::next_entry(&mut r, &resolver)? {
            match v {
                nav::Val::Object if k == field => {
                    println!("country {cid}, field `{field}`:");
                    let mut shown = 0;
                    while let Some((sk, sv)) = nav::next_entry(&mut r, &resolver)? {
                        match sv {
                            nav::Val::Scalar(s, ty) => println!("  {sk:<22} {ty:<8} = {s}"),
                            nav::Val::Object => {
                                r.skip_container()?;
                                println!("  {sk:<22} object/array");
                            }
                        }
                        shown += 1;
                        if shown >= 30 {
                            println!("  ...(truncated)");
                            r.skip_container()?; // bail out of the field object
                            break;
                        }
                    }
                    return Ok(());
                }
                nav::Val::Object => r.skip_container()?,
                nav::Val::Scalar(..) => {}
            }
            field_count += 1;
            if field_count > 200 {
                break;
            }
        }
    }
    anyhow::bail!("field `{field}` not found on first country");
}

/// Generic discovery: descend the given object path, then dump the immediate
/// fields of the first substantial entry found there (a "database" of entities).
fn dump_db(save: &str, path: &[String]) -> Result<()> {
    let resolver = tokens::load(TOKENS_PATH)?;
    let data = std::fs::read(save).with_context(|| format!("reading {save}"))?;
    let mut r = TokenReader::from_slice(&data);
    for seg in path {
        nav::enter(&mut r, &resolver, seg)?;
    }
    println!("path: {}\n", path.join("."));

    while let Some((id, val)) = nav::next_entry(&mut r, &resolver)? {
        let nav::Val::Object = val else { continue };
        let mut lines = Vec::new();
        while let Some((k, v)) = nav::next_entry(&mut r, &resolver)? {
            match v {
                nav::Val::Scalar(s, ty) => lines.push(format!("  {k:<28} {ty:<8} = {s}")),
                nav::Val::Object => {
                    r.skip_container()?;
                    lines.push(format!("  {k:<28} object/array"));
                }
            }
        }
        if lines.len() >= 3 {
            println!("first entry id={id} ({} fields):", lines.len());
            for l in &lines {
                println!("{l}");
            }
            return Ok(());
        }
    }
    anyhow::bail!("no substantial entry at path {}", path.join("."));
}

/// Discovery: descend `path`, then recursively render the first entry that has at
/// least 8 immediate fields (skips minimal/water placeholder entries), down to a
/// fixed depth with a per-level breadth cap. Reveals nested structure the shallow
/// `dump`/`scan`/`nfield` probes can't see (e.g. owner refs buried 2-3 levels in).
fn tree_db(save: &str, path: &[String]) -> Result<()> {
    const MAX_DEPTH: usize = 4;
    const MAX_BREADTH: usize = 80;
    // Optional trailing `@N` arg selects the Nth (1-based) substantial entry, so a
    // specific larger entry (e.g. a great power with a full pop_statistics) can be
    // targeted rather than always the first.
    // `@N` -> Nth substantial entry; `@=TAG` -> first entry whose render contains
    // `definition = TAG` (target a specific country/state).
    let (path, want_idx, want_tag): (&[String], usize, Option<String>) = match path.split_last() {
        Some((last, head)) if last.starts_with("@=") => (head, 0, Some(last[2..].to_string())),
        Some((last, head)) if last.starts_with('@') => (head, last[1..].parse().unwrap_or(1), None),
        _ => (path, 1, None),
    };
    let resolver = tokens::load(TOKENS_PATH)?;
    let data = std::fs::read(save).with_context(|| format!("reading {save}"))?;
    let mut r = TokenReader::from_slice(&data);
    for seg in path {
        nav::enter(&mut r, &resolver, seg)?;
    }
    println!("path: {}\n", path.join("."));

    let mut seen = 0usize;
    while let Some((id, val)) = nav::next_entry(&mut r, &resolver)? {
        let nav::Val::Object = val else { continue };
        let mut out: Vec<String> = Vec::new();
        render_tree(&mut r, &resolver, 1, MAX_DEPTH, MAX_BREADTH, &mut out)?;
        // Count top-level (2-space-indented) fields to gauge substance.
        let top = out.iter().filter(|l| l.starts_with("  ") && !l.starts_with("    ")).count();
        if top >= 8 {
            seen += 1;
            if let Some(tag) = &want_tag {
                let hit = out.iter().any(|l| {
                    l.contains("definition") && l.split('=').nth(1).map(str::trim) == Some(tag.as_str())
                });
                if !hit {
                    continue;
                }
            } else if seen < want_idx {
                continue;
            }
            println!("substantial entry #{seen} id={id}:");
            for l in &out {
                println!("{l}");
            }
            return Ok(());
        }
    }
    anyhow::bail!("no substantial entry at path {}", path.join("."));
}

/// Render a value/element token into a discovery string. Floats via Vic3Flavor.
fn render_tok(tok: &Token, res: &impl TokenResolver) -> String {
    use jomini::binary::BinaryFlavor;
    match tok {
        Token::Id(id) => res.resolve(*id).map(str::to_string).unwrap_or_else(|| format!("#{id}")),
        Token::Quoted(s) | Token::Unquoted(s) => s.to_string(),
        Token::I32(v) => v.to_string(),
        Token::U32(v) => v.to_string(),
        Token::I64(v) => v.to_string(),
        Token::U64(v) => v.to_string(),
        Token::Bool(b) => b.to_string(),
        Token::F32(d) => format!("{:.5}", flavor::Vic3Flavor.visit_f32(*d)),
        Token::F64(d) => format!("{:.5}", flavor::Vic3Flavor.visit_f64(*d)),
        Token::Rgb(_) => "<rgb>".into(),
        Token::Lookup(i) => i.to_string(),
        Token::Open | Token::Close | Token::Equal => "?".into(),
    }
}

/// Drain the rest of the current container (positioned inside it) without rendering.
fn drain_container<R: std::io::Read>(r: &mut TokenReader<R>) -> Result<()> {
    let mut depth = 0usize;
    while let Some(tok) = r.next()? {
        match tok {
            Token::Open => depth += 1,
            Token::Close => {
                if depth == 0 {
                    return Ok(());
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Recursively render one container (reader positioned inside it) via a raw-token
/// state machine, consuming through its matching close. Unlike `nav::next_entry`
/// this tolerates scalar arrays (`{ "a" "b" }`), object arrays, and mixed content
/// by treating a scalar that is *not* followed by `=` as an array element.
fn render_tree<R: std::io::Read>(
    r: &mut TokenReader<R>,
    res: &impl TokenResolver,
    depth: usize,
    max_depth: usize,
    breadth: usize,
    out: &mut Vec<String>,
) -> Result<()> {
    let indent = "  ".repeat(depth);
    // A scalar we've read but not yet classified as key (if `=` follows) or
    // array element (if anything else follows).
    let mut pending: Option<String> = None;
    let mut n = 0usize;
    loop {
        let Some(tok) = r.next()? else { return Ok(()) };
        match tok {
            Token::Close => {
                if let Some(p) = pending.take() {
                    out.push(format!("{indent}- {p}"));
                }
                return Ok(());
            }
            Token::Equal => {
                let key = pending.take().unwrap_or_else(|| "?".into());
                let Some(val) = r.next()? else { return Ok(()) };
                n += 1;
                if n > breadth {
                    if let Token::Open = val {
                        drain_container(r)?;
                    }
                    drain_container(r)?;
                    out.push(format!("{indent}...(more)"));
                    return Ok(());
                }
                match val {
                    Token::Open if depth >= max_depth => {
                        drain_container(r)?;
                        out.push(format!("{indent}{key} {{...}}"));
                    }
                    Token::Open => {
                        out.push(format!("{indent}{key} {{"));
                        render_tree(r, res, depth + 1, max_depth, breadth, out)?;
                        out.push(format!("{indent}}}"));
                    }
                    other => out.push(format!("{indent}{key:<28} = {}", render_tok(&other, res))),
                }
            }
            Token::Open => {
                // Anonymous container (array element). Any pending scalar before it
                // was a preceding array element.
                if let Some(p) = pending.take() {
                    out.push(format!("{indent}- {p}"));
                }
                n += 1;
                if n > breadth || depth >= max_depth {
                    drain_container(r)?;
                    out.push(format!("{indent}{{...}}"));
                } else {
                    out.push(format!("{indent}{{"));
                    render_tree(r, res, depth + 1, max_depth, breadth, out)?;
                    out.push(format!("{indent}}}"));
                }
            }
            scalar => {
                // A previous pending scalar (if any) was an array element.
                if let Some(p) = pending.take() {
                    n += 1;
                    if n <= breadth {
                        out.push(format!("{indent}- {p}"));
                    }
                }
                pending = Some(render_tok(&scalar, res));
            }
        }
    }
}

/// Discovery: recursively walk the raw token stream (optionally under `topkey`)
/// and report the dotted path of every key whose name contains `needle`
/// (case-insensitive), with a scalar sample or `{obj}`/`[arr]` shape. Caps hits
/// so a hit-heavy needle stays fast.
fn find_keys(save: &str, needle: &str, topkey: Option<&str>) -> Result<()> {
    const MAX_HITS: usize = 60;
    let resolver = tokens::load(TOKENS_PATH)?;
    let data = std::fs::read(save).with_context(|| format!("reading {save}"))?;
    let mut r = TokenReader::from_slice(&data);
    let mut prefix: Vec<String> = Vec::new();
    if let Some(tk) = topkey {
        nav::enter(&mut r, &resolver, tk)?;
        prefix.push(tk.to_string());
    }
    let needle = needle.to_lowercase();
    let mut hits: Vec<String> = Vec::new();
    find_walk(&mut r, &resolver, &mut prefix, &needle, &mut hits, MAX_HITS)?;
    println!("paths containing `{needle}`{}:", topkey.map(|t| format!(" under {t}")).unwrap_or_default());
    for h in &hits {
        println!("  {h}");
    }
    if hits.is_empty() {
        println!("  (none)");
    }
    Ok(())
}

/// Raw-token recursive search. `path` is the current key stack. Records into `hits`
/// any key matching `needle`. Tolerates scalar/object/mixed arrays like `render_tree`.
fn find_walk<R: std::io::Read>(
    r: &mut TokenReader<R>,
    res: &impl TokenResolver,
    path: &mut Vec<String>,
    needle: &str,
    hits: &mut Vec<String>,
    max_hits: usize,
) -> Result<()> {
    let mut pending: Option<String> = None;
    let mut arr_idx = 0usize;
    loop {
        if hits.len() >= max_hits {
            return Ok(());
        }
        let Some(tok) = r.next()? else { return Ok(()) };
        match tok {
            Token::Close => return Ok(()),
            Token::Equal => {
                let key = pending.take().unwrap_or_else(|| "?".into());
                let Some(val) = r.next()? else { return Ok(()) };
                match val {
                    Token::Open => {
                        if key.to_lowercase().contains(needle) {
                            hits.push(format!("{}.{key} {{obj}}", path.join(".")));
                        }
                        path.push(key);
                        find_walk(r, res, path, needle, hits, max_hits)?;
                        path.pop();
                    }
                    other => {
                        if key.to_lowercase().contains(needle) {
                            hits.push(format!("{}.{key} = {}", path.join("."), render_tok(&other, res)));
                        }
                    }
                }
            }
            Token::Open => {
                let _ = pending.take();
                path.push(format!("[{arr_idx}]"));
                arr_idx += 1;
                find_walk(r, res, path, needle, hits, max_hits)?;
                path.pop();
            }
            scalar => {
                let _ = pending.take();
                pending = Some(render_tok(&scalar, res));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// gentokens: derive `tokens.json` by melt-alignment.
//
// Given the SAME save in two forms — a binary token stream and the equivalent
// plaintext — we walk both as parallel "atom" streams (`{`, `}`, `=`, and
// scalars/keys). PDX writes both in identical document order, so wherever the
// binary side is a token id and the text side is an identifier word, that word
// IS the id's name. Votes are tallied across the whole save and resolved by
// majority, so the occasional local divergence (e.g. a packed value) can't
// corrupt the result. This is the reproducible replacement for the old
// hand-derived (and mis-labelled) table.
// ---------------------------------------------------------------------------

/// One structural unit of the binary stream.
#[derive(Clone, Copy, Debug)]
enum BAtom {
    Open,
    Close,
    Eq,
    Id(u16),
    Scalar,
}

/// One structural unit of the text stream. `Name` carries an identifier-shaped
/// word (a token-name candidate); quoted strings / numbers / dates are `Scalar`.
#[derive(Debug)]
enum TAtom {
    Open,
    Close,
    Eq,
    Name(String),
    Scalar,
}

/// 0=open 1=close 2=eq 3=value — the alignment category of an atom.
fn b_cat(a: &BAtom) -> u8 {
    match a {
        BAtom::Open => 0,
        BAtom::Close => 1,
        BAtom::Eq => 2,
        _ => 3,
    }
}
fn t_cat(a: &TAtom) -> u8 {
    match a {
        TAtom::Open => 0,
        TAtom::Close => 1,
        TAtom::Eq => 2,
        _ => 3,
    }
}

/// The binary token stream as peekable atoms with brace-depth tracking, so the
/// aligner can look one atom ahead and drain a whole container when the two
/// streams diverge.
struct BStream<R: std::io::Read> {
    r: TokenReader<R>,
    peeked: Option<Option<BAtom>>,
    depth: i64,
}

impl<R: std::io::Read> BStream<R> {
    fn new(r: TokenReader<R>) -> Self {
        Self { r, peeked: None, depth: 0 }
    }
    /// Read the next raw atom, collapsing every literal kind to `Scalar`.
    fn lex(&mut self) -> Result<Option<BAtom>> {
        Ok(match self.r.next()? {
            None => None,
            Some(Token::Open) => Some(BAtom::Open),
            Some(Token::Close) => Some(BAtom::Close),
            Some(Token::Equal) => Some(BAtom::Eq),
            Some(Token::Id(id)) => Some(BAtom::Id(id)),
            Some(_) => Some(BAtom::Scalar),
        })
    }
    fn peek(&mut self) -> Result<Option<BAtom>> {
        if self.peeked.is_none() {
            self.peeked = Some(self.lex()?);
        }
        Ok(self.peeked.unwrap())
    }
    fn bump(&mut self) -> Result<Option<BAtom>> {
        let a = self.peek()?;
        self.peeked = None;
        match a {
            Some(BAtom::Open) => self.depth += 1,
            Some(BAtom::Close) => self.depth -= 1,
            _ => {}
        }
        Ok(a)
    }
}

/// The plaintext save as a peekable atom stream, mirroring `BStream`'s interface
/// (a minimal PDX lexer over raw bytes plus one-atom lookahead and depth).
struct TStream<'a> {
    b: &'a [u8],
    i: usize,
    peeked: Option<Option<TAtom>>,
    depth: i64,
}

impl<'a> TStream<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, i: 0, peeked: None, depth: 0 }
    }
    fn lex(&mut self) -> Option<TAtom> {
        loop {
            while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
                self.i += 1;
            }
            if self.i >= self.b.len() {
                return None;
            }
            match self.b[self.i] {
                b'{' => {
                    self.i += 1;
                    return Some(TAtom::Open);
                }
                b'}' => {
                    self.i += 1;
                    return Some(TAtom::Close);
                }
                // An operator run (`=`, `==`, `>=`, `?=`, ...) is one `=` atom.
                b'=' | b'<' | b'>' | b'!' | b'?' => {
                    self.i += 1;
                    while self.i < self.b.len()
                        && matches!(self.b[self.i], b'=' | b'<' | b'>' | b'!' | b'?')
                    {
                        self.i += 1;
                    }
                    return Some(TAtom::Eq);
                }
                b'#' => {
                    while self.i < self.b.len() && self.b[self.i] != b'\n' {
                        self.i += 1;
                    }
                }
                b'"' => {
                    self.i += 1;
                    while self.i < self.b.len() {
                        match self.b[self.i] {
                            b'\\' => self.i += 2,
                            b'"' => {
                                self.i += 1;
                                break;
                            }
                            _ => self.i += 1,
                        }
                    }
                    return Some(TAtom::Scalar);
                }
                _ => {
                    let start = self.i;
                    while self.i < self.b.len() {
                        let d = self.b[self.i];
                        if d.is_ascii_whitespace()
                            || matches!(d, b'{' | b'}' | b'=' | b'<' | b'>' | b'"' | b'#')
                        {
                            break;
                        }
                        self.i += 1;
                    }
                    let w = &self.b[start..self.i];
                    let has_alpha = w.iter().any(u8::is_ascii_alphabetic);
                    let ok = w
                        .iter()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-' | b':'));
                    if has_alpha && ok {
                        return Some(TAtom::Name(String::from_utf8_lossy(w).into_owned()));
                    }
                    return Some(TAtom::Scalar);
                }
            }
        }
    }
    fn fill(&mut self) {
        if self.peeked.is_none() {
            self.peeked = Some(self.lex());
        }
    }
    fn peek_cat(&mut self) -> Option<u8> {
        self.fill();
        self.peeked.as_ref().unwrap().as_ref().map(t_cat)
    }
    /// The peeked atom's name, cloned, iff it is a `Name`.
    fn peek_name(&mut self) -> Option<String> {
        self.fill();
        match self.peeked.as_ref().unwrap() {
            Some(TAtom::Name(w)) => Some(w.clone()),
            _ => None,
        }
    }
    fn bump(&mut self) {
        self.fill();
        match self.peeked.take().unwrap() {
            Some(TAtom::Open) => self.depth += 1,
            Some(TAtom::Close) => self.depth -= 1,
            _ => {}
        }
    }
}

/// Derive a token table from a binary save (`bin_path`) and the same save as
/// plaintext (`text_path`), writing JSON to `out_path`.
fn gen_tokens(bin_path: &str, text_path: &str, out_path: &str) -> Result<()> {
    use std::collections::{BTreeMap, HashMap};

    let bin = std::fs::read(bin_path).with_context(|| format!("reading binary save {bin_path}"))?;
    let txt = std::fs::read(text_path).with_context(|| format!("reading text save {text_path}"))?;
    println!(
        "aligning {:.1} MB binary against {:.1} MB text",
        bin.len() as f64 / 1_048_576.0,
        txt.len() as f64 / 1_048_576.0
    );

    let mut bs = BStream::new(TokenReader::from_slice(&bin));
    let mut ts = TStream::new(&txt);

    // id -> { name -> count } ballots.
    let mut votes: HashMap<u16, HashMap<String, u32>> = HashMap::new();
    let (mut steps, mut mismatches) = (0u64, 0u64);
    let mut samples: Vec<String> = Vec::new();

    loop {
        let b = match bs.peek()? {
            Some(b) => b,
            None => break,
        };
        let tc = match ts.peek_cat() {
            Some(c) => c,
            None => break,
        };
        let bc = b_cat(&b);

        if bc == tc {
            // Aligned: a binary token id sitting where the text writes a name IS
            // that id's name.
            if let BAtom::Id(id) = b {
                if let Some(name) = ts.peek_name() {
                    *votes.entry(id).or_default().entry(name).or_insert(0) += 1;
                }
            }
            bs.bump()?;
            ts.bump();
            steps += 1;
            continue;
        }

        // Structural divergence: one side expressed a value the other packed
        // differently. Consume the mismatched pair, then re-anchor by brace
        // depth — drain whichever side is now deeper back to parity. A bounded
        // drain (not a whole container) keeps surrounding data votable; any
        // depth-neutral skew self-heals at the next boundary and is out-voted.
        mismatches += 1;
        if samples.len() < 20 {
            samples.push(format!("  bin={b:?} txt_cat={tc} (bd={} td={})", bs.depth, ts.depth));
        }
        bs.bump()?;
        ts.bump();
        while bs.depth > ts.depth {
            if bs.bump()?.is_none() {
                break;
            }
        }
        while ts.depth > bs.depth {
            ts.fill();
            if ts.peeked.as_ref().unwrap().is_none() {
                break;
            }
            ts.bump();
        }
    }

    // Resolve each id to its majority name.
    let mut map: BTreeMap<u16, String> = BTreeMap::new();
    let mut low_conf = 0u64;
    let mut dropped = 0u64;
    for (id, names) in &votes {
        let total: u32 = names.values().sum();
        let (best, &cnt) = names.iter().max_by_key(|(_, c)| **c).unwrap();
        if cnt * 100 < total * 60 {
            dropped += 1;
            continue;
        }
        if cnt * 100 < total * 95 {
            low_conf += 1;
        }
        map.insert(*id, best.clone());
    }

    // Write `{ "<id>": "<name>" }` sorted by id.
    let mut out = String::from("{\n");
    for (n, (id, name)) in map.iter().enumerate() {
        let comma = if n + 1 < map.len() { "," } else { "" };
        out.push_str(&format!("  \"{id}\": {}{comma}\n", serde_json::to_string(name)?));
    }
    out.push_str("}\n");
    std::fs::write(out_path, &out).with_context(|| format!("writing {out_path}"))?;

    println!(
        "\n{steps} aligned atoms, {mismatches} structural mismatches re-synced.\n\
         {} distinct ids resolved -> {out_path} ({low_conf} low-confidence, {dropped} dropped as ambiguous).",
        map.len()
    );
    if !samples.is_empty() {
        println!("\nfirst divergences:");
        for s in &samples {
            println!("{s}");
        }
    }
    // Spot-check known anchors (meta header + a memory.md-recovered id).
    for &(id, expect) in &[(21933u16, "meta_data"), (238, "version"), (21870, "infamy")] {
        match map.get(&id) {
            Some(name) => println!("anchor {id} = {name} (expected {expect})"),
            None => println!("anchor {id} = <unresolved> (expected {expect})"),
        }
    }
    Ok(())
}

/// Run an arbitrary read-only SQL query against `analysis.db` and print rows
/// tab-separated. A verification aid for inspecting freshly-loaded columns.
fn run_sql(query: &str) -> Result<()> {
    use rusqlite::types::ValueRef;
    let conn = rusqlite::Connection::open_with_flags(
        DB_PATH,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .with_context(|| format!("opening {DB_PATH} read-only"))?;
    let mut stmt = conn.prepare(query)?;
    let ncol = stmt.column_count();
    let names: Vec<String> = stmt.column_names().into_iter().map(String::from).collect();
    println!("{}", names.join("\t"));
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let cells: Vec<String> = (0..ncol)
            .map(|i| match row.get_ref(i) {
                Ok(ValueRef::Null) | Err(_) => "NULL".to_string(),
                Ok(ValueRef::Integer(v)) => v.to_string(),
                Ok(ValueRef::Real(v)) => format!("{v:.4}"),
                Ok(ValueRef::Text(t)) => String::from_utf8_lossy(t).to_string(),
                Ok(ValueRef::Blob(_)) => "<blob>".to_string(),
            })
            .collect();
        println!("{}", cells.join("\t"));
    }
    Ok(())
}

/// Normalize a save's `social_class` token (e.g. `middle_class`) to a strata code.
fn normalize_strata(raw: &str) -> String {
    let r = raw.to_ascii_lowercase();
    if r.contains("lower") {
        "lower".into()
    } else if r.contains("middle") {
        "middle".into()
    } else if r.contains("upper") {
        "upper".into()
    } else {
        raw.to_string()
    }
}

/// Populate `dim_pop_type` (pop_type -> strata) for one save's campaign. Strata is
/// a fixed property of a pop type — each pop carries `social_class { social_class =
/// X }` — so a single save suffices. The map is campaign-scoped (each mod has its
/// own strata) and resolved via the save's top-level `playthrough_id`, so the DB
/// must already hold that campaign. Feeds the dashboard's by-strata literacy/SoL/
/// wealth breakdowns; no full reload needed.
fn populate_pop_strata(save: &str) -> Result<()> {
    let resolver = tokens::load(TOKENS_PATH)?;
    let data = std::fs::read(save).with_context(|| format!("reading {save}"))?;
    let mut r = TokenReader::from_slice(&data);

    // Single top-level pass: capture the campaign's playthrough_id and the pop map.
    let mut playthrough_id: Option<String> = None;
    let mut map: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    while let Some(tok) = r.next()? {
        let key = match tok {
            Token::Id(id) => resolver.resolve(id).map(str::to_string).unwrap_or_default(),
            Token::Quoted(s) | Token::Unquoted(s) => s.to_string(),
            Token::Open => {
                r.skip_container()?;
                continue;
            }
            _ => continue,
        };
        let value = match r.next()? {
            Some(Token::Equal) => r.next()?,
            other => other,
        };
        match key.as_str() {
            "playthrough_id" => {
                if let Some(Token::Quoted(s)) | Some(Token::Unquoted(s)) = value {
                    playthrough_id = Some(s.to_string());
                }
            }
            "pops" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, &resolver, "database")?;
                    collect_pop_strata(&mut r, &resolver, &mut map)?;
                    r.skip_container()?;
                }
            }
            _ => {
                if let Some(Token::Open) = value {
                    r.skip_container()?;
                }
            }
        }
    }
    let playthrough_id = playthrough_id.context("no top-level playthrough_id in save")?;

    let conn = rusqlite::Connection::open(DB_PATH).with_context(|| format!("opening {DB_PATH}"))?;
    let campaign_id: i64 = conn
        .query_row(
            "SELECT campaign_id FROM dim_campaign WHERE playthrough_id = ?1",
            rusqlite::params![playthrough_id],
            |r| r.get(0),
        )
        .with_context(|| format!("campaign for playthrough {playthrough_id} not in {DB_PATH} (load it first)"))?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS dim_pop_type
            (campaign_id INTEGER NOT NULL, pop_type TEXT NOT NULL, strata TEXT,
             PRIMARY KEY (campaign_id, pop_type))",
    )?;
    {
        let mut ins = conn.prepare(
            "INSERT OR REPLACE INTO dim_pop_type (campaign_id, pop_type, strata) VALUES (?1, ?2, ?3)",
        )?;
        for (t, s) in &map {
            ins.execute(rusqlite::params![campaign_id, t, s])?;
            println!("  {t:<28} -> {s}");
        }
    }
    println!("dim_pop_type: {} pop types written for campaign {campaign_id} from {save}", map.len());
    Ok(())
}

/// Collect `pop_type -> strata` from `pops.database` (reader positioned inside it),
/// first-sighting-wins (strata is constant within a pop type).
fn collect_pop_strata<R: std::io::Read>(
    r: &mut TokenReader<R>,
    resolver: &impl TokenResolver,
    map: &mut std::collections::BTreeMap<String, String>,
) -> Result<()> {
    while let Some((_id, val)) = nav::next_entry(r, resolver)? {
        let nav::Val::Object = val else { continue };
        let mut pop_type: Option<String> = None;
        let mut strata: Option<String> = None;
        while let Some((k, v)) = nav::next_entry(r, resolver)? {
            match (k.as_str(), v) {
                ("type", nav::Val::Scalar(s, _)) => pop_type = Some(s),
                ("social_class", nav::Val::Object) => {
                    while let Some((ik, iv)) = nav::next_entry(r, resolver)? {
                        match (ik.as_str(), iv) {
                            ("social_class", nav::Val::Scalar(s, _)) => strata = Some(s),
                            (_, nav::Val::Object) => r.skip_container()?,
                            (_, nav::Val::Scalar(..)) => {}
                        }
                    }
                }
                (_, nav::Val::Object) => r.skip_container()?,
                (_, nav::Val::Scalar(..)) => {}
            }
        }
        if let (Some(t), Some(s)) = (pop_type, strata) {
            // Keep in sync with extract::EXCLUDED_POP_TYPES.
            if t == "peasants_irreplaceable" {
                continue;
            }
            map.entry(t).or_insert_with(|| normalize_strata(&s));
        }
    }
    Ok(())
}

const INPUT_DIR: &str = "input_saves";
const DB_PATH: &str = "analysis.db";

/// The result of parsing one save, sent from a parser thread to the writer.
enum Outcome {
    Loaded(Box<extract::SaveData>),
    Failed(String),
    Skipped,
}
struct Msg {
    name: String,
    hash: String,
    size: i64,
    mtime: i64,
    outcome: Outcome,
}

/// Milestone 3: parallel extract (rayon) + single-writer load (one SQLite
/// connection) with progress, fault isolation, and resume.
///
/// `count == None` loads all saves; `Some(n)` loads the first n.
///
/// POST-RELOAD MANUAL STEPS (data `load` does NOT fill):
///   * `dim_pop_type` — run `popstrata <a save from each campaign>` once per campaign
///     (it resolves the save's playthrough_id to a campaign). Gates the dashboard's
///     by-strata literacy/SoL/wealth charts. NB: input_saves folder names need not
///     match DB campaign ids — populate from a save of each *playthrough*.
///   * `tokens.json` — only when the GAME VERSION changes (not per reload): regenerate
///     via `python tokens/extract.py` + `gentokens` (see CLAUDE.md).
///   * `dim_goods` — currently never populated (market charts label goods `#<id>`);
///     no populate command exists yet.
fn load(count: Option<usize>) -> Result<()> {
    use rayon::prelude::*;

    let resolver = tokens::load(TOKENS_PATH)?;
    let mut database = db::Db::open(DB_PATH)?;
    // Per-campaign goods/loc are derived during load from this config (folder -> mod
    // dirs). Absent config just leaves goods unlabeled (charts show #<id>).
    match gamefiles::GamedataConfig::load(GAMEDATA_CONFIG)? {
        Some(cfg) => {
            println!("{GAMEDATA_CONFIG}: {} campaign(s) configured for goods derivation", cfg.campaigns.len());
            database.set_gamedata_config(Some(cfg));
        }
        None => eprintln!("note: no {GAMEDATA_CONFIG} found — goods will be unlabeled (#<id>)"),
    }
    let done = database.done_manifest()?;

    // Recursive discovery: any directory under input_saves/ that holds a
    // `gamestate` is a save; its identity is its path relative to input_saves/
    // (e.g. `run2/autosave_1`), so campaigns can live in sub-folders without
    // colliding on the resume key.
    let mut saves = discover_saves(std::path::Path::new(INPUT_DIR))
        .with_context(|| format!("scanning {INPUT_DIR}"))?;
    // Stable order: group by campaign sub-folder, autosaves numeric within each.
    saves.sort_by(|a, b| save_order(&a.1).cmp(&save_order(&b.1)));
    saves.truncate(count.unwrap_or(usize::MAX));
    let total = saves.len() as u64;
    println!("loading {total} saves into {DB_PATH} ({} already done)\n", done.len());

    // Cap parser concurrency so peak memory (each thread holds a ~160 MB file)
    // stays bounded regardless of core count.
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8);
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build()?;

    let bar = indicatif::ProgressBar::new(total);
    bar.set_style(
        indicatif::ProgressStyle::with_template(
            "{spinner} [{elapsed_precise}] {bar:40.cyan/blue} {pos}/{len} {msg}",
        )
        .unwrap(),
    );

    // Bounded channel applies backpressure: parsers can run at most a few saves
    // ahead of the writer.
    let (tx, rx) = crossbeam_channel::bounded::<Msg>(threads * 2);

    // Single writer owns the only write connection.
    let writer = std::thread::spawn(move || -> Result<(usize, usize, usize)> {
        let mut database = database;
        let (mut ok, mut failed, mut skipped) = (0usize, 0usize, 0usize);
        for msg in rx {
            match msg.outcome {
                Outcome::Loaded(sd) => {
                    database.write_save(&msg.name, &msg.hash, msg.size, msg.mtime, &sd)?;
                    ok += 1;
                }
                Outcome::Failed(err) => {
                    database.mark_failed(&msg.name, &msg.hash, &err)?;
                    failed += 1;
                }
                Outcome::Skipped => skipped += 1,
            }
        }
        database.finalize()?;
        Ok((ok, failed, skipped))
    });

    let t0 = Instant::now();
    pool.install(|| {
        saves.par_iter().for_each(|(dir, name)| {
            let msg = process_dir(dir, name, &resolver, &done);
            bar.set_message(name.clone());
            bar.inc(1);
            let _ = tx.send(msg);
        });
    });
    drop(tx); // close channel so the writer loop ends

    let (ok, failed, skipped) = writer.join().expect("writer thread panicked")?;
    bar.finish_and_clear();
    println!(
        "done in {:?}: {ok} loaded, {skipped} skipped, {failed} failed",
        t0.elapsed()
    );
    if failed > 0 {
        eprintln!("note: {failed} saves failed — see ingest_manifest.status='failed' for errors");
    }
    Ok(())
}

/// Stat, read, hash, and parse one save directory (runs on a parser thread).
///
/// Fast-resume: if the file's (size, mtime) match a prior 'done' entry, we skip
/// without reading the 160 MB payload. Otherwise we read, hash, and parse.
fn process_dir(
    dir: &std::path::Path,
    name: &str,
    resolver: &std::collections::HashMap<u16, String>,
    done: &std::collections::HashMap<String, (i64, i64)>,
) -> Msg {
    let gamestate = dir.join("gamestate");
    let (size, mtime) = match std::fs::metadata(&gamestate) {
        Ok(m) => (m.len() as i64, file_mtime_secs(&m)),
        Err(e) => {
            return Msg { name: name.into(), hash: String::new(), size: -1, mtime: -1, outcome: Outcome::Failed(format!("stat: {e}")) }
        }
    };
    if done.get(name) == Some(&(size, mtime)) {
        return Msg { name: name.into(), hash: String::new(), size, mtime, outcome: Outcome::Skipped };
    }

    let data = match std::fs::read(&gamestate) {
        Ok(d) => d,
        Err(e) => {
            return Msg { name: name.into(), hash: String::new(), size, mtime, outcome: Outcome::Failed(format!("read: {e}")) }
        }
    };
    let hash = blake3::hash(&data).to_hex().to_string();
    let outcome = match extract::extract(&data, resolver) {
        Ok(sd) => Outcome::Loaded(Box::new(sd)),
        Err(e) => Outcome::Failed(format!("{e:#}")),
    };
    Msg { name: name.into(), hash, size, mtime, outcome }
}

/// File modification time as unix seconds, or -1 if unavailable.
fn file_mtime_secs(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(-1)
}

/// Sort key: autosaves by ascending number, everything else after.
fn ordinal(name: &str) -> (u8, u64, String) {
    if let Some(rest) = name.strip_prefix("autosave_") {
        if let Ok(n) = rest.parse::<u64>() {
            return (0, n, String::new());
        }
    }
    (1, 0, name.to_string())
}

/// Sort key for a relative save path: group by sub-folder, then order the leaf
/// (autosave) numerically within each folder.
fn save_order(rel: &str) -> (String, (u8, u64, String)) {
    match rel.rsplit_once('/') {
        Some((parent, leaf)) => (parent.to_string(), ordinal(leaf)),
        None => (String::new(), ordinal(rel)),
    }
}

/// Recursively find every save under `root`: a directory containing a `gamestate`
/// file. Each is returned with its path relative to `root` (forward-slashed), which
/// is the `source_file` resume key. A directory holding a `gamestate` is treated as
/// a leaf (not recursed further).
fn discover_saves(root: &std::path::Path) -> Result<Vec<(std::path::PathBuf, String)>> {
    let mut out = Vec::new();
    collect_saves(root, root, &mut out)?;
    Ok(out)
}

fn collect_saves(
    root: &std::path::Path,
    dir: &std::path::Path,
    out: &mut Vec<(std::path::PathBuf, String)>,
) -> Result<()> {
    let rd = std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))?;
    for entry in rd {
        let path = entry?.path();
        if !path.is_dir() {
            continue;
        }
        if path.join("gamestate").exists() {
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            out.push((path, rel));
        } else {
            collect_saves(root, &path, out)?;
        }
    }
    Ok(())
}

/// Milestone 1: stream the top level and list keys + value shapes.
fn smoke(save: &str) -> Result<()> {
    let resolver = tokens::load(TOKENS_PATH)?;
    println!("loaded {} tokens", resolver.len());

    let data = std::fs::read(save).with_context(|| format!("reading {save}"))?;
    println!("read {save} ({:.1} MB)", data.len() as f64 / 1_048_576.0);

    let t1 = Instant::now();
    let mut reader = TokenReader::from_slice(&data);
    let mut keys: Vec<(String, &'static str, Option<String>)> = Vec::new();
    let mut unresolved = 0usize;

    while let Some(tok) = reader.next().context("lexing top-level key")? {
        let key = match tok {
            Token::Id(id) => resolver.resolve(id).map(str::to_string).unwrap_or_else(|| {
                unresolved += 1;
                format!("#{id} (0x{id:04x})")
            }),
            Token::Quoted(s) | Token::Unquoted(s) => s.to_string(),
            Token::Open => {
                reader.skip_container()?;
                continue;
            }
            _ => continue,
        };
        let value_tok = match reader.next()? {
            Some(Token::Equal) => reader.next()?,
            other => other,
        };
        let (shape, sample) = match value_tok {
            Some(Token::Open) => {
                reader.skip_container()?;
                ("object", None)
            }
            Some(Token::Quoted(s)) | Some(Token::Unquoted(s)) => ("string", Some(s.to_string())),
            Some(Token::I32(v)) if key == "date" => {
                let d = DateHour::from_binary(v)
                    .map(|d| format!("{v} (iso {}, year {})", d.iso_8601(), d.year()))
                    .unwrap_or_else(|| format!("{v} (undecodable)"));
                ("date", Some(d))
            }
            Some(Token::I32(v)) => ("i32", Some(v.to_string())),
            Some(Token::U32(v)) => ("u32", Some(v.to_string())),
            Some(Token::I64(v)) => ("i64", Some(v.to_string())),
            Some(Token::U64(v)) => ("u64", Some(v.to_string())),
            Some(Token::Bool(v)) => ("bool", Some(v.to_string())),
            Some(Token::F32(_)) => ("f32", None),
            Some(Token::F64(_)) => ("f64", None),
            Some(Token::Rgb(_)) => ("rgb", None),
            Some(Token::Id(id)) => (
                "token-ref",
                Some(resolver.resolve(id).map(str::to_string).unwrap_or_else(|| format!("#{id}"))),
            ),
            Some(Token::Lookup(i)) => ("lookup", Some(i.to_string())),
            Some(_) => ("?", None),
            None => break,
        };
        keys.push((key, shape, sample));
    }

    println!("\n{} top-level keys, {unresolved} unresolved, parsed in {:?}\n", keys.len(), t1.elapsed());
    for (k, shape, sample) in &keys {
        match sample {
            Some(v) => println!("  {k:<28} {shape:<10} = {v}"),
            None => println!("  {k:<28} {shape}"),
        }
    }
    Ok(())
}

/// Field discovery: stream-navigate into `country_manager.database` and dump the
/// immediate fields of the first substantial country object.
fn explore_country(save: &str) -> Result<()> {
    let resolver = tokens::load(TOKENS_PATH)?;
    let data = std::fs::read(save).with_context(|| format!("reading {save}"))?;
    println!("read {save} ({:.1} MB)", data.len() as f64 / 1_048_576.0);

    let t = Instant::now();
    let mut r = TokenReader::from_slice(&data);
    nav::enter(&mut r, &resolver, "country_manager")?;
    nav::enter(&mut r, &resolver, "database")?;

    // Sub-objects whose inner scalars hold the metrics we want for fact_country.
    const DESCEND: &[&str] = &["gdp", "prestige", "literacy", "avgsoltrend", "budget", "pop_statistics"];

    // Walk database entries (intKey = {country}); descend the first substantial one.
    while let Some((id, val)) = nav::next_entry(&mut r, &resolver)? {
        let nav::Val::Object = val else { continue };

        let mut lines: Vec<String> = Vec::new();
        while let Some((key, v)) = nav::next_entry(&mut r, &resolver)? {
            match v {
                nav::Val::Scalar(sample, ty) => lines.push(format!("  {key:<26} {ty:<8} = {sample}")),
                nav::Val::Object if DESCEND.contains(&key.as_str()) => {
                    lines.push(format!("  {key} {{"));
                    while let Some((sk, sv)) = nav::next_entry(&mut r, &resolver)? {
                        match sv {
                            nav::Val::Scalar(s, ty) => lines.push(format!("      {sk:<22} {ty:<8} = {s}")),
                            nav::Val::Object => {
                                r.skip_container()?;
                                lines.push(format!("      {sk:<22} object"));
                            }
                        }
                    }
                    lines.push("  }".into());
                }
                nav::Val::Object => {
                    r.skip_container()?;
                    lines.push(format!("  {key:<26} object"));
                }
            }
        }

        if lines.len() >= 10 {
            println!("first country id={id} ({:?}):\n", t.elapsed());
            for l in &lines {
                println!("{l}");
            }
            return Ok(());
        }
    }
    anyhow::bail!("no substantial country object found");
}

/// Probe the trend-channel structure of the first country's `gdp` so we know how
/// to compute the current value.
fn probe_gdp(save: &str) -> Result<()> {
    let resolver = tokens::load(TOKENS_PATH)?;
    let data = std::fs::read(save).with_context(|| format!("reading {save}"))?;
    let mut r = TokenReader::from_slice(&data);
    nav::enter(&mut r, &resolver, "country_manager")?;
    nav::enter(&mut r, &resolver, "database")?;

    loop {
        let Some((_, val)) = nav::next_entry(&mut r, &resolver)? else {
            anyhow::bail!("no country");
        };
        let nav::Val::Object = val else { continue };
        while let Some((key, v)) = nav::next_entry(&mut r, &resolver)? {
            match v {
                nav::Val::Object if key == "gdp" => {
                    while let Some((gk, gv)) = nav::next_entry(&mut r, &resolver)? {
                        match gv {
                            nav::Val::Scalar(s, ty) => println!("gdp.{gk:<14} {ty} = {s}"),
                            nav::Val::Object if gk == "channels" => {
                                if let Some((cid, cv)) = nav::next_entry(&mut r, &resolver)? {
                                    println!("gdp.channels first id = {cid}");
                                    if let nav::Val::Object = cv {
                                        while let Some((ck, cvv)) = nav::next_entry(&mut r, &resolver)? {
                                            match cvv {
                                                nav::Val::Scalar(s, ty) => {
                                                    println!("    channel.{ck:<10} {ty} = {s}")
                                                }
                                                nav::Val::Object => {
                                                    let last = nav::read_last_scalar(&mut r, &resolver)?;
                                                    println!("    channel.{ck:<10} container, last_scalar = {last:?}")
                                                }
                                            }
                                        }
                                    }
                                }
                                return Ok(());
                            }
                            nav::Val::Object => r.skip_container()?,
                        }
                    }
                }
                nav::Val::Object => r.skip_container()?,
                nav::Val::Scalar(..) => {}
            }
        }
    }
}
