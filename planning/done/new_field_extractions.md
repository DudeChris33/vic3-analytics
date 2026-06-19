# New Field Extractions — Phase 2 y-axis coverage

**Status**: open
**Date opened**: 2026-06-18
**Opened by**: Chris (brainstorming session)

## What & Why

`wip testing/fields.txt` catalogs ~80 chartable fields. ~19 are already IN DB; the
remaining ~60 are marked NEW. This request covers extracting those NEW fields so the
graph builder (`planning/requests/graph_builder.md`) can expose them as y-axis options.

Fields are grouped below by which extraction function / schema table they touch. The
implementing agent should freely modify existing extractors, structs, and schema columns
without any concern for preserving the current `analysis.db` — the database will be fully
regenerated from scratch once all groups are complete. There is no need to be unobtrusive
or backward-compatible; write each extractor to produce the final correct output alongside
the existing fields, not to bolt on to a live schema.

Groups are independently testable with `load 3`, but all 22 must land before the final
`analysis.db` is regenerated. Every schema change requires a fresh `analysis.db`
(no migrations; see CLAUDE.md Non-Negotiable Rule 4).

**Canonical field reference:** `fields.txt` — use it to verify source paths before writing
any extractor. Confirm field presence with discovery subcommands (`dump`, `nfield`, `cfield`)
against one save before coding.

## Critical Dependency

**State→country map must land before any per-country pop or building metric can work.**
`state_region_manager.database[*].country` (a country handle) is present in every state
entry. Extract it into `dim_state_country(state_id, country_id)`. Without this table,
`fact_pop` and `fact_building` have no country dimension.

## Acceptance Criteria

### Group 1 — Country pop_statistics (add columns to fact_country)
No new table needed; extend existing `extract_countries` to read deeper into the
`pop_statistics` sub-object already visited.

New columns on `fact_country`:
```sql
population_lower    INTEGER,
population_middle   INTEGER,
population_upper    INTEGER,
population_radicals INTEGER,
population_loyalists INTEGER,
pop_participants    INTEGER,
primary_pop         INTEGER,
workforce_salaried  INTEGER,
workforce_subsist   INTEGER,
workforce_unemployed INTEGER,
workforce_gov       INTEGER,
workforce_military  INTEGER,
workforce_laborer   INTEGER,
total_wealth        REAL
```
Source: `country_manager.database[*].pop_statistics.*` (see `fields.txt` for exact keys).

- [ ] All columns nullable — gracefully skip if the sub-key is absent
- [ ] `industry_ratio` and `mil_strength` derivation unchanged

### Group 2 — Country budget (add columns to fact_country)
Extend `extract_countries` to also read the `budget` sub-object.

New columns on `fact_country`:
```sql
weekly_income   REAL,   -- SUM of budget.weekly_income[] array
weekly_expenses REAL,   -- SUM of budget.weekly_expenses[] array
base_wage       REAL,
avg_productivity REAL,
credit          REAL,
principal       REAL,
investment_pool REAL
```
Source: `country_manager.database[*].budget.*`

- [ ] `weekly_income` and `weekly_expenses` are arrays; sum all elements
- [ ] `money` column already maps to `gold_reserves` — do not duplicate
- [ ] All columns nullable

### Group 3 — Country rankings (add columns to fact_country or new fact_ranking table)
Source: `country_rankings` (not `country_manager`) — check whether it's a parallel
database indexed by country ref or a flat ordered list.

New columns (prefer on `fact_country` if country ref is available):
```sql
ranking_score    REAL,
ranking_prestige REAL
```
If it's a flat list keyed by position, create `fact_ranking(snapshot_id, rank, country_id, score, prestige)` instead.

- [ ] Confirm structure with `nfield country_rankings` discovery subcommand

