# CLAUDE.md — victoria3-etl Agent Contract

## Start Every Thread Here
1. Read this file in full
2. Read `memory.md`
3. Read `prompts/_shared.md`
4. Choose your mode — read the corresponding file in `prompts/`
   - Exploring options before committing → `prompts/brainstorming.md`
   - Scoping new work → `prompts/planning.md`
   - Implementing approved work → `prompts/building.md`
   - Fixing a bug → `prompts/bug_fixer.md`
   - Improving structure without changing behavior → `prompts/refactoring.md`
5. Find the single file in `planning/requests/` or `planning/issues/` with `Status: in-progress` and read it

## Project Map
`victoria3-etl` is a single Rust binary that ETLs Victoria 3 binary autosaves (`input_saves/autosave_N/gamestate`, Jomini token format) into a SQLite analytics DB (`analysis.db`) and serves a dashboard. Flow: `extract.rs` streams each save via `jomini` + the `nav.rs` primitives into record structs → `db.rs` loads them in one transaction per save against `schema/schema.sql`. `main.rs` is the subcommand dispatcher (discovery tools + `load`/`query`/`dashboard`). `dashboard.rs` + `dashboard/index.html` are a `tiny_http` server with a JSON API and self-contained SVG charts. `tokens.json` (gitignored) maps binary token ids to field names.

## Non-Negotiable Rules
1. **Binary crate, no `lib.rs`.** Modules are declared with `mod` in `src/main.rs`; add new modules there.
2. **All parsing goes through `nav.rs`** (`enter`, `next_entry`, `skip_container`, `read_last_scalar`). Never hand-roll `TokenReader` loops. `next_entry` assumes `key = value`; for any container you don't descend, call `skip_container` — iterating an array as key/value will error.
3. **Decode floats only via `flavor::Vic3Flavor`** (f64 = i64/100000, f32 = raw IEEE). Never `f64::from_le_bytes` directly.
4. **Schema lives in `schema/schema.sql`**, applied idempotently via `include_str!` in `Db::open` (`CREATE … IF NOT EXISTS`). There are no migrations — changing a table's columns requires a fresh `analysis.db`.
5. **Single-writer DB.** Only the writer thread touches the write `Connection`; `rayon` parser threads only produce `SaveData` and send it over the channel. Never open a write connection off the writer thread.
6. **Country refs resolve via `ref_to_id`** (full handle AND low-24-bit index). Laws/military reference countries by index, not by `dim_country.country_id`.
7. **Errors are `anyhow::Result`; the per-save path never panics.** A bad save is recorded to `ingest_manifest` (status `failed`) and the run continues — no `unwrap()` on save data.
8. **Confirm field names by discovery before writing an extractor.** Use the `dump`/`distinct`/`scan`/`nfield`/`cfield`/`explore`/`gdp` subcommands against one save; the modded save (fantasy total-conversion) does not match historical Vic3.

## Layer Conventions

### Extraction (`src/extract.rs`, `src/nav.rs`)
One `extract_<entity>` fn per manager, iterating its `database` with `nav::next_entry`, aggregating into a `HashMap` then collecting into record structs (`CountryRecord`, `BuildingAgg`, …).
Example: `fn extract_buildings<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Vec<BuildingAgg>>`.
Forbidden: raw token loops; descending a container without knowing it's an object; holding a `Token` across the next `r.next()`.

### Loading (`src/db.rs`)
`Db::write_save` does **one transaction per save** with `prepare_cached` statements and in-memory dim caches (tag→id, building-code→id). Fact tables are `WITHOUT ROWID`, keyed `(snapshot_id, …)`.
Forbidden: a transaction per row; writing facts before their dimension rows exist; ad-hoc `ALTER TABLE` migrations.

### Orchestration / CLI (`src/main.rs`)
Dispatch on `args[0]`. `load` = rayon parse → bounded `crossbeam_channel` → single writer + `indicatif` progress + stat-based fast-resume. Keep logic in the layer modules; `main.rs` only wires.
Forbidden: business/SQL logic inline in `main.rs` beyond argument plumbing.

