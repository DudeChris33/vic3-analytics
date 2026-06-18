//! Extract one save's snapshot + country records by streaming the binary stream.
//!
//! We drive [`nav`] selectively: capture the top-level `date`, descend into
//! `country_manager.database`, and for each country pull the handful of fields we
//! need, skipping everything else. Peak memory stays tiny — we never materialize
//! the whole 160 MB document.

use std::collections::HashMap;

use anyhow::{Context, Result};
use jomini::binary::{Token, TokenReader, TokenResolver};
use jomini::common::{DateHour, PdsDate};

use crate::nav::{self, Val};

/// One country's metrics at a single point in game-time.
#[derive(Debug, Default)]
pub struct CountryRecord {
    /// The country's `country_manager.database` handle (type<<24 | index).
    pub handle: i64,
    pub tag: String,
    pub is_main: bool,
    pub government: Option<String>,
    pub gdp: Option<f64>,
    pub prestige: Option<f64>,
    pub literacy: Option<f64>,
    pub population: Option<f64>,
    pub avg_sol: Option<f64>,
    pub gold_reserves: Option<f64>,
}

/// One active law assigned to a country.
#[derive(Debug)]
pub struct LawRecord {
    /// References a country by handle or low-24-bit index (resolved at load).
    pub country_ref: i64,
    pub law: String,
}

/// Buildings of one type in one state, aggregated.
#[derive(Debug)]
pub struct BuildingAgg {
    pub state_id: i64,
    pub building_type: String,
    pub levels: i64,
    pub count: i64,
}

/// Pops of one (type, culture, religion) in one state, aggregated.
#[derive(Debug)]
pub struct PopAgg {
    pub state_id: i64,
    pub pop_type: String,
    pub culture_id: i64,
    pub religion: String,
    pub size: f64,
    pub literate: f64,
    pub count: i64,
}

/// A state_region id -> human code (template name), for `dim_state`.
#[derive(Debug)]
pub struct StateInfo {
    pub id: i64,
    pub code: String,
}

/// Combat units aggregated per country, split army vs navy.
#[derive(Debug)]
pub struct MilitaryAgg {
    /// Country handle/index (resolved at load, same as laws).
    pub country_ref: i64,
    pub army_units: i64,
    pub navy_units: i64,
    pub army_power: f64,
    pub navy_power: f64,
}

/// Everything we lift out of a single save file.
pub struct SaveData {
    pub game_date: String, // ISO YYYY-MM-DD
    pub game_year: i32,
    pub countries: Vec<CountryRecord>,
    pub laws: Vec<LawRecord>,
    pub buildings: Vec<BuildingAgg>,
    pub pops: Vec<PopAgg>,
    pub states: Vec<StateInfo>,
    pub military: Vec<MilitaryAgg>,
}

