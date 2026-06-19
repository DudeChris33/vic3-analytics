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
mod nav;
mod tokens;

use std::time::Instant;

use anyhow::{Context, Result};
use jomini::binary::{Token, TokenReader, TokenResolver};
use jomini::common::{DateHour, PdsDate};

const DEFAULT_SAVE: &str = "input_saves/autosave_1/gamestate";
const TOKENS_PATH: &str = "tokens.json";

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
        // `load [count]` — count omitted loads all saves.
        "load" => load(args.get(1).and_then(|s| s.parse::<usize>().ok())),
        "query" => db::Db::open(DB_PATH)?.verify(),
        // sql "<SELECT ...>"  run a read-only query against analysis.db (verification aid)
        "sql" => run_sql(args.get(1).map(String::as_str).unwrap_or("SELECT 1")),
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
    const MAX_BREADTH: usize = 30;
    let resolver = tokens::load(TOKENS_PATH)?;
    let data = std::fs::read(save).with_context(|| format!("reading {save}"))?;
    let mut r = TokenReader::from_slice(&data);
    for seg in path {
        nav::enter(&mut r, &resolver, seg)?;
    }
    println!("path: {}\n", path.join("."));

    while let Some((id, val)) = nav::next_entry(&mut r, &resolver)? {
        let nav::Val::Object = val else { continue };
        let mut out: Vec<String> = Vec::new();
        render_tree(&mut r, &resolver, 1, MAX_DEPTH, MAX_BREADTH, &mut out)?;
        // Count top-level (2-space-indented) fields to gauge substance.
        let top = out.iter().filter(|l| l.starts_with("  ") && !l.starts_with("    ")).count();
        if top >= 8 {
            println!("first substantial entry id={id}:");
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
fn load(count: Option<usize>) -> Result<()> {
    use rayon::prelude::*;

    let resolver = tokens::load(TOKENS_PATH)?;
    let database = db::Db::open(DB_PATH)?;
    let done = database.done_manifest()?;

    let mut dirs: Vec<std::path::PathBuf> = std::fs::read_dir(INPUT_DIR)
        .with_context(|| format!("reading {INPUT_DIR}"))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir() && p.join("gamestate").exists())
        .collect();
    dirs.sort_by_key(|p| ordinal(&p.file_name().unwrap_or_default().to_string_lossy()));
    dirs.truncate(count.unwrap_or(usize::MAX));
    let total = dirs.len() as u64;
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
                    database.write_save(&msg.name, &msg.hash, None, msg.size, msg.mtime, &sd)?;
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
        dirs.par_iter().for_each(|dir| {
            let name = dir.file_name().unwrap_or_default().to_string_lossy().to_string();
            let msg = process_dir(dir, &name, &resolver, &done);
            bar.set_message(name);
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
