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
`victoria3-etl` is a single Rust binary that ETLs Victoria 3 binary autosaves (`input_saves/**/gamestate`, Jomini token format) into a SQLite analytics DB (`analysis.db`) and serves a dashboard. Flow: `extract.rs` streams each save via `jomini` + the `nav.rs` primitives into record structs → `db.rs` loads them in one transaction per save against `schema/schema.sql`. `main.rs` is the subcommand dispatcher (discovery tools + `load`/`query`/`dashboard`/`gamedata`). `dashboard.rs` + `dashboard/index.html` are a `tiny_http` server with a JSON API and self-contained SVG charts. `tokens.json` (gitignored) maps binary token ids to field names. `gamefiles.rs` parses the mod + base-game *text* files (not the save) to fill the localization/goods reference tables — see the `gamedata` layer note.

**Multi-campaign:** one DB can hold many playthroughs. Each save's intrinsic top-level `playthrough_id` (a UUID) is the campaign's identity → `dim_campaign`; every `snapshots` row carries `campaign_id`. `load` discovers saves **recursively** under `input_saves/` (any dir with a `gamestate`), keyed by `source_file` = path **relative** to `input_saves/` (forward-slashed, e.g. `run2/autosave_1`) — this keeps the stat-based resume key unique across campaign sub-folders without parsing. A save can be deleted after a successful ingest (it stays `done` in `ingest_manifest`; the folder walk just won't re-see it).

## Non-Negotiable Rules
1. **Binary crate, no `lib.rs`.** Modules are declared with `mod` in `src/main.rs`; add new modules there.
2. **All *binary-save* parsing goes through `nav.rs`** (`enter`, `next_entry`, `skip_container`, `read_last_scalar`). Never hand-roll `TokenReader` loops. `next_entry` assumes `key = value`; for any container you don't descend, call `skip_container` — iterating an array as key/value will error. (Parsing the game's *text* files — mod/base `common/**` + `localization/` — is a separate concern and lives in `gamefiles.rs`, NOT `nav.rs`, which is binary-only. See the `gamedata` layer note.)
3. **Decode floats only via `flavor::Vic3Flavor`** (f64 = i64/100000, f32 = raw IEEE). Never `f64::from_le_bytes` directly.
4. **Schema lives in `schema/schema.sql`**, applied idempotently via `include_str!` in `Db::open` (`CREATE … IF NOT EXISTS`). **Additive** schema growth is supported: new tables go in `schema.sql`; new columns on existing tables go in the `MIGRATIONS` list in `db.rs` as idempotent `ALTER TABLE … ADD COLUMN` (run after the schema, tolerant of "duplicate column name"). This lets new metrics be added to a DB whose saves are already deleted (old campaigns read NULL). **Destructive** changes (drop/rename/retype a column) are NOT migratable and still require a fresh `analysis.db`.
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
`Db::write_save` does **one transaction per save** with `prepare_cached` statements and in-memory dim caches (playthrough_id→campaign_id, tag→id, building-code→id). Each save resolves/creates its `dim_campaign` row (from the save's intrinsic `playthrough_id`) before the snapshot row, which carries `campaign_id`. New campaigns auto-name `"<last mod> #<n>"`. Fact tables are `WITHOUT ROWID`, keyed `(snapshot_id, …)`.
Forbidden: a transaction per row; writing facts before their dimension rows exist; **inline** ad-hoc `ALTER TABLE` (additive column changes go through the `MIGRATIONS` list, see rule #4).

### Orchestration / CLI (`src/main.rs`)
Dispatch on `args[0]`. `load` = rayon parse → bounded `crossbeam_channel` → single writer + `indicatif` progress + stat-based fast-resume. Keep logic in the layer modules; `main.rs` only wires.
Forbidden: business/SQL logic inline in `main.rs` beyond argument plumbing.

### Dashboard (`src/dashboard.rs`, `dashboard/index.html`)
`tiny_http` server (single-threaded — a single local user is the design point; it stalls under many simultaneous browser connections, a known limitation), read-only connection, JSON endpoints. The HTML is dependency-free (hand-rolled SVG, no CDN). **Three-pane "Explorer" UI (2026-06-26):** searchable grouped metric rail (left, built from `/api/metrics` `group`), chart canvas with a **line/stacked-area/bar** segmented toggle + hover crosshair/tooltip + legend-toggle (center), series multi-select + **saved views** (right). Live render (no button); full chart state (metric, members, country, freq, campaign, chart-type) is encoded in the **URL hash** for share/recall. Stacked/bar are offered only for **additive** metrics — `/api/metrics` exposes a derived `stackable` flag (true for `Cols` breakdowns and plain `SUM`/`COUNT` exprs with no `/`; false for ratios like GDP-per-capita and `GrowthPct`). **Saved views persist in a sidecar JSON file `<db>.views.json`, NOT the read-only DB** (preserves the read-only/single-writer rule); `handle()` is method+body-aware to serve `GET/POST/DELETE /api/views` ({id,name,metric,members,country,freq,campaign,chart}). Missing campaign/country in a foreign-DB link falls back to defaults.
**The one abstraction is a metric's breakdown `Dim`.** Every chartable metric in the `catalog()` whitelist declares exactly one dimension it splits into series by — `World` (single line), `Country`, `PopType`, `BuildingType`, `Goods`, or `Culture`. A chart is "one metric, one series per selected member of its dim", so country and non-country data are charted identically (5 goods = 5 lines, same as 5 countries). Each `Dim` owns its own SQL in one place: `key_expr()` (the series key over fact alias `f`/dim alias `d`), `join()` (empty when the key is a column of `f`), and `members_sql()` (lists `(key,label)` members, one `?` = campaign).
**Endpoints:** `/api/metrics` (the `catalog()` → `{id,label,group,dim}`, single source of truth — the frontend builds its dropdown from this, never hardcodes the list), `/api/members?dim=&campaign=` (selectable members for a dim), `/api/campaigns` (single-select picker), `/api/chart?metric=&members=&freq=&campaign=` → `{ metric, dim, dates, series:[{key,label,values}] }` (all series share the pre-bucketed `dates` array, null where a member has no value). `catalog()` is a `static` of `Metric{ id,label,group,dim,table,expr }`; `expr` is the only source of aggregate SQL.
**Scope (deliberate simplifications):** single-campaign (a `campaign` param, default `MIN(campaign_id)`). The **one** multi-campaign feature is an opt-in **compare-campaigns overlay for single-line metrics only** (`series_src()=="single"`, i.e. `Global`+`None`): `/api/chart?compare=campaigns&campaigns=<ids>` runs `campaign_compare_chart` (a `rep` spanning the chosen campaigns, one series per campaign, aligned on shared calendar-date buckets). The frontend shows a "Compare" checkbox only for those metrics and reuses the members/legend/Top-N machinery by treating campaigns as the series. Multi-series metrics have **no** overlay. A metric's **`scope`** is `Global` (world aggregate), `National` (one country, `country` param, via `fact_state`), or **`Market`** (one economic market, `market` param — rolls up `fact_state → fact_country.market_id`; the market picker lists markets labeled by their largest-economy member, since the stored `market_capital` ref resolves inconsistently; note the save has only a single **world** goods price, no per-market local price). A metric may also carry an optional **`join`** string (via the `mj(...)` catalog helper), appended in `keyed_chart`, so its `expr` can reference an extra table — e.g. the production-value-at-**market-price** metrics join `fact_market_price mp` to weight `output` by `mp.price`. Pop/building metrics aggregate **world-wide by sub-category** (the `Dim` is `PopType`/`BuildingType`) — there is **no per-country `ViaState` rollup** in the dashboard anymore; if per-country pop/building is needed, add it as a new dim/metric. The `catalog()` ships a representative set across all six dims; adding a country scalar is one `m(...)` line.
Forbidden: interpolating request input into SQL (member keys/campaign/freq are bound, the metric is whitelisted via `catalog()`, the dim's SQL is whitelisted via the `Dim` methods); adding external JS/CSS dependencies; reintroducing the old `MetricSpec`/`Join` (`Direct`/`ViaState`/`World`) model, or extending the multi-campaign overlay **beyond** the single-line compare feature (e.g. overlaying multi-series metrics across campaigns), without flagging it.

### State→Country Mapping
**Resolved (2026-06-18; key corrected 2026-06-22).** The owning country is **not** in `state_region_manager` (that holds only static geography: template/arable_land/traits/resources). It lives in **`states.database[*].country`** — the owned-state-instance DB, keyed by the same state id that `pops.location` / `building.state` use. (Pre-token-fix this DB was reached under the mislabelled key `timed_modifiers`; the regenerated `tokens.json` exposes its true key `states`.) It is extracted into **`fact_state(snapshot_id, state_id, country_id, …)`** (per-snapshot, since ownership changes over time). Per-country roll-ups of `fact_pop`/`fact_building` JOIN `fact_state` on `(snapshot_id, state_id)`. (The 2026-06-24 dashboard rebuild dropped its `ViaState` join — it aggregates pop/building world-wide by sub-category instead — but the `fact_state` map itself is still the way to roll those per-state facts up to a country.)

### Discovery subcommands
Confirm field names before writing an extractor (the modded save diverges from vanilla). `dump`/`scan`/`distinct`/`nfield`/`cfield`/`explore`/`gdp` inspect direct children only; **`tree <path...>`** recursively dumps the first substantial entry and **`find <needle> [topkey]`** reports the dotted path of every key matching a name (both use a raw-token walker that tolerates scalar/mixed arrays). `sql "<SELECT …>"` runs a read-only query against `analysis.db` for verification.

### Game-file reference data (`gamedata`, `src/gamefiles.rs`)
The save stores only raw codes/indices; human names + static defs live in the **game files**, not the save (the save carries goods *codes* in `traded_goods` but NOT in channel-index order, so the index→code map still needs the mod's goods load order). `gamefiles.rs` parses the mod + base-game *text* files (NOT `nav.rs`) via `parse_localization` (the `l_english:` `key:N "Text"` files, later roots override earlier, ~15-line parser — no YAML dep) and `parse_goods` (a brace-depth scanner over `common/goods/*.txt` in **load order**; the goods channel index is first-seen order, and the Paradox **`REPLACE:` directive keeps a good's slot** — honoring it aligns 53 base + 15 RoE = 68 = indices 0–67). **CAMPAIGN-SCOPED, derived during `load`:** `dim_goods(campaign_id, goods_id → code/name/category/base_price)` and `dim_loc(campaign_id, key → name)` are populated **per campaign as it first enters the DB** — because different campaigns' mod sets order/define goods differently. A config **`gamedata.json`** (`{ base_dir, campaigns: { "<folder>": ["<mod dir>", …] } }`, keyed by the top-level `input_saves/` folder = `dim_campaign.name`) maps each campaign to its mod dirs (load order); `load` reads it (`GamedataConfig`), and `write_save` parses that campaign's goods/loc once when it creates the campaign (`write_campaign_reference`/`insert_reference`, non-fatal on a bad mod dir). The **`gamedata`** subcommand (no args) re-applies `gamedata.json` to campaigns already in the DB (`apply_gamedata_config`) to refresh labels without a reload. `base_price` (goods `cost`) feeds the production-value metrics (× each building's `output_goods` in `fact_building_output`). The dashboard localizes the metric rail (`/api/members`) and legend (`/api/chart`) via `labels_for`/`loc_names`/`goods_names`/`company_names`, **all scoped to the chart's campaign** (`… WHERE campaign_id = ?`), falling back to the raw code. Unit tests live in `gamefiles.rs` (`#[cfg(test)]`).

### Regenerating `tokens.json` (melt-alignment)
`tokens.json` is **derived, gitignored, and game-version-keyed** (one table per Vic3 version, e.g. 1.13.8 — works across mods, since the binary token table is the game's, not the mod's). Rebuild it from the SAME save exported two ways (a compressed `.v3` and a plaintext `.v3`, both in `tokens/`): `python tokens/extract.py` carves `_gamestate.bin` + `_text_body.txt`, then **`victoria3-etl gentokens [bin] [text] [out]`** walks both as parallel atom streams (`{`/`}`/`=`/scalar) and majority-votes `id→name` wherever the binary side is a token id and the text side is an identifier word. Depth-resync absorbs local export differences; validate by 0 unresolved top-level keys (`smoke`). Do **not** hand-edit `tokens.json` — regenerate it.

### Tests
The only unit tests so far are the `gamefiles.rs` parsers (`cargo test`; loc-line + goods-order/`REPLACE:` cases). Everything else is verified by the smoke loop: `cargo build --release` → `victoria3-etl load 3` → `victoria3-etl query` (and, for reference data, `gamedata <mod> <base>` → `sql` spot-checks). Use Rust's built-in `#[cfg(test)]` modules + `cargo test` for new tests.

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