/// Parse a save's raw bytes into a [`SaveData`].
pub fn extract<RES: TokenResolver>(data: &[u8], res: &RES) -> Result<SaveData> {
    let mut r = TokenReader::from_slice(data);
    let mut date_raw: Option<i32> = None;
    let mut countries: Option<Vec<CountryRecord>> = None;
    let mut laws: Option<Vec<LawRecord>> = None;
    let mut buildings: Option<Vec<BuildingAgg>> = None;
    let mut pops: Option<Vec<PopAgg>> = None;
    let mut states: Option<Vec<StateInfo>> = None;

    // Military is a join across managers, so we collect raw pieces during the
    // single pass and assemble `fact_military` afterwards:
    //   army_units  : count of combat units per country
    //   building_country : barracks/conscription building -> owning country
    //   mil_employees    : (workplace building, size) for soldiers + officers pops
    //   formation_country: formation handle -> owning country (incl. fleets)
    //   ships            : (fleet handle, hit_points) per ship
    let mut army_units: HashMap<i64, i64> = HashMap::new();
    let mut building_country: HashMap<i64, i64> = HashMap::new();
    let mut mil_employees: Vec<(i64, f64)> = Vec::new();
    let mut formation_country: HashMap<i64, i64> = HashMap::new();
    let mut ships: Vec<(i64, f64)> = Vec::new();
    let mut seen_units = false;
    let mut seen_formations = false;
    let mut seen_ships = false;

    while let Some(tok) = r.next()? {
        let key = match tok {
            Token::Id(id) => res.resolve(id).map(str::to_string).unwrap_or_default(),
            Token::Quoted(s) | Token::Unquoted(s) => s.to_string(),
            Token::Open => {
                r.skip_container()?;
                continue;
            }
            _ => continue,
        };
        // Consume the '=' then read the first value token.
        let value = match r.next()? {
            Some(Token::Equal) => r.next()?,
            other => other,
        };
        match key.as_str() {
            "date" => {
                if let Some(Token::I32(d)) = value {
                    date_raw = Some(d);
                }
            }
            // Both managers are objects with a `database` child. After extracting
            // the database we `skip_container` to consume the rest of the manager
            // so the top-level walk stays aligned.
            "country_manager" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    countries = Some(extract_countries(&mut r, res)?);
                    r.skip_container()?; // finish country_manager
                }
            }
            "laws" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    laws = Some(extract_laws(&mut r, res)?);
                    r.skip_container()?; // finish laws
                }
            }
            "building_manager" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    buildings = Some(extract_buildings(&mut r, res)?);
                    r.skip_container()?;
                }
            }
            "pops" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    pops = Some(extract_pops(&mut r, res, &mut mil_employees)?);
                    r.skip_container()?;
                }
            }
            "state_region_manager" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    states = Some(extract_states(&mut r, res)?);
                    r.skip_container()?;
                }
            }
            "new_combat_unit_manager" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    extract_combat_units(&mut r, res, &mut army_units, &mut building_country)?;
                    seen_units = true;
                    r.skip_container()?;
                }
            }
            "military_formation_manager" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    extract_formations(&mut r, res, &mut formation_country)?;
                    seen_formations = true;
                    r.skip_container()?;
                }
            }
            "ship_manager" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    extract_ships(&mut r, res, &mut ships)?;
                    seen_ships = true;
                    r.skip_container()?;
                }
            }
            _ => {
                if let Some(Token::Open) = value {
                    r.skip_container()?;
                }
            }
        }

        if countries.is_some()
            && laws.is_some()
            && buildings.is_some()
            && pops.is_some()
            && states.is_some()
            && seen_units
            && seen_formations
            && seen_ships
        {
            break; // have everything we need
        }
    }

    let military = assemble_military(
        army_units,
        building_country,
        mil_employees,
        formation_country,
        ships,
    );

    let date_raw = date_raw.context("no top-level `date` found")?;
    let dh = DateHour::from_binary(date_raw).context("undecodable date")?;
    let iso_full = dh.iso_8601().to_string(); // e.g. "1195-12-01T00"
    let game_date = iso_full.split('T').next().unwrap_or(&iso_full).to_string();

    Ok(SaveData {
        game_date,
        game_year: dh.year() as i32,
        countries: countries.context("no country_manager.database found")?,
        laws: laws.unwrap_or_default(),
        buildings: buildings.unwrap_or_default(),
        pops: pops.unwrap_or_default(),
        states: states.unwrap_or_default(),
        military,
    })
}

/// Join the raw military pieces collected during the pass into per-country rows.
fn assemble_military(
    army_units: HashMap<i64, i64>,
    building_country: HashMap<i64, i64>,
    mil_employees: Vec<(i64, f64)>,
    formation_country: HashMap<i64, i64>,
    ships: Vec<(i64, f64)>,
) -> Vec<MilitaryAgg> {
    // country_ref -> (army_units, navy_units, army_power, navy_power)
    let mut acc: HashMap<i64, (i64, i64, f64, f64)> = HashMap::new();
    for (cref, n) in army_units {
        acc.entry(cref).or_default().0 += n;
    }
    // Army manpower = soldiers/officers employment, attributed to the country that
    // owns their workplace (barracks/conscription center, via combat units).
    for (workplace, size) in mil_employees {
        if let Some(&cref) = building_country.get(&workplace) {
            acc.entry(cref).or_default().2 += size;
        }
    }
    // Navy = ships, attributed via fleet -> formation -> country.
    for (fleet, hp) in ships {
        if let Some(&cref) = formation_country.get(&fleet) {
            let e = acc.entry(cref).or_default();
            e.1 += 1;
            e.3 += hp;
        }
    }
    acc.into_iter()
        .map(|(country_ref, (army_units, navy_units, army_power, navy_power))| MilitaryAgg {
            country_ref,
            army_units,
            navy_units,
            army_power,
            navy_power,
        })
        .collect()
}

/// Iterate `database` entries (positioned inside it); parse each country object.
fn extract_countries<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Vec<CountryRecord>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut out = Vec::new();
    while let Some((id, val)) = nav::next_entry(r, res)? {
        match val {
            Val::Object => {
                if let Some(mut rec) = parse_country(r, res)? {
                    rec.handle = id.parse().unwrap_or(0);
                    out.push(rec);
                }
            }
            Val::Scalar(..) => {} // dead/placeholder slot
        }
    }
    Ok(out)
}

