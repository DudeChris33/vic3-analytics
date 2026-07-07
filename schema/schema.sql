-- Victoria 3 autosave analytics schema (SQLite).
-- Star schema: `snapshots` is the time spine (one row per save), dimensions are
-- deduplicated entities, and every `fact_*` row carries `snapshot_id` so any
-- "metric over time" query is a JOIN against snapshots. Applied idempotently at
-- startup (CREATE ... IF NOT EXISTS).

PRAGMA foreign_keys = ON;

-- ─────────────── CAMPAIGN (playthrough) DIMENSION ───────────────
-- One row per Victoria 3 playthrough, keyed by the save's intrinsic
-- `playthrough_id` UUID (top-level, stable across a playthrough's autosaves and
-- unique per playthrough). This is what lets one DB hold many campaigns and tell
-- them apart; every snapshot carries `campaign_id`. `name` is auto-derived
-- (mod name + per-mod counter) on first sight and is user-editable.
CREATE TABLE IF NOT EXISTS dim_campaign (
    campaign_id    INTEGER PRIMARY KEY,
    playthrough_id TEXT    NOT NULL UNIQUE,        -- e.g. 'e23690aa-8614-...'
    name           TEXT,                           -- 'Realms of Exether #1'
    mod_name       TEXT,                           -- last/primary mod (meta_data.mods)
    mod_version    TEXT,                           -- meta_data.version, e.g. '1.13.8'
    mods           TEXT,                           -- full mod list, ', '-joined
    first_ingested TEXT    NOT NULL DEFAULT (datetime('now'))
);

-- ─────────────── TIME SPINE / FACT ANCHOR ───────────────
CREATE TABLE IF NOT EXISTS snapshots (
    snapshot_id   INTEGER PRIMARY KEY,            -- surrogate (autosave ordinal)
    campaign_id   INTEGER NOT NULL REFERENCES dim_campaign(campaign_id),
    source_file   TEXT    NOT NULL,               -- path relative to input_saves/, e.g. 'run2/autosave_137'
    game_date     TEXT    NOT NULL,               -- ISO 'YYYY-MM-DD'
    game_year     INTEGER NOT NULL,               -- 1836.. for fast range filters
    save_version  TEXT,
    content_hash  TEXT    NOT NULL UNIQUE,        -- blake3, dedupe / resume
    ingested_at   TEXT    NOT NULL DEFAULT (datetime('now')),
    -- Group 13: world-level counters per snapshot. The mod-specific coup/disaster/
    -- veil counters from the request do not exist in this save and stay NULL.
    num_countries    INTEGER,                     -- count of countries this snapshot
    cumulative_wars  INTEGER,                     -- count of war_manager entries
    num_power_blocs  INTEGER,                     -- count of power blocs
    avg_prestige     REAL,                        -- country_rankings.average_prestige
    highest_prestige REAL,                        -- country_rankings.highest_prestige
    num_coups        INTEGER,
    failed_coups     INTEGER,
    successful_coups INTEGER,
    mega_earthquakes INTEGER,
    mega_floods      INTEGER,
    mega_eruptions   INTEGER,
    veil_integrity   REAL,
    -- A save is unique within its campaign by its relative path; content_hash gives
    -- global content dedupe across all campaigns.
    UNIQUE(campaign_id, source_file)
);
CREATE INDEX IF NOT EXISTS ix_snapshots_year ON snapshots(campaign_id, game_year);

