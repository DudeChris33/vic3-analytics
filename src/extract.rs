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

/// Vic3 stores pop-count fields as fixed-point f64 (raw i64 ÷ 100000), but they are
/// actual people counts — the raw integer is the real value. Multiply decoded
/// counts by this to recover real people (matches the in-game ~1.8B world pop).
const POP_SCALE: f64 = 100_000.0;

/// Pop types excluded from all aggregation (and thus all charts). `peasants_irreplaceable`
/// is a bookkeeping pop type that distorts breakdowns.
const EXCLUDED_POP_TYPES: &[&str] = &["peasants_irreplaceable"];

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
    // Group 1: pop_statistics breakdown.
    pub population_lower: Option<f64>,
    pub population_middle: Option<f64>,
    pub population_upper: Option<f64>,
    pub population_radicals: Option<f64>,
    pub population_loyalists: Option<f64>,
    pub pop_participants: Option<f64>,
    pub primary_pop: Option<f64>,
    pub workforce_salaried: Option<f64>,
    pub workforce_subsist: Option<f64>,
    pub workforce_unemployed: Option<f64>,
    pub workforce_gov: Option<f64>,
    pub workforce_military: Option<f64>,
    pub workforce_laborer: Option<f64>,
    pub total_wealth: Option<f64>,
    // Group 2: budget.
    pub weekly_income: Option<f64>,
    pub weekly_expenses: Option<f64>,
    pub base_wage: Option<f64>,
    pub avg_productivity: Option<f64>,
    pub credit: Option<f64>,
    pub principal: Option<f64>,
    pub investment_pool: Option<f64>,
    // Phase 3 (Tier A): additional headline / budget / pop_statistics scalars.
    pub infamy: Option<f64>,
    pub merchant_marine_shortage: Option<f64>,
    pub gov_cash_reserves: Option<f64>,
    pub building_income: Option<f64>,
    pub building_expense: Option<f64>,
    pub military_pol_strength: Option<f64>,
    pub pop_eligible_voters: Option<f64>,
    pub population_slaves: Option<f64>,
    pub population_slave_workforce: Option<f64>,
    pub slave_sol: Option<f64>,
    /// `counters.legitimacy` (integer; stored as REAL).
    pub legitimacy: Option<f64>,
    /// `country_type` scalar (`recognized` / `unrecognized`).
    pub country_type: Option<String>,
    /// `pop_radicals_and_loyalists_statistics.radicals_increase` / `_decrease`
    /// (weekly flow; their difference is the net radicalization rate).
    pub radicals_increase: Option<f64>,
    pub radicals_decrease: Option<f64>,
    /// Economic market: `market` (the market's id) and `market_capital` (capital
    /// country ref, resolved to a country_id at load). Used for per-market rollups.
    pub market_id: Option<i64>,
    pub market_capital_ref: Option<i64>,
    // Phase 3 (Tier B): budget income/expense line items (line_item, kind, amount).
    pub budget_lines: Vec<(String, &'static str, f64)>,
    /// Budget spend per building, `(building_code, kind, amount)`, summed across
    /// budget categories (db.rs rolls these up per building type).
    pub budget_building: Vec<(String, &'static str, f64)>,
    // Group 3 rankings, Group 12 tech_count and Group 15 event counts reference
    // countries by ref (different managers), so they are carried in their own
    // collections and joined to fact_country via ref_to_id at load.
}

/// One country's ranking entry from the (flat-array) `country_rankings`.
#[derive(Debug)]
pub struct RankingRecord {
    /// References a country by handle or low-24-bit index (resolved at load).
    pub country_ref: i64,
    pub score: Option<f64>,
    pub prestige: Option<f64>,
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
    // Group 10 (staffing/throughput are AVG across the group; rest are SUM).
    pub staffing: Option<f64>,
    pub throughput: Option<f64>,
    pub goods_cost: Option<f64>,
    pub profit: Option<f64>,
    pub income_taxes: Option<f64>,
    pub dividends: Option<f64>,
}

/// Per-state, per-good production output (quantity), summed across all buildings in
/// the state. Source: `building_manager.database[*].output_goods.goods.<idx>.value`
/// (already the net of the building's active production methods). Rolled up to a
/// country via `fact_state`; valued at the good's base price in the dashboard.
#[derive(Debug)]
pub struct StateGoodsOutput {
    pub state_id: i64,
    pub goods_id: i64,
    pub output: f64,
}

/// One building-ownership entry (source: `building_ownership_manager.database[*]`).
/// `owner_ref` = identity.country; `building_id` resolves to a state→country
/// (the location) at load via the building→state map and `fact_state`.
#[derive(Debug)]
pub struct BuildingOwnershipRecord {
    pub owner_ref: i64,
    pub building_id: i64,
    pub levels: f64,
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
    // Group 9 (pop_size-weighted avgs / sums; absent fields stay None).
    pub wealth: Option<f64>,
    pub political_strength: Option<f64>,
    pub food_security: Option<f64>,
    pub acceptance_value: Option<f64>,
}

/// One interest group of one country (source: `interest_groups.database[*]`).
#[derive(Debug)]
pub struct IgRecord {
    pub country_ref: i64,
    pub ig_type: String,
    pub clout: Option<f64>,
    pub radicals_pol_str: Option<f64>,
    pub loyalists_pol_str: Option<f64>,
    pub approval: Option<f64>,
    pub in_government: Option<i64>,
}

/// Companies aggregated per country (source: `companies.database[*]`).
#[derive(Debug)]
pub struct CompanyAgg {
    pub country_ref: i64,
    pub count: i64,
    pub profit: f64,
    pub revenue: f64,
}

/// One company (source: `companies.database[*]`), kept individually for per-company
/// charts. `building_count` = number of `regional_hqs` (the buildings it operates).
#[derive(Debug)]
pub struct CompanyDetailRecord {
    pub company_id: i64,
    pub country_ref: i64,
    pub company_type: String,
    pub prosperity: Option<f64>,
    pub cumulative_profit: f64, // profit_trend current
    pub building_count: i64,
}

/// Pops aggregated per (state, interest-group-support index), support-weighted
/// (source: pop `interest_group_support_data.interest_group_support_array`). The
/// movement variant is identical but keyed by `political_movement_support` id.
#[derive(Debug)]
pub struct PopSupportAgg {
    pub state_id: i64,
    pub key: i64,    // ig index, or political-movement id
    pub size: f64,   // Σ pop_size · support_fraction
    pub literate: f64, // Σ num_literate · support_fraction
    pub wealth: Option<f64>, // size-weighted avg wealth across the supporting pops
}

/// Accumulator for `PopSupportAgg`: support-weighted sums per (state, key).
#[derive(Default)]
struct SupportAcc {
    size: f64,        // Σ size·frac
    literate: f64,    // Σ literate·frac
    wealth_w: f64,    // Σ wealth·size·frac (divided by `size` to get the weighted avg)
}

/// Drain a support accumulator map into `PopSupportAgg` rows.
fn support_rows(agg: HashMap<(i64, i64), SupportAcc>) -> Vec<PopSupportAgg> {
    agg.into_iter()
        .map(|((state_id, key), a)| PopSupportAgg {
            state_id,
            key,
            size: a.size,
            literate: a.literate,
            wealth: if a.size > 0.0 { Some(a.wealth_w / a.size) } else { None },
        })
        .collect()
}

/// A state_region id -> human code (template name), for `dim_state`.
#[derive(Debug)]
pub struct StateInfo {
    pub id: i64,
    pub code: String,
}

/// One owned-state instance per snapshot (source: `timed_modifiers.database[*]`).
/// `state_id` matches `pops.location` / `building.state`; `country_ref` resolves
/// (handle or low-24-bit index) to the owning country at load.
#[derive(Debug)]
pub struct StateRecord {
    pub state_id: i64,
    pub country_ref: Option<i64>,
    pub incorporated: Option<i64>, // 0/1 from the `incorporation` float
    pub infrastructure: Option<f64>,
    pub infrastructure_usage: Option<f64>,
    pub trade_capacity: Option<f64>,
    pub trade_capacity_usage: Option<f64>,
    pub wage: Option<f64>, // pop_statistics.wage
    pub arable_land: Option<f64>,
    // Phase 3 (Tier A): additional per-state scalars.
    pub devastation: Option<f64>,
    pub colony_progress: Option<f64>,
    pub land: Option<f64>,
    pub base_pop_bureaucracy_cost: Option<f64>,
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
    // Group 5: combat-unit detail.
    pub total_manpower: Option<f64>,
    pub avg_veterancy: Option<f64>,
    // Group 6: formation detail.
    pub formation_count: Option<i64>,
    pub avg_organization: Option<f64>,
}

/// A pact between two countries (source: `pacts.database[*]`).
#[derive(Debug)]
pub struct PactRecord {
    pub country_ref: i64, // targets.first
    pub action: String,
    pub target_ref: Option<i64>, // targets.second
}

/// A civil war keyed by origin country (source: `civil_war.database[*]`).
#[derive(Debug)]
pub struct CivilWarRecord {
    pub country_ref: i64,
    pub progress: Option<f64>,
}

/// A political movement (source: `political_movement_manager.database[*]`).
#[derive(Debug)]
pub struct MovementRecord {
    pub country_ref: i64,
    pub radicalism: Option<f64>,
}

/// A famine, keyed by a state handle resolved to a country at load (Group 18).
#[derive(Debug)]
pub struct FamineRecord {
    pub state_ref: i64,
}

/// A power bloc (source: `power_bloc_manager.database[*]`).
#[derive(Debug)]
pub struct PowerBlocRecord {
    pub bloc_name: String,
    pub leader_ref: Option<i64>,
    pub cohesion: Option<f64>,
}

/// A strait (source: `strait_manager.database[*]`). Toll rates are raw token ids.
#[derive(Debug)]
pub struct StraitRecord {
    pub definition: String,
    pub first_toll: Option<i64>,
    pub second_toll: Option<i64>,
}

/// Per-religion fervor / war casualties (source: `religion.database[*]`).
#[derive(Debug)]
pub struct CultureRecord {
    /// `cultures.database` key = the numeric culture id used by `pop.culture`.
    pub id: i64,
    pub name: String,
    pub fervor: Option<f64>,
    pub war_casualties: Option<f64>,
}

/// One battle (source: `battle_manager.database[*]`). World-level scatter point.
#[derive(Debug)]
pub struct BattleRecord {
    pub battle_id: i64,
    pub attacker_battalions: Option<f64>,
    pub defender_battalions: Option<f64>,
    pub attacker_manpower: Option<f64>,
    pub defender_manpower: Option<f64>,
    pub attacker_morale: Option<f64>,
    pub defender_morale: Option<f64>,
    pub power_ratio: Option<f64>,
}

/// Per-country election confidence (source: `election_manager.database[*]`).
#[derive(Debug)]
pub struct ElectionRecord {
    pub country_ref: i64,
    pub electoral_confidence: Option<f64>,
}

/// One institution of one country (source: `institutions.database[*]`).
#[derive(Debug)]
pub struct InstitutionRecord {
    pub country_ref: i64,
    pub institution: String,
    pub investment: Option<f64>,
    pub growth: Option<f64>,
}

/// World-level counters for one snapshot (Group 13).
#[derive(Debug, Default)]
pub struct Globals {
    pub avg_prestige: Option<f64>,
    pub highest_prestige: Option<f64>,
    pub war_count: Option<i64>,
    /// Count of `war_manager.database` entries with `dead = false` (active wars).
    pub active_war_count: Option<i64>,
    /// Top-level `counters` cumulative tallies (the mod tracks these world-wide).
    pub harvest_conditions: Option<i64>,
    pub constructions_progressed: Option<i64>,
    pub diplomatic_play_participants: Option<i64>,
}

/// Everything we lift out of a single save file.
pub struct SaveData {
    pub game_date: String, // ISO YYYY-MM-DD
    pub game_year: i32,
    /// Top-level `playthrough_id` UUID — the campaign's stable, intrinsic identity.
    pub playthrough_id: String,
    /// `meta_data.version` (e.g. "1.13.8").
    pub save_version: Option<String>,
    /// `meta_data.mods` in load order (last is typically the total-conversion).
    pub mods: Vec<String>,
    pub countries: Vec<CountryRecord>,
    pub laws: Vec<LawRecord>,
    pub buildings: Vec<BuildingAgg>,
    /// Per-(state, good) production output quantity (from buildings' `output_goods`).
    pub building_output: Vec<StateGoodsOutput>,
    pub pops: Vec<PopAgg>,
    pub states: Vec<StateInfo>,
    pub state_facts: Vec<StateRecord>,
    pub military: Vec<MilitaryAgg>,
    pub rankings: Vec<RankingRecord>,
    pub interest_groups: Vec<IgRecord>,
    pub companies: Vec<CompanyAgg>,
    pub company_details: Vec<CompanyDetailRecord>,
    /// Pops by interest-group support (per state × IG index), support-weighted.
    pub pop_ig: Vec<PopSupportAgg>,
    /// Pops by political-movement support (per state × movement id), support-weighted.
    pub pop_movement: Vec<PopSupportAgg>,
    pub building_ownership: Vec<BuildingOwnershipRecord>,
    /// building id -> state id (for resolving ownership location to a country).
    pub building_state: HashMap<i64, i64>,
    /// country ref -> count of acquired technologies (Group 12).
    pub tech_counts: Vec<(i64, i64)>,
    // Groups 13–22.
    pub globals: Globals,
    pub pacts: Vec<PactRecord>,
    pub civil_wars: Vec<CivilWarRecord>,
    pub movements: Vec<MovementRecord>,
    pub famines: Vec<FamineRecord>,
    pub power_blocs: Vec<PowerBlocRecord>,
    pub straits: Vec<StraitRecord>,
    pub market_prices: Vec<(i64, f64)>,
    pub cultures: Vec<CultureRecord>,
    // Phase 3 (Tier C).
    pub battles: Vec<BattleRecord>,
    pub elections: Vec<ElectionRecord>,
    pub institutions: Vec<InstitutionRecord>,
    /// (country_ref, tension) from relations.first.country.
    pub relations: Vec<(i64, f64)>,
    /// (country_ref, war_support) per war participant.
    pub war_supports: Vec<(i64, f64)>,
    // Group 15 per-country event counts (country ref -> count).
    pub diplo_counts: HashMap<i64, i64>,
    pub decree_counts: HashMap<i64, i64>,
    pub treaty_counts: HashMap<i64, i64>,
    pub party_counts: HashMap<i64, i64>,
}

/// Parse a save's raw bytes into a [`SaveData`].
pub fn extract<RES: TokenResolver>(data: &[u8], res: &RES) -> Result<SaveData> {
    let mut r = TokenReader::from_slice(data);
    let mut date_raw: Option<i32> = None;
    let mut playthrough_id: Option<String> = None;
    let mut save_version: Option<String> = None;
    let mut mods: Vec<String> = Vec::new();
    let mut countries: Option<Vec<CountryRecord>> = None;
    let mut laws: Option<Vec<LawRecord>> = None;
    let mut buildings: Option<Vec<BuildingAgg>> = None;
    let mut pops: Option<Vec<PopAgg>> = None;
    let mut states: Option<Vec<StateInfo>> = None;
    let mut state_facts: Vec<StateRecord> = Vec::new();
    let mut rankings: Vec<RankingRecord> = Vec::new();
    let mut interest_groups: Vec<IgRecord> = Vec::new();
    let mut companies: Vec<CompanyAgg> = Vec::new();
    let mut company_details: Vec<CompanyDetailRecord> = Vec::new();
    // Pop support aggregation: (state_id, key) -> (size·frac, literate·frac, wealth·size·frac).
    let mut ig_agg: HashMap<(i64, i64), SupportAcc> = HashMap::new();
    let mut mov_agg: HashMap<(i64, i64), SupportAcc> = HashMap::new();
    let mut building_ownership: Vec<BuildingOwnershipRecord> = Vec::new();
    let mut building_state: HashMap<i64, i64> = HashMap::new();
    // (state_id, goods_idx) -> summed output quantity across the state's buildings.
    let mut goods_output: HashMap<(i64, i64), f64> = HashMap::new();
    let mut tech_counts: Vec<(i64, i64)> = Vec::new();
    let mut globals = Globals::default();
    let mut pacts: Vec<PactRecord> = Vec::new();
    let mut civil_wars: Vec<CivilWarRecord> = Vec::new();
    let mut movements: Vec<MovementRecord> = Vec::new();
    let mut famines: Vec<FamineRecord> = Vec::new();
    let mut power_blocs: Vec<PowerBlocRecord> = Vec::new();
    let mut straits: Vec<StraitRecord> = Vec::new();
    let mut market_prices: Vec<(i64, f64)> = Vec::new();
    let mut cultures: Vec<CultureRecord> = Vec::new();
    let mut battles: Vec<BattleRecord> = Vec::new();
    let mut elections: Vec<ElectionRecord> = Vec::new();
    let mut institutions: Vec<InstitutionRecord> = Vec::new();
    let mut relations: Vec<(i64, f64)> = Vec::new();
    let mut war_supports: Vec<(i64, f64)> = Vec::new();
    let mut diplo_counts: HashMap<i64, i64> = HashMap::new();
    let mut decree_counts: HashMap<i64, i64> = HashMap::new();
    let mut treaty_counts: HashMap<i64, i64> = HashMap::new();
    let mut party_counts: HashMap<i64, i64> = HashMap::new();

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
    // Group 5/6 detail accumulators (country_ref -> metric).
    let mut unit_manpower: HashMap<i64, f64> = HashMap::new();
    let mut unit_vet: HashMap<i64, (f64, i64)> = HashMap::new(); // (sum, count) for AVG
    let mut formation_org: HashMap<i64, (f64, i64)> = HashMap::new(); // (sum, count) for AVG
    let mut formation_count: HashMap<i64, i64> = HashMap::new();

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
            // Campaign identity: a top-level UUID string, stable across the
            // playthrough's autosaves. Captured immediately into an owned String
            // (no `r.next()` while the borrowed token is alive).
            "playthrough_id" => {
                if let Some(Token::Quoted(s)) | Some(Token::Unquoted(s)) = value {
                    playthrough_id = Some(s.to_string());
                }
            }
            // Save header: version + mod list (for campaign self-description/naming).
            // `extract_meta` consumes the whole `meta_data` object (its `next_entry`
            // walk eats the closing brace), so no trailing skip_container is needed.
            "meta_data" => {
                if let Some(Token::Open) = value {
                    let (v, m) = extract_meta(&mut r, res)?;
                    save_version = v;
                    mods = m;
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
            // `country_rankings` is a flat object (not a `database`): scalar
            // `average_prestige`/`highest_prestige` plus a `country_rankings`
            // array of per-country ranking entries.
            "country_rankings" => {
                if let Some(Token::Open) = value {
                    let (avg, high, rk) = extract_rankings(&mut r, res)?;
                    globals.avg_prestige = avg;
                    globals.highest_prestige = high;
                    rankings = rk;
                }
            }
            "pacts" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    pacts = extract_pacts(&mut r, res)?;
                    r.skip_container()?;
                }
            }
            "civil_war" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    civil_wars = extract_civil_wars(&mut r, res)?;
                    r.skip_container()?;
                }
            }
            "political_movement_manager" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    movements = extract_movements(&mut r, res)?;
                    r.skip_container()?;
                }
            }
            "famine_manager" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    famines = extract_famines(&mut r, res)?;
                    r.skip_container()?;
                }
            }
            "power_bloc_manager" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    power_blocs = extract_power_blocs(&mut r, res)?;
                    r.skip_container()?;
                }
            }
            "strait_manager" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    straits = extract_straits(&mut r, res)?;
                    r.skip_container()?;
                }
            }
            "market_manager" => {
                if let Some(Token::Open) = value {
                    market_prices = extract_market_prices(&mut r, res)?;
                    // extract_market_prices consumes the world_market subtree only;
                    // skip the remainder of market_manager.
                    r.skip_container()?;
                }
            }
            // Per-culture fervor/war-casualties. (Pre-token-fix this DB was reached
            // under the mislabelled key `religion`; with a correct token table it is
            // its true top-level key `cultures`.)
            "cultures" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    cultures = extract_cultures(&mut r, res)?;
                    r.skip_container()?;
                }
            }
            "war_manager" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    let (count, active, supports) = extract_wars(&mut r, res)?;
                    globals.war_count = Some(count);
                    globals.active_war_count = Some(active);
                    war_supports = supports;
                    r.skip_container()?;
                }
            }
            "battle_manager" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    battles = extract_battles(&mut r, res)?;
                    r.skip_container()?;
                }
            }
            "election_manager" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    elections = extract_elections(&mut r, res)?;
                    r.skip_container()?;
                }
            }
            "institutions" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    institutions = extract_institutions(&mut r, res)?;
                    r.skip_container()?;
                }
            }
            "relations" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    relations = extract_relations(&mut r, res)?;
                    r.skip_container()?;
                }
            }
            "diplomatic_plays" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    diplo_counts = count_by_country(&mut r, res, &["initiator", "target"])?;
                    r.skip_container()?;
                }
            }
            "decree_manager" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    decree_counts = count_by_country(&mut r, res, &["owner"])?;
                    r.skip_container()?;
                }
            }
            "treaty_article_manager" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    treaty_counts =
                        count_by_country(&mut r, res, &["source_country", "target_country"])?;
                    r.skip_container()?;
                }
            }
            "parties" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    party_counts = count_by_country(&mut r, res, &["country"])?;
                    r.skip_container()?;
                }
            }
            "interest_groups" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    interest_groups = extract_interest_groups(&mut r, res)?;
                    r.skip_container()?;
                }
            }
            "companies" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    companies = extract_companies(&mut r, res, &mut company_details)?;
                    r.skip_container()?;
                }
            }
            // Top-level world-counter tallies (cumulative). num_countries/num_power_blocs
            // are NOT taken from here — those are derived by counting live entries, which
            // is more meaningful than the mod's cumulative counter values.
            "counters" => {
                if let Some(Token::Open) = value {
                    let m = read_object_scalars(
                        &mut r,
                        res,
                        &["harvest_conditions", "constructions_progressed", "diplomatic_play_participants"],
                    )?;
                    globals.harvest_conditions = m.get("harvest_conditions").map(|v| *v as i64);
                    globals.constructions_progressed =
                        m.get("constructions_progressed").map(|v| *v as i64);
                    globals.diplomatic_play_participants =
                        m.get("diplomatic_play_participants").map(|v| *v as i64);
                }
            }
            "building_manager" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    buildings =
                        Some(extract_buildings(&mut r, res, &mut building_state, &mut goods_output)?);
                    r.skip_container()?;
                }
            }
            "building_ownership_manager" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    building_ownership = extract_building_ownership(&mut r, res)?;
                    r.skip_container()?;
                }
            }
            "technology" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    tech_counts = extract_technology(&mut r, res)?;
                    r.skip_container()?;
                }
            }
            "pops" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    pops = Some(extract_pops(
                        &mut r,
                        res,
                        &mut mil_employees,
                        &mut ig_agg,
                        &mut mov_agg,
                    )?);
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
            // The owned-state-instance DB — source of the state→country map and
            // per-state metrics (Group 4). (Pre-token-fix this was reached under the
            // mislabelled key `timed_modifiers`; with a correct token table it is its
            // true top-level key `states`.)
            "states" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    state_facts = extract_state_facts(&mut r, res)?;
                    r.skip_container()?;
                }
            }
            "new_combat_unit_manager" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    extract_combat_units(
                        &mut r,
                        res,
                        &mut army_units,
                        &mut building_country,
                        &mut unit_manpower,
                        &mut unit_vet,
                    )?;
                    r.skip_container()?;
                }
            }
            "military_formation_manager" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    extract_formations(
                        &mut r,
                        res,
                        &mut formation_country,
                        &mut formation_org,
                        &mut formation_count,
                    )?;
                    r.skip_container()?;
                }
            }
            "ship_manager" => {
                if let Some(Token::Open) = value {
                    nav::enter(&mut r, res, "database")?;
                    extract_ships(&mut r, res, &mut ships)?;
                    r.skip_container()?;
                }
            }
            _ => {
                if let Some(Token::Open) = value {
                    r.skip_container()?;
                }
            }
        }

        // NOTE: no early break — we now extract managers spread across the whole
        // file (country_rankings, and more in later groups), so we scan to EOF.
        // The per-section cost is dominated by the sections we descend, not the
        // cheap top-level skips, so a full pass is the safe, correct choice.
    }

    let military = assemble_military(
        army_units,
        building_country,
        mil_employees,
        formation_country,
        ships,
        unit_manpower,
        unit_vet,
        formation_org,
        formation_count,
    );

    let date_raw = date_raw.context("no top-level `date` found")?;
    let dh = DateHour::from_binary(date_raw).context("undecodable date")?;
    let iso_full = dh.iso_8601().to_string(); // e.g. "1195-12-01T00"
    let game_date = iso_full.split('T').next().unwrap_or(&iso_full).to_string();

    let playthrough_id = playthrough_id.context("no top-level `playthrough_id` found")?;

    Ok(SaveData {
        game_date,
        game_year: dh.year() as i32,
        playthrough_id,
        save_version,
        mods,
        countries: countries.context("no country_manager.database found")?,
        laws: laws.unwrap_or_default(),
        buildings: buildings.unwrap_or_default(),
        building_output: goods_output
            .into_iter()
            .map(|((state_id, goods_id), output)| StateGoodsOutput { state_id, goods_id, output })
            .collect(),
        pops: pops.unwrap_or_default(),
        states: states.unwrap_or_default(),
        state_facts,
        military,
        rankings,
        interest_groups,
        companies,
        company_details,
        pop_ig: support_rows(ig_agg),
        pop_movement: support_rows(mov_agg),
        building_ownership,
        building_state,
        tech_counts,
        globals,
        pacts,
        civil_wars,
        movements,
        famines,
        power_blocs,
        straits,
        market_prices,
        cultures,
        battles,
        elections,
        institutions,
        relations,
        war_supports,
        diplo_counts,
        decree_counts,
        treaty_counts,
        party_counts,
    })
}