### Dashboard (`src/dashboard.rs`, `dashboard/index.html`)
`tiny_http` server, read-only connection, JSON endpoints. SQL aggregate expressions come from the `chart_metric` **whitelist** (a `MetricSpec` per metric), never from raw query strings. The HTML is dependency-free (hand-rolled SVG, no CDN).
The unified `/api/chart` endpoint returns `{ dates: [...], series: [{ tag, values: [...] }] }` — all series share the same pre-bucketed dates array. This shape supports line, stacked area, and stream charts without per-tag sequential requests. `MetricSpec.join` selects the country dimension: `Direct` (fact carries `country_id`), `ViaState` (per-state fact JOINed to `fact_state` on `(snapshot_id, state_id)`), or `World` (no country dimension → a single "World" series). An optional `(param, predicate)` filter scopes a metric by a sub-dimension (pop_type, ig_type, building_type, goods_id, strait/culture name); the predicate is whitelisted, only the value is bound.
Forbidden: interpolating request input into SQL except through the metric whitelist; adding external JS/CSS dependencies.

### State→Country Mapping
**Resolved (2026-06-18; key corrected 2026-06-22).** The owning country is **not** in `state_region_manager` (that holds only static geography: template/arable_land/traits/resources). It lives in **`states.database[*].country`** — the owned-state-instance DB, keyed by the same state id that `pops.location` / `building.state` use. (Pre-token-fix this DB was reached under the mislabelled key `timed_modifiers`; the regenerated `tokens.json` exposes its true key `states`.) It is extracted into **`fact_state(snapshot_id, state_id, country_id, …)`** (per-snapshot, since ownership changes over time). Per-country roll-ups of `fact_pop`/`fact_building` JOIN `fact_state` on `(snapshot_id, state_id)` — the dashboard calls this the `ViaState` join.

### Discovery subcommands
Confirm field names before writing an extractor (the modded save diverges from vanilla). `dump`/`scan`/`distinct`/`nfield`/`cfield`/`explore`/`gdp` inspect direct children only; **`tree <path...>`** recursively dumps the first substantial entry and **`find <needle> [topkey]`** reports the dotted path of every key matching a name (both use a raw-token walker that tolerates scalar/mixed arrays). `sql "<SELECT …>"` runs a read-only query against `analysis.db` for verification.

### Regenerating `tokens.json` (melt-alignment)
`tokens.json` is **derived, gitignored, and game-version-keyed** (one table per Vic3 version, e.g. 1.13.8 — works across mods, since the binary token table is the game's, not the mod's). Rebuild it from the SAME save exported two ways (a compressed `.v3` and a plaintext `.v3`, both in `tokens/`): `python tokens/extract.py` carves `_gamestate.bin` + `_text_body.txt`, then **`victoria3-etl gentokens [bin] [text] [out]`** walks both as parallel atom streams (`{`/`}`/`=`/scalar) and majority-votes `id→name` wherever the binary side is a token id and the text side is an identifier word. Depth-resync absorbs local export differences; validate by 0 unresolved top-level keys (`smoke`). Do **not** hand-edit `tokens.json` — regenerate it.

### Tests
**None exist yet.** The smoke loop is `cargo build --release` → `victoria3-etl load 3` → `victoria3-etl query`. If you add tests, use Rust's built-in `#[cfg(test)]` modules + `cargo test`.

## Agent Guardrails
- **Safe to generate wholesale:** new `schema.sql` tables, new `extract_<entity>` fns following the existing pattern, new dashboard endpoints/panels.
- **High-risk — read surrounding code first:** `nav.rs` (object-vs-array invariant), the multi-source military join in `extract.rs` (order-dependent), `flavor.rs` decoding.
- **Expensive operations:** `load` with no count reads ~34 GB (~80 s). Iterate with `load 3`. `analysis.db` is ~580 MB — query it via the binary, never Read it as a file. `input_saves/` is 216 × ~160 MB dirs — never `ls`/Read a `gamestate`; use a discovery subcommand on one save.
- **No test suite** — do not claim "tests pass"; state the smoke commands you actually ran.

## Pre-Edit Checklist
Before modifying any file:
- [ ] Read the file in full, not just the target function
- [ ] Confirmed no other module depends on the thing being changed
- [ ] Know what layer this belongs to
- [ ] Know how it's verified (smoke loop, or a test if one exists)

## Done Criteria
A task is closed only when:
- [ ] All changed code follows the conventions above
- [ ] Verified via the smoke loop (`cargo build --release` → `load 3` → `query`), or a test if one exists
- [ ] No new compiler warnings (`cargo build --release` is clean)
- [ ] `memory.md` updated if a decision was made
- [ ] If a new pattern was established, added above under Layer Conventions
- [ ] Request/issue file moved to `planning/done/`

> Files in `planning/done/` are closed. Do not read them unless explicitly investigating history.

<!-- Line count: 75/150 — trim before exceeding -->