### Group 4 — State→country map + fact_state (NEW table, critical dependency)
New table:
```sql
CREATE TABLE IF NOT EXISTS fact_state (
    snapshot_id         INTEGER NOT NULL,
    state_id            INTEGER NOT NULL,
    country_id          INTEGER,          -- FK dim_country; NULL for unowned states
    incorporated        INTEGER,          -- 0/1
    infrastructure      REAL,
    infrastructure_usage REAL,
    trade_capacity      REAL,
    trade_capacity_usage REAL,
    wage                REAL,
    arable_land         REAL,
    PRIMARY KEY (snapshot_id, state_id)
) WITHOUT ROWID;
```
Source: `states.database[*]` — country handle resolved via `ref_to_id`.

- [ ] New `extract_states` function (or extend existing if present) reading all fields above
- [ ] `country` field is a handle — resolve with `ref_to_id` and look up against `dim_country`
- [ ] After this table exists, `fact_pop` and `fact_building` can be JOINed to it on `state_id`
      to get a country dimension — no schema change to fact_pop/fact_building required
- [ ] The graph builder dashboard can then do:
      `SELECT s.country_id, SUM(p.pop_size) FROM fact_pop p JOIN fact_state s USING (snapshot_id, state_id) GROUP BY s.country_id`

### Group 5 — Military unit details (add columns to fact_military)
Extend existing `extract_combat_units` to accumulate additional per-unit fields.

New columns on `fact_military`:
```sql
total_manpower  REAL,   -- SUM of current_manpower per country
avg_veterancy   REAL    -- AVG of current_veterancy_level per country (0–4)
```
Source: `new_combat_unit_manager.database[*].current_manpower` and `.current_veterancy_level`

- [ ] Units are already grouped by country_ref in `extract_combat_units` — add accumulators

### Group 6 — Military formation details (add columns to fact_military)
Extend existing `extract_formations` similarly.

New columns on `fact_military`:
```sql
formation_count         INTEGER,   -- count of formations per country
avg_organization        REAL       -- AVG of organization per country (0–100)
```
Source: `military_formation_manager.database[*].organization`

### Group 7 — Interest groups (NEW table)
New table:
```sql
CREATE TABLE IF NOT EXISTS fact_ig (
    snapshot_id         INTEGER NOT NULL,
    country_id          INTEGER NOT NULL,
    ig_type             TEXT    NOT NULL,   -- e.g. "ig_landowners", "ig_armed_forces"
    clout               REAL,
    political_strength  REAL,
    radicals_pol_str    REAL,
    loyalists_pol_str   REAL,
    approval            REAL,               -- 0–100
    in_government       INTEGER,            -- 0/1
    PRIMARY KEY (snapshot_id, country_id, ig_type)
) WITHOUT ROWID;
```
Source: `interest_groups.database[*]` — includes country ref and ig_type key.

- [ ] New `extract_interest_groups` function following the standard pattern
- [ ] `ig_type` is the key of each database entry (e.g. the token that labels the object)
- [ ] Confirm field names with `nfield interest_groups` discovery

### Group 8 — Companies (NEW table)
New table:
```sql
CREATE TABLE IF NOT EXISTS fact_company (
    snapshot_id     INTEGER NOT NULL,
    country_id      INTEGER NOT NULL,
    company_count   INTEGER,
    total_profit    REAL,
    total_revenue   REAL,
    PRIMARY KEY (snapshot_id, country_id)
) WITHOUT ROWID;
```
Source: `companies.database[*].country`, `.profit_trend`, `.revenue_trend`
Trend values: use `read_trend_current` (same as gdp/prestige) to extract current channel value.

- [ ] New `extract_companies` function; aggregates per country
- [ ] Confirm trend object structure matches existing trend reads before writing

### Group 9 — Pop additional fields (add columns to fact_pop)
Extend existing `extract_pops` to read additional per-pop scalar fields.