/// Read the `meta_data` header object (reader positioned inside it) and return
/// `(version, mods)`. `next_entry` consumes the object's closing brace, so the
/// caller needs no trailing `skip_container`. `mods` is a scalar array (no `=`),
/// so it is read with `nav::read_string_array`, not `next_entry`.
fn extract_meta<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<(Option<String>, Vec<String>)>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut version = None;
    let mut mods = Vec::new();
    while let Some((key, val)) = nav::next_entry(r, res)? {
        match (key.as_str(), val) {
            ("version", Val::Scalar(s, _)) => version = Some(s),
            ("mods", Val::Object) => mods = nav::read_string_array(r, res)?,
            (_, Val::Object) => r.skip_container()?,
            (_, Val::Scalar(..)) => {}
        }
    }
    Ok((version, mods))
}

/// Join the raw military pieces collected during the pass into per-country rows.
#[allow(clippy::too_many_arguments)]
fn assemble_military(
    army_units: HashMap<i64, i64>,
    building_country: HashMap<i64, i64>,
    mil_employees: Vec<(i64, f64)>,
    formation_country: HashMap<i64, i64>,
    ships: Vec<(i64, f64)>,
    unit_manpower: HashMap<i64, f64>,
    unit_vet: HashMap<i64, (f64, i64)>,
    formation_org: HashMap<i64, (f64, i64)>,
    formation_count: HashMap<i64, i64>,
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
    // Ensure countries that only appear in the Group 5/6 detail maps still get a row.
    for cref in unit_manpower.keys().chain(formation_count.keys()) {
        acc.entry(*cref).or_default();
    }
    acc.into_iter()
        .map(|(country_ref, (army_units, navy_units, army_power, navy_power))| {
            let total_manpower = unit_manpower.get(&country_ref).copied();
            let avg_veterancy = unit_vet
                .get(&country_ref)
                .filter(|(_, n)| *n > 0)
                .map(|(sum, n)| sum / *n as f64);
            let avg_organization = formation_org
                .get(&country_ref)
                .filter(|(_, n)| *n > 0)
                .map(|(sum, n)| sum / *n as f64);
            MilitaryAgg {
                country_ref,
                army_units,
                navy_units,
                army_power,
                navy_power,
                total_manpower,
                avg_veterancy,
                formation_count: formation_count.get(&country_ref).copied(),
                avg_organization,
            }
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
            ("market", Val::Scalar(s, _)) => rec.market_id = s.parse().ok(),
            ("market_capital", Val::Scalar(s, _)) => rec.market_capital_ref = s.parse().ok(),
            ("government", Val::Scalar(s, _)) => rec.government = Some(s),
            ("country_type", Val::Scalar(s, _)) => rec.country_type = Some(s),
            ("infamy", Val::Scalar(s, _)) => rec.infamy = s.parse().ok(),
            ("merchant_marine_shortage", Val::Scalar(s, _)) => {
                rec.merchant_marine_shortage = s.parse().ok()
            }
            ("counters", Val::Object) => {
                let m = read_object_scalars(r, res, &["legitimacy"])?;
                rec.legitimacy = m.get("legitimacy").copied();
            }
            // Net radicalization flow: weekly radicals gained vs. lost.
            ("pop_radicals_and_loyalists_statistics", Val::Object) => {
                // People-count flows — same fixed-point scaling as population.
                let m = read_object_scalars(r, res, &["radicals_increase", "radicals_decrease"])?;
                rec.radicals_increase = m.get("radicals_increase").map(|v| v * POP_SCALE);
                rec.radicals_decrease = m.get("radicals_decrease").map(|v| v * POP_SCALE);
            }
            ("gdp", Val::Object) => rec.gdp = read_trend_current(r, res)?,
            ("prestige", Val::Object) => rec.prestige = read_trend_current(r, res)?,
            ("literacy", Val::Object) => rec.literacy = read_trend_current(r, res)?,
            // avg standard of living is the per-capita SoL trend; the
            // `primary_cultures_standard_of_living` pop_statistics scalar is a large
            // aggregate, not the 0–40 SoL the dashboard wants.
            ("avgsoltrend", Val::Object) => rec.avg_sol = read_trend_current(r, res)?,
            ("budget", Val::Object) => parse_budget(r, res, &mut rec)?,
            ("pop_statistics", Val::Object) => {
                // Group 1: full strata/workforce breakdown. Absent keys (e.g.
                // radicals/loyalists/gov/military workforce in this mod) → None.
                let m = read_object_scalars(
                    r,
                    res,
                    &[
                        "population_by_strata",
                        "primary_cultures_standard_of_living",
                        "population_lower_strata",
                        "population_middle_strata",
                        "population_upper_strata",
                        "population_radicals",
                        "population_loyalists",
                        "population_political_participants",
                        "primary_cultures_population",
                        "population_salaried_workforce",
                        "population_subsisting_workforce",
                        "population_unemployed_workforce",
                        "population_government_workforce",
                        "population_military_workforce",
                        "population_laborer_workforce",
                        "total_wealth",
                        "military_political_strength",
                        "population_eligible_voters",
                        "population_slaves",
                        "population_slave_workforce",
                        "slave_standard_of_living",
                    ],
                )?;
                // pop_statistics population counts are Vic3 fixed-point f64 (raw
                // i64 ÷ 100000), but they are *people counts* — the raw integer is
                // the real value. So multiply the decoded value back by POP_SCALE to
                // recover actual people (e.g. 547.56 -> 54,756,293). Ratios
                // (literacy/SoL) are scale-invariant; only money/level fields
                // (total_wealth, military_political_strength, slave SoL) keep the
                // plain decoded value.
                let cnt = |k: &str| m.get(k).map(|v| v * POP_SCALE);
                // Total population = sum of the three strata scalars (there is no
                // single scalar total; `population_by_strata` is an array). avg_sol
                // comes from the `avgsoltrend` trend, handled above.
                rec.population = match (
                    cnt("population_lower_strata"),
                    cnt("population_middle_strata"),
                    cnt("population_upper_strata"),
                ) {
                    (None, None, None) => None,
                    (lo, mi, up) => {
                        Some(lo.unwrap_or(0.0) + mi.unwrap_or(0.0) + up.unwrap_or(0.0))
                    }
                };
                rec.population_lower = cnt("population_lower_strata");
                rec.population_middle = cnt("population_middle_strata");
                rec.population_upper = cnt("population_upper_strata");
                rec.population_radicals = cnt("population_radicals");
                rec.population_loyalists = cnt("population_loyalists");
                rec.pop_participants = cnt("population_political_participants");
                rec.primary_pop = cnt("primary_cultures_population");
                rec.workforce_salaried = cnt("population_salaried_workforce");
                rec.workforce_subsist = cnt("population_subsisting_workforce");
                rec.workforce_unemployed = cnt("population_unemployed_workforce");
                rec.workforce_gov = cnt("population_government_workforce");
                rec.workforce_military = cnt("population_military_workforce");
                rec.workforce_laborer = cnt("population_laborer_workforce");
                // total_wealth is a pop-weighted sum (≈ people × wealth level), so it
                // scales with population; keeping wealth-per-capita correct.
                rec.total_wealth = cnt("total_wealth");
                rec.military_pol_strength = m.get("military_political_strength").copied();
                rec.pop_eligible_voters = cnt("population_eligible_voters");
                rec.population_slaves = cnt("population_slaves");
                rec.population_slave_workforce = cnt("population_slave_workforce");
                rec.slave_sol = m.get("slave_standard_of_living").copied();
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

/// Parse a country `budget` object (positioned inside it). `weekly_income` and
/// `weekly_expenses` are flat scalar arrays (summed); the rest are scalars.
/// `principal`/`investment_pool` are absent in this mod and stay None.
fn parse_budget<RES, R>(r: &mut TokenReader<R>, res: &RES, rec: &mut CountryRecord) -> Result<()>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    while let Some((key, val)) = nav::next_entry(r, res)? {
        match (key.as_str(), val) {
            ("weekly_income", Val::Object) => rec.weekly_income = Some(nav::read_scalar_sum(r, res)?),
            ("weekly_expenses", Val::Object) => {
                rec.weekly_expenses = Some(nav::read_scalar_sum(r, res)?)
            }
            ("money", Val::Scalar(s, _)) => rec.gold_reserves = s.parse().ok(),
            ("base_wage", Val::Scalar(s, _)) => rec.base_wage = s.parse().ok(),
            ("average_productivity", Val::Scalar(s, _)) => rec.avg_productivity = s.parse().ok(),
            ("credit", Val::Scalar(s, _)) => rec.credit = s.parse().ok(),
            ("principal", Val::Scalar(s, _)) => rec.principal = s.parse().ok(),
            ("investment_pool", Val::Scalar(s, _)) => rec.investment_pool = s.parse().ok(),
            ("government_cash_reserves_ownership", Val::Scalar(s, _)) => {
                rec.gov_cash_reserves = s.parse().ok()
            }
            ("country_building_budget", Val::Object) => parse_country_building_budget(r, res, rec)?,
            (_, Val::Object) => r.skip_container()?,
            (_, Val::Scalar(..)) => {}
        }
    }
    Ok(())
}

/// Parse `budget.country_building_budget` (positioned inside it). Pulls the scalar
/// `income`/`expense` totals (Tier A) and the per-category `incomes`/`expenses`
/// line items (Tier B). Each category is a `{ values={ building=amount … } }`
/// object with no scalar total, so we sum its `values`.
fn parse_country_building_budget<RES, R>(
    r: &mut TokenReader<R>,
    res: &RES,
    rec: &mut CountryRecord,
) -> Result<()>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    while let Some((key, val)) = nav::next_entry(r, res)? {
        match (key.as_str(), val) {
            ("income", Val::Scalar(s, _)) => rec.building_income = s.parse().ok(),
            ("expense", Val::Scalar(s, _)) => rec.building_expense = s.parse().ok(),
            ("incomes", Val::Object) => {
                parse_budget_lines(r, res, &mut rec.budget_lines, &mut rec.budget_building, "income")?
            }
            ("expenses", Val::Object) => {
                parse_budget_lines(r, res, &mut rec.budget_lines, &mut rec.budget_building, "expense")?
            }
            (_, Val::Object) => r.skip_container()?,
            (_, Val::Scalar(..)) => {}
        }
    }
    Ok(())
}

/// Parse an `incomes`/`expenses` object (positioned inside it). Each child is a
/// budget category whose `values` sub-object holds per-building amounts. We push
/// `(category, kind, sum-of-values)` to `out` (the per-line-item total, Tier B) and
/// each `(building, kind, amount)` to `bld_out` (the per-building split, used to
/// roll up budget-by-building-type).
fn parse_budget_lines<RES, R>(
    r: &mut TokenReader<R>,
    res: &RES,
    out: &mut Vec<(String, &'static str, f64)>,
    bld_out: &mut Vec<(String, &'static str, f64)>,
    kind: &'static str,
) -> Result<()>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    while let Some((cat, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut sum = 0.0f64;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                // `values = { building = amount … }`: read each building's amount,
                // accumulate the category total, and record the per-building split.
                ("values", Val::Object) => {
                    while let Some((building, bv)) = nav::next_entry(r, res)? {
                        match bv {
                            Val::Scalar(s, _) => {
                                if let Ok(amt) = s.parse::<f64>() {
                                    sum += amt;
                                    bld_out.push((building, kind, amt));
                                }
                            }
                            Val::Object => r.skip_container()?,
                        }
                    }
                }
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        out.push((cat, kind, sum));
    }
    Ok(())
}

/// Parse the flat-object `country_rankings` (positioned inside it): scalar
/// `average_prestige`/`highest_prestige` (Group 13 globals) and a `country_rankings`
/// array of per-country ranking entries (Group 3).
fn extract_rankings<RES, R>(
    r: &mut TokenReader<R>,
    res: &RES,
) -> Result<(Option<f64>, Option<f64>, Vec<RankingRecord>)>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut out = Vec::new();
    let mut avg: Option<f64> = None;
    let mut high: Option<f64> = None;
    while let Some((key, val)) = nav::next_entry(r, res)? {
        match (key.as_str(), val) {
            ("average_prestige", Val::Scalar(s, _)) => avg = s.parse().ok(),
            ("highest_prestige", Val::Scalar(s, _)) => high = s.parse().ok(),
            // The inner array is a sequence of *unkeyed* objects, so we step over
            // its braces with the raw reader and parse each element via `next_entry`.
            ("country_rankings", Val::Object) => loop {
                match r.next()? {
                    None | Some(Token::Close) => break,
                    Some(Token::Open) => {
                        let mut country: Option<i64> = None;
                        let mut score: Option<f64> = None;
                        let mut prestige: Option<f64> = None;
                        while let Some((k, v)) = nav::next_entry(r, res)? {
                            match (k.as_str(), v) {
                                ("country", Val::Scalar(s, _)) => country = s.parse().ok(),
                                ("score", Val::Scalar(s, _)) => score = s.parse().ok(),
                                ("prestige", Val::Scalar(s, _)) => prestige = s.parse().ok(),
                                (_, Val::Object) => r.skip_container()?,
                                (_, Val::Scalar(..)) => {}
                            }
                        }
                        if let Some(country_ref) = country {
                            out.push(RankingRecord { country_ref, score, prestige });
                        }
                    }
                    _ => {} // stray scalar between elements — ignore
                }
            },
            (_, Val::Object) => r.skip_container()?,
            (_, Val::Scalar(..)) => {}
        }
    }
    Ok((avg, high, out))
}

/// Iterate `building_manager.database`; aggregate levels & counts per (state, type).
fn extract_buildings<RES, R>(
    r: &mut TokenReader<R>,
    res: &RES,
    building_state: &mut HashMap<i64, i64>,
    goods_output: &mut HashMap<(i64, i64), f64>,
) -> Result<Vec<BuildingAgg>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    #[derive(Default)]
    struct Acc {
        levels: i64,
        count: i64,
        staffing_sum: f64,
        throughput_sum: f64,
        goods_cost: f64,
        profit: f64,
        income_taxes: f64,
        dividends: f64,
    }
    let mut agg: HashMap<(i64, String), Acc> = HashMap::new();
    while let Some((id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let building_id: i64 = id.parse().unwrap_or(-1);
        let mut btype: Option<String> = None;
        let mut state: Option<i64> = None;
        let mut levels: i64 = 0;
        let (mut staffing, mut throughput) = (0.0f64, 0.0f64);
        let (mut goods_cost, mut profit, mut income_taxes, mut dividends) =
            (0.0f64, 0.0f64, 0.0f64, 0.0f64);
        // (goods_idx, output quantity) for this building; folded into `goods_output`
        // by state after the loop (the `state` field may be read after output_goods).
        let mut out_goods: Vec<(i64, f64)> = Vec::new();
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("building", Val::Scalar(s, _)) => btype = Some(s),
                ("state", Val::Scalar(s, _)) => state = s.parse().ok(),
                ("levels", Val::Scalar(s, _)) => levels = s.parse().unwrap_or(0),
                ("staffing", Val::Scalar(s, _)) => staffing = s.parse().unwrap_or(0.0),
                ("throughput", Val::Scalar(s, _)) => throughput = s.parse().unwrap_or(0.0),
                ("goods_cost", Val::Scalar(s, _)) => goods_cost = s.parse().unwrap_or(0.0),
                ("profit_after_investments", Val::Scalar(s, _)) => profit = s.parse().unwrap_or(0.0),
                ("income_taxes", Val::Scalar(s, _)) => income_taxes = s.parse().unwrap_or(0.0),
                ("dividends", Val::Scalar(s, _)) => dividends = s.parse().unwrap_or(0.0),
                // output_goods = { behavior=… goods = { <idx> = { value=… prestige_goods={…} } } }
                ("output_goods", Val::Object) => read_output_goods(r, res, &mut out_goods)?,
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if let Some(st) = state {
            if building_id >= 0 {
                building_state.insert(building_id, st);
            }
            for (idx, qty) in out_goods {
                *goods_output.entry((st, idx)).or_insert(0.0) += qty;
            }
            if let Some(bt) = btype {
                let e = agg.entry((st, bt)).or_default();
                e.levels += levels;
                e.count += 1;
                e.staffing_sum += staffing;
                e.throughput_sum += throughput;
                e.goods_cost += goods_cost;
                e.profit += profit;
                e.income_taxes += income_taxes;
                e.dividends += dividends;
            }
        }
    }
    Ok(agg
        .into_iter()
        .map(|((state_id, building_type), a)| {
            let n = a.count.max(1) as f64;
            BuildingAgg {
                state_id,
                building_type,
                levels: a.levels,
                count: a.count,
                staffing: Some(a.staffing_sum / n),
                throughput: Some(a.throughput_sum / n),
                goods_cost: Some(a.goods_cost),
                profit: Some(a.profit),
                income_taxes: Some(a.income_taxes),
                dividends: Some(a.dividends),
            }
        })
        .collect())
}

/// Parse a building's `output_goods` object (reader positioned just inside it),
/// pushing `(goods_idx, value)` for each produced good. Structure:
/// `{ behavior=… goods = { <idx> = { value=<qty> prestige_goods={ … } } … } }`.
/// `prestige_goods` is a scalar array → skipped via `skip_container`.
fn read_output_goods<RES, R>(
    r: &mut TokenReader<R>,
    res: &RES,
    out: &mut Vec<(i64, f64)>,
) -> Result<()>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    while let Some((k, v)) = nav::next_entry(r, res)? {
        match (k.as_str(), v) {
            ("goods", Val::Object) => {
                while let Some((gk, gv)) = nav::next_entry(r, res)? {
                    let idx: i64 = gk.parse().unwrap_or(-1);
                    match gv {
                        Val::Object => {
                            let mut value = 0.0f64;
                            while let Some((k2, v2)) = nav::next_entry(r, res)? {
                                match (k2.as_str(), v2) {
                                    ("value", Val::Scalar(s, _)) => value = s.parse().unwrap_or(0.0),
                                    (_, Val::Object) => r.skip_container()?, // prestige_goods array
                                    (_, Val::Scalar(..)) => {}
                                }
                            }
                            if idx >= 0 {
                                out.push((idx, value));
                            }
                        }
                        // Defensive: a bare `<idx> = <qty>` scalar form.
                        Val::Scalar(s, _) => {
                            if idx >= 0 {
                                out.push((idx, s.parse().unwrap_or(0.0)));
                            }
                        }
                    }
                }
            }
            (_, Val::Object) => r.skip_container()?,
            (_, Val::Scalar(..)) => {}
        }
    }
    Ok(())
}

/// Iterate `building_ownership_manager.database`; one record per ownership entry
/// (`identity.country` = owner, `building` id, `levels`).
fn extract_building_ownership<RES, R>(
    r: &mut TokenReader<R>,
    res: &RES,
) -> Result<Vec<BuildingOwnershipRecord>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut out = Vec::new();
    while let Some((_id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut owner: Option<i64> = None;
        let mut building: Option<i64> = None;
        let mut levels = 0.0f64;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("levels", Val::Scalar(s, _)) => levels = s.parse().unwrap_or(0.0),
                ("building", Val::Scalar(s, _)) => building = s.parse().ok(),
                ("identity", Val::Object) => {
                    // identity = { country = <ref> }
                    let m = read_object_scalars(r, res, &["country"])?;
                    owner = m.get("country").map(|v| *v as i64);
                }
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if let (Some(owner_ref), Some(building_id)) = (owner, building) {
            out.push(BuildingOwnershipRecord { owner_ref, building_id, levels });
        }
    }
    Ok(out)
}

/// Iterate `technology.database`; count acquired technologies per country. Each
/// entry has `country` plus an `acquired_technologies` **flat scalar array** of
/// tech-name tokens (`{ - enclosure - manufacturies … }`) — count its elements.
/// (`progressed_technologies` is a separate list of still-in-progress techs.)
fn extract_technology<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Vec<(i64, i64)>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut out = Vec::new();
    while let Some((_id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut country: Option<i64> = None;
        let mut tech_count: i64 = 0;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("country", Val::Scalar(s, _)) => country = s.parse().ok(),
                ("acquired_technologies", Val::Object) => {
                    tech_count = nav::count_array_len(r, res)?;
                }
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if let Some(c) = country {
            out.push((c, tech_count));
        }
    }
    Ok(out)
}

/// Iterate `pops.database`; aggregate size/literacy/count per (state, type,
/// culture, religion). Also append soldiers'/officers' (workplace, size) to
/// `mil_employees` for the military join.
#[allow(clippy::too_many_arguments)]
fn extract_pops<RES, R>(
    r: &mut TokenReader<R>,
    res: &RES,
    mil_employees: &mut Vec<(i64, f64)>,
    ig_agg: &mut HashMap<(i64, i64), SupportAcc>,
    mov_agg: &mut HashMap<(i64, i64), SupportAcc>,
) -> Result<Vec<PopAgg>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    type Key = (i64, String, i64, String);
    // Scratch buffers for one pop's support arrays, reused across pops.
    let mut ig_buf: Vec<(i64, f64)> = Vec::new();
    let mut mov_buf: Vec<(i64, f64)> = Vec::new();
    // (size, literate, count, wealth_w, polstr, fs_w, acc_w) — *_w are size-weighted sums.
    #[derive(Default)]
    struct Acc {
        size: f64,
        literate: f64,
        count: i64,
        wealth_w: f64,
        polstr: f64,
        fs_w: f64,
        acc_w: f64,
    }
    let mut agg: HashMap<Key, Acc> = HashMap::new();
    while let Some((_id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut pop_type = String::new();
        let mut location: Option<i64> = None;
        let mut culture_id: i64 = -1;
        let mut religion = String::new();
        let mut workplace: Option<i64> = None;
        let (mut workforce, mut dependents, mut literate) = (0.0f64, 0.0f64, 0.0f64);
        let (mut wealth, mut polstr, mut food_sec, mut acceptance) =
            (None::<f64>, 0.0f64, None::<f64>, None::<f64>);
        ig_buf.clear();
        mov_buf.clear();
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
                ("wealth", Val::Scalar(s, _)) => wealth = s.parse().ok(),
                ("political_strength", Val::Scalar(s, _)) => polstr = s.parse().unwrap_or(0.0),
                // `food_security` and `acceptance_data` are scalars here; the dup
                // `food_security` object occurrence is skipped by the catch-all.
                ("food_security", Val::Scalar(s, _)) => food_sec = s.parse().ok(),
                ("acceptance_data", Val::Scalar(s, _)) => acceptance = s.parse().ok(),
                // Support arrays (index/id -> fraction): interest-group support is
                // nested one level under interest_group_support_data; movement
                // support is direct. Both use the mixed-array reader.
                ("interest_group_support_data", Val::Object) => {
                    while let Some((ik, iv)) = nav::next_entry(r, res)? {
                        match (ik.as_str(), iv) {
                            ("interest_group_support_array", Val::Object) => {
                                nav::read_index_frac_map(r, res, &mut ig_buf)?
                            }
                            (_, Val::Object) => r.skip_container()?,
                            (_, Val::Scalar(..)) => {}
                        }
                    }
                }
                ("political_movement_support", Val::Object) => {
                    nav::read_index_frac_map(r, res, &mut mov_buf)?
                }
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        // Exclude bookkeeping pop types from every aggregate (and thus every chart).
        if EXCLUDED_POP_TYPES.contains(&pop_type.as_str()) {
            continue;
        }
        // Counts are Vic3 fixed-point (÷100000) but represent real people — rescale.
        let size = (workforce + dependents) * POP_SCALE;
        let literate = literate * POP_SCALE;
        if (pop_type == "soldiers" || pop_type == "officers") && workplace.is_some() {
            mil_employees.push((workplace.unwrap(), size));
        }
        if let Some(loc) = location {
            // Support-weighted fold into the IG / movement aggregates.
            let fold = |buf: &[(i64, f64)], dst: &mut HashMap<(i64, i64), SupportAcc>| {
                for &(key, frac) in buf {
                    let a = dst.entry((loc, key)).or_default();
                    a.size += size * frac;
                    a.literate += literate * frac;
                    if let Some(w) = wealth {
                        a.wealth_w += w * size * frac;
                    }
                }
            };
            fold(&ig_buf, ig_agg);
            fold(&mov_buf, mov_agg);

            let e = agg.entry((loc, pop_type, culture_id, religion)).or_default();
            e.size += size;
            e.literate += literate;
            e.count += 1;
            e.polstr += polstr;
            if let Some(w) = wealth {
                e.wealth_w += w * size;
            }
            if let Some(f) = food_sec {
                e.fs_w += f * size;
            }
            if let Some(a) = acceptance {
                e.acc_w += a * size;
            }
        }
    }
    Ok(agg
        .into_iter()
        .map(|((state_id, pop_type, culture_id, religion), a)| {
            // Weighted averages share the group's total pop_size as denominator.
            let wavg = |num: f64| if a.size > 0.0 { Some(num / a.size) } else { None };
            PopAgg {
                state_id,
                pop_type,
                culture_id,
                religion,
                size: a.size,
                literate: a.literate,
                count: a.count,
                wealth: wavg(a.wealth_w),
                political_strength: Some(a.polstr),
                food_security: wavg(a.fs_w),
                acceptance_value: wavg(a.acc_w),
            }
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
    unit_manpower: &mut HashMap<i64, f64>,
    unit_vet: &mut HashMap<i64, (f64, i64)>,
) -> Result<()>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    while let Some((_id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut country: Option<i64> = None;
        let mut building: Option<i64> = None;
        let mut manpower = 0.0f64;
        let mut veterancy: Option<f64> = None;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("country", Val::Scalar(s, _)) => country = s.parse().ok(),
                ("building", Val::Scalar(s, _)) => building = s.parse().ok(),
                ("current_manpower", Val::Scalar(s, _)) => manpower = s.parse().unwrap_or(0.0),
                ("current_veterancy_level", Val::Scalar(s, _)) => veterancy = s.parse().ok(),
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if let Some(c) = country {
            *army_units.entry(c).or_insert(0) += 1;
            *unit_manpower.entry(c).or_insert(0.0) += manpower;
            if let Some(v) = veterancy {
                let e = unit_vet.entry(c).or_insert((0.0, 0));
                e.0 += v;
                e.1 += 1;
            }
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
    formation_org: &mut HashMap<i64, (f64, i64)>,
    formation_count: &mut HashMap<i64, i64>,
) -> Result<()>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    while let Some((id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let formation_id: i64 = id.parse().unwrap_or(-1);
        let mut country: Option<i64> = None;
        let mut organization: Option<f64> = None;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("country", Val::Scalar(s, _)) => country = s.parse().ok(),
                ("organization", Val::Scalar(s, _)) => organization = s.parse().ok(),
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if let Some(c) = country {
            formation_country.insert(formation_id, c);
            *formation_count.entry(c).or_insert(0) += 1;
            if let Some(o) = organization {
                let e = formation_org.entry(c).or_insert((0.0, 0));
                e.0 += o;
                e.1 += 1;
            }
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

/// Iterate `interest_groups.database`; one record per IG. `ig_type` is the
/// `definition` token; `political_strength` is derived = radicals + loyalists.
fn extract_interest_groups<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Vec<IgRecord>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut out = Vec::new();
    while let Some((_id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut country: Option<i64> = None;
        let mut ig_type: Option<String> = None;
        let mut clout: Option<f64> = None;
        let mut radicals: Option<f64> = None;
        let mut loyalists: Option<f64> = None;
        let mut approval: Option<f64> = None;
        let mut in_gov: Option<i64> = None;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("country", Val::Scalar(s, _)) => country = s.parse().ok(),
                ("definition", Val::Scalar(s, _)) => ig_type = Some(s),
                ("clout", Val::Scalar(s, _)) => clout = s.parse().ok(),
                ("radicals_political_strength", Val::Scalar(s, _)) => radicals = s.parse().ok(),
                ("loyalists_political_strength", Val::Scalar(s, _)) => loyalists = s.parse().ok(),
                ("approval", Val::Scalar(s, _)) => approval = s.parse().ok(),
                ("in_government", Val::Scalar(s, _)) => in_gov = Some((s == "true") as i64),
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if let (Some(country_ref), Some(ig_type)) = (country, ig_type) {
            out.push(IgRecord {
                country_ref,
                ig_type,
                clout,
                radicals_pol_str: radicals,
                loyalists_pol_str: loyalists,
                approval,
                in_government: in_gov,
            });
        }
    }
    Ok(out)
}

/// Iterate `companies.database`; aggregate count + current profit/revenue per
/// country (`profit_trend`/`revenue_trend` use the gdp trend format) and emit one
/// `CompanyDetailRecord` per company for per-company charts.
fn extract_companies<RES, R>(
    r: &mut TokenReader<R>,
    res: &RES,
    details: &mut Vec<CompanyDetailRecord>,
) -> Result<Vec<CompanyAgg>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut agg: HashMap<i64, (i64, f64, f64)> = HashMap::new();
    while let Some((id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let company_id: i64 = id.parse().unwrap_or(-1);
        let mut country: Option<i64> = None;
        let mut profit = 0.0f64;
        let mut revenue = 0.0f64;
        let mut company_type: Option<String> = None;
        let mut prosperity: Option<f64> = None;
        let mut building_count = 0i64;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("country", Val::Scalar(s, _)) => country = s.parse().ok(),
                ("company_type", Val::Scalar(s, _)) => company_type = Some(s),
                ("prosperity", Val::Scalar(s, _)) => prosperity = s.parse().ok(),
                ("regional_hqs", Val::Object) => building_count = nav::count_array_len(r, res)?,
                ("profit_trend", Val::Object) => {
                    profit = read_trend_current(r, res)?.unwrap_or(0.0)
                }
                ("revenue_trend", Val::Object) => {
                    revenue = read_trend_current(r, res)?.unwrap_or(0.0)
                }
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if let Some(c) = country {
            let e = agg.entry(c).or_insert((0, 0.0, 0.0));
            e.0 += 1;
            e.1 += profit;
            e.2 += revenue;
            details.push(CompanyDetailRecord {
                company_id,
                country_ref: c,
                company_type: company_type.unwrap_or_default(),
                prosperity,
                cumulative_profit: profit,
                building_count,
            });
        }
    }
    Ok(agg
        .into_iter()
        .map(|(country_ref, (count, profit, revenue))| CompanyAgg {
            country_ref,
            count,
            profit,
            revenue,
        })
        .collect())
}

/// Iterate `timed_modifiers.database` (owned-state instances); collect the
/// state→country ref plus per-state metrics. Entry id is the state id used by
/// pops/buildings. `wage` lives in a nested `pop_statistics` sub-object.
fn extract_state_facts<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Vec<StateRecord>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut out = Vec::new();
    while let Some((id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut rec = StateRecord {
            state_id: id.parse().unwrap_or(-1),
            country_ref: None,
            incorporated: None,
            infrastructure: None,
            infrastructure_usage: None,
            trade_capacity: None,
            trade_capacity_usage: None,
            wage: None,
            arable_land: None,
            devastation: None,
            colony_progress: None,
            land: None,
            base_pop_bureaucracy_cost: None,
        };
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("country", Val::Scalar(s, _)) => rec.country_ref = s.parse().ok(),
                ("incorporation", Val::Scalar(s, _)) => {
                    rec.incorporated = s.parse::<f64>().ok().map(|x| if x >= 0.5 { 1 } else { 0 })
                }
                ("infrastructure", Val::Scalar(s, _)) => rec.infrastructure = s.parse().ok(),
                ("infrastructure_usage", Val::Scalar(s, _)) => {
                    rec.infrastructure_usage = s.parse().ok()
                }
                ("trade_capacity", Val::Scalar(s, _)) => rec.trade_capacity = s.parse().ok(),
                ("trade_capacity_usage", Val::Scalar(s, _)) => {
                    rec.trade_capacity_usage = s.parse().ok()
                }
                ("arable_land", Val::Scalar(s, _)) => rec.arable_land = s.parse().ok(),
                ("devastation", Val::Scalar(s, _)) => rec.devastation = s.parse().ok(),
                ("colony_progress", Val::Scalar(s, _)) => rec.colony_progress = s.parse().ok(),
                ("land", Val::Scalar(s, _)) => rec.land = s.parse().ok(),
                ("base_pop_bureaucracy_cost", Val::Scalar(s, _)) => {
                    rec.base_pop_bureaucracy_cost = s.parse().ok()
                }
                ("pop_statistics", Val::Object) => {
                    let m = read_object_scalars(r, res, &["wage"])?;
                    rec.wage = m.get("wage").copied();
                }
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        out.push(rec);
    }
    Ok(out)
}

/// Iterate `pacts.database`; one record per pact. The two countries live under a
/// `targets` sub-object (`first`/`second`); `action` is the pact type.
fn extract_pacts<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Vec<PactRecord>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut out = Vec::new();
    while let Some((_id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut action: Option<String> = None;
        let mut first: Option<i64> = None;
        let mut second: Option<i64> = None;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("action", Val::Scalar(s, _)) => action = Some(s),
                ("targets", Val::Object) => {
                    let m = read_object_scalars(r, res, &["first", "second"])?;
                    first = m.get("first").map(|v| *v as i64);
                    second = m.get("second").map(|v| *v as i64);
                }
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if let (Some(country_ref), Some(action)) = (first, action) {
            out.push(PactRecord { country_ref, action, target_ref: second });
        }
    }
    Ok(out)
}

/// Iterate `civil_war.database`; one record per civil war (origin + progress).
fn extract_civil_wars<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Vec<CivilWarRecord>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut out = Vec::new();
    while let Some((_id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut country: Option<i64> = None;
        let mut progress: Option<f64> = None;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("origin_country", Val::Scalar(s, _)) => country = s.parse().ok(),
                ("progress", Val::Scalar(s, _)) => progress = s.parse().ok(),
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if let Some(country_ref) = country {
            out.push(CivilWarRecord { country_ref, progress });
        }
    }
    Ok(out)
}

/// Iterate `political_movement_manager.database`; one record per movement.
fn extract_movements<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Vec<MovementRecord>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut out = Vec::new();
    while let Some((_id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut country: Option<i64> = None;
        let mut radicalism: Option<f64> = None;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("country", Val::Scalar(s, _)) => country = s.parse().ok(),
                ("radicalism", Val::Scalar(s, _)) => radicalism = s.parse().ok(),
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if let Some(country_ref) = country {
            out.push(MovementRecord { country_ref, radicalism });
        }
    }
    Ok(out)
}

/// Iterate `famine_manager.database`; record each famine's state handle (resolved
/// to a country at load via fact_state).
fn extract_famines<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Vec<FamineRecord>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut out = Vec::new();
    while let Some((_id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut state: Option<i64> = None;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("state", Val::Scalar(s, _)) => state = s.parse().ok(),
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if let Some(state_ref) = state {
            out.push(FamineRecord { state_ref });
        }
    }
    Ok(out)
}

/// Iterate `power_bloc_manager.database`; one record per bloc. The display name is
/// nested `name.name.localized_name`.
fn extract_power_blocs<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Vec<PowerBlocRecord>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut out = Vec::new();
    while let Some((id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut bloc_name: Option<String> = None;
        let mut leader: Option<i64> = None;
        let mut cohesion: Option<f64> = None;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("leader", Val::Scalar(s, _)) => leader = s.parse().ok(),
                ("cohesion", Val::Scalar(s, _)) => cohesion = s.parse().ok(),
                ("name", Val::Object) => {
                    // name { name { localized_name = X } }
                    while let Some((k1, v1)) = nav::next_entry(r, res)? {
                        match (k1.as_str(), v1) {
                            ("name", Val::Object) => {
                                while let Some((k2, v2)) = nav::next_entry(r, res)? {
                                    match (k2.as_str(), v2) {
                                        ("localized_name", Val::Scalar(s, _)) => bloc_name = Some(s),
                                        (_, Val::Object) => r.skip_container()?,
                                        (_, Val::Scalar(..)) => {}
                                    }
                                }
                            }
                            (_, Val::Object) => r.skip_container()?,
                            (_, Val::Scalar(..)) => {}
                        }
                    }
                }
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        // Fall back to the entry id if the bloc has no localized name.
        let bloc_name = bloc_name.unwrap_or_else(|| format!("power_bloc_{id}"));
        out.push(PowerBlocRecord { bloc_name, leader_ref: leader, cohesion });
    }
    Ok(out)
}

/// Iterate `strait_manager.database`; one record per strait. Toll rates are raw
/// token ids (the vanilla `*_tolls` name tokens don't resolve in this mod).
fn extract_straits<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Vec<StraitRecord>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let parse_toll = |s: &str| s.trim_start_matches('#').parse::<i64>().ok();
    let mut out = Vec::new();
    while let Some((_id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut definition: Option<String> = None;
        let mut first_toll: Option<i64> = None;
        let mut second_toll: Option<i64> = None;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("definition", Val::Scalar(s, _)) => definition = Some(s),
                ("first_toll_rate", Val::Scalar(s, _)) => first_toll = parse_toll(&s),
                ("second_toll_rate", Val::Scalar(s, _)) => second_toll = parse_toll(&s),
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if let Some(definition) = definition {
            out.push(StraitRecord { definition, first_toll, second_toll });
        }
    }
    Ok(out)
}

/// Read `market_manager` (positioned inside it): descend `world_market.price_trend`
/// and return each goods channel's current price. Consumes through world_market.
fn extract_market_prices<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Vec<(i64, f64)>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    nav::enter(r, res, "world_market")?;
    let mut out = Vec::new();
    while let Some((k, v)) = nav::next_entry(r, res)? {
        match (k.as_str(), v) {
            ("price_trend", Val::Object) => {
                out = nav::read_trend_by_channel(r, res)?.into_iter().collect();
            }
            (_, Val::Object) => r.skip_container()?,
            (_, Val::Scalar(..)) => {}
        }
    }
    Ok(out)
}

/// Iterate `religion.database`; per-religion fervor + war casualties (Group 22).
fn extract_cultures<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Vec<CultureRecord>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut out = Vec::new();
    while let Some((id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let cid: i64 = id.parse().unwrap_or(-1);
        let mut name: Option<String> = None;
        let mut fervor: Option<f64> = None;
        let mut casualties: Option<f64> = None;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("type", Val::Scalar(s, _)) => name = Some(s),
                ("current_fervor", Val::Scalar(s, _)) => fervor = s.parse().ok(),
                // War casualties are a people count in Vic3 fixed-point (÷100000) —
                // rescale to real people, like population.
                ("casualties_from_wars", Val::Scalar(s, _)) => {
                    casualties = s.parse::<f64>().ok().map(|v| v * POP_SCALE)
                }
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if let Some(name) = name {
            out.push(CultureRecord { id: cid, name, fervor, war_casualties: casualties });
        }
    }
    Ok(out)
}

/// Iterate `battle_manager.database`; one record per battle (world-level scatter).
fn extract_battles<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Vec<BattleRecord>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut out = Vec::new();
    while let Some((id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let m = read_object_scalars(
            r,
            res,
            &[
                "attacker_start_battalions",
                "defender_start_battalions",
                "attacker_starting_manpower",
                "defender_starting_manpower",
                "attacker_starting_morale",
                "defender_starting_morale",
                "initial_power_ratio",
            ],
        )?;
        // Skip empty/placeholder battles (no scale data at all).
        if m.is_empty() {
            continue;
        }
        out.push(BattleRecord {
            battle_id: id.parse().unwrap_or(-1),
            attacker_battalions: m.get("attacker_start_battalions").copied(),
            defender_battalions: m.get("defender_start_battalions").copied(),
            attacker_manpower: m.get("attacker_starting_manpower").copied(),
            defender_manpower: m.get("defender_starting_manpower").copied(),
            attacker_morale: m.get("attacker_starting_morale").copied(),
            defender_morale: m.get("defender_starting_morale").copied(),
            power_ratio: m.get("initial_power_ratio").copied(),
        });
    }
    Ok(out)
}

/// Iterate `election_manager.database`; one record per country election.
fn extract_elections<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Vec<ElectionRecord>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut out = Vec::new();
    while let Some((_id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut country: Option<i64> = None;
        let mut confidence: Option<f64> = None;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("country", Val::Scalar(s, _)) => country = s.parse().ok(),
                ("electoral_confidence", Val::Scalar(s, _)) => confidence = s.parse().ok(),
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if let Some(country_ref) = country {
            out.push(ElectionRecord { country_ref, electoral_confidence: confidence });
        }
    }
    Ok(out)
}

/// Iterate `institutions.database`; one record per (country, institution).
fn extract_institutions<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Vec<InstitutionRecord>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut out = Vec::new();
    while let Some((_id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut country: Option<i64> = None;
        let mut institution: Option<String> = None;
        let mut investment: Option<f64> = None;
        let mut growth: Option<f64> = None;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("country", Val::Scalar(s, _)) => country = s.parse().ok(),
                ("institution", Val::Scalar(s, _)) => institution = Some(s),
                ("investment", Val::Scalar(s, _)) => investment = s.parse().ok(),
                ("growth", Val::Scalar(s, _)) => growth = s.parse().ok(),
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if let (Some(country_ref), Some(institution)) = (country, institution) {
            out.push(InstitutionRecord { country_ref, institution, investment, growth });
        }
    }
    Ok(out)
}

/// Iterate `relations.database`; one `(country_ref, tension)` per relation,
/// attributed to `first.country`.
fn extract_relations<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<Vec<(i64, f64)>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut out = Vec::new();
    while let Some((_id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut country: Option<i64> = None;
        let mut tension: Option<f64> = None;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("tension", Val::Scalar(s, _)) => tension = s.parse().ok(),
                ("first", Val::Object) => {
                    let m = read_object_scalars(r, res, &["country"])?;
                    country = m.get("country").map(|v| *v as i64);
                }
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if let (Some(c), Some(t)) = (country, tension) {
            out.push((c, t));
        }
    }
    Ok(out)
}

/// Iterate `war_manager.database`; return `(war_count, active_count, [(country_ref,
/// war_support)])` over every war participant. `active_count` counts wars whose
/// `dead` flag is not set (an over-and-resolved war is marked `dead = true`).
fn extract_wars<RES, R>(r: &mut TokenReader<R>, res: &RES) -> Result<(i64, i64, Vec<(i64, f64)>)>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    let mut count = 0i64;
    let mut active = 0i64;
    let mut out = Vec::new();
    while let Some((_id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        count += 1;
        let mut dead = false;
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match (k.as_str(), v) {
                ("dead", Val::Scalar(s, _)) => dead = s == "true",
                // war_participants is a sequence of *unkeyed* objects; step over its
                // braces with the raw reader (next_entry would read '{' as a key).
                ("war_participants", Val::Object) => loop {
                    match r.next()? {
                        None | Some(Token::Close) => break,
                        Some(Token::Open) => {
                            let m = read_object_scalars(r, res, &["country", "war_support"])?;
                            if let (Some(c), Some(s)) = (m.get("country"), m.get("war_support")) {
                                out.push((*c as i64, *s));
                            }
                        }
                        _ => {}
                    }
                },
                (_, Val::Object) => r.skip_container()?,
                (_, Val::Scalar(..)) => {}
            }
        }
        if !dead {
            active += 1;
        }
    }
    Ok((count, active, out))
}

/// Tally, per country ref, how many `database` entries reference it through any of
/// `fields` (e.g. initiator/target, owner, source/target_country). The u32 "none"
/// sentinel (4294967295) is ignored.
fn count_by_country<RES, R>(
    r: &mut TokenReader<R>,
    res: &RES,
    fields: &[&str],
) -> Result<HashMap<i64, i64>>
where
    RES: TokenResolver,
    R: std::io::Read,
{
    const NONE_REF: i64 = 4294967295;
    let mut counts: HashMap<i64, i64> = HashMap::new();
    while let Some((_id, val)) = nav::next_entry(r, res)? {
        let Val::Object = val else { continue };
        let mut refs: Vec<i64> = Vec::new();
        while let Some((k, v)) = nav::next_entry(r, res)? {
            match v {
                Val::Scalar(s, _) if fields.contains(&k.as_str()) => {
                    if let Ok(n) = s.parse::<i64>() {
                        refs.push(n);
                    }
                }
                Val::Object => r.skip_container()?,
                Val::Scalar(..) => {}
            }
        }
        for n in refs {
            if n != NONE_REF {
                *counts.entry(n).or_insert(0) += 1;
            }
        }
    }
    Ok(counts)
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
