//! A self-contained analytics dashboard for `analysis.db`.
//!
//! `victoria3-etl dashboard [port]` serves one HTML page (hand-rolled SVG line
//! charts, no CDN deps) plus a small read-only JSON API. The chart catalog is the
//! set of charts in `chris_testing/wanted_charts.md`.
//!
//! ## Model
//! A chart is one `Metric`, described by four orthogonal fields:
//!   * `scope`  — `Global` (one aggregate line across the whole world) or
//!                `National` (one series per selected country).
//!   * `brk`    — how the metric splits into multiple series: `None`, `PopType`,
//!                `Religion`, `Goods`, or `Cols` (a fixed set of fact columns, e.g.
//!                strata or employment). A `National` metric with a `brk` charts a
//!                single chosen country, split by the breakdown.
//!   * `expr`   — the SQL aggregate over fact alias `f` (the only source of column
//!                text; whitelisted via this catalog).
//!   * `xform`  — an optional post-aggregation transform (`GrowthPct`).
//!
//! ## Bucketing
//! Every query first reduces each time-bucket to its **representative snapshot**
//! (the latest snapshot in the bucket) before aggregating, so global sums are not
//! inflated by the ~12 snapshots a yearly bucket contains.
//!
//! All request input (member keys, campaign, country, freq) is bound; the metric
//! is whitelisted; breakdown SQL comes only from the `Brk`/`Metric` definitions.

