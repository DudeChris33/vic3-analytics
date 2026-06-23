# victoria3-etl — Working Memory

_Hygiene: max 5 bullets per section. Outcomes over narrative. Archive when resolved._

## Current Focus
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
- New-field-extractions: state→country modeled as per-snapshot `fact_state.country_id` (no static dim table); `fact_country` rewritten from scratch with full column set incl. populating the 3 previously-NULL cols; dashboard wiring (MetricSpec join modes Direct/ViaState/World) in scope.

## Key Decisions
_Non-obvious choices made — why, not just what._
- Graph builder `/api/chart`: single `MetricSpec` whitelist (table+col+agg+per_country) replaces the two `*_col` fns; per-metric MAX (stocks/levels) vs AVG (rates/ratios) within freq buckets. Backend pivots the N×T matrix (dates = distinct bucket keys, null-filled) so line/stacked/stream share one payload.
- Phase-2 metrics (pop/building/IG/market/strait) ship in the y-axis dropdown but `/api/chart` returns an informative error — they have no per-country dimension yet.

## Watch List
_Fragile areas, known debt, things to tread carefully._
- `fact_country.state_count`/`.industry_ratio`/`.mil_strength` now POPULATED (state_count from fact_state count; industry_ratio = salaried/(salaried+subsist); mil_strength = army_power+navy_power).
- `dim_goods` still unpopulated → market metrics keyed by raw `goods_id`; `/api/filters` goods_codes lists numeric ids from fact_market_price.
- `extract()` now scans to EOF (early-break removed) — every NEW top-level manager just needs its own match arm; no break condition to update. This is the deliberate fix for the "manager dropped before break" footgun.
- Duplicate keys are pervasive in this mod (staffing, pop_statistics workforce, building income/profit): `read_object_scalars` is last-wins. staffing/throughput hold raw mod values, not 0–1.
- Adaptations where request/mod diverged: G10 building fields (profit_after_investments/income_taxes/dividends, not salary_rate/goods_sales/cash_reserves); G18 famine deaths/births = unresolved tokens → NULL; G20 strait owner absent, toll = raw token id; G19 power_bloc member_count/mandate absent; G15 active_war_count/battle_count too nested → NULL; G22 "cultures" = religion.database fervor/casualties.

## In Progress
_Pointer only — do not duplicate planning/:_
- None.

## Archive