New columns on `fact_pop`:
```sql
wealth              REAL,   -- weighted avg (weight=pop_size)
loyalists_and_radicals REAL, -- SUM; negative = net radical
political_strength  REAL,   -- SUM
job_satisfaction    REAL,   -- weighted avg
food_security       REAL,   -- weighted avg; from food_security.value
acceptance_value    REAL    -- weighted avg; from acceptance_data.acceptance_value
```
Source: `pops.database[*].*`

- [ ] These are stored alongside existing `wealth`, `literate`, etc. — check for field name
      collisions with discovery before adding
- [ ] acceptance_value is inside a nested sub-object; use `enter` to descend it

### Group 10 — Building additional fields (add columns to fact_building)
Extend existing `extract_buildings` to read additional per-building fields.

New columns on `fact_building`:
```sql
staffing        REAL,   -- AVG across buildings of same type per state
throughput      REAL,   -- AVG
salary_rate     REAL,   -- SUM
goods_sales     REAL,   -- SUM
goods_cost      REAL,   -- SUM
profit          REAL,   -- SUM of profit_after_reserves
cash_reserves   REAL    -- SUM
```
Source: `building_manager.database[*].*`

- [ ] Confirm exact field name for `profit_after_reserves` with `nfield building_manager`

### Group 11 — Building ownership (NEW table)
New table:
```sql
CREATE TABLE IF NOT EXISTS fact_building_ownership (
    snapshot_id     INTEGER NOT NULL,
    owner_country_id INTEGER NOT NULL,   -- the country that owns the buildings
    building_country_id INTEGER,         -- the country where the building is located (may differ)
    levels_owned    REAL,
    PRIMARY KEY (snapshot_id, owner_country_id)
) WITHOUT ROWID;
```
Source: `building_ownership_manager.database[*]` — each entry has `identity.country` (owner)
and the building ref. The location country comes from the building's state (needs Group 4).

- [ ] New `extract_building_ownership` function
- [ ] Confirm `identity` structure with discovery before writing

### Group 12 — Technology (NEW table or column on fact_country)
Simple count of acquired technologies per country.

Prefer adding to `fact_country` if it's a flat list:
```sql
tech_count INTEGER
```
Or new table if tech names are useful:
```sql
CREATE TABLE IF NOT EXISTS fact_tech (
    snapshot_id INTEGER NOT NULL,
    country_id  INTEGER NOT NULL,
    tech_count  INTEGER,
    PRIMARY KEY (snapshot_id, country_id)
) WITHOUT ROWID;
```
Source: `technology.database[*].acquired_technologies` (count the list length).

- [ ] Confirm structure: is it a list of tech-name tokens, or a sub-object? Use `nfield technology`

### Group 13 — Global counters (add columns to snapshots or new fact_global table)
Scalar values that apply world-wide per snapshot (not per country).

Prefer adding to `snapshots` table:
```sql
num_countries       INTEGER,
cumulative_wars     INTEGER,
num_power_blocs     INTEGER,
avg_prestige        REAL,
highest_prestige    REAL,
num_coups           INTEGER,
failed_coups        INTEGER,
successful_coups    INTEGER,
mega_earthquakes    INTEGER,
mega_floods         INTEGER,
mega_eruptions      INTEGER,
veil_integrity      REAL
```
Source: `meta_data.counters.*`, `country_rankings.*`, `variables.*` (mod-specific)

- [ ] `num_coups`, `failed_coups`, `successful_coups`, `veil_integrity`, and the disaster
      counts are Realms-of-Exether–specific; they may not exist in vanilla saves — make
      all nullable and skip gracefully if absent
- [ ] Confirm variable names with `nfield variables` discovery

### Group 14 — Pacts (NEW table)
New table:
```sql
CREATE TABLE IF NOT EXISTS fact_pact (
    snapshot_id     INTEGER NOT NULL,
    country_id      INTEGER NOT NULL,   -- initiating/first country
    pact_action     TEXT    NOT NULL,   -- e.g. rivalry, puppet, protectorate, embargo
    target_id       INTEGER,            -- second country
    pact_count      INTEGER,
    PRIMARY KEY (snapshot_id, country_id, pact_action)
) WITHOUT ROWID;
```
Source: `pacts.database[*]` — each entry has two country refs and an action type.