use anyhow::{anyhow, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::collections::HashMap;
use tiny_http::{Header, Method, Response, Server};

const INDEX_HTML: &str = include_str!("../dashboard/index.html");

/// A fixed breakdown series of a fact table: `(key, label, expr)`. `expr` is a full
/// SQL expression over fact alias `f` (so a column is `"f.col"`), letting a `Cols`
/// breakdown carry derived series (e.g. radicals as a % of population), not just
/// raw columns. It is aggregated as `<agg>(<expr>)` in `cols_chart`.
type Col = (&'static str, &'static str, &'static str);

const STRATA: &[Col] = &[
    ("lower", "Lower", "f.population_lower"),
    ("middle", "Middle", "f.population_middle"),
    ("upper", "Upper", "f.population_upper"),
];
const EMPLOYMENT: &[Col] = &[
    ("salaried", "Salaried", "f.workforce_salaried"),
    ("subsist", "Subsisting", "f.workforce_subsist"),
    ("unemployed", "Unemployed", "f.workforce_unemployed"),
    ("gov", "Government", "f.workforce_gov"),
    ("military", "Military", "f.workforce_military"),
    ("laborer", "Laborer", "f.workforce_laborer"),
];
/// Radicalism shown as % of population: loyalists positive, radicals negative.
const RADICALISM: &[Col] = &[
    ("loyalists", "Loyalists (% of pop)", "100.0*f.population_loyalists/NULLIF(f.population,0)"),
    ("radicals", "Radicals (% of pop)", "-100.0*f.population_radicals/NULLIF(f.population,0)"),
];

/// How a metric splits into series.
#[derive(Clone, Copy, PartialEq)]
enum Brk {
    None,
    PopType,
    Religion,
    Goods,
    /// Per-culture rows of `fact_culture` (Global only).
    CultureName,
    /// `fact_pop` split by culture, labelled via `dim_culture`.
    Culture,
    /// `fact_pop` split by strata, mapped from `pop_type` via `dim_pop_type`.
    Strata,
    /// `fact_country_budget` split by `line_item`, filtered to one `kind`
    /// (`"income"` or `"expense"`). National scope charts one country directly via
    /// `fact_country_budget.country_id` (no `fact_state` rollup).
    Budget(&'static str),
    /// `fact_pop_ig` split by interest-group-support index (`fact_state` rollup for
    /// National, like the pop breakdowns).
    IgSupport,
    /// `fact_pop_movement` split by political-movement id (`fact_state` rollup).
    MovementSupport,
    /// `fact_country` countries counted, grouped by `country_type` (Global only).
    CountryType,
    /// `fact_company_detail` split by `company_type`, scoped to one country directly
    /// via `country_id` (National only; no `fact_state` rollup).
    Company,
    Cols(&'static [Col]),
}

#[derive(Clone, Copy, PartialEq)]
enum Scope {
    Global,
    National,
    /// Charts one selected economic market (rollup via fact_state → fact_country.market_id).
    Market,
}

#[derive(Clone, Copy, PartialEq)]
enum Xform {
    Flat,
    GrowthPct,
    /// Period-over-period absolute change (current − previous bucket).
    Delta,
}

struct Metric {
    id: &'static str,
    label: &'static str,
    group: &'static str,
    scope: Scope,
    brk: Brk,
    table: &'static str,
    expr: &'static str,
    xform: Xform,
    /// Extra per-metric JOIN appended in `keyed_chart` (empty for most). Used e.g. to
    /// bring in `fact_market_price mp` so `expr` can value output at the world price.
    join: &'static str,
}

impl Metric {
    /// The frontend token for what fills the series multi-select.
    fn series_src(&self) -> &'static str {
        match self.brk {
            Brk::Cols(_) => "cols",
            Brk::PopType => "pop_type",
            Brk::Religion => "religion",
            Brk::Goods => "goods",
            Brk::CultureName => "culture_name",
            Brk::Culture => "culture_name",
            Brk::Strata => "strata",
            Brk::Budget(kind) => {
                if kind == "income" {
                    "income_source"
                } else {
                    "expense_source"
                }
            }
            Brk::IgSupport => "ig_support",
            Brk::MovementSupport => "movement_support",
            Brk::CountryType => "country_type",
            Brk::Company => "company",
            Brk::None => match self.scope {
                Scope::Global => "single",
                Scope::National => "country",
                Scope::Market => "market",
            },
        }
    }
    /// A `National` metric broken down charts a single chosen country.
    fn needs_country(&self) -> bool {
        self.scope == Scope::National && self.brk != Brk::None
    }
    /// A `Market` metric charts a single chosen market.
    fn needs_market(&self) -> bool {
        self.scope == Scope::Market
    }
    /// Whether stacked-area / bar charts are meaningful: additive quantities only.
    /// `Cols` breakdowns (strata/employment populations) are additive; otherwise the
    /// metric must be a plain SUM/COUNT with no ratio (`/`) and no growth transform.
    /// This excludes weighted-average ratios like GDP-per-capita and literacy rate,
    /// whose `expr` starts with `SUM` but contains a `/`.
    fn stackable(&self) -> bool {
        if let Brk::Cols(_) = self.brk {
            return true;
        }
        let e = self.expr.trim_start();
        self.xform == Xform::Flat
            && !e.contains('/')
            && !e.contains('-')
            && (e.starts_with("SUM") || e.starts_with("COUNT"))
    }
    /// Inline `(key,label)` members for `Cols` metrics (sent to the frontend so it
    /// needn't call `/api/members`).
    fn cols(&self) -> Option<&'static [Col]> {
        match self.brk {
            Brk::Cols(c) => Some(c),
            _ => None,
        }
    }
}

/// The catalog = the wanted-charts set (`chris_testing/wanted_charts.md`) buildable
/// from currently-extracted data. Charts still flagged `[extract]` in the spec
/// (interest-group / political-movement / strata breakdowns of pop facts, market
/// buy/sell orders + price-diff-from-base, per-company profit/buildings, budget-by-
/// building-type, net radicalization flow, primary-culture SoL, #countries by
/// type, harvest/diplo/construction counters) have scaffolded schema but no data
/// yet, so they are intentionally omitted here until an extraction pass + reload
/// populates them (the spec's "no broken charts" rule).
fn catalog() -> &'static [Metric] {
    use Brk::*;
    use Scope::*;
    use Xform::*;
    const fn m(
        id: &'static str,
        label: &'static str,
        group: &'static str,
        scope: Scope,
        brk: Brk,
        table: &'static str,
        expr: &'static str,
        xform: Xform,
    ) -> Metric {
        Metric { id, label, group, scope, brk, table, expr, xform, join: "" }
    }
    /// Like `m`, but with an extra JOIN the `expr` can reference (e.g. `fact_market_price mp`).
    const fn mj(
        id: &'static str,
        label: &'static str,
        group: &'static str,
        scope: Scope,
        brk: Brk,
        table: &'static str,
        expr: &'static str,
        xform: Xform,
        join: &'static str,
    ) -> Metric {
        Metric { id, label, group, scope, brk, table, expr, xform, join }
    }
    static CATALOG: &[Metric] = &[
        // ─────────────── GLOBAL ───────────────
        m("g_gdp", "GDP", "Global · GDP", Global, None, "fact_country", "SUM(f.gdp)", Flat),
        m("g_gdp_growth", "GDP growth %", "Global · GDP", Global, None, "fact_country", "SUM(f.gdp)", GrowthPct),
        m("g_gdp_pc", "GDP per capita", "Global · GDP per capita", Global, None, "fact_country",
          "SUM(f.gdp)*1.0/NULLIF(SUM(f.population),0)", Flat),
        m("g_gdp_pc_growth", "GDP per capita growth %", "Global · GDP per capita", Global, None, "fact_country",
          "SUM(f.gdp)*1.0/NULLIF(SUM(f.population),0)", GrowthPct),
        // Literacy
        m("g_lit", "Literacy rate", "Global · Literacy", Global, None, "fact_pop",
          "SUM(f.literate)*1.0/NULLIF(SUM(f.pop_size),0)", Flat),
        m("g_lit_change", "Literacy rate change %", "Global · Literacy", Global, None, "fact_pop",
          "SUM(f.literate)*1.0/NULLIF(SUM(f.pop_size),0)", GrowthPct),
        m("g_lit_poptype", "Literacy by pop type", "Global · Literacy", Global, PopType, "fact_pop",
          "SUM(f.literate)*1.0/NULLIF(SUM(f.pop_size),0)", Flat),
        m("g_lit_religion", "Literacy by religion", "Global · Literacy", Global, Religion, "fact_pop",
          "SUM(f.literate)*1.0/NULLIF(SUM(f.pop_size),0)", Flat),
        // Standard of living (pop wealth ladder as the SoL measure)
        m("g_sol", "Avg standard of living", "Global · Standard of living", Global, None, "fact_country",
          "SUM(f.avg_sol*f.population)/NULLIF(SUM(f.population),0)", Flat),
        m("g_sol_change", "Avg SoL change %", "Global · Standard of living", Global, None, "fact_country",
          "SUM(f.avg_sol*f.population)/NULLIF(SUM(f.population),0)", GrowthPct),
        m("g_sol_poptype", "SoL by pop type", "Global · Standard of living", Global, PopType, "fact_pop",
          "SUM(f.wealth*f.pop_size)/NULLIF(SUM(f.pop_size),0)", Flat),
        m("g_sol_religion", "SoL by religion", "Global · Standard of living", Global, Religion, "fact_pop",
          "SUM(f.wealth*f.pop_size)/NULLIF(SUM(f.pop_size),0)", Flat),
        // Population
        m("g_pop", "Population", "Global · Population", Global, None, "fact_country", "SUM(f.population)", Flat),
        m("g_pop_growth", "Population growth %", "Global · Population", Global, None, "fact_country", "SUM(f.population)", GrowthPct),
        m("g_pop_poptype", "Population by pop type", "Global · Population", Global, PopType, "fact_pop", "SUM(f.pop_size)", Flat),
        m("g_pop_religion", "Population by religion", "Global · Population", Global, Religion, "fact_pop", "SUM(f.pop_size)", Flat),
        m("g_pop_strata", "Population by strata", "Global · Population", Global, Cols(STRATA), "fact_country", "", Flat),
        // Wealth (pop_statistics total wealth)
        m("g_wealth", "Total wealth", "Global · Wealth", Global, None, "fact_country", "SUM(f.total_wealth)", Flat),
        m("g_wealth_pc", "Wealth per capita", "Global · Wealth", Global, None, "fact_country",
          "SUM(f.total_wealth)/NULLIF(SUM(f.population),0)", Flat),
        m("g_wealth_poptype", "Wealth by pop type", "Global · Wealth", Global, PopType, "fact_pop", "SUM(f.wealth*f.pop_size)", Flat),
        m("g_wealth_religion", "Wealth by religion", "Global · Wealth", Global, Religion, "fact_pop", "SUM(f.wealth*f.pop_size)", Flat),
        m("g_wealth_culture", "Wealth by culture", "Global · Wealth", Global, Culture, "fact_pop", "SUM(f.wealth*f.pop_size)", Flat),
        // Welfare rates
        m("g_participation", "Political participation rate", "Global · Welfare", Global, None, "fact_country",
          "SUM(f.pop_participants)*1.0/NULLIF(SUM(f.population),0)", Flat),
        // Unemployment excludes subsistence (peasants) from the workforce, and
        // dependents are never in the workforce columns to begin with.
        m("g_unemployment", "Unemployment rate", "Global · Welfare", Global, None, "fact_country",
          "SUM(f.workforce_unemployed)*1.0/NULLIF(SUM(f.workforce_salaried+f.workforce_unemployed+f.workforce_gov+f.workforce_military+f.workforce_laborer),0)", Flat),
        // Budget (world aggregate)
        m("g_netbalance", "Net balance (income − expense)", "Global · Budget", Global, None, "fact_country",
          "SUM(f.weekly_income)-SUM(f.weekly_expenses)", Flat),
        // Territory
        m("g_states", "States owned", "Global · Territory", Global, None, "fact_country", "SUM(f.state_count)", Flat),
        // Technology
        m("g_tech_avg", "Avg tech count", "Global · Technology", Global, None, "fact_country", "AVG(f.tech_count)", Flat),
        m("g_tech_high", "Highest tech count", "Global · Technology", Global, None, "fact_country", "MAX(f.tech_count)", Flat),
        // World counters
        m("g_num_countries", "Living countries", "Global · World counters", Global, None, "snapshots", "MAX(f.num_countries)", Flat),
        m("g_num_countries_growth", "Living countries growth %", "Global · World counters", Global, None, "snapshots", "MAX(f.num_countries)", GrowthPct),
        m("g_num_countries_delta", "Living countries Δ (net formed)", "Global · World counters", Global, None, "snapshots", "MAX(f.num_countries)", Delta),
        m("g_num_power_blocs", "Power blocs", "Global · World counters", Global, None, "snapshots", "MAX(f.num_power_blocs)", Flat),
        m("g_harvest", "Harvest-condition events", "Global · World counters", Global, None, "snapshots", "MAX(f.harvest_conditions)", Flat),
        m("g_constructions", "Constructions progressed", "Global · World counters", Global, None, "snapshots", "MAX(f.constructions_in_progress)", Flat),
        m("g_diplo_plays", "Diplomatic-play participants", "Global · World counters", Global, None, "snapshots", "MAX(f.active_diplo_plays)", Flat),
        m("g_countries_by_type", "Countries by type", "Global · World counters", Global, CountryType, "fact_country", "COUNT(DISTINCT f.country_id)", Flat),
        // Conflict
        m("g_active_wars", "Active wars", "Global · Conflict", Global, None, "snapshots", "MAX(f.active_wars)", Flat),
        m("g_battles", "Battles", "Global · Conflict", Global, None, "fact_battle", "COUNT(DISTINCT f.battle_id)", Flat),
        m("g_casualties", "Casualties", "Global · Conflict", Global, None, "fact_culture", "SUM(f.war_casualties)", Flat),
        m("g_casualties_culture", "Casualties by culture", "Global · Conflict", Global, CultureName, "fact_culture", "SUM(f.war_casualties)", Flat),
        // By culture (fact_pop split via dim_culture)
        m("g_pop_culture", "Population by culture", "Global · Population", Global, Culture, "fact_pop", "SUM(f.pop_size)", Flat),
        m("g_lit_culture", "Literacy by culture", "Global · Literacy", Global, Culture, "fact_pop",
          "SUM(f.literate)*1.0/NULLIF(SUM(f.pop_size),0)", Flat),
        m("g_sol_culture", "SoL by culture", "Global · Standard of living", Global, Culture, "fact_pop",
          "SUM(f.wealth*f.pop_size)/NULLIF(SUM(f.pop_size),0)", Flat),
        // By interest-group support / political-movement support (fact_pop_ig / fact_pop_movement)
        m("g_pop_ig", "Population by IG support", "Global · Population", Global, IgSupport, "fact_pop_ig", "SUM(f.pop_size)", Flat),
        m("g_lit_ig", "Literacy by IG support", "Global · Literacy", Global, IgSupport, "fact_pop_ig",
          "SUM(f.literate)*1.0/NULLIF(SUM(f.pop_size),0)", Flat),
        m("g_sol_ig", "SoL by IG support", "Global · Standard of living", Global, IgSupport, "fact_pop_ig",
          "SUM(f.wealth*f.pop_size)/NULLIF(SUM(f.pop_size),0)", Flat),
        m("g_pop_movement", "Population by movement support", "Global · Population", Global, MovementSupport, "fact_pop_movement", "SUM(f.pop_size)", Flat),
        // By strata (fact_pop mapped to strata via dim_pop_type)
        m("g_lit_strata", "Literacy by strata", "Global · Literacy", Global, Strata, "fact_pop",
          "SUM(f.literate)*1.0/NULLIF(SUM(f.pop_size),0)", Flat),
        m("g_sol_strata", "SoL by strata", "Global · Standard of living", Global, Strata, "fact_pop",
          "SUM(f.wealth*f.pop_size)/NULLIF(SUM(f.pop_size),0)", Flat),
        m("g_wealth_strata", "Wealth by strata", "Global · Wealth", Global, Strata, "fact_pop", "SUM(f.wealth*f.pop_size)", Flat),
        // World market
        m("g_price_goods", "Goods price", "Global · World market", Global, Goods, "fact_market_price", "AVG(f.price)", Flat),
        // ── Production by good (over fact_building_output) ──
        // Three valuations — base price (dim_goods.base_price via the auto Brk::Goods join),
        // world market price (fact_market_price mp, brought in by `mj`'s join), and raw
        // quantity — across Global (world sum), National (one country via fact_state), and
        // Market (one economic market via fact_state → fact_country.market_id).
        m("g_production_value_goods", "Production value by good (base price)", "Global · Production", Global, Goods, "fact_building_output", "SUM(f.output * g.base_price)", Flat),
        mj("g_production_value_goods_market", "Production value by good (market price)", "Global · Production", Global, Goods, "fact_building_output", "SUM(f.output * mp.price)", Flat, " JOIN fact_market_price mp ON mp.snapshot_id = f.snapshot_id AND mp.goods_id = f.goods_id"),
        m("g_production_qty_goods", "Production quantity by good", "Global · Production", Global, Goods, "fact_building_output", "SUM(f.output)", Flat),
        m("n_production_value_goods", "Production value by good (base price)", "National · Production", National, Goods, "fact_building_output", "SUM(f.output * g.base_price)", Flat),
        mj("n_production_value_goods_market", "Production value by good (market price)", "National · Production", National, Goods, "fact_building_output", "SUM(f.output * mp.price)", Flat, " JOIN fact_market_price mp ON mp.snapshot_id = f.snapshot_id AND mp.goods_id = f.goods_id"),
        m("n_production_qty_goods", "Production quantity by good", "National · Production", National, Goods, "fact_building_output", "SUM(f.output)", Flat),
        m("m_production_value_goods", "Production value by good (base price)", "Market · Production", Market, Goods, "fact_building_output", "SUM(f.output * g.base_price)", Flat),
        mj("m_production_value_goods_market", "Production value by good (market price)", "Market · Production", Market, Goods, "fact_building_output", "SUM(f.output * mp.price)", Flat, " JOIN fact_market_price mp ON mp.snapshot_id = f.snapshot_id AND mp.goods_id = f.goods_id"),
        m("m_production_qty_goods", "Production quantity by good", "Market · Production", Market, Goods, "fact_building_output", "SUM(f.output)", Flat),
        // Companies (one series per company type, across all companies world-wide)
        m("g_company_profit", "Company profit", "Global · Companies", Global, Company, "fact_company_detail", "SUM(f.cumulative_profit)", Flat),
        m("g_company_buildings", "Company buildings owned", "Global · Companies", Global, Company, "fact_company_detail", "SUM(f.building_count)", Flat),
        // ─────────────── NATIONAL (series = country) ───────────────
        m("n_infamy", "Infamy", "National · Standing", National, None, "fact_country", "MAX(f.infamy)", Flat),
        m("n_prestige", "Prestige", "National · Standing", National, None, "fact_country", "MAX(f.prestige)", Flat),
        // Only `counters.legitimacy` exists in the save (0–729 in this mod); clamp to
        // the 0–100 legitimacy scale for display.
        m("n_legitimacy", "Legitimacy", "National · Standing", National, None, "fact_country", "MIN(MAX(f.legitimacy),100)", Flat),
        m("n_tech", "Tech count", "National · Standing", National, None, "fact_country", "MAX(f.tech_count)", Flat),
        // Budget
        m("n_income", "Income", "National · Budget", National, None, "fact_country", "MAX(f.weekly_income)", Flat),
        m("n_expense", "Expense", "National · Budget", National, None, "fact_country", "MAX(f.weekly_expenses)", Flat),
        m("n_basewage", "Base wage", "National · Budget", National, None, "fact_country", "AVG(f.base_wage)", Flat),
        m("n_productivity", "Avg productivity", "National · Budget", National, None, "fact_country", "AVG(f.avg_productivity)", Flat),
        m("n_treasury", "Treasury", "National · Budget", National, None, "fact_country", "MAX(f.gold_reserves)", Flat),
        m("n_netbalance", "Net balance (income − expense)", "National · Budget", National, None, "fact_country",
          "MAX(f.weekly_income)-MAX(f.weekly_expenses)", Flat),
        m("n_income_source", "Income by source", "National · Budget", National, Budget("income"), "fact_country_budget", "SUM(f.amount)", Flat),
        m("n_expense_source", "Expenses by source", "National · Budget", National, Budget("expense"), "fact_country_budget", "SUM(f.amount)", Flat),
        // GDP
        m("n_gdp", "GDP", "National · GDP", National, None, "fact_country", "MAX(f.gdp)", Flat),
        m("n_gdp_growth", "GDP growth %", "National · GDP", National, None, "fact_country", "MAX(f.gdp)", GrowthPct),
        m("n_gdp_pc", "GDP per capita", "National · GDP per capita", National, None, "fact_country",
          "MAX(f.gdp)*1.0/NULLIF(MAX(f.population),0)", Flat),
        m("n_gdp_pc_growth", "GDP per capita growth %", "National · GDP per capita", National, None, "fact_country",
          "MAX(f.gdp)*1.0/NULLIF(MAX(f.population),0)", GrowthPct),
        // Literacy
        m("n_lit", "Literacy rate", "National · Literacy", National, None, "fact_country", "AVG(f.literacy)", Flat),
        m("n_lit_change", "Literacy rate change %", "National · Literacy", National, None, "fact_country", "AVG(f.literacy)", GrowthPct),
        m("n_lit_poptype", "Literacy by pop type", "National · Literacy", National, PopType, "fact_pop",
          "SUM(f.literate)*1.0/NULLIF(SUM(f.pop_size),0)", Flat),
        m("n_lit_religion", "Literacy by religion", "National · Literacy", National, Religion, "fact_pop",
          "SUM(f.literate)*1.0/NULLIF(SUM(f.pop_size),0)", Flat),
        // Standard of living
        m("n_sol", "Avg standard of living", "National · Standard of living", National, None, "fact_country", "AVG(f.avg_sol)", Flat),
        m("n_sol_change", "Avg SoL change %", "National · Standard of living", National, None, "fact_country", "AVG(f.avg_sol)", GrowthPct),
        m("n_sol_poptype", "SoL by pop type", "National · Standard of living", National, PopType, "fact_pop",
          "SUM(f.wealth*f.pop_size)/NULLIF(SUM(f.pop_size),0)", Flat),
        m("n_sol_religion", "SoL by religion", "National · Standard of living", National, Religion, "fact_pop",
          "SUM(f.wealth*f.pop_size)/NULLIF(SUM(f.pop_size),0)", Flat),
        // Population
        m("n_pop", "Population", "National · Population", National, None, "fact_country", "MAX(f.population)", Flat),
        m("n_pop_growth", "Population growth %", "National · Population", National, None, "fact_country", "MAX(f.population)", GrowthPct),
        m("n_pop_strata", "Population by strata", "National · Population", National, Cols(STRATA), "fact_country", "", Flat),
        m("n_pop_employment", "Population by employment", "National · Population", National, Cols(EMPLOYMENT), "fact_country", "", Flat),
        m("n_pop_poptype", "Population by pop type", "National · Population", National, PopType, "fact_pop", "SUM(f.pop_size)", Flat),
        m("n_pop_religion", "Population by religion", "National · Population", National, Religion, "fact_pop", "SUM(f.pop_size)", Flat),
        m("n_pop_culture", "Population by culture", "National · Population", National, Culture, "fact_pop", "SUM(f.pop_size)", Flat),
        m("n_radicalism", "Radicalism (% of pop)", "National · Population", National, Cols(RADICALISM), "fact_country", "", Flat),
        m("n_net_radicalization", "Net radicalization flow", "National · Population", National, None, "fact_country",
          "MAX(f.radicals_increase)-MAX(f.radicals_decrease)", Flat),
        m("n_pop_ig", "Population by IG support", "National · Population", National, IgSupport, "fact_pop_ig", "SUM(f.pop_size)", Flat),
        m("n_pop_movement", "Population by movement support", "National · Population", National, MovementSupport, "fact_pop_movement", "SUM(f.pop_size)", Flat),
        m("n_lit_ig", "Literacy by IG support", "National · Literacy", National, IgSupport, "fact_pop_ig",
          "SUM(f.literate)*1.0/NULLIF(SUM(f.pop_size),0)", Flat),
        m("n_sol_ig", "SoL by IG support", "National · Standard of living", National, IgSupport, "fact_pop_ig",
          "SUM(f.wealth*f.pop_size)/NULLIF(SUM(f.pop_size),0)", Flat),
        m("n_lit_strata", "Literacy by strata", "National · Literacy", National, Strata, "fact_pop",
          "SUM(f.literate)*1.0/NULLIF(SUM(f.pop_size),0)", Flat),
        m("n_sol_strata", "SoL by strata", "National · Standard of living", National, Strata, "fact_pop",
          "SUM(f.wealth*f.pop_size)/NULLIF(SUM(f.pop_size),0)", Flat),
        m("n_wealth_strata", "Wealth by strata", "National · Wealth & welfare", National, Strata, "fact_pop", "SUM(f.wealth*f.pop_size)", Flat),
        m("n_lit_culture", "Literacy by culture", "National · Literacy", National, Culture, "fact_pop",
          "SUM(f.literate)*1.0/NULLIF(SUM(f.pop_size),0)", Flat),
        m("n_sol_culture", "SoL by culture", "National · Standard of living", National, Culture, "fact_pop",
          "SUM(f.wealth*f.pop_size)/NULLIF(SUM(f.pop_size),0)", Flat),
        // Wealth & welfare
        m("n_wealth", "Total wealth", "National · Wealth & welfare", National, None, "fact_country", "MAX(f.total_wealth)", Flat),
        m("n_wealth_pc", "Wealth per capita", "National · Wealth & welfare", National, None, "fact_country",
          "MAX(f.total_wealth)/NULLIF(MAX(f.population),0)", Flat),
        m("n_wealth_poptype", "Wealth by pop type", "National · Wealth & welfare", National, PopType, "fact_pop", "SUM(f.wealth*f.pop_size)", Flat),
        m("n_wealth_religion", "Wealth by religion", "National · Wealth & welfare", National, Religion, "fact_pop", "SUM(f.wealth*f.pop_size)", Flat),
        m("n_wealth_culture", "Wealth by culture", "National · Wealth & welfare", National, Culture, "fact_pop", "SUM(f.wealth*f.pop_size)", Flat),
        m("n_participation", "Political participation rate", "National · Wealth & welfare", National, None, "fact_country",
          "MAX(f.pop_participants)*1.0/NULLIF(MAX(f.population),0)", Flat),
        m("n_unemployment", "Unemployment rate", "National · Wealth & welfare", National, None, "fact_country",
          "MAX(f.workforce_unemployed)*1.0/NULLIF(MAX(f.workforce_salaried+f.workforce_unemployed+f.workforce_gov+f.workforce_military+f.workforce_laborer),0)", Flat),
        m("n_slaves", "Slave population", "National · Wealth & welfare", National, None, "fact_country", "MAX(f.population_slaves)", Flat),
        m("n_slaves_pct", "Slave population (% of total)", "National · Wealth & welfare", National, None, "fact_country",
          "MAX(f.population_slaves)*1.0/NULLIF(MAX(f.population),0)", Flat),
        m("n_slave_sol", "Slave standard of living", "National · Wealth & welfare", National, None, "fact_country", "AVG(f.slave_sol)", Flat),
        m("n_primary_share", "Primary-culture pop share", "National · Wealth & welfare", National, None, "fact_country",
          "MAX(f.primary_pop)*1.0/NULLIF(MAX(f.population),0)", Flat),
        // Territory
        m("n_states", "States owned", "National · Territory", National, None, "fact_country", "MAX(f.state_count)", Flat),
    ];
    CATALOG
}

fn find_metric(id: &str) -> Option<&'static Metric> {
    catalog().iter().find(|m| m.id == id)
}

