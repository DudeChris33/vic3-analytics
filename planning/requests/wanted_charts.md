# Chart set = wanted_charts.md (cross-layer)

**Status**: in-progress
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
- **REMAINING — Step 2b: heavier extraction + ONE more reload (~16 min):**
  - IG support → per-pop `interest_group_support_data.interest_group_support_array` → new
    per-state×ig fact (rollup like fact_pop) for population/literacy/SoL by IG support.
  - political movement support → per-pop `political_movement_support` → new per-state×movement fact.
  - per-company → `companies.database.<id>` profit_trend + building count → fact_company_detail.
  - market buy/sell orders + price-diff-from-base → deeper market_manager parse.
  - by-strata literacy/SoL → needs pop_type→strata static map over fact_pop.
  - veil_damage → country variable `variables.data[*]{flag=="veil_damage"}.data` → fact_country.

## Acceptance Criteria
- [ ] Discovery confirms (or rules out) each bucket-D field on the save.
- [ ] schema/extract/db updated for all extractable bucket-D fields.
- [ ] Fresh DB rebuild; `query` clean; no new warnings.
- [ ] Dashboard catalog == wanted_charts.md (every buildable wanted chart present,
      nothing extra); new dims/derivations implemented.
- [ ] Verified live (preview) across global, national, and each breakdown dim.
- [ ] CLAUDE.md + memory.md updated.

## Resolution
**Closed**:
**Branch**: chris_rust
**Files changed**:
**Tests added**:
