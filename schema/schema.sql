-- Victoria 3 autosave analytics schema (SQLite).
-- Star schema: `snapshots` is the time spine (one row per save), dimensions are
-- deduplicated entities, and every `fact_*` row carries `snapshot_id` so any
-- "metric over time" query is a JOIN against snapshots. Applied idempotently at
-- startup (CREATE ... IF NOT EXISTS).

PRAGMA foreign_keys = ON;

-- ─────────────── TIME SPINE / FACT ANCHOR ───────────────
CREATE TABLE IF NOT EXISTS snapshots (
    snapshot_id   INTEGER PRIMARY KEY,            -- surrogate (autosave ordinal)
    source_file   TEXT    NOT NULL UNIQUE,        -- 'autosave_137'
    game_date     TEXT    NOT NULL,               -- ISO 'YYYY-MM-DD'
    game_year     INTEGER NOT NULL,               -- 1836.. for fast range filters
    save_version  TEXT,
    content_hash  TEXT    NOT NULL UNIQUE,        -- blake3, dedupe / resume
    ingested_at   TEXT    NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX IF NOT EXISTS ix_snapshots_year ON snapshots(game_year);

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
CREATE TABLE IF NOT EXISTS dim_goods (
    goods_id INTEGER PRIMARY KEY,
    code     TEXT NOT NULL UNIQUE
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
    state_count    INTEGER,
    govt_type      TEXT,
    industry_ratio REAL,         -- derived: industrial vs total workforce
    mil_strength   REAL,         -- derived army+navy index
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
    PRIMARY KEY (snapshot_id, state_id, building_type_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS ix_fb_type ON fact_building(building_type_id, snapshot_id);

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
    PRIMARY KEY (snapshot_id, state_id, pop_type, culture_id, religion)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS ix_fp_state ON fact_pop(state_id, snapshot_id);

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