/// SQL expression producing a bucket key from `snapshots s`. Doubles as the
/// `dates` array element returned to the frontend.
fn bucket_expr(freq: &str) -> &'static str {
    match freq {
        "monthly" => "strftime('%Y-%m', s.game_date)",
        "5yearly" => "CAST(CAST(s.game_year / 5 AS INTEGER) * 5 AS TEXT)",
        _ => "strftime('%Y', s.game_date)", // yearly
    }
}

pub fn serve(db_path: &str, port: u16) -> Result<()> {
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| anyhow!("opening {db_path} read-only: {e}"))?;

    // Saved views persist in a sibling JSON file (NOT the read-only DB). The
    // tiny_http loop is single-threaded, so file read-modify-write needs no lock.
    let views_path = format!("{db_path}.views.json");

    let server = Server::http(("127.0.0.1", port)).map_err(|e| anyhow!("binding port {port}: {e}"))?;
    println!("dashboard running at http://127.0.0.1:{port}  (Ctrl-C to stop)");

    for mut req in server.incoming_requests() {
        let url = req.url().to_string();
        let method = req.method().clone();
        let mut body = String::new();
        if matches!(method, Method::Post | Method::Delete) {
            let _ = req.as_reader().read_to_string(&mut body);
        }
        let (out, content_type) = match handle(&conn, &views_path, &method, &url, &body) {
            Ok(pair) => pair,
            Err(e) => (json!({ "error": e.to_string() }).to_string(), "application/json"),
        };
        let header = Header::from_bytes(&b"Content-Type"[..], content_type.as_bytes()).unwrap();
        let _ = req.respond(Response::from_string(out).with_header(header));
    }
    Ok(())
}