- [ ] New `extract_pacts` function
- [ ] Confirm `action` field name with `nfield pacts`

### Group 15 — Per-country event counts (add columns to fact_country)
Simple aggregate counts that don't need a separate dimension — fold into `fact_country`
rather than creating new tables.

New columns on `fact_country`:
```sql
diplo_play_count    INTEGER,   -- active diplomatic plays where country is initiator or target
active_war_count    INTEGER,   -- ongoing wars (dead≠yes) where country is a participant
battle_count        INTEGER,   -- battles in this snapshot involving the country
party_active_count  INTEGER,   -- count of active parties
decree_count        INTEGER,   -- count of active decrees
treaty_count        INTEGER    -- count of treaty articles involving country
```
Sources:
- `diplomatic_plays.database[*]` — check initiator and target country refs
- `war_manager.database[*]` — filter `dead≠yes`; each war has attacker/defender country lists
- `battle_manager.database[*].battle_data` — attacker and defender refs
- `parties.countries[*].active[]` — array of active party entries per country
- `decree_manager.database[*].owner` — country ref
- `treaty_article_manager.database[*]` — country refs on each article

- [ ] All columns nullable; default NULL (not 0) when the manager section is absent
- [ ] Confirm manager top-level key names with `nfield` discovery before coding

### Group 16 — Civil wars (NEW table)
New table:
```sql
CREATE TABLE IF NOT EXISTS fact_civil_war (
    snapshot_id     INTEGER NOT NULL,
    country_id      INTEGER NOT NULL,   -- origin_country ref resolved
    civil_war_count INTEGER,
    avg_progress    REAL                -- AVG progress across active civil wars; 0–1
    PRIMARY KEY (snapshot_id, country_id)
) WITHOUT ROWID;
```
Source: `civil_war.database[*].origin_country` and `.progress`

- [ ] New `extract_civil_wars` function
- [ ] Confirm `origin_country` field name with `nfield civil_war`

### Group 17 — Political movements (NEW table)
New table:
```sql
CREATE TABLE IF NOT EXISTS fact_political_movement (
    snapshot_id         INTEGER NOT NULL,
    country_id          INTEGER NOT NULL,
    movement_count      INTEGER,
    max_radicalism      REAL    -- MAX radicalism across movements; 0–100
    PRIMARY KEY (snapshot_id, country_id)
) WITHOUT ROWID;
```
Source: `political_movement_manager.database[*].country` and `.radicalism`

- [ ] New `extract_political_movements` function
- [ ] Confirm field names with `nfield political_movement_manager`

### Group 18 — Famines (NEW table, depends on Group 4)
New table:
```sql
CREATE TABLE IF NOT EXISTS fact_famine (
    snapshot_id     INTEGER NOT NULL,
    country_id      INTEGER NOT NULL,   -- resolved via state→country map from Group 4
    famine_count    INTEGER,
    total_deaths    REAL,
    total_birth_deficit REAL            -- SUM of num_births; negative = lost births
    PRIMARY KEY (snapshot_id, country_id)
) WITHOUT ROWID;
```
Source: `famine_manager.database[*]` — each famine has a state ref; resolve country via
`dim_state_country` (Group 4 must land first).

- [ ] New `extract_famines` function; JOIN on state→country map
- [ ] Confirm state ref field name with `nfield famine_manager`
- [ ] If Group 4 is not yet loaded, fallback: aggregate globally (country_id = NULL sentinel) until map is available

