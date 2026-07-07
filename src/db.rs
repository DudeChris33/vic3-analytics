//! SQLite loading: schema application, bulk-load PRAGMAs, dimension caching, and
//! one-transaction-per-save writes with manifest bookkeeping for resume.

use std::collections::HashMap;

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};

use crate::extract::SaveData;
use crate::gamefiles::GoodsDef;

const SCHEMA: &str = include_str!("../schema/schema.sql");

/// Additive-only, idempotent schema migrations applied after `SCHEMA` in `open`.
/// New `fact_*` tables go in `schema.sql` (CREATE … IF NOT EXISTS); columns added
/// to *existing* tables go here as `ALTER TABLE … ADD COLUMN`, which is re-run on
/// every open and tolerant of "duplicate column name" (i.e. already applied). This
/// is what lets new metrics be added to a DB whose saves are already deleted —
/// old campaigns simply read NULL for the new column. Destructive changes
/// (drop/rename/retype) are NOT supported here and still require a fresh DB.
const MIGRATIONS: &[&str] = &[
    // e.g. "ALTER TABLE fact_country ADD COLUMN new_metric REAL",
    "ALTER TABLE fact_country ADD COLUMN legitimacy REAL",
    "ALTER TABLE snapshots ADD COLUMN active_wars INTEGER",
    // wanted_charts.md [extract] columns. Most are populated by the 2026-06-28
    // extraction pass; two stay NULL because the data is absent in this mod and are
    // kept only so the schema is uniform: fact_market_price base/buy/sell (no such
    // fields in market_manager) and fact_country.primary_sol (the only candidate,
    // primary_cultures_standard_of_living, is an aggregate, not a 0–40 SoL).
    "ALTER TABLE fact_market_price ADD COLUMN base_price REAL",   // absent — NULL
    "ALTER TABLE fact_market_price ADD COLUMN buy_orders REAL",   // absent — NULL
    "ALTER TABLE fact_market_price ADD COLUMN sell_orders REAL",  // absent — NULL
    "ALTER TABLE fact_country ADD COLUMN radicals_increase REAL", // net radicalization flow
    "ALTER TABLE fact_country ADD COLUMN radicals_decrease REAL",
    "ALTER TABLE fact_country ADD COLUMN primary_sol REAL",       // absent — NULL
    "ALTER TABLE fact_country ADD COLUMN country_type TEXT",      // #countries by type
    "ALTER TABLE snapshots ADD COLUMN harvest_conditions INTEGER",       // world counters
    "ALTER TABLE snapshots ADD COLUMN constructions_in_progress INTEGER",
    "ALTER TABLE snapshots ADD COLUMN active_diplo_plays INTEGER",
    // gamedata: game-file-derived name + category baked onto the (global) goods dim.
    "ALTER TABLE dim_goods ADD COLUMN name TEXT",
    "ALTER TABLE dim_goods ADD COLUMN category TEXT",
    "ALTER TABLE dim_goods ADD COLUMN base_price REAL",  // goods `cost` (production-value weighting)
    // Economic-market membership, for per-market production rollups.
    "ALTER TABLE fact_country ADD COLUMN market_id INTEGER",          // country.market
    "ALTER TABLE fact_country ADD COLUMN market_capital_id INTEGER",  // resolved capital country_id
];

pub struct Db {
    conn: Connection,
    /// playthrough_id -> campaign_id cache (one `dim_campaign` hit per new campaign).
    campaign_ids: HashMap<String, i64>,
    /// tag -> country_id cache, so we hit `dim_country` once per new tag.
    country_ids: HashMap<String, i64>,
    /// building code -> building_type_id cache.
    building_type_ids: HashMap<String, i64>,
    /// state ids already inserted into dim_state this run.
    seen_states: std::collections::HashSet<i64>,
    /// Optional `gamedata.json`: derives each campaign's goods/loc during `load`.
    gamedata_config: Option<crate::gamefiles::GamedataConfig>,
}

/// Apply each additive migration idempotently, ignoring "already applied"
/// (duplicate column) errors so re-opening an up-to-date DB is a no-op.
fn apply_migrations(conn: &Connection) -> Result<()> {
    for stmt in MIGRATIONS {
        match conn.execute_batch(stmt) {
            Ok(()) => {}
            Err(e) if e.to_string().contains("duplicate column name") => {}
            Err(e) => return Err(e).with_context(|| format!("migration `{stmt}`")),
        }
    }
    Ok(())
}

/// Parse a campaign's mods (from the config) and write its scoped goods/loc rows.
/// Silently no-ops when the folder isn't configured.
fn write_campaign_reference(
    conn: &Connection,
    cfg: &crate::gamefiles::GamedataConfig,
    campaign_id: i64,
    folder: &str,
) -> Result<()> {
    let Some(roots) = cfg.roots_for(folder) else { return Ok(()) };
    let (goods, loc) = crate::gamefiles::parse_reference(&roots)?;
    insert_reference(conn, campaign_id, &goods, &loc)?;
    Ok(())
}

/// Insert campaign-scoped `dim_goods` (index→code/name/category/base_price, name via
/// loc lookup) and `dim_loc` (code→name) rows. Idempotent (`INSERT OR REPLACE`).
fn insert_reference(
    conn: &Connection,
    campaign_id: i64,
    goods: &[GoodsDef],
    loc: &HashMap<String, String>,
) -> Result<(usize, usize)> {
    let mut ins_g = conn.prepare_cached(
        "INSERT OR REPLACE INTO dim_goods (campaign_id, goods_id, code, name, category, base_price)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    for (idx, g) in goods.iter().enumerate() {
        let name = loc.get(&g.code).map(String::as_str);
        ins_g.execute(params![campaign_id, idx as i64, g.code, name, g.category, g.cost])?;
    }
    let mut ins_l = conn.prepare_cached(
        "INSERT OR REPLACE INTO dim_loc (campaign_id, key, name) VALUES (?1, ?2, ?3)",
    )?;
    for (key, name) in loc {
        ins_l.execute(params![campaign_id, key, name])?;
    }
    Ok((goods.len(), loc.len()))
}

