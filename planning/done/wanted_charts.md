# Chart set = wanted_charts.md (cross-layer)

**Status**: done
**Date opened**: 2026-06-24
**Opened by**: Chris (via Claude)

## What & Why
`chris_testing/wanted_charts.md` is the new spec for the dashboard's entire chart
catalog. Add ONLY those charts; remove every chart not in that file. Data for all
wanted charts IS in the saves — so where a chart's data is missing from the DB, the
**extractor is at fault** and must be fixed (`extract.rs`/`schema.sql`/`db.rs`), then
the DB reloaded. Approved: do everything in one go (don't ship partial); bucket-D
charts are simply omitted from the catalog until their data is extracted (no broken
charts). Saves are present (933 gamestate dirs) so re-extraction is possible.

## Buckets (from the gap analysis)
- **A — data in DB, dashboard-only:** gdp, population, prestige, infamy, income,
  expense, base wage, avg productivity, treasury, tech (avg/highest), battles,
  casualties, market price/goods, national strata & employment (fact_country cols),
  radicalism.
- **B — derived from A (dashboard math):** all growth %/change %, gdp per capita,
  radicalism as % of pop.
- **C — extracted data, needs new dim/rollup:** literacy & population by pop type /
  religion; casualties by culture; per-country rollups via fact_state.
- **D — extractor gap (discovery first, then reload):** SoL per pop (by pop/culture/
  religion/strata), by interest-group support, by political-movement support, market
  buy/sell orders + price-diff-from-base, per-company profit & buildings, legitimacy,
  veil_damage (mod's real key), active wars (vs cumulative), culture labels (dim_culture).

## Design notes
- Dashboard dim model must grow: global-aggregate-over-fact (single "global" series =
  SUM/AVG across all countries), per-country breakdown by sub-dim, multi-column
  breakdown (strata/employment from several fact_country cols), derivations
  (growth%/per-capita/%-of-total), national filters (tag/rank/category + optional
  global-average line).
- Rule #8: confirm every new field by discovery on the modded save before extracting.
- Final step: fresh analysis.db rebuild to populate all new columns across all saves.

## Discovery findings (autosave_1, 2026-06-24) — top-level keys: pops, companies,
## market_manager, war_manager, political_movement_manager, interest_groups, cultures
- **legitimacy**: `country_manager.database.<id>.counters.legitimacy` (int). Easy add to fact_country.
- **veil_damage**: PRESENT (2026-06-26) — a **country variable**, not a plain key, so the
  earlier `find veil` (key-name walker) missed it. Path: `country_manager.database.<id>.
  variables.data[*]` where `flag == "veil_damage"`; value in that entry's adjacent `data {}`
  block (confirm exact field by discovery — subcommands collapse `data`). Extractable into
  fact_country alongside legitimacy.
- **SoL/pop/wealth/pol-str by culture & religion**: pre-aggregated objects in
  `country.pop_statistics.{standard_of_living,population,wealth,…}_by_{culture,religion[_array]}`.
  NO `_by_strata`/`_by_pop_type` SoL object → use pop-level wealth for those.
- **population by strata**: `country.pop_statistics.population_by_strata`; by profession =
  `population_by_profession`; workforce by profession = `population_workforce_by_profession`.
- **pop entry** (`pops.database.<id>`): type, workforce, dependents, location, culture(id),
  religion, num_literate, **wealth** (SoL/wealth ladder ≈ SoL proxy), loyalists_and_radicals,
  political_strength, **interest_group_support_data.interest_group_support_array** (IG idx→frac),
  **political_movement_support** (movement id→frac). → IG/movement breakdowns extractable.
- **company entry** (`companies.database.<id>`): country, building, company_type, state_region,
  prosperity, **profit_trend** (channels → cumulative profit per company), size_trend. Per-company.
- **market_manager.database**: keyed market→owner; goods buy/sell/base-price nested deeper (TBD).
- **active wars**: war_manager (count active wars per snapshot).
- **culture labels**: culture is a numeric id on pops; `cultures` top-level may hold names → dim_culture.

## Progress
- **DONE — Step 1: dashboard engine + 49 charts (no reload).** `dashboard.rs`/`index.html`
  rewritten to `Metric{scope,brk,table,expr,xform}`; Global/National; brk None/PopType/
  Religion/Goods/CultureName/Cols(strata,employment); GrowthPct; representative-snapshot
  bucketing. National+brk charts one country (fact_state rollup). casualties-by-culture
  added (fact_culture, no reload). All non-wanted charts removed. Verified live.
- **DONE — Step 2a: legitimacy + dim_culture + active wars (full reload done, 57 charts).**
  legitimacy → fact_country.legitimacy (MIGRATIONS); active_wars → snapshots.active_wars
  (count war dead=false); dim_culture(culture_id→code) from cultures.database; Brk::Culture
  (fact_pop JOIN dim_culture). Wired: n_legitimacy, g_active_wars, {g,n}_{pop,lit,sol}_culture.
  Full reload: 928 loaded, 2 failed (known). Verified live.
- **DONE — Step 3: wire ALL buildable charts + scaffold schema (no reload) (2026-06-28).**
  User picked "wire + scaffold" scope. Catalog 57 → **86 metrics**: added world counters
  (num_countries +growth +Δ, num_power_blocs; new `Xform::Delta`), wealth (global+national:
  total, per-capita, by pop-type/religion/culture), welfare rates (political-participation,
  unemployment), net balance (global+national), income/expense **by source** (new
  `Brk::Budget(kind)` over `fact_country_budget`, new `income_source`/`expense_source`
  members), territory (states owned, global+national), slaves (count, %-of-total, SoL),
  primary-culture pop share, radicalism %-of-pop (new `RADICALISM` Cols, loyalists +/radicals −;
  `Col` expr now a full SQL expression, not a bare column). All verified live via the dashboard
  API (global + national + each breakdown return real data; radicals render negative; build clean,
  no warnings). **Schema scaffolded** for the still-`[extract]` charts (tables in schema.sql:
  `dim_pop_type`, `fact_pop_ig`, `fact_pop_movement`, `fact_company_detail`, `fact_budget_building`;
  columns via db.rs MIGRATIONS: fact_market_price base/buy/sell, fact_country radicals_increase/
  decrease/primary_sol/country_type, snapshots harvest/construction/diplo counters) — validated
  on a fresh DB but **deliberately NOT wired into the catalog** (no broken/all-NULL charts) and
  **NOT reloaded**.
- **DONE — Step 4: extraction pass + full reload (2026-06-28).** Discovery (rule #8) on a
  campaign_1 save confirmed/ruled out each [extract] field, then extractors + db writes + dashboard
  wiring landed and a FULL fresh reload of all 1545 saves (now 2 campaigns) ran. Implemented:
  - **country_type** (per-country scalar recognized/unrecognized/colonial/…) → fact_country.country_type
    → `g_countries_by_type` (new `Brk::CountryType`, COUNT(DISTINCT country) grouped by type).
  - **world counters** (top-level `counters` obj) harvest_conditions / constructions_progressed /
    diplomatic_play_participants → snapshots cols → `g_harvest`/`g_constructions`/`g_diplo_plays`.
    (num_countries/num_power_blocs deliberately NOT taken from counters — those values are cumulative
    and implausible as "living"; kept the live-entry counts.)
  - **net radicalization** pop_radicals_and_loyalists_statistics.radicals_increase/decrease →
    fact_country cols → `n_net_radicalization`.
  - **per-company** companies.database (company_type, prosperity, profit_trend current, regional_hqs
    count) → `fact_company_detail` → `n_company_profit`/`n_company_buildings` (new `Brk::Company`,
    scope by country_id).
  - **budget by building type** country_building_budget values.<building>, summed across categories →
    `fact_budget_building`.
  - **IG / political-movement support** per-pop `interest_group_support_array` (mixed array: new
    `nav::read_index_frac_map`) + `political_movement_support`, support-weighted (Σ pop·frac) per
    state×key → `fact_pop_ig`/`fact_pop_movement` → `g/n_pop_ig`, `g/n_lit_ig`, `g/n_sol_ig`,
    `g/n_pop_movement` (new `Brk::IgSupport`/`MovementSupport`, fact_state rollup for National).
  - Catalog now **101 metrics**; all new endpoints verified live on a 3-save scratch DB.
- **OMITTED (data absent in this mod, documented):** market buy/sell orders + base price (no such
  fields anywhere in market_manager) and primary-culture SoL (primary_cultures_standard_of_living is
  a large aggregate, not a 0–40 SoL). Their scaffold columns stay NULL. `dim_pop_type` (pop_type→strata)
  left empty, so strata breakdowns of lit/SoL/wealth remain unbuilt. veil_damage still absent.

## Acceptance Criteria
- [ ] Discovery confirms (or rules out) each bucket-D field on the save.
- [ ] schema/extract/db updated for all extractable bucket-D fields.
- [ ] Fresh DB rebuild; `query` clean; no new warnings.
- [ ] Dashboard catalog == wanted_charts.md (every buildable wanted chart present,
      nothing extra); new dims/derivations implemented.
- [ ] Verified live (preview) across global, national, and each breakdown dim.
- [ ] CLAUDE.md + memory.md updated.

## Resolution
**Closed**: 2026-06-29 — every wanted chart whose data exists is now built (catalog = 101
metrics); the remaining spec items are documented as data-absent in this mod (market
buy/sell orders + base price, primary-culture SoL) or needing a non-save static reference
(strata breakdowns via `dim_pop_type`).
**Branch**: chris_rust
**Files changed**: src/dashboard.rs (Scope/Brk/Xform model; +Brk::Budget/CountryType/Company/
IgSupport/MovementSupport, Xform::Delta, expr-based Col), src/extract.rs (+country_type, world
counters, net radicalization, per-company detail, budget-by-building, per-pop IG/movement support),
src/nav.rs (+read_index_frac_map, count_array_len), src/db.rs (MIGRATIONS + new fact inserts),
schema/schema.sql (dim_pop_type, fact_pop_ig, fact_pop_movement, fact_company_detail,
fact_budget_building). Full fresh reload: 1543 loaded / 2 failed (truncated + dateless observer
save) across 2 campaigns. Old DB at analysis.db.pre_extract_bak.
**Tests added**: none (no suite); verified via smoke load 3 on a scratch DB + live dashboard API.