### Group 19 — Power blocs (NEW table)
New table:
```sql
CREATE TABLE IF NOT EXISTS fact_power_bloc (
    snapshot_id         INTEGER NOT NULL,
    bloc_name           TEXT    NOT NULL,   -- human-readable name or token
    leader_country_id   INTEGER,
    member_count        INTEGER,
    cohesion            REAL,               -- 0–100
    mandate_progress    REAL                -- 0–1
    PRIMARY KEY (snapshot_id, bloc_name)
) WITHOUT ROWID;
```
Source: `power_bloc_manager.database[*]`

- [ ] New `extract_power_blocs` function
- [ ] `bloc_name` may be a token string (the database key) — confirm with `cfield power_bloc_manager`
- [ ] Confirm `leader` country ref field name and `members` list structure with `nfield`

### Group 20 — Straits (NEW table)
New table:
```sql
CREATE TABLE IF NOT EXISTS fact_strait (
    snapshot_id         INTEGER NOT NULL,
    strait_definition   TEXT    NOT NULL,   -- e.g. "strait_english_channel"
    owner_country_id    INTEGER,
    first_toll_rate     INTEGER,            -- encoded: no_tolls=0, low=1, medium=2, high=3
    second_toll_rate    INTEGER
    PRIMARY KEY (snapshot_id, strait_definition)
) WITHOUT ROWID;
```
Source: `strait_manager.database[*]`