fn handle(
    conn: &Connection,
    views_path: &str,
    method: &Method,
    url: &str,
    body: &str,
) -> Result<(String, &'static str)> {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let params = parse_query(query);
    let json_body = match (method, path) {
        (Method::Get, "/") | (Method::Get, "/index.html") => {
            return Ok((INDEX_HTML.to_string(), "text/html; charset=utf-8"))
        }
        (Method::Get, "/api/metrics") => api_metrics(),
        (Method::Get, "/api/campaigns") => api_campaigns(conn)?,
        (Method::Get, "/api/members") => api_members(conn, &params)?,
        (Method::Get, "/api/chart") => api_chart(conn, &params)?,
        (Method::Get, "/api/views") => json!({ "views": read_views(views_path) }),
        (Method::Post, "/api/views") => views_post(views_path, body)?,
        (Method::Delete, "/api/views") => views_delete(views_path, &params)?,
        _ => return Ok((json!({ "error": "not found" }).to_string(), "application/json")),
    };
    Ok((json_body.to_string(), "application/json"))
}

// ───────────────────────── Saved views (sidecar JSON) ─────────────────────────
// Persisted in a file beside the DB so the dashboard's DB connection stays
// read-only. A view is an opaque chart-state object; the server only assigns ids.
// Missing or corrupt file ⇒ empty list (never an error).