/// Iterate `laws.database` entries; record each active law and its country ref.
fn extract_laws<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Vec<LawRecord>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut out = Vec::new();
    while let Some((_id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut law: Option<String> = None;
        let mut country: Option<i64> = None;
        let mut active = false;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("law", Val::Scalar(s, _)) => law = Some(s),
                ("country", Val::Scalar(s, _)) => country = s.parse().ok(),
                ("active", Val::Scalar(s, _)) => active = s == "true",
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if active {
            if let (Some(law), Some(country_ref)) = (law, country) {
                out.push(LawRecord { law, country_ref });
            }
        }
    }
    Ok(out)
}

/// Parse one country object (positioned inside it), consuming through its close.
fn parse_country<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Option<CountryRecord>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut rec = CountryRecord::default();
    while let Some((key, val)) = nav::next_entry(r, res)? {
        match (key.as_str(), val) {
            ("definition", Val::Scalar(s, _)) => rec.tag = s,
            ("is_main_tag", Val::Scalar(s, _)) => rec.is_main = s == "true",
            ("government", Val::Scalar(s, _)) => rec.government = Some(s),
            ("gdp", Val::Object) => rec.gdp = read_trend_current(r, res)?,
            ("prestige", Val::Object) => rec.prestige = read_trend_current(r, res)?,
            ("literacy", Val::Object) => rec.literacy = read_trend_current(r, res)?,
            ("budget", Val::Object) => {
                let m = read_object_scalars(r, res, &["money"])?;
                rec.gold_reserves = m.get("money").copied();
            }
            ("pop_statistics", Val::Object) => {
                let m = read_object_scalars(
                    r,
                    res,
                    &["population_by_strata", "primary_cultures_standard_of_living"],
                )?;
                rec.population = m.get("population_by_strata").copied();
                rec.avg_sol = m.get("primary_cultures_standard_of_living").copied();
            }
            // Any other container we don't care about: skip it whole.
            (_, Val::Object) => r.skip_container()?,
            (_, Val::Scalar(..)) => {}
        }
    }

    if rec.tag.is_empty() {
        Ok(None)
    } else {
        Ok(Some(rec))
    }
}

/// Iterate `building_manager.database`; aggregate levels & counts per (state, type).
fn extract_buildings<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Vec<BuildingAgg>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut agg: HashMap<(i64, String), (i64, i64)> = HashMap::new();
    while let Some((_id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut btype: Option<String> = None;
        let mut state: Option<i64> = None;
        let mut levels: i64 = 0;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("building", Val::Scalar(s, _)) => btype = Some(s),
                ("state", Val::Scalar(s, _)) => state = s.parse().ok(),
                ("levels", Val::Scalar(s, _)) => levels = s.parse().unwrap_or(0),
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if let (Some(bt), Some(st)) = (btype, state) {
            let e = agg.entry((st, bt)).or_insert((0, 0));
            e.0 += levels;
            e.1 += 1;
        }
    }
    Ok(agg
        .into_iter()
        .map(|((state_id, building_type), (levels, count))| BuildingAgg {
            state_id,
            building_type,
            levels,
            count,
        })
        .collect())
}

/// Iterate `pops.database`; aggregate size/literacy/count per (state, type,
/// culture, religion). Also append soldiers'/officers' (workplace, size) to
/// `mil_employees` for the military join.
fn extract_pops<RES, R>(
    r: &mut TokenReader<R>,
    res: &RES,
    mil_employees: &mut Vec<(i64, f64)>,
) -> Result<Vec<PopAgg>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    type Key = (i64, String, i64, String);
    let mut agg: HashMap<Key, (f64, f64, i64)> = HashMap::new();
    while let Some((_id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut pop_type = String::new();
        let mut location: Option<i64> = None;
        let mut culture_id: i64 = -1;
        let mut religion = String::new();
        let mut workplace: Option<i64> = None;
        let (mut workforce, mut dependents, mut literate) = (0.0f64, 0.0f64, 0.0f64);
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("type", Val::Scalar(s, _)) => pop_type = s,
                ("location", Val::Scalar(s, _)) => location = s.parse().ok(),
                ("culture", Val::Scalar(s, _)) => culture_id = s.parse().unwrap_or(-1),
                ("religion", Val::Scalar(s, _)) => religion = s,
                ("workplace", Val::Scalar(s, _)) => workplace = s.parse().ok(),
                ("workforce", Val::Scalar(s, _)) => workforce = s.parse().unwrap_or(0.0),
                ("dependents", Val::Scalar(s, _)) => dependents = s.parse().unwrap_or(0.0),
                ("num_literate", Val::Scalar(s, _)) => literate = s.parse().unwrap_or(0.0),
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        let size = workforce + dependents;
        if (pop_type == "soldiers" || pop_type == "officers") && workplace.is_some() {
            mil_employees.push((workplace.unwrap(), size));
        }
        if let Some(loc) = location {
            let e = agg.entry((loc, pop_type, culture_id, religion)).or_insert((0.0, 0.0, 0));
            e.0 += size;
            e.1 += literate;
            e.2 += 1;
        }
    }
    Ok(agg
        .into_iter()
        .map(|((state_id, pop_type, culture_id, religion), (size, literate, count))| PopAgg {
            state_id,
            pop_type,
            culture_id,
            religion,
            size,
            literate,
            count,
        })
        .collect())
}

