# victoria3-etl — Working Memory

_Hygiene: max 5 bullets per section. Outcomes over narrative. Archive when resolved._

## Current Focus
- **DASHBOARD EXPLORER UI DONE (2026-06-26).** Three-pane redesign (Option B from brainstorm):
  searchable grouped metric rail | chart canvas | series + saved views. Replaces the single-chart
  "Graph Builder". Adds **line/stacked-area/bar** toggle (frontend-only, reuses `/api/chart`
  payload; stacked/bar gated to additive metrics via new `stackable` flag on `/api/metrics` =
  `Cols` OR `SUM`/`COUNT` expr w/o `/`), **hover crosshair+tooltip**, legend-toggle, live render
  (no button), **URL-hash deep-link** of full state, and **saved views in a sidecar JSON file
  `<db>.views.json`** (NOT the read-only DB) via new `GET/POST/DELETE /api/views` (`handle()` made
  method+body-aware). All verified live via preview eval. **Decision:** found `tiny_http` server is
  single-threaded and stalls under many parallel browser connections; attempted an 8-worker fix but
  it didn't reliably solve it on Windows and was out of scope → reverted, kept single-threaded
  (fine for the single-user-localhost design point), logged as a Watch-List limitation.
  See planning/done/dashboard_explorer_ui.md.
- **CHARTS = wanted_charts.md, IN PROGRESS (2026-06-24).** New spec: catalog == the charts in
  `chris_testing/wanted_charts.md`; remove all others. Data IS in saves → missing data = fix the
  extractor. Approved: everything in one go; omit bucket-D charts until extracted. **Step 1 DONE**
  (dashboard engine rewrite, 48 charts, no reload): model is `Metric{scope,brk,table,expr,xform}`
  — scope Global(world aggregate)/National(per-country); brk None/PopType/Religion/Goods/Cols(strata,
  employment); xform Flat/GrowthPct. National+brk charts ONE country (country param, fact_state
  rollup). **Representative-snapshot bucketing** (latest snapshot per bucket) fixes old cross-snapshot
  SUM inflation. Endpoints: /api/metrics (scope/src/needs_country/cols), /api/members?src=, /api/chart.
  Verified live. **Step 2a DONE (extraction batch + full reload, 57 charts):** legitimacy →
  fact_country.legitimacy (MIGRATIONS, from country.counters.legitimacy); active_wars →
  snapshots.active_wars (count war_manager dead=false); dim_culture(culture_id→code from
  cultures.database) → Brk::Culture (fact_pop JOIN dim_culture). Wired n_legitimacy, g_active_wars,
  {g,n}_{pop,lit,sol}_culture, g_casualties_culture. Full reload OK (928 loaded, 2 known-fail,
  ~16min). **Step 2b TODO (one more ~16min reload):** IG support & political_movement support
  (per-pop arrays in pops.database → new fact tables + label maps), per-company profit/buildings
  (companies.database), market buy/sell orders + price-diff-from-base, by-strata literacy/SoL
  (needs pop_type→strata map). veil_damage NOT in saves → omitted. See planning/requests/wanted_charts.md.
- **DASHBOARD REBUILT FROM SCRATCH (2026-06-24).** Both `dashboard.rs` + `index.html`
  rewritten; line chart ONLY. One abstraction: a metric's breakdown `Dim`
  (World/Country/PopType/BuildingType/Goods/Culture) — a chart is "one metric, one series
  per selected member of its dim", so non-country data (goods, pop types, cultures, world
  globals) is first-class, charted exactly like countries. Endpoints: `/api/metrics`
  (`catalog()` is the single source of truth — frontend no longer hardcodes the list),
  `/api/members?dim=&campaign=`, `/api/campaigns`, `/api/chart` → `{metric,dim,dates,
  series:[{key,label,values}]}`. Each `Dim` owns its SQL (`key_expr`/`join`/`members_sql`).
  Dropped: multi-campaign overlay (now single `campaign` param, default MIN), stat cards,
  stacked/stream/scatter, the old `MetricSpec`/`Join` Direct/ViaState/World model. Pop/
  building aggregate world-wide by sub-category (NO ViaState rollup). `catalog()` ships a
  representative 24-metric set across all six dims; adding a country scalar = one `m(...)`
  line. Verified live via preview eval: country gdp (8 lines), goods ("goods #N" labels),
  world (single "World" line), no console errors; smoke build clean. See CLAUDE.md Dashboard.
- **MULTI-CAMPAIGN SUPPORT DONE (2026-06-24).** One `analysis.db` now holds many playthroughs.
  Campaign identity = the save's intrinsic top-level `playthrough_id` UUID → `dim_campaign`
  (auto-named `"<last mod> #<n>"`); every `snapshots` row carries `campaign_id`. `load` discovers
  saves **recursively** under `input_saves/`, keyed by `source_file` = path **relative** to
  `input_saves/` (forward-slashed) so the stat-based resume key stays unique across campaign
  sub-folders. Saves can be **deleted after ingest** (manifest, not the file, records `done`).
  Required a one-time fresh DB rebuild (schema added `campaign_id`); old DB at
  `analysis.db.old_schema_bak`. Rebuild verified: 931 done / 2 failed, 1 campaign, 1178–1258.