fn read_views(path: &str) -> Vec<Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

fn write_views(path: &str, views: &[Value]) -> Result<()> {
    std::fs::write(path, serde_json::to_string_pretty(&json!(views))?)?;
    Ok(())
}

fn views_post(path: &str, body: &str) -> Result<Value> {
    let mut view: Value = serde_json::from_str(body).map_err(|e| anyhow!("bad view json: {e}"))?;
    let mut views = read_views(path);
    let next_id = views.iter().filter_map(|v| v["id"].as_i64()).max().unwrap_or(0) + 1;
    view["id"] = json!(next_id);
    views.push(view.clone());
    write_views(path, &views)?;
    Ok(view)
}

fn views_delete(path: &str, params: &[(String, String)]) -> Result<Value> {
    let id: i64 = get(params, "id")
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| anyhow!("missing or bad view id"))?;
    let mut views = read_views(path);
    views.retain(|v| v["id"].as_i64() != Some(id));
    write_views(path, &views)?;
    Ok(json!({ "ok": true }))
}

fn parse_query(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|s| !s.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (k.to_string(), urldecode(v))
        })
        .collect()
}

fn urldecode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                if let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(b as char);
                    i += 3;
                    continue;
                }
                out.push('%');
                i += 1;
            }
            b'+' => {
                out.push(' ');
                i += 1;
            }
            c => {
                out.push(c as char);
                i += 1;
            }
        }
    }
    out
}

fn get<'a>(params: &'a [(String, String)], k: &str) -> Option<&'a str> {
    params.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
}

fn api_metrics() -> Value {
    let metrics: Vec<Value> = catalog()
        .iter()
        .map(|m| {
            let mut v = json!({
                "id": m.id, "label": m.label, "group": m.group,
                "scope": if m.scope == Scope::Global { "global" } else { "national" },
                "src": m.series_src(),
                "needs_country": m.needs_country(),
                "needs_market": m.needs_market(),
                "stackable": m.stackable(),
            });
            if let Some(cols) = m.cols() {
                v["members"] = Value::Array(
                    cols.iter().map(|(k, l, _)| json!({ "key": k, "label": l })).collect(),
                );
            }
            v
        })
        .collect();
    json!({ "metrics": metrics })
}

fn api_campaigns(conn: &Connection) -> Result<Value> {
    let mut stmt = conn.prepare(
        "SELECT dc.campaign_id, dc.name, MIN(s.game_year), MAX(s.game_year), COUNT(s.snapshot_id)
         FROM dim_campaign dc LEFT JOIN snapshots s ON s.campaign_id = dc.campaign_id
         GROUP BY dc.campaign_id ORDER BY dc.campaign_id",
    )?;
    let rows: Vec<Value> = stmt
        .query_map([], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?, "name": r.get::<_, Option<String>>(1)?,
                "year_min": r.get::<_, Option<i64>>(2)?, "year_max": r.get::<_, Option<i64>>(3)?,
                "snapshots": r.get::<_, i64>(4)?,
            }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({ "campaigns": rows }))
}

fn default_campaign(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT MIN(campaign_id) FROM dim_campaign", [], |r| r.get(0))?)
}

fn campaign_param(conn: &Connection, params: &[(String, String)]) -> Result<i64> {
    match get(params, "campaign").and_then(|v| v.parse::<i64>().ok()) {
        Some(c) => Ok(c),
        None => default_campaign(conn),
    }
}