/// Iterate `new_combat_unit_manager.database` (army battalions): count units per
/// country and record each unit's barracks `building` -> country.
fn extract_combat_units<RES, R>(
    r: &mut TokenReader<R>,
    res: &RES,
    army_units: &mut HashMap<i64, i64>,
    building_country: &mut HashMap<i64, i64>,
) -> Result<()>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    while let Some((_id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut country: Option<i64> = None;
        let mut building: Option<i64> = None;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("country", Val::Scalar(s, _)) => country = s.parse().ok(),
                ("building", Val::Scalar(s, _)) => building = s.parse().ok(),
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if let Some(c) = country {
            *army_units.entry(c).or_insert(0) += 1;
            if let Some(b) = building {
                building_country.entry(b).or_insert(c);
            }
        }
    }
    Ok(())
}

/// Iterate `military_formation_manager.database`: map each formation handle (army
/// or fleet) to its owning country.
fn extract_formations<RES, R>(
    r: &mut TokenReader<R>,
    res: &RES,
    formation_country: &mut HashMap<i64, i64>,
) -> Result<()>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    while let Some((id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let formation_id: i64 = id.parse().unwrap_or(-1);
        let mut country: Option<i64> = None;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("country", Val::Scalar(s, _)) => country = s.parse().ok(),
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if let Some(c) = country {
            formation_country.insert(formation_id, c);
        }
    }
    Ok(())
}

/// Iterate `ship_manager.database`: record each ship's `fleet` handle + hit points.
fn extract_ships<RES, R>(
    r: &mut TokenReader<R>,
    res: &RES,
    ships: &mut Vec<(i64, f64)>,
) -> Result<()>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    while let Some((_id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut fleet: Option<i64> = None;
        let mut hit_points = 0.0f64;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("fleet", Val::Scalar(s, _)) => fleet = s.parse().ok(),
                ("hit_points", Val::Scalar(s, _)) => hit_points = s.parse().unwrap_or(0.0),
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if let Some(f) = fleet {
            ships.push((f, hit_points));
        }
    }
    Ok(())
}

/// Iterate `state_region_manager.database`; map state id -> template code.
fn extract_states<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Vec<StateInfo>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut out = Vec::new();
    while let Some((id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut code: Option<String> = None;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("template", Val::Scalar(s, _)) => code = Some(s),
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if let Some(code) = code {
            out.push(StateInfo { id: id.parse().unwrap_or(-1), code });
        }
    }
    Ok(out)
}

/// Read a Vic3 trend object (positioned inside it) and return the current value:
/// the sum across channels of each channel's most-recent sample.
fn read_trend_current<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Option<f64>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut total: Option<f64> = None;
    while let Some((key, val)) = nav::next_entry(r, res)? {
        match (key.as_str(), val) {
            ("channels", Val::Object) => {
                while let Some((_cid, cv)) = nav::next_entry(r, res)? {
                    let Val::Object = cv else { continue };
                    let mut chan_last: Option<f64> = None;
                    while let Some((ck, cvv)) = nav::next_entry(r, res)? {
                        match (ck.as_str(), cvv) {
                            ("values", Val::Object) => chan_last = nav::read_last_scalar(r, res)?,
                            (_, Val::Object) => r.skip_container()?,
                            (_, Val::Scalar(..)) => {}
                        }
                    }
                    if let Some(v) = chan_last {
                        total = Some(total.unwrap_or(0.0) + v);
                    }
                }
            }
            (_, Val::Object) => r.skip_container()?,
            (_, Val::Scalar(..)) => {}
        }
    }
    Ok(total)
}

/// Read an object (positioned inside it) and collect the named scalar fields as
/// f64, skipping everything else. Last value wins on duplicate keys.
fn read_object_scalars<RES, R>(
    r: &mut TokenReader<R>,
    res: &RES,
    wanted: &[&str],
) -> Result<HashMap<String, f64>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut out = HashMap::new();
    while let Some((key, val)) = nav::next_entry(r, res)? {
        match val {
            Val::Scalar(s, _) if wanted.contains(&key.as_str()) => {
                if let Ok(v) = s.parse::<f64>() {
                    out.insert(key, v);
                }
            }
            Val::Object => r.skip_container()?,
            Val::Scalar(..) => {}
        }
    }
    Ok(out)
}
