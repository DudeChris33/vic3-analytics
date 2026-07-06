//! Streaming navigation over a Victoria 3 binary token stream.
//!
//! jomini's serde deserializer is ideal for *known* typed fields, but its binary
//! `deserialize_any` cannot materialize arbitrary nested structure (it yields an
//! `__internal_identifier_ignore` sentinel). For exploration and selective
//! descent we drive the low-level [`TokenReader`] directly, keeping peak memory
//! tiny: we only ever hold one object's worth of fields.

use std::io::Read;

use anyhow::{bail, Context, Result};
use jomini::binary::{BinaryFlavor, Token, TokenReader, TokenResolver};

use crate::flavor::Vic3Flavor;

/// The value side of a `key = value` pair, with the reader already past the `=`.
pub enum Val {
    /// A scalar value: (rendered sample, type tag).
    Scalar(String, &'static str),
    /// A container `{...}`. The reader is positioned *inside* it (just after the
    /// opening brace); the caller must either descend or `skip_container`.
    Object,
}

/// Render a token used as a key into an owned string.
fn key_str<R>(tok: Token, res: &R) -> String
where
    R: TokenResolver,
{
    match tok {
        Token::Id(id) => res.resolve(id).map(str::to_string).unwrap_or_else(|| format!("#{id}")),
        Token::Quoted(s) | Token::Unquoted(s) => s.to_string(),
        Token::U32(v) => v.to_string(),
        Token::I32(v) => v.to_string(),
        Token::U64(v) => v.to_string(),
        Token::I64(v) => v.to_string(),
        other => format!("<{other:?}>"),
    }
}

/// Read the next `key = value` entry of the current object.
///
/// Returns `None` when the object's closing brace is reached. On `Val::Object`
/// the reader is left positioned inside the value container.
pub fn next_entry<RES, R>(
    r: &mut TokenReader<R>,
    res: &RES,
) -> Result<Option<(String, Val)>>
where
    RES: TokenResolver,
    R: Read,
{
    let key = match r.next()? {
        None | Some(Token::Close) => return Ok(None),
        Some(tok) => key_str(tok, res),
    };

    match r.next()? {
        Some(Token::Equal) => {}
        // Some manager containers are arrays of scalars; we don't parse those
        // field-wise, so treat a missing `=` as a hard signal to the caller.
        other => bail!("expected '=' after key '{key}', got {other:?}"),
    }

    let val = match r.next()?.context("expected value after '='")? {
        Token::Open => Val::Object,
        Token::Quoted(s) | Token::Unquoted(s) => Val::Scalar(s.to_string(), "string"),
        Token::I32(v) => Val::Scalar(v.to_string(), "i32"),
        Token::U32(v) => Val::Scalar(v.to_string(), "u32"),
        Token::I64(v) => Val::Scalar(v.to_string(), "i64"),
        Token::U64(v) => Val::Scalar(v.to_string(), "u64"),
        Token::Bool(b) => Val::Scalar(b.to_string(), "bool"),
        Token::F32(d) => Val::Scalar(format!("{:.5}", Vic3Flavor.visit_f32(d)), "f32"),
        Token::F64(d) => Val::Scalar(format!("{:.5}", Vic3Flavor.visit_f64(d)), "f64"),
        Token::Id(id) => {
            Val::Scalar(res.resolve(id).map(str::to_string).unwrap_or_else(|| format!("#{id}")), "ref")
        }
        Token::Rgb(_) => Val::Scalar("<rgb>".into(), "rgb"),
        Token::Lookup(i) => Val::Scalar(i.to_string(), "lookup"),
        Token::Equal | Token::Close => bail!("unexpected token as value for '{key}'"),
    };
    Ok(Some((key, val)))
}

/// Read a container of scalars (the reader is positioned just inside it) and
/// return the *last* scalar value as f64, consuming through the matching close.
/// Nested containers are skipped. Suitable for a trend channel's `values` ring
/// buffer where the most-recent sample is the last appended element.
pub fn read_last_scalar<RES, R>(r: &mut TokenReader<R>, _res: &RES) -> Result<Option<f64>>
where
    RES: TokenResolver,
    R: Read,
{
    let mut depth = 0usize;
    let mut last: Option<f64> = None;
    loop {
        let tok = r.next()?.context("unterminated container")?;
        match tok {
            Token::Open => depth += 1,
            Token::Close => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            _ if depth > 0 => {}
            Token::F64(d) => last = Some(Vic3Flavor.visit_f64(d)),
            Token::F32(d) => last = Some(Vic3Flavor.visit_f32(d) as f64),
            Token::I32(v) => last = Some(v as f64),
            Token::I64(v) => last = Some(v as f64),
            Token::U32(v) => last = Some(v as f64),
            Token::U64(v) => last = Some(v as f64),
            _ => {}
        }
    }
    Ok(last)
}

/// Read a container of scalars (reader positioned just inside it) and return the
/// SUM of all top-level numeric scalars, consuming through the matching close.
/// Nested containers are skipped. Suitable for budget `weekly_income`/`weekly_expenses`
/// which are flat `{ v v v ... }` arrays.
pub fn read_scalar_sum<RES, R>(r: &mut TokenReader<R>, _res: &RES) -> Result<f64>
where
    RES: TokenResolver,
    R: Read,
{
    let mut depth = 0usize;
    let mut sum = 0.0f64;
    loop {
        let tok = r.next()?.context("unterminated container")?;
        match tok {
            Token::Open => depth += 1,
            Token::Close => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            _ if depth > 0 => {}
            Token::F64(d) => sum += Vic3Flavor.visit_f64(d),
            Token::F32(d) => sum += Vic3Flavor.visit_f32(d) as f64,
            Token::I32(v) => sum += v as f64,
            Token::I64(v) => sum += v as f64,
            Token::U32(v) => sum += v as f64,
            Token::U64(v) => sum += v as f64,
            _ => {}
        }
    }
    Ok(sum)
}

/// Read a Vic3 trend object (positioned inside it) and return each channel's most
/// recent value, keyed by the channel id (e.g. goods_id for market prices). Unlike
/// `read_trend_current` (in extract.rs) this keeps channels separate instead of
/// summing them. Consumes through the trend object's close.
pub fn read_trend_by_channel<RES, R>(
    r: &mut TokenReader<R>,
    res: &RES,
) -> Result<std::collections::HashMap<i64, f64>>
where
    RES: TokenResolver,
    R: Read,
{
    let mut out = std::collections::HashMap::new();
    while let Some((key, val)) = next_entry(r, res)? {
        match (key.as_str(), val) {
            ("channels", Val::Object) => {
                while let Some((cid, cv)) = next_entry(r, res)? {
                    let Val::Object = cv else { continue };
                    let channel_id: i64 = cid.parse().unwrap_or(-1);
                    let mut last: Option<f64> = None;
                    while let Some((ck, cvv)) = next_entry(r, res)? {
                        match (ck.as_str(), cvv) {
                            ("values", Val::Object) => last = read_last_scalar(r, res)?,
                            (_, Val::Object) => r.skip_container()?,
                            (_, Val::Scalar(..)) => {}
                        }
                    }
                    if let Some(v) = last {
                        out.insert(channel_id, v);
                    }
                }
            }
            (_, Val::Object) => r.skip_container()?,
            (_, Val::Scalar(..)) => {}
        }
    }
    Ok(out)
}

/// Read an array of scalar strings (reader positioned just inside it) such as
/// `meta_data.mods = { "More Autosaves" "Realms of Exether" }`, returning each
/// top-level quoted/unquoted token and consuming through the matching close.
/// Nested containers are skipped. Such arrays have no `=`, so `next_entry` would
/// error on them — this is the scalar-array reader for that case.
pub fn read_string_array<RES, R>(r: &mut TokenReader<R>, _res: &RES) -> Result<Vec<String>>
where
    RES: TokenResolver,
    R: Read,
{
    let mut depth = 0usize;
    let mut out = Vec::new();
    loop {
        let tok = r.next()?.context("unterminated array")?;
        match tok {
            Token::Open => depth += 1,
            Token::Close => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            Token::Quoted(s) | Token::Unquoted(s) if depth == 0 => out.push(s.to_string()),
            _ => {}
        }
    }
    Ok(out)
}

/// Read a mixed `{ <bare> index = frac index = frac … }` container (positioned
/// just inside it) into `out` as `(index, value)` pairs, consuming through the
/// matching close. This is the shape of a pop's `interest_group_support_array`
/// (a leading bare capacity scalar, then `igIndex = supportFraction`) and
/// `political_movement_support` (`movementId = fraction`, no leading bare scalar).
/// `next_entry` cannot parse these — a bare scalar with no `=` makes it bail — so
/// this is the tolerant reader for that case. Bare scalars (no following `=`) are
/// ignored; an unexpected object value is skipped. `out` is NOT cleared (the
/// caller reuses a scratch buffer).
pub fn read_index_frac_map<RES, R>(
    r: &mut TokenReader<R>,
    _res: &RES,
    out: &mut Vec<(i64, f64)>,
) -> Result<()>
where
    RES: TokenResolver,
    R: Read,
{
    let mut depth = 0usize;
    let mut pending: Option<i64> = None; // last scalar seen — a candidate key
    loop {
        let tok = r.next()?.context("unterminated index/frac map")?;
        match tok {
            Token::Open => depth += 1,
            Token::Close => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            _ if depth > 0 => {}
            Token::Equal => {
                // The previous scalar is a key; the next token is its numeric value.
                if let Some(k) = pending.take() {
                    match r.next()?.context("expected value after '='")? {
                        Token::F32(d) => out.push((k, Vic3Flavor.visit_f32(d) as f64)),
                        Token::F64(d) => out.push((k, Vic3Flavor.visit_f64(d))),
                        Token::I32(v) => out.push((k, v as f64)),
                        Token::I64(v) => out.push((k, v as f64)),
                        Token::U32(v) => out.push((k, v as f64)),
                        Token::U64(v) => out.push((k, v as f64)),
                        // Unexpected object value — skip it whole.
                        Token::Open => {
                            let mut d2 = 1usize;
                            while d2 > 0 {
                                match r.next()?.context("unterminated value object")? {
                                    Token::Open => d2 += 1,
                                    Token::Close => d2 -= 1,
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            Token::I32(v) => pending = Some(v as i64),
            Token::I64(v) => pending = Some(v),
            Token::U32(v) => pending = Some(v as i64),
            Token::U64(v) => pending = Some(v as i64),
            Token::Id(id) => pending = Some(id as i64),
            _ => pending = None, // a bare float / other token is not a key
        }
    }
    Ok(())
}

/// Count the top-level elements of a scalar array (reader positioned just inside
/// it), consuming through the matching close. Nested containers count as one
/// element each. Suitable for `regional_hqs { - id - id … }`.
pub fn count_array_len<RES, R>(r: &mut TokenReader<R>, _res: &RES) -> Result<i64>
where
    RES: TokenResolver,
    R: Read,
{
    let mut depth = 0usize;
    let mut n = 0i64;
    loop {
        let tok = r.next()?.context("unterminated array")?;
        match tok {
            Token::Open => {
                if depth == 0 {
                    n += 1;
                }
                depth += 1;
            }
            Token::Close => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            Token::Equal => {} // shouldn't appear in a scalar array
            _ if depth == 0 => n += 1,
            _ => {}
        }
    }
    Ok(n)
}

/// Within the current object, advance into the field named `target`, leaving the
/// reader positioned inside that field's container. Skips preceding fields.
pub fn enter<RES, R>(r: &mut TokenReader<R>, res: &RES, target: &str) -> Result<()>
where
    RES: TokenResolver,
    R: Read,
{
    while let Some((key, val)) = next_entry(r, res)? {
        match val {
            Val::Object if key == target => return Ok(()),
            Val::Object => r.skip_container()?,
            Val::Scalar(..) => {}
        }
    }
    bail!("field '{target}' not found in object")
}
