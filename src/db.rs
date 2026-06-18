//! SQLite loading: schema application, bulk-load PRAGMAs, dimension caching, and
//! one-transaction-per-save writes with manifest bookkeeping for resume.

use std::collections::HashMap;

use anyhow::{Context, Result};
use rusqlite::{params, Connection};

use crate::extract::SaveData;

const SCHEMA: &str = include_str!("../schema/schema.sql");

pub struct Db {
    conn: Connection,
    /// tag -> country_id cache, so we hit `dim_country` once per new tag.
    country_ids: HashMap<String, i64>,
    /// building code -> building_type_id cache.
    building_type_ids: HashMap<String, i64>,
    /// state ids already inserted into dim_state this run.
    seen_states: std::collections::HashSet<i64>,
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

        // Warm the dimension caches from any prior run.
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
        Ok(Self { conn, country_ids, building_type_ids, seen_states })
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
        save_version: Option<&str>,
        file_size: i64,
        file_mtime: i64,
        data: &SaveData,
    ) -> Result<usize> {
        let tx = self.conn.transaction()?;

        tx.execute(
            "INSERT OR REPLACE INTO snapshots
                (source_file, game_date, game_year, save_version, content_hash)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![source_file, data.game_date, data.game_year, save_version, content_hash],
        )?;
        let snapshot_id = tx.last_insert_rowid();

        let mut written = 0usize;
        // Resolve a country reference (full handle or low-24-bit index) to its id,
        // so laws can be attributed to countries within this snapshot.
        let mut ref_to_id: HashMap<i64, i64> = HashMap::new();
        {
            let mut find_country = tx.prepare_cached("SELECT country_id FROM dim_country WHERE tag = ?1")?;
            let mut new_country =
                tx.prepare_cached("INSERT INTO dim_country (tag) VALUES (?1) RETURNING country_id")?;
            let mut ins = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_country
                    (snapshot_id, country_id, gdp, population, literacy, prestige,
                     gold_reserves, avg_sol, govt_type)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?;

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
                ins.execute(params![
                    snapshot_id,
                    country_id,
                    c.gdp,
                    c.population.map(|p| p.round() as i64),
                    c.literacy,
                    c.prestige,
                    c.gold_reserves,
                    c.avg_sol,
                    c.government,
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
                    (snapshot_id, state_id, building_type_id, levels, building_count)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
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
                ins_b.execute(params![snapshot_id, b.state_id, bt_id, b.levels, b.count])?;
            }
        }

        // Military: combat units aggregated per country (army vs navy).
        {
            let mut ins_m = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_military
                    (snapshot_id, country_id, army_units, navy_units, army_power, navy_power)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for m in &data.military {
                if let Some(&country_id) = ref_to_id.get(&m.country_ref) {
                    ins_m.execute(params![
                        snapshot_id,
                        country_id,
                        m.army_units,
                        m.navy_units,
                        m.army_power,
                        m.navy_power
                    ])?;
                }
            }
        }

        // Pops aggregated per state/(type, culture, religion).
        {
            let mut ins_p = tx.prepare_cached(
                "INSERT OR REPLACE INTO fact_pop
                    (snapshot_id, state_id, pop_type, culture_id, religion, pop_size, literate, pop_count)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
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
                    p.count
                ])?;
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