/// Members `[{key,label}]` for a series source, campaign-scoped. `country` lists
/// tags (by GDP); `pop_type`/`religion`/`goods` list the breakdown categories.
fn api_members(conn: &Connection, params: &[(String, String)]) -> Result<Value> {
    let src = get(params, "src").unwrap_or("country");
    let campaign = campaign_param(conn, params)?;
    let sql = match src {
        "country" => {
            "SELECT d.tag, d.tag FROM fact_country f
             JOIN snapshots s ON s.snapshot_id = f.snapshot_id
             JOIN dim_country d ON d.country_id = f.country_id
             WHERE s.campaign_id = ? GROUP BY d.tag ORDER BY MAX(f.gdp) DESC NULLS LAST"
        }
        // Economic markets, keyed by market_id with the largest-economy member's TAG as
        // the raw label (localized in the post-step, like `country`). Biggest-market-first.
        "market" => {
            "SELECT k, tag FROM (
                SELECT CAST(fc.market_id AS TEXT) AS k,
                       d.tag AS tag,
                       COUNT(*) OVER (PARTITION BY fc.market_id) AS members,
                       ROW_NUMBER() OVER (PARTITION BY fc.market_id ORDER BY fc.gdp DESC) AS rn
                FROM (SELECT market_id, country_id, MAX(gdp) AS gdp
                      FROM fact_country f2 JOIN snapshots s2 ON s2.snapshot_id = f2.snapshot_id
                      WHERE s2.campaign_id = ? AND f2.market_id IS NOT NULL
                      GROUP BY market_id, country_id) fc
                JOIN dim_country d ON d.country_id = fc.country_id)
             WHERE rn = 1 ORDER BY members DESC, CAST(k AS INTEGER)"
        }
        "pop_type" => {
            "SELECT DISTINCT f.pop_type, f.pop_type FROM fact_pop f
             JOIN snapshots s ON s.snapshot_id = f.snapshot_id
             WHERE s.campaign_id = ? AND f.pop_type <> '' ORDER BY f.pop_type"
        }
        "religion" => {
            "SELECT DISTINCT f.religion, f.religion FROM fact_pop f
             JOIN snapshots s ON s.snapshot_id = f.snapshot_id
             WHERE s.campaign_id = ? AND f.religion <> '' ORDER BY f.religion"
        }
        "goods" => {
            "SELECT DISTINCT CAST(f.goods_id AS TEXT), 'goods #' || f.goods_id FROM fact_market_price f
             JOIN snapshots s ON s.snapshot_id = f.snapshot_id
             WHERE s.campaign_id = ? ORDER BY f.goods_id"
        }
        "culture_name" => {
            "SELECT DISTINCT f.culture_name, f.culture_name FROM fact_culture f
             JOIN snapshots s ON s.snapshot_id = f.snapshot_id
             WHERE s.campaign_id = ? AND f.culture_name <> '' ORDER BY f.culture_name"
        }
        "income_source" => {
            "SELECT DISTINCT f.line_item, f.line_item FROM fact_country_budget f
             JOIN snapshots s ON s.snapshot_id = f.snapshot_id
             WHERE s.campaign_id = ? AND f.kind = 'income' ORDER BY f.line_item"
        }
        "expense_source" => {
            "SELECT DISTINCT f.line_item, f.line_item FROM fact_country_budget f
             JOIN snapshots s ON s.snapshot_id = f.snapshot_id
             WHERE s.campaign_id = ? AND f.kind = 'expense' ORDER BY f.line_item"
        }
        "ig_support" => {
            "SELECT DISTINCT CAST(f.ig_index AS TEXT), 'IG #' || f.ig_index FROM fact_pop_ig f
             JOIN snapshots s ON s.snapshot_id = f.snapshot_id
             WHERE s.campaign_id = ? ORDER BY f.ig_index"
        }
        "movement_support" => {
            "SELECT DISTINCT CAST(f.movement_id AS TEXT), 'movement #' || f.movement_id FROM fact_pop_movement f
             JOIN snapshots s ON s.snapshot_id = f.snapshot_id
             WHERE s.campaign_id = ? ORDER BY f.movement_id"
        }
        "country_type" => {
            "SELECT DISTINCT f.country_type, f.country_type FROM fact_country f
             JOIN snapshots s ON s.snapshot_id = f.snapshot_id
             WHERE s.campaign_id = ? AND f.country_type IS NOT NULL AND f.country_type <> '' ORDER BY f.country_type"
        }
        "company" => {
            // key = 'TAG|company_type'; label = 'company_type (TAG)'. One entry per
            // (owner, company_type) so basic companies of different owners are distinct.
            "SELECT DISTINCT d.tag || '|' || f.company_type AS k, f.company_type || ' (' || d.tag || ')' AS label
             FROM fact_company_detail f
             JOIN snapshots s ON s.snapshot_id = f.snapshot_id
             JOIN dim_country d ON d.country_id = f.country_id
             WHERE s.campaign_id = ? AND f.company_type <> '' ORDER BY f.company_type, d.tag"
        }
        // dim_pop_type is campaign-scoped (each mod defines its own strata).
        "strata" => {
            "SELECT strata, strata FROM dim_pop_type WHERE campaign_id = ?1 AND strata <> ''
             GROUP BY strata
             ORDER BY MIN(CASE strata WHEN 'lower' THEN 0 WHEN 'middle' THEN 1 WHEN 'upper' THEN 2 ELSE 3 END)"
        }
        _ => return Ok(json!({ "src": src, "members": [json!({"key":"Global","label":"World"})] })),
    };
    let mut stmt = conn.prepare(sql)?;
    let rows: Vec<(String, String)> = stmt
        .query_map([campaign], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<_>>()?;

    // Localize labels the same way the chart legend does, so the rail agrees.
    let keys: Vec<String> = rows.iter().map(|(k, _)| k.clone()).collect();
    let labels: HashMap<String, String> = match src {
        "goods" => goods_names(conn, campaign),
        "company" => company_names(conn, campaign, &keys),
        // market rows are (market_id, member tag); localize the tag, key by market_id.
        "market" => {
            let tags: Vec<String> = rows.iter().map(|(_, tag)| tag.clone()).collect();
            let names = loc_names(conn, campaign, &tags);
            rows.iter()
                .filter_map(|(mid, tag)| names.get(tag).map(|n| (mid.clone(), n.clone())))
                .collect()
        }
        "country" | "pop_type" | "religion" | "culture_name" | "income_source"
        | "expense_source" | "country_type" => loc_names(conn, campaign, &keys),
        _ => HashMap::new(),
    };
    let members: Vec<Value> = rows
        .into_iter()
        .map(|(k, deflabel)| {
            let label = labels.get(&k).cloned().unwrap_or(deflabel);
            json!({ "key": k, "label": label })
        })
        .collect();
    Ok(json!({ "src": src, "members": members }))
}

/// A `(key, label)` series row plus its bucketed values. Built during the pivot.
struct Series {
    key: String,
    label: String,
    values: Vec<Value>,
}

/// The chart endpoint. Returns `{ metric, dates, series:[{key,label,values}] }`.
fn api_chart(conn: &Connection, params: &[(String, String)]) -> Result<Value> {
    let metric_id = get(params, "metric").unwrap_or("g_gdp");
    let metric = find_metric(metric_id).ok_or_else(|| anyhow!("unknown metric '{metric_id}'"))?;
    let freq = get(params, "freq").unwrap_or("monthly");
    let campaign = campaign_param(conn, params)?;
    let bucket = bucket_expr(freq);
    let members: Vec<&str> =
        get(params, "members").unwrap_or("").split(',').filter(|s| !s.is_empty()).collect();
    let country = get(params, "country").unwrap_or("");
    let market = get(params, "market").unwrap_or("");
    let compare = get(params, "compare").unwrap_or("");

    // Per-bucket representative snapshot: the latest snapshot in each bucket. All
    // aggregation happens against just that snapshot, so global sums aren't
    // inflated by the multiple snapshots a bucket contains.
    let rep = format!(
        "(SELECT {bucket} AS b, MAX(s.snapshot_id) AS sid FROM snapshots s WHERE s.campaign_id = ? GROUP BY {bucket})"
    );

    let (dates, series) = if compare == "campaigns" && metric.series_src() == "single" {
        // Opt-in overlay: one line per campaign (single-line metrics only).
        let mut campaigns: Vec<i64> = get(params, "campaigns")
            .unwrap_or("")
            .split(',')
            .filter_map(|s| s.parse().ok())
            .collect();
        if campaigns.is_empty() {
            campaigns = all_campaign_ids(conn)?;
        }
        campaign_compare_chart(conn, metric, &bucket, &campaigns)?
    } else if let Brk::Cols(cols) = metric.brk {
        cols_chart(conn, metric, cols, &rep, campaign, &members, country)?
    } else {
        keyed_chart(conn, metric, &rep, campaign, &members, country, market)?
    };

    let series: Vec<Value> = series
        .into_iter()
        .map(|s| {
            let values = apply_xform(metric.xform, s.values);
            json!({ "key": s.key, "label": s.label, "values": values })
        })
        .collect();
    Ok(json!({ "metric": metric_id, "dates": dates, "series": series }))
}

/// Build the per-bucket distinct dates and the index map from a sorted bucket list.
fn date_index(dates: &[String]) -> HashMap<String, usize> {
    dates.iter().enumerate().map(|(i, d)| (d.clone(), i)).collect()
}

/// Display names for a set of plain codes/tags from the campaign's `dim_loc` rows.
/// Missing keys are absent; callers fall back to the code.
fn loc_names(conn: &Connection, campaign: i64, keys: &[String]) -> HashMap<String, String> {
    if keys.is_empty() {
        return HashMap::new();
    }
    let sql = format!(
        "SELECT key, name FROM dim_loc WHERE campaign_id = ? AND key IN ({})",
        placeholders(keys.len())
    );
    // Bind campaign first, then the keys.
    let mut binds: Vec<rusqlite::types::Value> = vec![campaign.into()];
    binds.extend(keys.iter().map(|k| rusqlite::types::Value::Text(k.clone())));
    let mut out = HashMap::new();
    if let Ok(mut stmt) = conn.prepare(&sql) {
        if let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(binds.iter()), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        }) {
            out.extend(rows.flatten());
        }
    }
    out
}