-- ─────────────── DIMENSIONS (slowly/never changing) ───────────────
CREATE TABLE IF NOT EXISTS dim_country (
    country_id INTEGER PRIMARY KEY,
    tag        TEXT NOT NULL UNIQUE,              -- 'GBR' (incl. modded tags)
    name       TEXT
);
CREATE TABLE IF NOT EXISTS dim_building_type (
    building_type_id INTEGER PRIMARY KEY,
    code             TEXT NOT NULL UNIQUE,        -- 'building_steel_mills'
    category         TEXT                         -- industry/rural/development/...
);
CREATE TABLE IF NOT EXISTS dim_state (
    state_id INTEGER PRIMARY KEY,
    code     TEXT NOT NULL UNIQUE,                -- 'STATE_HOME_COUNTIES'
    region   TEXT
);
-- Goods reference, CAMPAIGN-SCOPED: the price_trend channel index -> code/name/
-- category/base_price. Derived per campaign during `load` from that campaign's mod
-- files (config `gamedata.json`), because different campaigns' mod sets order goods
-- differently. `goods_id` is the channel index; unique only within a campaign.
CREATE TABLE IF NOT EXISTS dim_goods (
    campaign_id INTEGER NOT NULL,
    goods_id    INTEGER NOT NULL,              -- price_trend channel index (per campaign)
    code        TEXT    NOT NULL,
    name        TEXT,
    category    TEXT,
    base_price  REAL,
    PRIMARY KEY (campaign_id, goods_id)
);
-- Culture id -> name (from cultures.database[*].type); labels fact_pop.culture_id
-- for by-culture roll-ups.
CREATE TABLE IF NOT EXISTS dim_culture (
    culture_id INTEGER PRIMARY KEY,
    code       TEXT NOT NULL                 -- culture name, e.g. 'dumonian'
);