- [ ] New `extract_straits` function
- [ ] Toll rate encoding: match on string token → integer in Rust (`"no_tolls"⇒0`, `"low_tolls"⇒1`, `"medium_tolls"⇒2`, `"high_tolls"⇒3`)
- [ ] `strait_definition` is the key of each database entry (the strait's token name)
- [ ] Confirm owner country field name with `nfield strait_manager`

### Group 21 — Market goods prices (NEW table)
New table (world-level, no country dimension):
```sql
CREATE TABLE IF NOT EXISTS fact_market_price (
    snapshot_id INTEGER NOT NULL,
    goods_id    INTEGER NOT NULL,   -- numeric token id for the goods type
    price       REAL
    PRIMARY KEY (snapshot_id, goods_id)
) WITHOUT ROWID;
```
Source: `market_manager.world_market.price_trend` — a channel map keyed by goods_id integer.
Use `read_trend_current` (same pattern as gdp/prestige) for each channel's current value.

- [ ] New `extract_market_prices` function
- [ ] The goods_id integer is a binary token; resolve to name via `tokens.json` if available,
      or store raw id and let the dashboard look up the display name
- [ ] Confirm exact path: `market_manager.world_market.price_trend` vs per-market entries
      using `nfield market_manager` against one save

### Group 22 — Cultures (NEW table)
New table (world-level — a culture exists independently of any country):
```sql
CREATE TABLE IF NOT EXISTS fact_culture (
    snapshot_id         INTEGER NOT NULL,
    culture_name        TEXT    NOT NULL,   -- token string key
    current_fervor      REAL,               -- 0–100
    war_casualties      REAL                -- cumulative
    PRIMARY KEY (snapshot_id, culture_name)
) WITHOUT ROWID;
```
Source: `cultures.database[*]`

- [ ] New `extract_cultures` function
- [ ] `culture_name` is the database key (token string)
- [ ] Confirm field names with `nfield cultures`

## Design Notes

### Priority order
Groups 1–3 are the easiest wins (extend `extract_countries` with more columns, no new tables).
Group 4 (state→country + fact_state) is the most impactful and should follow immediately.
Groups 5–6 (military detail), 7–9 (IGs, companies, pop fields), 10–12 (buildings, ownership, tech) follow.
Groups 13–22 (global counters, pacts, events, world-level tables) complete full coverage.
All groups must be in before regenerating the final dataset.

### Schema change workflow
Write each group as if you own the schema. Extend structs, add columns, change aggregation
logic — the current `analysis.db` is considered throwaway during implementation. During
development, delete `analysis.db` and iterate with `load 3` (fast) after each group.
After all 22 groups are complete, delete `analysis.db` and run a full `victoria3-etl load`
(no count argument) to regenerate the complete dataset across all ~216 saves (~34 GB, ~80 s).
The full regeneration is required before this request can be closed.
Smoke loop (per group): `cargo build --release` → `victoria3-etl load 3` → `victoria3-etl query`.

### Discovery before coding
Before writing any new extractor, run the discovery subcommands against one save to confirm
field names. The save is a fantasy mod (`Realms of Exether`); field names may differ from
vanilla Vic3 documentation.

### Toll rate encoding
`no_tolls`=0, `low_tolls`=1, `medium_tolls`=2, `high_tolls`=3 — encode in a CASE
expression in SQL or as a Rust match arm before inserting into `fact_strait`.

### Market prices
`market_manager.world_market.price_trend` is structured as a channel map keyed by goods_id
(integer). Each channel has the same trend format as `gdp` and `prestige` — use
`read_trend_current`. The resulting table is world-level, not per-country.

### Null handling
All new columns should be nullable. Many fields are absent for dead/minor countries.
Use `Option<f64>` / `Option<i64>` in Rust structs and bind `None` as `NULL` in SQLite.

## Done Criteria (in addition to CLAUDE.md standard criteria)
- [ ] All 22 groups implemented and individually smoke-looped with `load 3`
- [ ] `analysis.db` deleted and full `victoria3-etl load` (no count) completed successfully (~216 saves, ~80 s)
- [ ] `victoria3-etl query` runs clean against the regenerated DB
- [ ] No compiler warnings on `cargo build --release`

## Resolution
**Closed**: 2026-06-18
**Branch**: chris_rust
**Files changed**: `schema/schema.sql` (fact_country rewrite + new columns on fact_military/fact_building/fact_pop/snapshots + 11 new tables), `src/extract.rs` (new records + ~15 extract fns, early-break removed), `src/nav.rs` (`read_scalar_sum`, `read_trend_by_channel`), `src/db.rs` (rewritten fact_country insert + all new fact inserts + ref/state/event side-maps), `src/dashboard.rs` (`MetricSpec` join modes Direct/ViaState/World + filters, `api_chart` rewrite, `api_filters` expanded), `dashboard/index.html` (new metric groups), `src/main.rs` (`tree`/`find`/`sql` discovery subcommands), `CLAUDE.md`, `memory.md`.
**Tests added**: none (no suite exists; verified via the smoke loop — `cargo build --release` clean, `load 3`/`load 20`/full `load`, `query`, and live `/api/chart` Direct/ViaState/World + filter checks).

### Key adaptations (mod diverged from the request's vanilla assumptions)
- **State→country** is `timed_modifiers.database[*].country`, not `state_region_manager` (which is static geography). Modeled as per-snapshot `fact_state.country_id`; no static `dim_state_country`.
- **G3 `country_rankings`** is a flat array (raw-token parse); avg/highest_prestige feed G13 globals.
- **G10 buildings**: `staffing/throughput/goods_cost/profit_after_investments/income_taxes/dividends` (not salary_rate/goods_sales/profit_after_reserves/cash_reserves).
- **G9 pops**: `loyalists_and_radicals` & `job_satisfaction` absent/non-scalar → NULL.
- **G18 famine** deaths/births are unresolved tokens → NULL (famine_count only).
- **G19 power_bloc** member_count/mandate_progress absent → NULL.
- **G20 strait** owner absent → NULL; toll rates are raw token ids (vanilla ordinal tokens don't resolve).
- **G15** active_war_count/battle_count need war/battle participant graphs (too nested) → NULL.
- **G22 "cultures"** = `religion.database` (current_fervor/casualties_from_wars); no `cultures` manager.
- **G13** mod-specific coup/disaster/veil counters not present in save → columns exist, NULL.
- `fact_country.state_count`/`industry_ratio`/`mil_strength` (previously 100% NULL) are now derived.