/// Goods display names keyed by channel index (as text), from the campaign's `dim_goods`.
fn goods_names(conn: &Connection, campaign: i64) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT CAST(goods_id AS TEXT), name FROM dim_goods WHERE campaign_id = ? AND name IS NOT NULL",
    ) {
        if let Ok(rows) =
            stmt.query_map([campaign], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        {
            out.extend(rows.flatten());
        }
    }
    out
}

/// Compose `'TAG|company_type'` keys into `'Company Type (Country)'`, each part
/// localized via `dim_loc` (raw part on miss).
fn company_names(conn: &Connection, campaign: i64, keys: &[String]) -> HashMap<String, String> {
    let parts: Vec<String> = keys
        .iter()
        .filter_map(|k| k.split_once('|'))
        .flat_map(|(tag, ct)| [tag.to_string(), ct.to_string()])
        .collect();
    let names = loc_names(conn, campaign, &parts);
    keys.iter()
        .filter_map(|k| {
            let (tag, ct) = k.split_once('|')?;
            let ctn = names.get(ct).map(String::as_str).unwrap_or(ct);
            let tagn = names.get(tag).map(String::as_str).unwrap_or(tag);
            Some((k.clone(), format!("{ctn} ({tagn})")))
        })
        .collect()
}

/// Map a breakdown's raw series keys to localized display labels, so the metric
/// rail (`/api/members`) and the chart legend (`/api/chart`) show the same names.
/// Unmapped keys fall back to the key. Numeric support indices, strata, and column
/// breakdowns have no name source and pass through unchanged.
fn labels_for(conn: &Connection, campaign: i64, brk: Brk, keys: &[String]) -> HashMap<String, String> {
    match brk {
        Brk::Goods => goods_names(conn, campaign),
        Brk::Company => company_names(conn, campaign, keys),
        Brk::IgSupport | Brk::MovementSupport | Brk::Strata | Brk::Cols(_) => HashMap::new(),
        // None(country tag), PopType, Religion, Culture(code), CountryType,
        // Budget(line_item), CultureName: plain codes/tags looked up in dim_loc.
        _ => loc_names(conn, campaign, keys),
    }
}

/// All campaign ids (default set when `compare=campaigns` sends none).
fn all_campaign_ids(conn: &Connection) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare("SELECT campaign_id FROM dim_campaign ORDER BY campaign_id")?;
    let ids = stmt.query_map([], |r| r.get::<_, i64>(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}

/// Campaign id (as text) -> name, for compare-mode series labels.
fn campaign_names(conn: &Connection, campaigns: &[i64]) -> HashMap<String, String> {
    if campaigns.is_empty() {
        return HashMap::new();
    }
    let sql = format!(
        "SELECT CAST(campaign_id AS TEXT), name FROM dim_campaign WHERE campaign_id IN ({})",
        placeholders(campaigns.len())
    );
    let mut out = HashMap::new();
    if let Ok(mut stmt) = conn.prepare(&sql) {
        if let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(campaigns.iter()), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default()))
        }) {
            out.extend(rows.flatten().filter(|(_, n)| !n.is_empty()));
        }
    }
    out
}