-- Localization: code -> display name, CAMPAIGN-SCOPED (each campaign's own mods).
-- Derived per campaign during `load` from that campaign's mod + base English loc
-- files. The dashboard LEFT JOINs this (scoped to the chart's campaign) to label
-- raw codes, falling back to the code itself when a key is absent.
CREATE TABLE IF NOT EXISTS dim_loc (
    campaign_id INTEGER NOT NULL,
    key  TEXT NOT NULL,                       -- internal code, e.g. 'building_steel_mills'
    name TEXT NOT NULL,                       -- localized display name, e.g. 'Steel Mills'
    PRIMARY KEY (campaign_id, key)
);

-- ─────────────── FACTS (time-series; one row per entity per snapshot) ───────────────
-- WITHOUT ROWID: the composite PK is the clustered storage order, so the PK
-- doubles as the primary time index and range scans are sequential.
CREATE TABLE IF NOT EXISTS fact_country (
    snapshot_id    INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    country_id     INTEGER NOT NULL REFERENCES dim_country(country_id),
    gdp            REAL,
    population     INTEGER,
    literacy       REAL,
    prestige       REAL,
    gold_reserves  REAL,
    avg_sol        REAL,         -- standard of living
    state_count    INTEGER,      -- derived: count of owned states (from fact_state)
    govt_type      TEXT,
    industry_ratio REAL,         -- derived: salaried / (salaried + subsistence) workforce
    mil_strength   REAL,         -- derived: army_power + navy_power
    -- Group 1: pop_statistics breakdown (absent keys load as NULL)
    population_lower     INTEGER,
    population_middle    INTEGER,
    population_upper     INTEGER,
    population_radicals  INTEGER,
    population_loyalists INTEGER,
    pop_participants     INTEGER,
    primary_pop          INTEGER,
    workforce_salaried   INTEGER,
    workforce_subsist    INTEGER,
    workforce_unemployed INTEGER,
    workforce_gov        INTEGER,
    workforce_military   INTEGER,
    workforce_laborer    INTEGER,
    total_wealth         REAL,
    -- Group 2: budget
    weekly_income    REAL,        -- SUM of budget.weekly_income[]
    weekly_expenses  REAL,        -- SUM of budget.weekly_expenses[]
    base_wage        REAL,
    avg_productivity REAL,
    credit           REAL,
    principal        REAL,        -- absent in this mod; NULL
    investment_pool  REAL,        -- absent in this mod; NULL
    -- Group 3: country_rankings (per-country entry)
    ranking_score    REAL,
    ranking_prestige REAL,
    -- Group 12: technology
    tech_count       INTEGER,
    -- Group 15: per-country event counts
    diplo_play_count   INTEGER,
    active_war_count   INTEGER,
    battle_count       INTEGER,
    party_active_count INTEGER,
    decree_count       INTEGER,
    treaty_count       INTEGER,
    -- Phase 3 (Tier A): additional confirmed-present scalars.
    infamy                   REAL,
    merchant_marine_shortage REAL,
    gov_cash_reserves        REAL,    -- budget.government_cash_reserves_ownership
    building_income          REAL,    -- budget.country_building_budget.income
    building_expense         REAL,    -- budget.country_building_budget.expense
    military_pol_strength    REAL,    -- pop_statistics.military_political_strength
    pop_eligible_voters      INTEGER, -- pop_statistics.population_eligible_voters
    population_slaves        INTEGER,
    population_slave_workforce INTEGER,
    slave_sol                REAL,    -- pop_statistics.slave_standard_of_living
    PRIMARY KEY (snapshot_id, country_id)
) WITHOUT ROWID;
-- reverse-order covering index for per-country time series (index-only scan)
CREATE INDEX IF NOT EXISTS ix_fc_country ON fact_country(country_id, snapshot_id);

-- Buildings aggregated per state per type. Vic3 stores per-building rows whose
-- owning country lives in a complex ownership graph; the natural, lossless
-- granularity here is the state (building.state -> state_region id). Country
-- roll-ups come via dim_state once a state->country map is added.
CREATE TABLE IF NOT EXISTS fact_building (
    snapshot_id      INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    state_id         INTEGER NOT NULL,            -- state_region id (building.state)
    building_type_id INTEGER NOT NULL REFERENCES dim_building_type(building_type_id),
    levels           INTEGER,                     -- summed building levels
    building_count   INTEGER,                     -- number of buildings
    -- Group 10: per-building economics. This mod exposes goods_cost / income_taxes /
    -- dividends / profit_after_investments (NOT salary_rate/goods_sales/cash_reserves).
    staffing     REAL,                            -- AVG across buildings (0–1)
    throughput   REAL,                            -- AVG
    goods_cost   REAL,                            -- SUM
    profit       REAL,                            -- SUM of profit_after_investments
    income_taxes REAL,                            -- SUM
    dividends    REAL,                            -- SUM
    PRIMARY KEY (snapshot_id, state_id, building_type_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS ix_fb_type ON fact_building(building_type_id, snapshot_id);

-- Per-state, per-good production output (quantity), summed across the state's
-- buildings. Source: building.output_goods.goods.<idx>.value. The dashboard values
-- it at each good's base price (dim_goods.base_price) and rolls up to a country via
-- fact_state — "production value by good type", global and national.
CREATE TABLE IF NOT EXISTS fact_building_output (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    state_id    INTEGER NOT NULL,                 -- state_region id (building.state)
    goods_id    INTEGER NOT NULL,                 -- goods channel index (dim_goods)
    output      REAL,                             -- SUM of output quantity
    PRIMARY KEY (snapshot_id, state_id, goods_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS ix_fbo_goods ON fact_building_output(goods_id, snapshot_id);

-- Pops aggregated per state per (type, culture, religion). Size is the sum of
-- workforce + dependents; literate is summed num_literate (for literacy rates).
CREATE TABLE IF NOT EXISTS fact_pop (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    state_id    INTEGER NOT NULL,                 -- pop.location (state_region id)
    pop_type    TEXT NOT NULL DEFAULT '',         -- laborers, farmers, ...
    culture_id  INTEGER NOT NULL DEFAULT -1,      -- numeric culture id
    religion    TEXT NOT NULL DEFAULT '',
    pop_size    REAL,                             -- summed workforce + dependents
    literate    REAL,                             -- summed num_literate
    pop_count   INTEGER,
    -- Group 9: per-pop fields, aggregated. (loyalists_and_radicals & job_satisfaction
    -- are absent/non-scalar in this mod and stay NULL.)
    wealth                 REAL,                  -- pop_size-weighted avg
    loyalists_and_radicals REAL,                  -- absent in this mod; NULL
    political_strength     REAL,                  -- SUM
    job_satisfaction       REAL,                  -- object in this mod; NULL
    food_security          REAL,                  -- pop_size-weighted avg
    acceptance_value       REAL,                  -- pop_size-weighted avg (from acceptance_data)
    PRIMARY KEY (snapshot_id, state_id, pop_type, culture_id, religion)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS ix_fp_state ON fact_pop(state_id, snapshot_id);

-- Owned-state instances per snapshot. Source is `timed_modifiers.database[*]`
-- (a mod token-name collision; it is the owned-state DB), keyed by the same state
-- id that `fact_pop.state_id`/`fact_building.state_id` use. `country_id` makes this
-- table the per-snapshot state→country map: JOIN fact_pop/fact_building on
-- (snapshot_id, state_id) to roll those per-state facts up to a country.
CREATE TABLE IF NOT EXISTS fact_state (
    snapshot_id          INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    state_id             INTEGER NOT NULL,
    country_id           INTEGER,          -- FK dim_country; NULL for unowned states
    incorporated         INTEGER,          -- 0/1
    infrastructure       REAL,
    infrastructure_usage REAL,
    trade_capacity       REAL,
    trade_capacity_usage REAL,
    wage                 REAL,             -- pop_statistics.wage
    arable_land          REAL,
    -- Phase 3 (Tier A): additional per-state scalars.
    devastation          REAL,
    colony_progress      REAL,
    land                 REAL,
    base_pop_bureaucracy_cost REAL,
    PRIMARY KEY (snapshot_id, state_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS ix_fs_country ON fact_state(country_id, snapshot_id);

CREATE TABLE IF NOT EXISTS fact_politics (
    snapshot_id  INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    country_id   INTEGER NOT NULL REFERENCES dim_country(country_id),
    law_category TEXT NOT NULL,                   -- governance, economy, ...
    active_law   TEXT NOT NULL,
    ruling_party TEXT,
    PRIMARY KEY (snapshot_id, country_id, law_category)
) WITHOUT ROWID;

-- Active laws per country per snapshot. The save gives the law name + owning
-- country but not the law's group/category, so we key on the law name itself;
-- "political changes over time" = diffing this table across snapshots.
CREATE TABLE IF NOT EXISTS fact_law (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    country_id  INTEGER NOT NULL REFERENCES dim_country(country_id),
    law         TEXT NOT NULL,
    PRIMARY KEY (snapshot_id, country_id, law)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS ix_fact_law_law ON fact_law(law, snapshot_id);

CREATE TABLE IF NOT EXISTS fact_military (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    country_id  INTEGER NOT NULL REFERENCES dim_country(country_id),
    army_units  INTEGER,
    navy_units  INTEGER,
    army_power  REAL,
    navy_power  REAL,
    -- Group 5: combat-unit detail
    total_manpower REAL,         -- SUM of current_manpower
    avg_veterancy  REAL,         -- AVG of current_veterancy_level (0–4)
    -- Group 6: formation detail
    formation_count  INTEGER,    -- count of formations
    avg_organization REAL,       -- AVG of organization (0–100)
    PRIMARY KEY (snapshot_id, country_id)
) WITHOUT ROWID;

-- Group 11: building ownership as an owner→location levels matrix per snapshot.
-- `building_country_id` (where the buildings sit) is resolved building→state→country
-- via fact_state; rows where owner≠location are foreign holdings.
CREATE TABLE IF NOT EXISTS fact_building_ownership (
    snapshot_id         INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    owner_country_id    INTEGER NOT NULL,         -- identity.country (the owner)
    building_country_id INTEGER NOT NULL,         -- country where buildings sit; -1 if unmapped
    levels_owned        REAL,
    PRIMARY KEY (snapshot_id, owner_country_id, building_country_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS ix_fbo_owner ON fact_building_ownership(owner_country_id, snapshot_id);

-- Group 7: interest groups per country per snapshot (filterable by ig_type).
CREATE TABLE IF NOT EXISTS fact_ig (
    snapshot_id        INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    country_id         INTEGER NOT NULL REFERENCES dim_country(country_id),
    ig_type            TEXT    NOT NULL,          -- e.g. 'ig_clans' (definition)
    clout              REAL,
    political_strength REAL,                      -- radicals + loyalists political strength
    radicals_pol_str   REAL,
    loyalists_pol_str  REAL,
    approval           REAL,                      -- -10..10 in this mod
    in_government      INTEGER,                   -- 0/1
    PRIMARY KEY (snapshot_id, country_id, ig_type)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS ix_fig_type ON fact_ig(ig_type, snapshot_id);

-- Group 8: companies aggregated per country per snapshot.
CREATE TABLE IF NOT EXISTS fact_company (
    snapshot_id   INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    country_id    INTEGER NOT NULL REFERENCES dim_country(country_id),
    company_count INTEGER,
    total_profit  REAL,                           -- SUM of profit_trend current
    total_revenue REAL,                           -- SUM of revenue_trend current
    PRIMARY KEY (snapshot_id, country_id)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS fact_migration (
    snapshot_id   INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    from_state_id INTEGER REFERENCES dim_state(state_id),
    to_state_id   INTEGER REFERENCES dim_state(state_id),
    culture       TEXT NOT NULL DEFAULT '',
    amount        INTEGER,
    PRIMARY KEY (snapshot_id, from_state_id, to_state_id, culture)
) WITHOUT ROWID;

-- Group 14: pacts aggregated per (initiating country, action type).
CREATE TABLE IF NOT EXISTS fact_pact (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    country_id  INTEGER NOT NULL,                 -- targets.first
    pact_action TEXT    NOT NULL,                 -- e.g. 'increase_relations', 'rivalry'
    target_id   INTEGER,                          -- targets.second (last seen for the pair)
    pact_count  INTEGER,
    PRIMARY KEY (snapshot_id, country_id, pact_action)
) WITHOUT ROWID;

-- Group 16: civil wars aggregated per origin country.
CREATE TABLE IF NOT EXISTS fact_civil_war (
    snapshot_id     INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    country_id      INTEGER NOT NULL,
    civil_war_count INTEGER,
    avg_progress    REAL,
    PRIMARY KEY (snapshot_id, country_id)
) WITHOUT ROWID;

-- Group 17: political movements aggregated per country.
CREATE TABLE IF NOT EXISTS fact_political_movement (
    snapshot_id    INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    country_id     INTEGER NOT NULL,
    movement_count INTEGER,
    max_radicalism REAL,
    PRIMARY KEY (snapshot_id, country_id)
) WITHOUT ROWID;

-- Group 18: famines aggregated per country (state→country via fact_state). Deaths/
-- birth-deficit are unresolved tokens in this mod and stay NULL.
CREATE TABLE IF NOT EXISTS fact_famine (
    snapshot_id         INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    country_id          INTEGER NOT NULL,
    famine_count        INTEGER,
    total_deaths        REAL,
    total_birth_deficit REAL,
    PRIMARY KEY (snapshot_id, country_id)
) WITHOUT ROWID;

-- Group 19: power blocs. `mandate_progress`/`member_count` are absent in this mod.
CREATE TABLE IF NOT EXISTS fact_power_bloc (
    snapshot_id       INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    bloc_name         TEXT    NOT NULL,
    leader_country_id INTEGER,
    member_count      INTEGER,
    cohesion          REAL,
    mandate_progress  REAL,
    PRIMARY KEY (snapshot_id, bloc_name)
) WITHOUT ROWID;

-- Group 20: straits. Owner is absent in this mod; toll rates are raw token ids
-- (not the vanilla no/low/medium/high ordinal — those tokens don't resolve here).
CREATE TABLE IF NOT EXISTS fact_strait (
    snapshot_id       INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    strait_definition TEXT    NOT NULL,
    owner_country_id  INTEGER,
    first_toll_rate   INTEGER,
    second_toll_rate  INTEGER,
    PRIMARY KEY (snapshot_id, strait_definition)
) WITHOUT ROWID;

-- Group 21: world market goods prices (world-level, no country dimension).
CREATE TABLE IF NOT EXISTS fact_market_price (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    goods_id    INTEGER NOT NULL,                 -- price_trend channel id
    price       REAL,
    PRIMARY KEY (snapshot_id, goods_id)
) WITHOUT ROWID;

-- Group 22: per-religion fervor/war-casualties (this mod's analog of the request's
-- "cultures"; current_fervor & casualties_from_wars live in religion.database).
CREATE TABLE IF NOT EXISTS fact_culture (
    snapshot_id    INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    culture_name   TEXT    NOT NULL,              -- religion token
    current_fervor REAL,
    war_casualties REAL,
    PRIMARY KEY (snapshot_id, culture_name)
) WITHOUT ROWID;

-- Phase 3 (Tier B): country budget broken into income/expense line items.
-- The categories are `{values={per-building}}` objects with no scalar total, so
-- `amount` is the sum of each category's values. Filter by `line_item`.
CREATE TABLE IF NOT EXISTS fact_country_budget (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    country_id  INTEGER NOT NULL REFERENCES dim_country(country_id),
    line_item   TEXT    NOT NULL,            -- e.g. 'income_taxes', 'military_wages'
    kind        TEXT    NOT NULL,            -- 'income' | 'expense'
    amount      REAL,
    PRIMARY KEY (snapshot_id, country_id, line_item)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS ix_fcb_item ON fact_country_budget(line_item, snapshot_id);

-- Phase 3 (Tier C): individual battles (world-level; charted as a scatter plot,
-- one point per battle per snapshot it is alive in). Source: battle_manager.
CREATE TABLE IF NOT EXISTS fact_battle (
    snapshot_id         INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    battle_id           INTEGER NOT NULL,
    attacker_battalions REAL,
    defender_battalions REAL,
    attacker_manpower   REAL,
    defender_manpower   REAL,
    attacker_morale     REAL,
    defender_morale     REAL,
    power_ratio         REAL,
    PRIMARY KEY (snapshot_id, battle_id)
) WITHOUT ROWID;

-- Phase 3 (Tier C): per-country election confidence. Source: election_manager.
CREATE TABLE IF NOT EXISTS fact_election (
    snapshot_id          INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    country_id           INTEGER NOT NULL REFERENCES dim_country(country_id),
    electoral_confidence REAL,
    PRIMARY KEY (snapshot_id, country_id)
) WITHOUT ROWID;

-- Phase 3 (Tier C): institutions per country (filter by institution).
CREATE TABLE IF NOT EXISTS fact_institution (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    country_id  INTEGER NOT NULL REFERENCES dim_country(country_id),
    institution TEXT    NOT NULL,
    investment  REAL,
    growth      REAL,
    PRIMARY KEY (snapshot_id, country_id, institution)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS ix_finst_inst ON fact_institution(institution, snapshot_id);

-- Phase 3 (Tier C): diplomatic tension/war support per country, aggregated.
-- tension is attributed to relations.first.country; war_support to each war
-- participant's country.
CREATE TABLE IF NOT EXISTS fact_relation (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    country_id  INTEGER NOT NULL REFERENCES dim_country(country_id),
    max_tension REAL,
    avg_tension REAL,
    PRIMARY KEY (snapshot_id, country_id)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS fact_war (
    snapshot_id    INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    country_id     INTEGER NOT NULL REFERENCES dim_country(country_id),
    max_war_support REAL,
    avg_war_support REAL,
    PRIMARY KEY (snapshot_id, country_id)
) WITHOUT ROWID;

-- ─────────────── EXTENDED EXTRACTION (wanted_charts.md [extract]) ───────────────
-- These back chart variants that were flagged [extract] in chris_testing/
-- wanted_charts.md and are now populated by the 2026-06-28 extraction pass.
-- (Two spec items stay unpopulated because the data is absent in this mod:
-- market buy/sell orders + base price — no such fields anywhere in market_manager;
-- and primary-culture SoL — primary_cultures_standard_of_living is a large
-- aggregate, not a 0–40 SoL. The scaffold columns for those, in db.rs MIGRATIONS,
-- read NULL and are not charted. `dim_pop_type` likewise stays empty until a
-- pop_type→strata reference is loaded, gating strata breakdowns of lit/SoL/wealth.)

-- pop_type -> strata map, so literacy/SoL/wealth can be broken down by strata.
-- CAMPAIGN-SCOPED: each mod defines its own strata (this DB's two campaigns use
-- entirely different sets — vanilla lower/middle/upper plus mod-specific classes
-- like 'starbrands'/'clergy' vs 'kvotmat'/'jaguda'), and even map the same pop_type
-- to different strata, so the key must include campaign_id. Populated per campaign
-- from a save's pop `social_class` by the `popstrata` subcommand (not a full reload).
CREATE TABLE IF NOT EXISTS dim_pop_type (
    campaign_id INTEGER NOT NULL,
    pop_type    TEXT NOT NULL,
    strata      TEXT,                            -- e.g. 'lower'/'middle'/'upper' or a mod class
    PRIMARY KEY (campaign_id, pop_type)
);

-- Pops split by interest-group support: per state per IG index, the support-weighted
-- pop/literate/wealth (Σ pop·fraction). Source: pops.database[*].
-- interest_group_support_data.interest_group_support_array (index -> fraction).
CREATE TABLE IF NOT EXISTS fact_pop_ig (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    state_id    INTEGER NOT NULL,                -- pop.location
    ig_index    INTEGER NOT NULL,                -- support-array index (IG identity)
    pop_size    REAL,                            -- Σ (workforce+dependents)·support_frac
    literate    REAL,                            -- Σ num_literate·support_frac
    wealth      REAL,                            -- support-weighted avg wealth
    PRIMARY KEY (snapshot_id, state_id, ig_index)
) WITHOUT ROWID;

-- Pops split by political-movement support. Source: pops.database[*].
-- political_movement_support (movement id -> fraction).
CREATE TABLE IF NOT EXISTS fact_pop_movement (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    state_id    INTEGER NOT NULL,
    movement_id INTEGER NOT NULL,
    pop_size    REAL,
    literate    REAL,
    wealth      REAL,
    PRIMARY KEY (snapshot_id, state_id, movement_id)
) WITHOUT ROWID;

-- Per-company detail (the existing fact_company is a per-country aggregate).
-- Source: companies.database[*] (country, company_type, profit_trend current,
-- regional_hqs count, prosperity).
CREATE TABLE IF NOT EXISTS fact_company_detail (
    snapshot_id       INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    company_id        INTEGER NOT NULL,
    country_id        INTEGER,                   -- FK dim_country
    company_type      TEXT,
    cumulative_profit REAL,                      -- profit_trend current
    building_count    INTEGER,                   -- # regional HQ buildings
    prosperity        REAL,
    PRIMARY KEY (snapshot_id, company_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS ix_fcd_country ON fact_company_detail(country_id, snapshot_id);

-- Budget rolled up per building type (summed across budget categories). Source:
-- country_building_budget.{expenses,incomes}.<cat>.values.<building>. Distinct from
-- fact_country_budget, which sums those values to a single per-line-item total.
CREATE TABLE IF NOT EXISTS fact_budget_building (
    snapshot_id      INTEGER NOT NULL REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
    country_id       INTEGER NOT NULL,
    kind             TEXT    NOT NULL,           -- 'income' | 'expense'
    building_type_id INTEGER NOT NULL REFERENCES dim_building_type(building_type_id),
    amount           REAL,                       -- Σ over categories for this building
    PRIMARY KEY (snapshot_id, country_id, kind, building_type_id)
) WITHOUT ROWID;

-- ─────────────── RUN BOOKKEEPING ───────────────
-- Drives idempotent re-runs and crash recovery (skip files already 'done').
CREATE TABLE IF NOT EXISTS ingest_manifest (
    source_file  TEXT PRIMARY KEY,
    content_hash TEXT NOT NULL,
    status       TEXT NOT NULL,                   -- 'done' | 'failed'
    error        TEXT,
    file_size    INTEGER,                         -- fast-resume: skip if size+mtime unchanged
    file_mtime   INTEGER,                         -- unix seconds
    updated_at   TEXT NOT NULL DEFAULT (datetime('now'))
);

-- ─────────────── CONVENIENCE VIEWS for dashboards ───────────────
CREATE VIEW IF NOT EXISTS v_country_timeline AS
SELECT s.game_date, s.game_year, c.tag, f.gdp, f.population, f.literacy,
       f.prestige, f.industry_ratio, f.mil_strength
FROM fact_country f
JOIN snapshots s   ON s.snapshot_id = f.snapshot_id
JOIN dim_country c ON c.country_id  = f.country_id;