- **tokens.json REGENERATED & VALIDATED (2026-06-22).** The old hand-derived table was
  systematically mis-labelled in the pop_statistics/headline region. Replaced via melt-alignment:
  `victoria3-etl gentokens` aligns the SAME save in binary (`tokens/_gamestate.bin`) vs plaintext
  (`tokens/_text_body.txt`) atom-by-atom and majority-votes id→name. 1241 entries (was 913);
  0 unresolved top-level keys on both this save AND input_saves/autosave_1; all 11 previously-known
  corrupt ids now correct (21870=infamy, 22335=population_radicals, …). Pipeline:
  `python tokens/extract.py` (carve the two `.v3` saves) → `gentokens`. Token table is game-version
  (1.13.8) keyed, so it serves every input save regardless of mod.
- `curated_field_extractions.md` (Phase 3) DONE & in planning/done/. Full regen complete
  (930 snapshots, 1178–1258). Fixing tokens required 2 extract.rs corrections (see Key Decisions):
  dispatcher keys `timed_modifiers`→`states`, `religion`→`cultures`; population=Σstrata,
  avg_sol from `avgsoltrend` (was the ~10 625 aggregate; now correct, dataset avg 9.8). Residual:
  battle `power_ratio` NULL (`initial_power_ratio` not in token table); 2 saves unparseable.
- `new_field_extractions.md` DONE (all 22 groups + dashboard wiring; full analysis.db regen).

## Discovery findings (autosave_1, Realms-of-Exether mod)
_Source-of-truth corrections; full details now in CLAUDE.md (State→Country) + Watch List._
- State→country = `states.database[*].country` (NOT state_region_manager, which is static geography). `country_rankings` is a flat array, not a `database`. Per-culture fervor/casualties = `cultures.database`. pops/buildings carry no country ref. NOTE: pre-token-fix these were reached under the MISLABELLED keys `timed_modifiers`/`religion`; the correct token table exposes their true keys `states`/`cultures` (dispatcher arms updated 2026-06-22).
- New raw-token discovery subcommands in main.rs: `tree <path...>`, `find <needle> [topkey]`, `sql "<query>"`. Use them to inspect nested structure / verify loaded columns.

## Key Decisions
_Non-obvious choices made — why, not just what._
- Multi-campaign: CLAUDE.md rule #4 relaxed to allow **additive** migrations (`ALTER TABLE ADD
  COLUMN` via the `MIGRATIONS` list in db.rs, run idempotently in `Db::open`) so new metrics can
  be added to a DB whose campaigns' saves are already deleted (old campaigns read NULL).
  Destructive column changes still need a fresh DB. `source_file`-relative-path chosen over
  re-keying the manifest by `campaign_id` because resume skips pre-parse (can't see playthrough_id).
- New-field-extractions: state→country modeled as per-snapshot `fact_state.country_id` (no static dim table); `fact_country` rewritten from scratch with full column set incl. populating the 3 previously-NULL cols; dashboard wiring (MetricSpec join modes Direct/ViaState/World) in scope.

## Key Decisions
_Non-obvious choices made — why, not just what._
- Graph builder `/api/chart`: single `MetricSpec` whitelist (table+col+agg+per_country) replaces the two `*_col` fns; per-metric MAX (stocks/levels) vs AVG (rates/ratios) within freq buckets. Backend pivots the N×T matrix (dates = distinct bucket keys, null-filled) so line/stacked/stream share one payload.
- Phase-2 metrics (pop/building/IG/market/strait) ship in the y-axis dropdown but `/api/chart` returns an informative error — they have no per-country dimension yet.

## Watch List
_Fragile areas, known debt, things to tread carefully._
- **Dashboard `tiny_http` server is single-threaded** — verified to stall under many simultaneous
  connections on Windows (12 parallel `curl` → 0/12; sequential always fine). OK for one local
  user (the design point), but if it ever needs to serve concurrent clients, an 8-worker `Arc<Server>`
  pool did NOT fix it (each worker still timed out) — needs deeper investigation, not a quick swap.
- `fact_country.state_count`/`.industry_ratio`/`.mil_strength` now POPULATED (state_count from fact_state count; industry_ratio = salaried/(salaried+subsist); mil_strength = army_power+navy_power).
- `dim_goods` still unpopulated → market metrics keyed by raw `goods_id`; `/api/filters` goods_codes lists numeric ids from fact_market_price.
- `extract()` now scans to EOF (early-break removed) — every NEW top-level manager just needs its own match arm; no break condition to update. This is the deliberate fix for the "manager dropped before break" footgun.
- Duplicate keys are pervasive in this mod (staffing, pop_statistics workforce, building income/profit): `read_object_scalars` is last-wins. staffing/throughput hold raw mod values, not 0–1.
- Adaptations where request/mod diverged: G10 building fields (profit_after_investments/income_taxes/dividends, not salary_rate/goods_sales/cash_reserves); G18 famine deaths/births = unresolved tokens → NULL; G20 strait owner absent, toll = raw token id; G19 power_bloc member_count/mandate absent; G15 active_war_count/battle_count too nested → NULL; G22 "cultures" = religion.database fervor/casualties.

## In Progress
_Pointer only — do not duplicate planning/:_
- None.

## Archive
