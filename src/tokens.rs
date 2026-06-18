//! Loads the Victoria 3 binary token table (`tokens.json`) into a resolver.
//!
//! The file maps 16-bit token ids (as JSON string keys) to field names, e.g.
//! `{ "11": "id", "27": "name", ... }`. A `HashMap<u16, String>` already
//! implements [`jomini::binary::TokenResolver`], so we return one directly.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Context;

/// Parse `tokens.json` into a token resolver usable by `jomini`.
///
/// Unparseable keys (non-numeric / out of u16 range) are skipped rather than
/// failing the whole load — the table is partial by design.
pub fn load(path: impl AsRef<Path>) -> anyhow::Result<HashMap<u16, String>> {
    let path = path.as_ref();
    let bytes = std::fs::read(path)
        .with_context(|| format!("reading token table {}", path.display()))?;
    let raw: HashMap<String, String> =
        serde_json::from_slice(&bytes).with_context(|| "parsing tokens.json")?;

    let map: HashMap<u16, String> = raw
        .into_iter()
        .filter_map(|(k, v)| k.parse::<u16>().ok().map(|id| (id, v)))
        .collect();

    anyhow::ensure!(!map.is_empty(), "token table resolved to zero entries");
    Ok(map)
}
