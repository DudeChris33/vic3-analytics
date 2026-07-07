# victoria3-etl — Working Memory

_Hygiene: max 5 bullets per section. Outcomes over narrative. Archive when resolved._

## Current Focus
- **PER-CAMPAIGN GOODS, DERIVED DURING LOAD (2026-07-06).** `dim_goods`/`dim_loc` are now
  **campaign-scoped** (PK gains `campaign_id`) and derived **per campaign as it enters the DB**,
  because different campaigns' mod sets order/define goods differently (a save lists ~20+ mods; the
  save has goods *codes* in `traded_goods` but NOT in channel-index order, so index→code still needs
  the mod's goods load order). New config **`gamedata.json`** `{ base_dir, campaigns: { "<folder>":
  ["<mod dir>"…] } }` (keyed by top-level input_saves folder = `dim_campaign.name`) maps each campaign
  to its mod dirs. `load` reads it (`GamedataConfig` on `Db`); `write_save`'s new-campaign branch calls
  `write_campaign_reference`→`insert_reference` once per campaign (non-fatal on bad mod dir). `gamefiles`
  generalized to a list of roots + `GamedataConfig`/`parse_reference`. The **`gamedata`** subcommand
  (no args) now re-applies the config to existing campaigns (`apply_gamedata_config`) — refresh labels
  without a reload. Dashboard `goods_names`/`loc_names`/`company_names`/`labels_for` + the `Brk::Goods`
  `dim_goods` join + market members all scoped `WHERE campaign_id = ?`. Reverses the earlier "global"
  decision (a second mod set is now in play). Destructive schema change → fresh reload. Build via
  `vcvars64.bat && cargo build` (MSVC). Old DB at `analysis.db.pre_percampaign_bak`.
- **PRODUCTION CHART VARIANTS + MARKET SCOPE DONE (2026-07-06).** 7 new metrics over
  `fact_building_output`: value at **base price**, value at **world market price** (new per-metric
  `join` field via `mj(...)` helper → joins `fact_market_price mp`, expr `SUM(f.output*mp.price)`), and
  raw **quantity** (`SUM(f.output)`), across Global / National / new **`Scope::Market`**. Market scope
  rolls up `fact_state → fact_country.market_id` (new extracted country fields `market`/`market_capital`;
  `fact_country.market_id`/`market_capital_id` via MIGRATIONS). Market picker (`/api/members?src=market`)
  labels each market by its **largest-economy member country** (the `market_capital` ref resolves
  inconsistently) and sorts biggest-first; frontend mirrors the country picker (`needs_market`, `#market`
  select, `market` URL param). Verified: containment holds (national⊆market⊆global), implied price ≈ base.
  **Full fresh reload** (input_saves changed: campaign_1 saves deleted → dropped per user; campaign_2
  renamed + new campaign_3 → 1743 saves, 2 campaigns; old DB at `analysis.db.pre_market_bak`) + `popstrata`
  per campaign. **Gotcha fixed:** a Rust string `\` line-continuation ate the space → `f.state_idJOIN` SQL
  error; keep a space before the backslash. **Toolchain:** MSVC BuildTools vanished mid-session, reinstalled
  via winget (VCTools); if bare `cargo build` picks Git's coreutils `link.exe`, build via
  `vcvars64.bat && cargo build`. See planning/done/production_chart_variants.md.
- **COMPARE-CAMPAIGNS OVERLAY DONE (2026-07-03).** Opt-in: single-line metrics (`series_src()=="single"`
  = Global+None, e.g. Population) get a "Compare" checkbox that plots one line per campaign. Reverses the
  deliberate single-campaign design (flagged; CLAUDE.md updated) but **narrowly** — multi-series metrics
  have no overlay. Backend: `campaign_compare_chart` (a `rep` spanning chosen campaigns carrying
  campaign_id; series key=campaign_id, label=name; **calendar-date** bucket union, null-gapped where a
  campaign's range doesn't cover a bucket); `api_chart` uses it only when `compare=campaigns` AND metric is
  single. Frontend (index.html): treats **campaigns as the members** so the existing checkbox/legend/Top-N/
  hover/URL-hash machinery is fully reused (new `compareMode`/`campaignsList`, `compare` hash field). All
  campaigns fetched; unchecking hides (no refetch). Dashboard-only, no reload. Verified live via preview:
  toggle→2 named lines, uncheck hides, toggle-off→single Global, deep-link restores, multi-series hides the
  toggle, no console errors. See planning/done/campaign_compare.md.
- **PRODUCTION VALUE BY GOOD CHART DONE (2026-07-03).** New metrics `g_production_value_goods`
  (Global·Production) + `n_production_value_goods` (National·Production) = Σ(building output qty × good
  base price), one series per good. **Key discovery:** each building in `building_manager.database[*]`
  stores `output_goods.goods.<idx>.value` = output **quantity** (already net of all its PMs — no PM-def
  math needed); `prestige_goods={ 0 0 0 }` inside is a scalar array → `skip_container`. `goods_sales` is
  the same but market-priced (the drop-in for a future "market value" variant). Extracted to new
  `fact_building_output(snapshot_id,state_id,goods_id,output)` (per-state grain, national rolls up via
  fact_state like other breakdowns). base_price = goods `cost` from game files → new `dim_goods.base_price`
  (migration; stored by `gamedata`). Dashboard: 2 catalog lines + a `JOIN dim_goods g` added to the
  `Brk::Goods` branch so expr `SUM(f.output*g.base_price)` resolves (harmless to `g_price_goods`). Required
  a **full fresh reload** (new fact from saves; old DB at `analysis.db.pre_prodvalue_bak`) + `popstrata`
  per campaign after. Incidental fix: `DEFAULT_SAVE` repointed to `input_saves/campaign_1/autosave_1/
  gamestate` (old path deleted in the multi-campaign restructure, broke all discovery subcommands).
  See planning/done/production_value_chart.md.
- **GAME-FILE REFERENCE DATA DONE (2026-07-03).** New `gamedata <mod_dir> <base_dir>` subcommand +
  `src/gamefiles.rs` parse the mod+base **text** files (NOT `nav.rs`, which is binary-only) into two
  **global** reference tables: `dim_goods` (channel index→code/name/category) and `dim_loc` (code→name).
  Goods index = load order base→mod, honoring Paradox **`REPLACE:`** (keeps slot): 53 base + 15 RoE = 68 =
  indices 0–67 (verified; both campaigns' fact goods stay ≤67, so both are RoE-only-indexed → global is
  safe). Ran on current DB: 68 goods (0=ammunition), 134078 loc entries; **no reload** (additive: `dim_loc`
  in schema.sql, `dim_goods` +name/+category via MIGRATIONS; `INSERT OR REPLACE`). Dashboard localizes rail
  (`/api/members`) + legend (`/api/chart`) via `labels_for`/`loc_names`/`goods_names`/`company_names`, raw
  code fallback. First repo unit tests (`gamefiles.rs`). Pipeline: `gamedata`→`load`→`popstrata`→`dashboard`.
  Building-`company_*` HQs + some formable tags have no static name (dynamic) → fall back to code (expected).
  Global assumption revisit only if a 2nd total-conversion enters the DB. See planning/done/gamedata_reference.md.
- **USER BUG-FIX BATCH 2 DONE (2026-06-29), all 5 verified live; full reload done.** (casualties)
  war_casualties is the SAME ÷100000 fixed-point people count → ×POP_SCALE in extract_cultures (~83M/culture,
  fmt auto-labels "M"; NOT ÷1,000,000). (tech) was all 0 — count comes from `acquired_technologies`, a FLAT
  scalar array of tech-name tokens (`{ - enclosure - ... }`), not `{}` objects and not `progressed_technologies`
  (that's in-progress only); use `nav::count_array_len` → 3-210. (legitimacy) only `counters.legitimacy` exists
  (0-729 in this mod, no native 0-100 field) → clamp `MIN(MAX(f.legitimacy),100)` in the metric expr (dashboard,
  non-destructive). (companies) Global chart, `Brk::Company` now keys by `d.tag||'|'||f.company_type` (join
  dim_country) so basic companies split per owner; api_members label = `type (TAG)`. (country picker) toolbar
  select → searchable `<input>`+`<datalist>`, tags sorted alphabetically (`countryTags` in index.html).
  NB the fresh reload made campaign_id match folder order (1=campaign_1, 2=campaign_2); re-ran popstrata per
  campaign. Backups: analysis.db.patched_bak (batch-1 in-place) + analysis.db.pre_extract_bak (pre-extract).
- **USER BUG-FIX BATCH DONE (2026-06-29), all 12 verified live.** Key non-obvious fixes:
  (#8 population) pop-count fields are Vic3 fixed-point f64 (raw i64 ÷100000) but are *people counts* —
  the raw int is real (547.56→54.76M); multiply by `POP_SCALE`=100000 in extract.rs. `total_wealth` is
  pop-weighted so it scales too (else wealth-per-capita breaks). World pop now ~1.8B. (#1) campaign name =
  top-level input_saves/ folder (db.rs write_save; NB folder names ≠ DB campaign_id order). (#7)
  `peasants_irreplaceable` excluded via `EXCLUDED_POP_TYPES` in extract_pops + popstrata. (#12) unemployment
  drops workforce_subsist (peasants). (#10) companies are Global-only now (all companies; `Brk::Company`
  scopes country only when National). (#2) freq default monthly. Frontend (index.html): all lines selected
  by default + deselect just hides (no refetch); chart-response cache; Top-N = series in top-N at ANY
  bucket (so >N shown); tooltip header = hovered (nearest) line label+value + date; tooltip body sorted by
  value; country dropped from URL when metric doesn't need it. **Current DB patched in place** (no reload):
  python UPDATE ×100000 on fact_country/fact_pop/fact_pop_ig/fact_pop_movement counts + total_wealth, DELETE
  peasants from fact_pop+dim_pop_type, rename campaigns. extract.rs already matches so a future fresh reload
  reproduces it (then re-run popstrata per campaign).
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
- **CHARTS wanted_charts.md FULLY DELIVERED (2026-06-28).** Two steps, one session: (3) wired every
  chart buildable from already-extracted data + scaffolded schema (57→86 metrics); (4) extraction pass +
  **full fresh reload of all 1545 saves (now 2 campaigns)** filled the scaffold → **101 metrics**. New
  dashboard machinery: `Xform::Delta`; `Brk::Budget(kind)` (income/expense BY SOURCE); `Brk::CountryType`
  (COUNT countries by type); `Brk::Company` (per-company, scope by country_id); `Brk::IgSupport`/
  `MovementSupport` (fact_state rollup); `Col` 3rd field is now a full SQL **expr** (enables RADICALISM
  %-of-pop). New extraction: country_type, world counters (top-level `counters`: harvest/constructions/
  diplo), net radicalization (pop_radicals_and_loyalists_statistics), per-company (fact_company_detail),
  budget-by-building (fact_budget_building), per-pop IG+movement support (fact_pop_ig/_movement,
  support-weighted via new `nav::read_index_frac_map` for the mixed `idx=frac` arrays). **Omitted (absent
  in mod):** market buy/sell orders + base price, primary-culture SoL (an aggregate, not 0–40), veil_damage.
  Old DB at analysis.db.pre_extract_bak.
- **STRATA BREAKDOWN ADDED (2026-06-29) → 107 metrics.** Lit/SoL/wealth by strata (`Brk::Strata`, global+
  national). Strata comes from each pop's `social_class.social_class`, NOT a static file — new `popstrata
  [save]` subcommand reads ONE save, maps pop_type→strata, writes **campaign-scoped** `dim_pop_type`
  (campaign_id,pop_type,strata) resolved via the save's playthrough_id. CAMPAIGN-SCOPED is essential: the
  two campaigns are different mods with different strata (c1: hidi/jaguda/kvotmat/sassat/starbrands; c2:
  clergy/zed/starbrands) and map shared pop_types differently — a global table would clobber. No reload
  needed (popstrata + dashboard wiring only). Dashboard join `dim_pop_type dp ON dp.pop_type=f.pop_type`
  + `dp.campaign_id=?` bound in WHERE (keeps bind order after rep's campaign). Repopulate after a fresh
  load by running `popstrata <a save from each campaign>` (NB folder names ≠ DB campaign ids; playthrough_id
  resolves it). normalize_strata canonicalizes lower/middle/upper; mod-custom classes pass through raw.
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
- **fact_pop breakdown charts are slow (~16s first load)** — culture/poptype/religion/strata/ig/movement
  aggregate millions of rows of the 42M-row fact_pop on a 9.6GB DB (cold-disk I/O, query plan is already
  optimal: drives from rep-snapshot, seeks fact_pop PK). fact_country charts are fast. Frontend cache makes
  re-views instant. A coarse rollup (snapshot×culture, dropping state → ~324k rows) would fix it but is a
  new table+extraction (deferred). All-lines + monthly defaults make it more visible.
- **peasants_irreplaceable residual in fact_pop_ig/fact_pop_movement** — the in-place DELETE only cleaned
  fact_pop (those tables have no pop_type col). Its support contribution is folded into IG/movement totals
  (invisible, ~0.15% of pops). A future full reload (extract.rs skips it) removes the residual.
- **Dashboard `tiny_http` server is single-threaded** — verified to stall under many simultaneous
  connections on Windows (12 parallel `curl` → 0/12; sequential always fine). OK for one local
  user (the design point), but if it ever needs to serve concurrent clients, an 8-worker `Arc<Server>`
  pool did NOT fix it (each worker still timed out) — needs deeper investigation, not a quick swap.
- `fact_country.state_count`/`.industry_ratio`/`.mil_strength` now POPULATED (state_count from fact_state count; industry_ratio = salaried/(salaried+subsist); mil_strength = army_power+navy_power).
- `dim_goods` `#<id>` labeling **RESOLVED (2026-07-03)** by the new `gamedata` subcommand — mod-file
  parsing (the "unless") is now implemented. Goods + country/pop/religion/culture/etc. codes show real
  names in both the rail and the legend. See Current Focus.
- `extract()` now scans to EOF (early-break removed) — every NEW top-level manager just needs its own match arm; no break condition to update. This is the deliberate fix for the "manager dropped before break" footgun.
- Duplicate keys are pervasive in this mod (staffing, pop_statistics workforce, building income/profit): `read_object_scalars` is last-wins. staffing/throughput hold raw mod values, not 0–1.
- Adaptations where request/mod diverged: G10 building fields (profit_after_investments/income_taxes/dividends, not salary_rate/goods_sales/cash_reserves); G18 famine deaths/births = unresolved tokens → NULL; G20 strait owner absent, toll = raw token id; G19 power_bloc member_count/mandate absent; G15 active_war_count/battle_count too nested → NULL; G22 "cultures" = religion.database fervor/casualties.

## In Progress
_Pointer only — do not duplicate planning/:_
- None.

## Archive