impl Db {
    /// Open (creating if needed) and prepare the database for bulk loading.
    pub fn open(path: &str) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("opening {path}"))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous  = NORMAL;
             PRAGMA cache_size   = -262144;
             PRAGMA temp_store   = MEMORY;
             PRAGMA foreign_keys = ON;",
        )
        .context("applying pragmas")?;
        conn.execute_batch(SCHEMA).context("applying schema")?;
        apply_migrations(&conn)?;

        // Warm the dimension caches from any prior run.
        let mut campaign_ids = HashMap::new();
        {
            let mut stmt = conn.prepare("SELECT campaign_id, playthrough_id FROM dim_campaign")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows {
                let (id, pid) = row?;
                campaign_ids.insert(pid, id);
            }
        }
        let mut country_ids = HashMap::new();
        {
            let mut stmt = conn.prepare("SELECT country_id, tag FROM dim_country")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows {
                let (id, tag) = row?;
                country_ids.insert(tag, id);
            }
        }
        let mut building_type_ids = HashMap::new();
        {
            let mut stmt = conn.prepare("SELECT building_type_id, code FROM dim_building_type")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows {
                let (id, code) = row?;
                building_type_ids.insert(code, id);
            }
        }
        let mut seen_states = std::collections::HashSet::new();
        {
            let mut stmt = conn.prepare("SELECT state_id FROM dim_state")?;
            let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
            for row in rows {
                seen_states.insert(row?);
            }
        }
        Ok(Self {
            conn,
            campaign_ids,
            country_ids,
            building_type_ids,
            seen_states,
            gamedata_config: None,
        })
    }

    /// Attach the parsed `gamedata.json` so `load` can derive each campaign's goods/loc
    /// as it first ingests that campaign.
    pub fn set_gamedata_config(&mut self, cfg: Option<crate::gamefiles::GamedataConfig>) {
        self.gamedata_config = cfg;
    }

    /// Snapshot of completed files (source_file -> (file_size, file_mtime)), read
    /// once up front so parser threads can skip unchanged files via a cheap stat,
    /// without reading or hashing the 160 MB payload.
    pub fn done_manifest(&self) -> Result<HashMap<String, (i64, i64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT source_file, COALESCE(file_size,-1), COALESCE(file_mtime,-1)
             FROM ingest_manifest WHERE status = 'done'",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, (r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))
        })?;
        let mut m = HashMap::new();
        for row in rows {
            let (k, v) = row?;
            m.insert(k, v);
        }
        Ok(m)
    }

    /// Write one save's snapshot + country facts atomically.
    pub fn write_save(
        &mut self,
        source_file: &str,
        content_hash: &str,
        file_size: i64,
        file_mtime: i64,
        data: &SaveData,
    ) -> Result<usize> {
        let tx = self.conn.transaction()?;

        // Resolve (or create) this save's campaign from its intrinsic playthrough_id
        // before the snapshot row, which references it. A new campaign is auto-named
        // "<primary mod> #<n>" (n = next per-mod ordinal); primary mod = last in the
        // load order (typically the total-conversion).
        let campaign_id = match self.campaign_ids.get(&data.playthrough_id) {
            Some(&id) => id,
            None => {
                let existing: Option<i64> = tx
                    .query_row(
                        "SELECT campaign_id FROM dim_campaign WHERE playthrough_id = ?1",
                        params![data.playthrough_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let id = match existing {
                    Some(id) => id,
                    None => {
                        let primary_mod = data.mods.last().map(String::as_str).unwrap_or("Unknown mod");
                        // Campaign name = the save's top-level folder under input_saves/
                        // (source_file is the forward-slashed relative path, e.g.
                        // "campaign_1/autosave_1" -> "campaign_1"). Falls back to the
                        // mod name for a save sitting directly in input_saves/.
                        let name = source_file
                            .split('/')
                            .next()
                            .filter(|f| !f.is_empty() && *f != source_file)
                            .map(String::from)
                            .unwrap_or_else(|| primary_mod.to_string());
                        let mods_joined = data.mods.join(", ");
                        let new_id: i64 = tx.query_row(
                            "INSERT INTO dim_campaign
                                (playthrough_id, name, mod_name, mod_version, mods)
                             VALUES (?1, ?2, ?3, ?4, ?5) RETURNING campaign_id",
                            params![data.playthrough_id, name, primary_mod, data.save_version, mods_joined],
                            |r| r.get(0),
                        )?;
                        // Derive this campaign's goods/loc from gamedata.json (once per
                        // campaign, when it first appears). Non-fatal: a missing/failed
                        // mod dir just leaves goods unlabeled (charts fall back to codes).
                        if let Some(cfg) = self.gamedata_config.as_ref() {
                            if let Err(e) = write_campaign_reference(&tx, cfg, new_id, &name) {
                                eprintln!("warning: gamedata for campaign '{name}': {e:#}");
                            }
                        }
                        new_id
                    }
                };
                self.campaign_ids.insert(data.playthrough_id.clone(), id);
                id
            }
        };

        tx.execute(
            "INSERT OR REPLACE INTO snapshots
                (campaign_id, source_file, game_date, game_year, save_version, content_hash,
                 num_countries, cumulative_wars, num_power_blocs, avg_prestige, highest_prestige,
                 active_wars, harvest_conditions, constructions_in_progress, active_diplo_plays)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                campaign_id,
                source_file,
                data.game_date,
                data.game_year,
                data.save_version,
                content_hash,
                data.countries.len() as i64,
                data.globals.war_count,
                data.power_blocs.len() as i64,
                data.globals.avg_prestige,
                data.globals.highest_prestige,
                data.globals.active_war_count,
                data.globals.harvest_conditions,
                data.globals.constructions_progressed,
                data.globals.diplomatic_play_participants,
            ],
        )?;
        let snapshot_id = tx.last_insert_rowid();

        let mut written = 0usize;
        // Resolve a country reference (full handle or low-24-bit index) to its id,
        // so laws/military/rankings can be attributed to countries this snapshot.
        let mut ref_to_id: HashMap<i64, i64> = HashMap::new();
        // First pass: resolve every country to its id and fill ref_to_id, so that
        // ref-keyed facts (rankings, military) can be mapped before we insert.
        let mut resolved: Vec<(i64, &crate::extract::CountryRecord)> =
            Vec::with_capacity(data.countries.len());
        {
            let mut find_country = tx.prepare_cached("SELECT country_id FROM dim_country WHERE tag = ?1")?;
            let mut new_country =
                tx.prepare_cached("INSERT INTO dim_country (tag) VALUES (?1) RETURNING country_id")?;
            for c in &data.countries {
                let country_id = match self.country_ids.get(&c.tag) {
                    Some(id) => *id,
                    None => {
                        let id: i64 = find_country
                            .query_row(params![c.tag], |r| r.get(0))
                            .or_else(|_| new_country.query_row(params![c.tag], |r| r.get(0)))?;
                        self.country_ids.insert(c.tag.clone(), id);
                        id
                    }
                };
                ref_to_id.insert(c.handle, country_id);
                ref_to_id.insert(c.handle & 0x00FF_FFFF, country_id);
                resolved.push((country_id, c));
            }
        }

        // Ref-keyed side maps, resolved via ref_to_id (handle or low-24-bit index).
        let mut ranking_by_country: HashMap<i64, (Option<f64>, Option<f64>)> = HashMap::new();
        for rk in &data.rankings {
            if let Some(&cid) = ref_to_id.get(&rk.country_ref) {
                ranking_by_country.insert(cid, (rk.score, rk.prestige));
            }
        }
        // mil_strength = army_power + navy_power for the country.
        let mut milstr_by_country: HashMap<i64, f64> = HashMap::new();
        for m in &data.military {
            if let Some(&cid) = ref_to_id.get(&m.country_ref) {
                *milstr_by_country.entry(cid).or_insert(0.0) += m.army_power + m.navy_power;
            }
        }
        // state_count = number of owned states per country (derived from fact_state).
        let mut state_count_by_country: HashMap<i64, i64> = HashMap::new();
        for s in &data.state_facts {
            if let Some(cref) = s.country_ref {
                if let Some(&cid) = ref_to_id.get(&cref) {
                    *state_count_by_country.entry(cid).or_insert(0) += 1;
                }
            }
        }
        // tech_count per country (Group 12), resolved via ref_to_id.
        let mut techcount_by_country: HashMap<i64, i64> = HashMap::new();
        for (cref, n) in &data.tech_counts {
            if let Some(&cid) = ref_to_id.get(cref) {
                techcount_by_country.insert(cid, *n);
            }
        }
        // state id -> owning country_id (this snapshot); used by building-ownership
        // location (Group 11) and famine country resolution (Group 18).
        let mut state_to_country: HashMap<i64, i64> = HashMap::new();
        for s in &data.state_facts {
            if let Some(cref) = s.country_ref {
                if let Some(&cid) = ref_to_id.get(&cref) {
                    state_to_country.insert(s.state_id, cid);
                }
            }
        }
        // Group 15 event counts: re-key the country-ref maps to country_id.
        let by_country = |src: &HashMap<i64, i64>| -> HashMap<i64, i64> {
            let mut m = HashMap::new();
            for (cref, n) in src {
                if let Some(&cid) = ref_to_id.get(cref) {
                    *m.entry(cid).or_insert(0) += *n;
                }
            }
            m
        };
        let diplo_by_country = by_country(&data.diplo_counts);
        let decree_by_country = by_country(&data.decree_counts);
        let treaty_by_country = by_country(&data.treaty_counts);
        let party_by_country = by_country(&data.party_counts);

        {
            let mut ins = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_country
                    (snapshot_id, country_id, gdp, population, literacy, prestige,
                     gold_reserves, avg_sol, state_count, govt_type, industry_ratio, mil_strength,
                     population_lower, population_middle, population_upper, population_radicals,
                     population_loyalists, pop_participants, primary_pop, workforce_salaried,
                     workforce_subsist, workforce_unemployed, workforce_gov, workforce_military,
                     workforce_laborer, total_wealth, weekly_income, weekly_expenses, base_wage,
                     avg_productivity, credit, principal, investment_pool, ranking_score,
                     ranking_prestige, tech_count, diplo_play_count, active_war_count,
                     battle_count, party_active_count, decree_count, treaty_count,
                     infamy, merchant_marine_shortage, gov_cash_reserves, building_income,
                     building_expense, military_pol_strength, pop_eligible_voters,
                     population_slaves, population_slave_workforce, slave_sol, legitimacy,
                     country_type, radicals_increase, radicals_decrease,
                     market_id, market_capital_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                     ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31,
                     ?32, ?33, ?34, ?35, ?36, ?37, ?38, ?39, ?40, ?41, ?42,
                     ?43, ?44, ?45, ?46, ?47, ?48, ?49, ?50, ?51, ?52, ?53, ?54, ?55, ?56,
                     ?57, ?58)",
            )?;
            let as_int = |v: Option<f64>| v.map(|x| x.round() as i64);
            for (country_id, c) in &resolved {
                let country_id = *country_id;
                // industry_ratio = salaried / (salaried + subsistence) workforce.
                let industry_ratio = match (c.workforce_salaried, c.workforce_subsist) {
                    (Some(sal), Some(sub)) if sal + sub > 0.0 => Some(sal / (sal + sub)),
                    _ => None,
                };
                let mil_strength = milstr_by_country.get(&country_id).copied();
                let (ranking_score, ranking_prestige) =
                    ranking_by_country.get(&country_id).copied().unwrap_or((None, None));
                // Resolve the market's capital country ref to a country_id (for labels).
                let market_capital_id =
                    c.market_capital_ref.and_then(|r| ref_to_id.get(&r).copied());
                ins.execute(params![
                    snapshot_id,
                    country_id,
                    c.gdp,
                    c.population.map(|p| p.round() as i64),
                    c.literacy,
                    c.prestige,
                    c.gold_reserves,
                    c.avg_sol,
                    state_count_by_country.get(&country_id).copied(),
                    c.government,
                    industry_ratio,
                    mil_strength,
                    as_int(c.population_lower),
                    as_int(c.population_middle),
                    as_int(c.population_upper),
                    as_int(c.population_radicals),
                    as_int(c.population_loyalists),
                    as_int(c.pop_participants),
                    as_int(c.primary_pop),
                    as_int(c.workforce_salaried),
                    as_int(c.workforce_subsist),
                    as_int(c.workforce_unemployed),
                    as_int(c.workforce_gov),
                    as_int(c.workforce_military),
                    as_int(c.workforce_laborer),
                    c.total_wealth,
                    c.weekly_income,
                    c.weekly_expenses,
                    c.base_wage,
                    c.avg_productivity,
                    c.credit,
                    c.principal,
                    c.investment_pool,
                    ranking_score,
                    ranking_prestige,
                    techcount_by_country.get(&country_id).copied(),
                    // Group 15 event counts. active_war_count/battle_count need
                    // war/battle participant graphs we don't extract — left NULL.
                    diplo_by_country.get(&country_id).copied(),
                    Option::<i64>::None, // active_war_count
                    Option::<i64>::None, // battle_count
                    party_by_country.get(&country_id).copied(),
                    decree_by_country.get(&country_id).copied(),
                    treaty_by_country.get(&country_id).copied(),
                    // Phase 3 (Tier A).
                    c.infamy,
                    c.merchant_marine_shortage,
                    c.gov_cash_reserves,
                    c.building_income,
                    c.building_expense,
                    c.military_pol_strength,
                    as_int(c.pop_eligible_voters),
                    as_int(c.population_slaves),
                    as_int(c.population_slave_workforce),
                    c.slave_sol,
                    c.legitimacy,
                    c.country_type,
                    c.radicals_increase,
                    c.radicals_decrease,
                    c.market_id,
                    market_capital_id,
                ])?;
                written += 1;
            }
        }

        {
            let mut ins_law = tx.prepare_cached(
                "INSERT OR IGNORE INTO fact_law (snapshot_id, country_id, law) VALUES (?1, ?2, ?3)",
            )?;
            for l in &data.laws {
                if let Some(&country_id) = ref_to_id.get(&l.country_ref) {
                    ins_law.execute(params![snapshot_id, country_id, l.law])?;
                }
            }
        }

        // State dimension (idempotent across the whole run).
        {
            let mut ins_state =
                tx.prepare_cached("INSERT OR IGNORE INTO dim_state (state_id, code) VALUES (?1, ?2)")?;
            for s in &data.states {
                if self.seen_states.insert(s.id) {
                    ins_state.execute(params![s.id, s.code])?;
                }
            }
        }

        // Buildings aggregated per state/type.
        {
            let mut find_bt =
                tx.prepare_cached("SELECT building_type_id FROM dim_building_type WHERE code = ?1")?;
            let mut new_bt = tx.prepare_cached(
                "INSERT INTO dim_building_type (code) VALUES (?1) RETURNING building_type_id",
            )?;
            let mut ins_b = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_building
                    (snapshot_id, state_id, building_type_id, levels, building_count,
                     staffing, throughput, goods_cost, profit, income_taxes, dividends)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?;
            for b in &data.buildings {
                let bt_id = match self.building_type_ids.get(&b.building_type) {
                    Some(id) => *id,
                    None => {
                        let id: i64 = find_bt
                            .query_row(params![b.building_type], |r| r.get(0))
                            .or_else(|_| new_bt.query_row(params![b.building_type], |r| r.get(0)))?;
                        self.building_type_ids.insert(b.building_type.clone(), id);
                        id
                    }
                };
                ins_b.execute(params![
                    snapshot_id,
                    b.state_id,
                    bt_id,
                    b.levels,
                    b.count,
                    b.staffing,
                    b.throughput,
                    b.goods_cost,
                    b.profit,
                    b.income_taxes,
                    b.dividends,
                ])?;
            }
        }

        // Per-(state, good) production output quantity (valued at base price in the dashboard).
        {
            let mut ins_o = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_building_output (snapshot_id, state_id, goods_id, output)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for o in &data.building_output {
                ins_o.execute(params![snapshot_id, o.state_id, o.goods_id, o.output])?;
            }
        }

        // Military: combat units aggregated per country (army vs navy).
        {
            let mut ins_m = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_military
                    (snapshot_id, country_id, army_units, navy_units, army_power, navy_power,
                     total_manpower, avg_veterancy, formation_count, avg_organization)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )?;
            for m in &data.military {
                if let Some(&country_id) = ref_to_id.get(&m.country_ref) {
                    ins_m.execute(params![
                        snapshot_id,
                        country_id,
                        m.army_units,
                        m.navy_units,
                        m.army_power,
                        m.navy_power,
                        m.total_manpower,
                        m.avg_veterancy,
                        m.formation_count,
                        m.avg_organization,
                    ])?;
                }
            }
        }

        // Pops aggregated per state/(type, culture, religion).
        {
            let mut ins_p = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_pop
                    (snapshot_id, state_id, pop_type, culture_id, religion, pop_size, literate,
                     pop_count, wealth, loyalists_and_radicals, political_strength,
                     job_satisfaction, food_security, acceptance_value)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            )?;
            for p in &data.pops {
                ins_p.execute(params![
                    snapshot_id,
                    p.state_id,
                    p.pop_type,
                    p.culture_id,
                    p.religion,
                    p.size,
                    p.literate,
                    p.count,
                    p.wealth,
                    Option::<f64>::None, // loyalists_and_radicals — absent in this mod
                    p.political_strength,
                    Option::<f64>::None, // job_satisfaction — object in this mod
                    p.food_security,
                    p.acceptance_value,
                ])?;
            }
        }

        // Interest groups per country (Group 7).
        {
            let mut ins_ig = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_ig
                    (snapshot_id, country_id, ig_type, clout, political_strength,
                     radicals_pol_str, loyalists_pol_str, approval, in_government)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?;
            for ig in &data.interest_groups {
                if let Some(&country_id) = ref_to_id.get(&ig.country_ref) {
                    // political_strength = radicals + loyalists (no plain field in this mod).
                    let pol = match (ig.radicals_pol_str, ig.loyalists_pol_str) {
                        (None, None) => None,
                        (a, b) => Some(a.unwrap_or(0.0) + b.unwrap_or(0.0)),
                    };
                    ins_ig.execute(params![
                        snapshot_id,
                        country_id,
                        ig.ig_type,
                        ig.clout,
                        pol,
                        ig.radicals_pol_str,
                        ig.loyalists_pol_str,
                        ig.approval,
                        ig.in_government,
                    ])?;
                }
            }
        }

        // Companies aggregated per country (Group 8).
        {
            let mut ins_co = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_company
                    (snapshot_id, country_id, company_count, total_profit, total_revenue)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for co in &data.companies {
                if let Some(&country_id) = ref_to_id.get(&co.country_ref) {
                    ins_co.execute(params![
                        snapshot_id,
                        country_id,
                        co.count,
                        co.profit,
                        co.revenue,
                    ])?;
                }
            }
        }

        // Per-company detail (one row per company; for per-company charts).
        {
            let mut ins_cd = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_company_detail
                    (snapshot_id, company_id, country_id, company_type, cumulative_profit,
                     building_count, prosperity)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            for cd in &data.company_details {
                let country_id = ref_to_id.get(&cd.country_ref).copied();
                ins_cd.execute(params![
                    snapshot_id,
                    cd.company_id,
                    country_id,
                    cd.company_type,
                    cd.cumulative_profit,
                    cd.building_count,
                    cd.prosperity,
                ])?;
            }
        }

        // Pops by interest-group support and by political-movement support
        // (per state × support key, support-weighted).
        {
            let mut ins_ig = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_pop_ig
                    (snapshot_id, state_id, ig_index, pop_size, literate, wealth)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for p in &data.pop_ig {
                ins_ig.execute(params![snapshot_id, p.state_id, p.key, p.size, p.literate, p.wealth])?;
            }
            let mut ins_mv = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_pop_movement
                    (snapshot_id, state_id, movement_id, pop_size, literate, wealth)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for p in &data.pop_movement {
                ins_mv.execute(params![snapshot_id, p.state_id, p.key, p.size, p.literate, p.wealth])?;
            }
        }

        // Building ownership matrix: owner country -> location country -> levels (Group 11).
        {
            // (owner_country_id, building_country_id|-1) -> summed levels.
            let mut acc: HashMap<(i64, i64), f64> = HashMap::new();
            for o in &data.building_ownership {
                let Some(&owner_id) = ref_to_id.get(&o.owner_ref) else { continue };
                let loc_id = data
                    .building_state
                    .get(&o.building_id)
                    .and_then(|st| state_to_country.get(st))
                    .copied()
                    .unwrap_or(-1);
                *acc.entry((owner_id, loc_id)).or_insert(0.0) += o.levels;
            }
            let mut ins_o = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_building_ownership
                    (snapshot_id, owner_country_id, building_country_id, levels_owned)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for ((owner_id, loc_id), levels) in acc {
                ins_o.execute(params![snapshot_id, owner_id, loc_id, levels])?;
            }
        }

        // Owned-state instances (state→country map + per-state metrics).
        {
            let mut ins_s = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_state
                    (snapshot_id, state_id, country_id, incorporated, infrastructure,
                     infrastructure_usage, trade_capacity, trade_capacity_usage, wage, arable_land,
                     devastation, colony_progress, land, base_pop_bureaucracy_cost)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            )?;
            for s in &data.state_facts {
                let country_id = s.country_ref.and_then(|cref| ref_to_id.get(&cref).copied());
                ins_s.execute(params![
                    snapshot_id,
                    s.state_id,
                    country_id,
                    s.incorporated,
                    s.infrastructure,
                    s.infrastructure_usage,
                    s.trade_capacity,
                    s.trade_capacity_usage,
                    s.wage,
                    s.arable_land,
                    s.devastation,
                    s.colony_progress,
                    s.land,
                    s.base_pop_bureaucracy_cost,
                ])?;
            }
        }

        // Group 14: pacts aggregated per (initiating country, action).
        {
            let mut acc: HashMap<(i64, String), (i64, Option<i64>)> = HashMap::new();
            for p in &data.pacts {
                let Some(&cid) = ref_to_id.get(&p.country_ref) else { continue };
                let tgt = p.target_ref.and_then(|t| ref_to_id.get(&t).copied());
                let e = acc.entry((cid, p.action.clone())).or_insert((0, None));
                e.0 += 1;
                if tgt.is_some() {
                    e.1 = tgt;
                }
            }
            let mut ins = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_pact
                    (snapshot_id, country_id, pact_action, target_id, pact_count)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for ((cid, action), (count, tgt)) in acc {
                ins.execute(params![snapshot_id, cid, action, tgt, count])?;
            }
        }

        // Group 16: civil wars aggregated per origin country.
        {
            let mut acc: HashMap<i64, (i64, f64, i64)> = HashMap::new(); // (count, prog_sum, prog_n)
            for cw in &data.civil_wars {
                if let Some(&cid) = ref_to_id.get(&cw.country_ref) {
                    let e = acc.entry(cid).or_insert((0, 0.0, 0));
                    e.0 += 1;
                    if let Some(p) = cw.progress {
                        e.1 += p;
                        e.2 += 1;
                    }
                }
            }
            let mut ins = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_civil_war
                    (snapshot_id, country_id, civil_war_count, avg_progress)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (cid, (count, psum, pn)) in acc {
                let avg = if pn > 0 { Some(psum / pn as f64) } else { None };
                ins.execute(params![snapshot_id, cid, count, avg])?;
            }
        }

        // Group 17: political movements aggregated per country.
        {
            let mut acc: HashMap<i64, (i64, f64)> = HashMap::new(); // (count, max_radicalism)
            for m in &data.movements {
                if let Some(&cid) = ref_to_id.get(&m.country_ref) {
                    let e = acc.entry(cid).or_insert((0, f64::MIN));
                    e.0 += 1;
                    if let Some(rad) = m.radicalism {
                        e.1 = e.1.max(rad);
                    }
                }
            }
            let mut ins = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_political_movement
                    (snapshot_id, country_id, movement_count, max_radicalism)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (cid, (count, maxrad)) in acc {
                let maxrad = if maxrad == f64::MIN { None } else { Some(maxrad) };
                ins.execute(params![snapshot_id, cid, count, maxrad])?;
            }
        }

        // Group 18: famines aggregated per country (state handle -> state_id -> country).
        {
            let mut acc: HashMap<i64, i64> = HashMap::new();
            for f in &data.famines {
                // famine.state is a handle; its low-24 bits are the state_id.
                let state_id = f.state_ref & 0x00FF_FFFF;
                if let Some(&cid) = state_to_country.get(&state_id) {
                    *acc.entry(cid).or_insert(0) += 1;
                }
            }
            let mut ins = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_famine
                    (snapshot_id, country_id, famine_count, total_deaths, total_birth_deficit)
                 VALUES (?1, ?2, ?3, NULL, NULL)",
            )?;
            for (cid, count) in acc {
                ins.execute(params![snapshot_id, cid, count])?;
            }
        }

        // Group 19: power blocs.
        {
            let mut ins = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_power_bloc
                    (snapshot_id, bloc_name, leader_country_id, member_count, cohesion, mandate_progress)
                 VALUES (?1, ?2, ?3, NULL, ?4, NULL)",
            )?;
            for b in &data.power_blocs {
                let leader = b.leader_ref.and_then(|l| ref_to_id.get(&l).copied());
                ins.execute(params![snapshot_id, b.bloc_name, leader, b.cohesion])?;
            }
        }

        // Group 20: straits.
        {
            let mut ins = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_strait
                    (snapshot_id, strait_definition, owner_country_id, first_toll_rate, second_toll_rate)
                 VALUES (?1, ?2, NULL, ?3, ?4)",
            )?;
            for s in &data.straits {
                ins.execute(params![snapshot_id, s.definition, s.first_toll, s.second_toll])?;
            }
        }

        // Group 21: world market goods prices.
        {
            let mut ins = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_market_price (snapshot_id, goods_id, price)
                 VALUES (?1, ?2, ?3)",
            )?;
            for (goods_id, price) in &data.market_prices {
                ins.execute(params![snapshot_id, goods_id, price])?;
            }
        }

        // Group 22: per-culture fervor / war casualties, plus the culture-id→name
        // dimension (so pop.culture_id can be labelled for by-culture charts).
        {
            let mut ins = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_culture
                    (snapshot_id, culture_name, current_fervor, war_casualties)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            let mut ins_dim = tx.prepare_cached(
                "INSERT OR IGNORE INTO dim_culture (culture_id, code) VALUES (?1, ?2)",
            )?;
            for c in &data.cultures {
                ins.execute(params![snapshot_id, c.name, c.fervor, c.war_casualties])?;
                if c.id >= 0 {
                    ins_dim.execute(params![c.id, c.name])?;
                }
            }
        }

        // Tier B: country budget line items (one row per category present).
        {
            let mut ins = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_country_budget
                    (snapshot_id, country_id, line_item, kind, amount)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for (country_id, c) in &resolved {
                for (line_item, kind, amount) in &c.budget_lines {
                    ins.execute(params![snapshot_id, country_id, line_item, kind, amount])?;
                }
            }
        }

        // Budget rolled up per building type (summed across categories), per country.
        {
            let mut find_bt =
                tx.prepare_cached("SELECT building_type_id FROM dim_building_type WHERE code = ?1")?;
            let mut new_bt = tx.prepare_cached(
                "INSERT INTO dim_building_type (code) VALUES (?1) RETURNING building_type_id",
            )?;
            let mut ins = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_budget_building
                    (snapshot_id, country_id, kind, building_type_id, amount)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            // (country_id, kind, building_type_id) -> summed amount.
            let mut acc: HashMap<(i64, &'static str, i64), f64> = HashMap::new();
            for (country_id, c) in &resolved {
                for (building, kind, amount) in &c.budget_building {
                    let bt_id = match self.building_type_ids.get(building) {
                        Some(id) => *id,
                        None => {
                            let id: i64 = find_bt
                                .query_row(params![building], |r| r.get(0))
                                .or_else(|_| new_bt.query_row(params![building], |r| r.get(0)))?;
                            self.building_type_ids.insert(building.clone(), id);
                            id
                        }
                    };
                    *acc.entry((*country_id, kind, bt_id)).or_insert(0.0) += amount;
                }
            }
            for ((country_id, kind, bt_id), amount) in acc {
                ins.execute(params![snapshot_id, country_id, kind, bt_id, amount])?;
            }
        }

        // Tier C: battles (world-level scatter).
        {
            let mut ins = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_battle
                    (snapshot_id, battle_id, attacker_battalions, defender_battalions,
                     attacker_manpower, defender_manpower, attacker_morale, defender_morale,
                     power_ratio)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?;
            for b in &data.battles {
                ins.execute(params![
                    snapshot_id,
                    b.battle_id,
                    b.attacker_battalions,
                    b.defender_battalions,
                    b.attacker_manpower,
                    b.defender_manpower,
                    b.attacker_morale,
                    b.defender_morale,
                    b.power_ratio,
                ])?;
            }
        }

        // Tier C: per-country election confidence.
        {
            let mut ins = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_election
                    (snapshot_id, country_id, electoral_confidence)
                 VALUES (?1, ?2, ?3)",
            )?;
            for e in &data.elections {
                if let Some(&cid) = ref_to_id.get(&e.country_ref) {
                    ins.execute(params![snapshot_id, cid, e.electoral_confidence])?;
                }
            }
        }

        // Tier C: institutions per (country, institution).
        {
            let mut ins = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_institution
                    (snapshot_id, country_id, institution, investment, growth)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for i in &data.institutions {
                if let Some(&cid) = ref_to_id.get(&i.country_ref) {
                    ins.execute(params![snapshot_id, cid, i.institution, i.investment, i.growth])?;
                }
            }
        }

        // Tier C: diplomatic tension per country (max/avg over relations).
        {
            let mut acc: HashMap<i64, (f64, f64, i64)> = HashMap::new(); // (max, sum, n)
            for (cref, tension) in &data.relations {
                if let Some(&cid) = ref_to_id.get(cref) {
                    let e = acc.entry(cid).or_insert((f64::MIN, 0.0, 0));
                    e.0 = e.0.max(*tension);
                    e.1 += *tension;
                    e.2 += 1;
                }
            }
            let mut ins = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_relation
                    (snapshot_id, country_id, max_tension, avg_tension)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (cid, (max, sum, n)) in acc {
                ins.execute(params![snapshot_id, cid, max, sum / n as f64])?;
            }
        }

        // Tier C: war support per participant country (max/avg over wars).
        {
            let mut acc: HashMap<i64, (f64, f64, i64)> = HashMap::new(); // (max, sum, n)
            for (cref, support) in &data.war_supports {
                if let Some(&cid) = ref_to_id.get(cref) {
                    let e = acc.entry(cid).or_insert((f64::MIN, 0.0, 0));
                    e.0 = e.0.max(*support);
                    e.1 += *support;
                    e.2 += 1;
                }
            }
            let mut ins = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_war
                    (snapshot_id, country_id, max_war_support, avg_war_support)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (cid, (max, sum, n)) in acc {
                ins.execute(params![snapshot_id, cid, max, sum / n as f64])?;
            }
        }

        tx.execute(
            "INSERT OR REPLACE INTO ingest_manifest
                (source_file, content_hash, status, error, file_size, file_mtime)
             VALUES (?1, ?2, 'done', NULL, ?3, ?4)",
            params![source_file, content_hash, file_size, file_mtime],
        )?;
        tx.commit()?;
        Ok(written)
    }

    /// Populate the game-file reference tables (`dim_goods`, `dim_loc`) from parsed
    /// mod+base data. Global (not per-save/campaign) and idempotent via
    /// `INSERT OR REPLACE`, so re-running `gamedata` just refreshes the tables. The
    /// goods `name` is looked up from localization and baked onto the goods row so
    /// the dashboard needs only one join for a goods label. Returns `(#goods, #loc)`.
    /// `gamedata` subcommand: (re)derive campaign-scoped goods/loc for every campaign
    /// already in the DB whose folder (`dim_campaign.name`) is in the config. Updates
    /// labels without a reload.
    pub fn apply_gamedata_config(&mut self, cfg: &crate::gamefiles::GamedataConfig) -> Result<()> {
        let campaigns: Vec<(String, i64)> = {
            let mut stmt = self.conn.prepare("SELECT name, campaign_id FROM dim_campaign")?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for (folder, cid) in campaigns {
            let Some(roots) = cfg.roots_for(&folder) else { continue };
            let (goods, loc) = crate::gamefiles::parse_reference(&roots)?;
            let tx = self.conn.transaction()?;
            let (ng, nl) = insert_reference(&tx, cid, &goods, &loc)?;
            tx.commit()?;
            println!("  campaign '{folder}' (id {cid}): {ng} goods, {nl} loc entries");
        }
        Ok(())
    }

    /// Record a failed save so a re-run can retry it without reprocessing the rest.
    pub fn mark_failed(&self, source_file: &str, content_hash: &str, error: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO ingest_manifest (source_file, content_hash, status, error)
             VALUES (?1, ?2, 'failed', ?3)",
            params![source_file, content_hash, error],
        )?;
        Ok(())
    }

    /// Post-load: refresh planner stats.
    pub fn finalize(&self) -> Result<()> {
        self.conn.execute_batch("PRAGMA optimize; ANALYZE;")?;
        Ok(())
    }

    /// Print a handful of sanity-check queries against the loaded data.
    pub fn verify(&self) -> Result<()> {
        let snaps: i64 = self.conn.query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0))?;
        let facts: i64 = self.conn.query_row("SELECT COUNT(*) FROM fact_country", [], |r| r.get(0))?;
        let countries: i64 = self.conn.query_row("SELECT COUNT(*) FROM dim_country", [], |r| r.get(0))?;
        let laws: i64 = self.conn.query_row("SELECT COUNT(*) FROM fact_law", [], |r| r.get(0))?;
        let (ymin, ymax): (Option<i64>, Option<i64>) = self.conn.query_row(
            "SELECT MIN(game_year), MAX(game_year) FROM snapshots", [], |r| Ok((r.get(0)?, r.get(1)?)))?;
        println!(
            "snapshots={snaps} (years {}..{})  fact_country={facts}  fact_law={laws}  distinct countries={countries}\n",
            ymin.unwrap_or(0), ymax.unwrap_or(0)
        );

        println!("Top 8 countries by GDP at the latest snapshot:");
        let mut stmt = self.conn.prepare(
            "SELECT c.tag, f.gdp, f.population, f.avg_sol, f.gold_reserves, f.govt_type
             FROM fact_country f
             JOIN dim_country c ON c.country_id = f.country_id
             WHERE f.snapshot_id = (SELECT MAX(snapshot_id) FROM snapshots)
             ORDER BY f.gdp DESC NULLS LAST LIMIT 8",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<f64>>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, Option<f64>>(3)?,
                r.get::<_, Option<f64>>(4)?,
                r.get::<_, Option<String>>(5)?,
            ))
        })?;
        println!("  {:<6} {:>16} {:>12} {:>8} {:>16}  {}", "tag", "gdp", "pop", "sol", "reserves", "government");
        for row in rows {
            let (tag, gdp, pop, sol, res, govt) = row?;
            println!(
                "  {:<6} {:>16} {:>12} {:>8} {:>16}  {}",
                tag,
                gdp.map(|v| format!("{v:.0}")).unwrap_or_else(|| "-".into()),
                pop.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
                sol.map(|v| format!("{v:.1}")).unwrap_or_else(|| "-".into()),
                res.map(|v| format!("{v:.0}")).unwrap_or_else(|| "-".into()),
                govt.unwrap_or_else(|| "-".into()),
            );
        }

        // GDP time series for the strongest country, proving "over time" works.
        let top_tag: Option<String> = self
            .conn
            .query_row(
                "SELECT c.tag FROM fact_country f JOIN dim_country c ON c.country_id=f.country_id
                 WHERE f.snapshot_id=(SELECT MAX(snapshot_id) FROM snapshots)
                 ORDER BY f.gdp DESC NULLS LAST LIMIT 1",
                [],
                |r| r.get(0),
            )
            .ok();
        if let Some(tag) = top_tag {
            println!("\nGDP over time for {tag}:");
            let mut ts = self.conn.prepare(
                "SELECT s.game_date, f.gdp FROM fact_country f
                 JOIN snapshots s ON s.snapshot_id=f.snapshot_id
                 JOIN dim_country c ON c.country_id=f.country_id
                 WHERE c.tag = ?1 ORDER BY s.game_date",
            )?;
            let rows = ts.query_map(params![tag], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<f64>>(1)?))
            })?;
            for row in rows {
                let (date, gdp) = row?;
                println!("  {date}  {}", gdp.map(|v| format!("{v:.0}")).unwrap_or_default());
            }
        }

        let nb: i64 = self.conn.query_row("SELECT COUNT(*) FROM fact_building", [], |r| r.get(0))?;
        let np: i64 = self.conn.query_row("SELECT COUNT(*) FROM fact_pop", [], |r| r.get(0))?;
        let ns: i64 = self.conn.query_row("SELECT COUNT(*) FROM dim_state", [], |r| r.get(0))?;
        let nbt: i64 = self.conn.query_row("SELECT COUNT(*) FROM dim_building_type", [], |r| r.get(0))?;
        println!("fact_building={nb}  fact_pop={np}  dim_state={ns}  dim_building_type={nbt}\n");

        // Industrialization: largest building types by total levels (latest snapshot).
        println!("Top building types by total levels (latest snapshot):");
        let mut bstmt = self.conn.prepare(
            "SELECT bt.code, SUM(f.levels) lv, SUM(f.building_count) n
             FROM fact_building f JOIN dim_building_type bt ON bt.building_type_id=f.building_type_id
             WHERE f.snapshot_id=(SELECT MAX(snapshot_id) FROM snapshots)
             GROUP BY bt.code ORDER BY lv DESC LIMIT 8",
        )?;
        let brows = bstmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
        })?;
        for row in brows {
            let (code, lv, n) = row?;
            println!("  {code:<34} levels={lv:<7} buildings={n}");
        }

        // Demographics: largest religions by total pop size (latest snapshot).
        println!("\nLargest religions by pop size (latest snapshot):");
        let mut pstmt = self.conn.prepare(
            "SELECT religion, SUM(pop_size) sz, SUM(pop_count) n
             FROM fact_pop WHERE snapshot_id=(SELECT MAX(snapshot_id) FROM snapshots)
             GROUP BY religion ORDER BY sz DESC LIMIT 8",
        )?;
        let prows = pstmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?, r.get::<_, i64>(2)?))
        })?;
        for row in prows {
            let (rel, sz, n) = row?;
            println!("  {rel:<28} size={sz:.1}  pop_groups={n}");
        }

        // Military: strongest armies and navies at the latest snapshot.
        let (tot_navy, navy_powers): (i64, i64) = self.conn.query_row(
            "SELECT COALESCE(SUM(navy_units),0), COUNT(*) FROM fact_military
             WHERE snapshot_id=(SELECT MAX(snapshot_id) FROM snapshots) AND navy_units>0",
            [], |r| Ok((r.get(0)?, r.get(1)?)))?;
        println!("\nMilitary: {tot_navy} ships across {navy_powers} naval powers (latest snapshot)");
        println!("Top armies by unit count:");
        let mut mstmt = self.conn.prepare(
            "SELECT c.tag, m.army_units, m.navy_units, m.army_power
             FROM fact_military m JOIN dim_country c ON c.country_id=m.country_id
             WHERE m.snapshot_id=(SELECT MAX(snapshot_id) FROM snapshots)
             ORDER BY m.army_units DESC LIMIT 5",
        )?;
        let mrows = mstmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, f64>(3)?))
        })?;
        for row in mrows {
            let (tag, army, navy, power) = row?;
            println!("  {tag:<6} army_units={army:<5} navy_units={navy:<4} soldier_manpower={power:.2}");
        }
        println!("Top navies by ship count:");
        let mut nstmt = self.conn.prepare(
            "SELECT c.tag, m.navy_units, m.navy_power
             FROM fact_military m JOIN dim_country c ON c.country_id=m.country_id
             WHERE m.snapshot_id=(SELECT MAX(snapshot_id) FROM snapshots)
             ORDER BY m.navy_units DESC LIMIT 5",
        )?;
        let nrows = nstmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, f64>(2)?))
        })?;
        for row in nrows {
            let (tag, navy, power) = row?;
            println!("  {tag:<6} navy_units={navy:<4} fleet_hitpoints={power:.0}");
        }

        // Political snapshot: most common active laws at the latest snapshot.
        println!("\nMost common active laws (latest snapshot):");
        let mut lstmt = self.conn.prepare(
            "SELECT law, COUNT(*) c FROM fact_law
             WHERE snapshot_id=(SELECT MAX(snapshot_id) FROM snapshots)
             GROUP BY law ORDER BY c DESC LIMIT 8",
        )?;
        let lrows = lstmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in lrows {
            let (law, c) = row?;
            println!("  {law:<40} {c}");
        }
        Ok(())
    }
}