/// Compare-campaigns chart for single-line (`Global`+`None`) metrics: one series per
/// campaign, aligned on shared calendar-date buckets (union; null where a campaign has
/// no bucket). Series key = campaign id, label = campaign name.
fn campaign_compare_chart(
    conn: &Connection,
    metric: &Metric,
    bucket: &str,
    campaigns: &[i64],
) -> Result<(Vec<String>, Vec<Series>)> {
    if campaigns.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    // rep: latest snapshot per (campaign, bucket) across the chosen campaigns.
    let rep = format!(
        "(SELECT {bucket} AS b, s.campaign_id AS cid, MAX(s.snapshot_id) AS sid
          FROM snapshots s WHERE s.campaign_id IN ({ph}) GROUP BY s.campaign_id, {bucket})",
        ph = placeholders(campaigns.len())
    );
    let sql = format!(
        "SELECT rep.b AS bucket, CAST(rep.cid AS TEXT) AS k, {expr} AS val
         FROM {table} f JOIN {rep} rep ON rep.sid = f.snapshot_id
         GROUP BY rep.b, rep.cid ORDER BY rep.b",
        expr = metric.expr,
        table = metric.table,
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows: Vec<(String, String, Option<f64>)> = stmt
        .query_map(rusqlite::params_from_iter(campaigns.iter()), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<f64>>(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;

    let mut dates: Vec<String> = Vec::new();
    for (b, _, _) in &rows {
        if dates.last().map(|d| d != b).unwrap_or(true) {
            dates.push(b.clone());
        }
    }
    let idx = date_index(&dates);
    let mut order: Vec<String> = Vec::new();
    let mut map: HashMap<String, Vec<Value>> = HashMap::new();
    for (b, k, v) in &rows {
        let entry = map.entry(k.clone()).or_insert_with(|| {
            order.push(k.clone());
            vec![Value::Null; dates.len()]
        });
        if let Some(&i) = idx.get(b) {
            entry[i] = json!(v);
        }
    }
    let names = campaign_names(conn, campaigns);
    let series = order
        .iter()
        .map(|k| Series {
            key: k.clone(),
            label: names.get(k).cloned().unwrap_or_else(|| format!("campaign {k}")),
            values: map.remove(k).unwrap(),
        })
        .collect();
    Ok((dates, series))
}

/// Keyed breakdowns (`None`/`PopType`/`Religion`/`Goods`): one SELECT yielding
/// `(bucket, key, value)`, pivoted into one series per key.
fn keyed_chart(
    conn: &Connection,
    metric: &Metric,
    rep: &str,
    campaign: i64,
    members: &[&str],
    country: &str,
    market: &str,
) -> Result<(Vec<String>, Vec<Series>)> {
    let mut binds: Vec<String> = vec![campaign.to_string()];
    let mut joins = String::new();
    let mut wheres: Vec<String> = Vec::new();

    // Series key + the country/member scoping, per (scope, brk).
    let key_expr: String = match (metric.scope, metric.brk) {
        (Scope::Global, Brk::None) => "'Global'".into(),
        (Scope::National, Brk::None) => {
            joins.push_str(" JOIN dim_country d ON d.country_id = f.country_id");
            if !members.is_empty() {
                wheres.push(format!("d.tag IN ({})", placeholders(members.len())));
                binds.extend(members.iter().map(|s| s.to_string()));
            }
            "d.tag".into()
        }
        (scope, Brk::Budget(kind)) => {
            // `fact_country_budget` carries `country_id` directly, so a National
            // budget breakdown scopes by country here (no `fact_state` rollup).
            wheres.push("f.kind = ?".into());
            binds.push(kind.to_string());
            if scope == Scope::National {
                wheres.push("f.country_id = (SELECT country_id FROM dim_country WHERE tag = ?)".into());
                binds.push(country.to_string());
            }
            if !members.is_empty() {
                wheres.push(format!("f.line_item IN ({})", placeholders(members.len())));
                binds.extend(members.iter().map(|s| s.to_string()));
            }
            "f.line_item".into()
        }
        // #countries grouped by country_type (Global; no rollup).
        (_, Brk::CountryType) => {
            if !members.is_empty() {
                wheres.push(format!("f.country_type IN ({})", placeholders(members.len())));
                binds.extend(members.iter().map(|s| s.to_string()));
            }
            "f.country_type".into()
        }
        // Companies (Global): one series per (owner tag, company_type) so the same
        // basic company owned by different countries is counted as separate lines.
        (_, Brk::Company) => {
            joins.push_str(" JOIN dim_country d ON d.country_id = f.country_id");
            if !members.is_empty() {
                wheres.push(format!("d.tag || '|' || f.company_type IN ({})", placeholders(members.len())));
                binds.extend(members.iter().map(|s| s.to_string()));
            }
            "d.tag || '|' || f.company_type".into()
        }
        (scope, brk) => {
            // A breakdown by pop type / religion / goods / support index.
            let kcol = match brk {
                Brk::PopType => "f.pop_type",
                Brk::Religion => "f.religion",
                Brk::Goods => "CAST(f.goods_id AS TEXT)",
                Brk::CultureName => "f.culture_name",
                Brk::Culture => "dc.code",
                Brk::Strata => "dp.strata",
                Brk::IgSupport => "CAST(f.ig_index AS TEXT)",
                Brk::MovementSupport => "CAST(f.movement_id AS TEXT)",
                _ => unreachable!(),
            };
            if brk == Brk::Culture {
                joins.push_str(" JOIN dim_culture dc ON dc.culture_id = f.culture_id");
            }
            if brk == Brk::Goods {
                // Exposes `g.base_price` to the metric expr (production-value weighting).
                // dim_goods is campaign-scoped (bind in the ON). LEFT so a good absent from
                // this campaign's dim_goods still charts (unlabeled, base_price NULL) rather
                // than vanishing. The bind sits in the FROM clause → before any WHERE binds.
                joins.push_str(" LEFT JOIN dim_goods g ON g.goods_id = f.goods_id AND g.campaign_id = ?");
                binds.push(campaign.to_string());
            }
            if brk == Brk::Strata {
                joins.push_str(" JOIN dim_pop_type dp ON dp.pop_type = f.pop_type");
                // dim_pop_type is campaign-scoped (each mod has its own strata).
                // Bound in WHERE (not the JOIN) so bind order stays after rep's campaign.
                wheres.push("dp.campaign_id = ?".into());
                binds.push(campaign.to_string());
            }
            // National breakdown charts a single country: roll pop facts up via fact_state.
            if scope == Scope::National {
                joins.push_str(
                    " JOIN fact_state fs ON fs.snapshot_id = f.snapshot_id AND fs.state_id = f.state_id",
                );
                wheres.push("fs.country_id = (SELECT country_id FROM dim_country WHERE tag = ?)".into());
                binds.push(country.to_string());
            }
            // Market breakdown charts one economic market: state → country → market_id.
            if scope == Scope::Market {
                joins.push_str(
                    " JOIN fact_state fs ON fs.snapshot_id = f.snapshot_id AND fs.state_id = f.state_id \
                      JOIN fact_country fc ON fc.snapshot_id = f.snapshot_id AND fc.country_id = fs.country_id",
                );
                wheres.push("fc.market_id = ?".into());
                binds.push(market.to_string());
            }
            if !members.is_empty() {
                wheres.push(format!("{kcol} IN ({})", placeholders(members.len())));
                binds.extend(members.iter().map(|s| s.to_string()));
            }
            kcol.to_string()
        }
    };

    // Extra per-metric join (e.g. fact_market_price for market-price valuation).
    joins.push_str(metric.join);
    let where_sql = if wheres.is_empty() { String::new() } else { format!("WHERE {}", wheres.join(" AND ")) };
    let sql = format!(
        "SELECT rep.b AS bucket, {key_expr} AS k, {expr} AS val
         FROM {table} f JOIN {rep} rep ON rep.sid = f.snapshot_id
         {joins} {where_sql}
         GROUP BY rep.b, k ORDER BY rep.b",
        expr = metric.expr,
        table = metric.table,
    );

    let mut stmt = conn.prepare(&sql)?;
    let rows: Vec<(String, String, Option<f64>)> = stmt
        .query_map(rusqlite::params_from_iter(binds.iter()), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<f64>>(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;

    let mut dates: Vec<String> = Vec::new();
    for (b, _, _) in &rows {
        if dates.last().map(|d| d != b).unwrap_or(true) {
            dates.push(b.clone());
        }
    }
    let idx = date_index(&dates);
    let mut order: Vec<String> = Vec::new();
    let mut map: HashMap<String, Vec<Value>> = HashMap::new();
    for (b, k, v) in &rows {
        let entry = map.entry(k.clone()).or_insert_with(|| {
            order.push(k.clone());
            vec![Value::Null; dates.len()]
        });
        if let Some(&i) = idx.get(b) {
            entry[i] = json!(v);
        }
    }
    let labels = labels_for(conn, campaign, metric.brk, &order);
    let series = order
        .iter()
        .map(|k| Series {
            key: k.clone(),
            label: labels.get(k).cloned().unwrap_or_else(|| k.clone()),
            values: map.remove(k).unwrap(),
        })
        .collect();
    Ok((dates, series))
}

/// `Cols` breakdowns (strata / employment): one series per selected fact column,
/// summed (Global) or taken per chosen country (National).
fn cols_chart(
    conn: &Connection,
    metric: &Metric,
    cols: &'static [Col],
    rep: &str,
    campaign: i64,
    members: &[&str],
    country: &str,
) -> Result<(Vec<String>, Vec<Series>)> {
    // Selected columns (all if none chosen), preserving catalog order.
    let chosen: Vec<&Col> = cols
        .iter()
        .filter(|(k, _, _)| members.is_empty() || members.contains(k))
        .collect();
    if chosen.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let agg = if metric.scope == Scope::Global { "SUM" } else { "MAX" };
    let selects: String = chosen
        .iter()
        .enumerate()
        .map(|(i, (_, _, expr))| format!("{agg}({expr}) AS c{i}"))
        .collect::<Vec<_>>()
        .join(", ");

    let mut binds: Vec<String> = vec![campaign.to_string()];
    let mut where_sql = String::new();
    if metric.scope == Scope::National {
        where_sql = "JOIN dim_country d ON d.country_id = f.country_id WHERE d.tag = ?".into();
        binds.push(country.to_string());
    }
    let sql = format!(
        "SELECT rep.b AS bucket, {selects}
         FROM {table} f JOIN {rep} rep ON rep.sid = f.snapshot_id
         {where_sql}
         GROUP BY rep.b ORDER BY rep.b",
        table = metric.table,
    );

    let n = chosen.len();
    let mut stmt = conn.prepare(&sql)?;
    let mut dates: Vec<String> = Vec::new();
    let mut series: Vec<Series> = chosen
        .iter()
        .map(|(k, l, _)| Series { key: k.to_string(), label: l.to_string(), values: Vec::new() })
        .collect();
    let mut rows = stmt.query(rusqlite::params_from_iter(binds.iter()))?;
    while let Some(row) = rows.next()? {
        dates.push(row.get::<_, String>(0)?);
        for (i, s) in series.iter_mut().enumerate().take(n) {
            s.values.push(json!(row.get::<_, Option<f64>>(i + 1)?));
        }
    }
    Ok((dates, series))
}

/// Apply a post-aggregation transform to one series' values.
fn apply_xform(xform: Xform, values: Vec<Value>) -> Vec<Value> {
    match xform {
        Xform::Flat => values,
        Xform::GrowthPct => {
            let nums: Vec<Option<f64>> = values.iter().map(|v| v.as_f64()).collect();
            nums.iter()
                .enumerate()
                .map(|(i, cur)| match (i, cur, i.checked_sub(1).and_then(|j| nums[j])) {
                    (0, _, _) => Value::Null,
                    (_, Some(c), Some(p)) if p != 0.0 => json!((c - p) / p.abs() * 100.0),
                    _ => Value::Null,
                })
                .collect()
        }
        Xform::Delta => {
            let nums: Vec<Option<f64>> = values.iter().map(|v| v.as_f64()).collect();
            nums.iter()
                .enumerate()
                .map(|(i, cur)| match (i, cur, i.checked_sub(1).and_then(|j| nums[j])) {
                    (0, _, _) => Value::Null,
                    (_, Some(c), Some(p)) => json!(c - p),
                    _ => Value::Null,
                })
                .collect()
        }
    }
}

fn placeholders(n: usize) -> String {
    std::iter::repeat("?").take(n).collect::<Vec<_>>().join(",")
}
