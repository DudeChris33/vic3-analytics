"""Curate fields.txt (the full structural dump of a gamestate) down to the
paths that make useful y-axis metrics for the dashboard graph builder.

Keep rule: a field is kept only if it is a numeric scalar that (a) varies
meaningfully over time and (b) rolls up to a country / state / world series
(directly, ViaState, or as a World aggregate). Per-building / per-company /
per-goods / per-pop_type explosions collapse to their aggregate parent --
that sub-dimension is a chart *filter*, not 200 separate metrics. IDs, refs,
flags, dates, names, localization, enums/types, RNG/seeds, save plumbing,
AI internals, pathfinding, and pure container nodes are dropped.

Reads fields.txt, writes fields.txt (grouped + commented). Every kept path is
validated against the dump so a typo is reported instead of silently dropped.
"""

from pathlib import Path

HERE = Path(__file__).resolve().parent
SRC = HERE / "fields.txt"

C = "country_manager/database/<country_id>"
S = "states/database/<state_id>"
B = "building_manager/database/<building_id>"

# pop_statistics scalar metrics shared by country and state.
POP_STATS = [
    "population_lower_strata", "population_middle_strata", "population_upper_strata",
    "population_radicals", "population_loyalists", "population_political_participants",
    "population_eligible_voters", "population_salaried_workforce",
    "population_subsisting_workforce", "population_unemployed_workforce",
    "population_government_workforce", "population_military_workforce",
    "population_laborer_workforce", "military_political_strength", "total_wealth",
    "primary_cultures_population", "primary_cultures_standard_of_living",
    "population_slaves", "population_slave_workforce", "slave_standard_of_living",
    # filterable breakdown parents (sub-dimension = chart filter)
    "population_by_strata", "population_by_profession",
    "population_workforce_by_profession", "population_by_culture",
    "wealth_by_culture", "standard_of_living_by_culture",
]

INC = "incomes/income_taxes incomes/poll_taxes incomes/dividends_taxes " \
      "incomes/government_share_dividends incomes/tariffs".split()
EXP = "expenses/government_goods expenses/government_wages expenses/government_slaves " \
      "expenses/military_goods expenses/military_wages expenses/military_slaves " \
      "expenses/construction_goods expenses/subsidies expenses/subventions " \
      "expenses/government_share_losses".split()

# Each entry: (section-header comment, [full normalized paths]).
GROUPS = [
    ("Country — headline", [f"{C}/{x}" for x in [
        "infamy", "gdp", "prestige", "literacy", "avgsoltrend", "tax_level",
        "leverage", "supply_ship_construction_level", "mil_salaries",
        "merchant_marine_shortage",
    ]]),
    ("Country — budget / economy", [f"{C}/budget/{x}" for x in [
        "money", "credit", "principal", "weekly_income", "weekly_expenses",
        "investment", "investment_pool", "base_wage", "average_productivity",
        "government_cash_reserves_ownership",
        "weekly_investment_pool_change_from_construction",
        "weekly_investment_pool_change_from_investment",
        "country_building_budget/income", "country_building_budget/expense",
    ]] + [f"{C}/budget/country_building_budget/{x}" for x in INC + EXP]),
    ("Country — pop statistics", [f"{C}/pop_statistics/{x}" for x in POP_STATS]
        + [f"{C}/pop_statistics/trend_population"]
        + [f"{C}/pop_radicals_and_loyalists_statistics/{x}" for x in
           ["loyalists_increase", "loyalists_decrease", "radicals_increase", "radicals_decrease"]]),
    ("Country — rankings (world + per-country)", [
        "country_rankings/average_prestige", "country_rankings/highest_prestige",
        "country_rankings/country_rankings/0/rank",
        "country_rankings/country_rankings/0/score",
        "country_rankings/country_rankings/0/prestige",
    ]),
    ("State", [f"{S}/{x}" for x in [
        "arable_land", "infrastructure", "infrastructure_usage", "trade_capacity",
        "trade_capacity_usage", "devastation", "colony_progress", "land",
        "base_pop_bureaucracy_cost",
        "last_week_pop_migration_statistics/weekly_immigration",
        "last_week_pop_migration_statistics/weekly_emigration",
        "pop_migration_statistics/weekly_immigration",
        "pop_migration_statistics/weekly_emigration",
        "state_building_budget/income", "state_building_budget/expense",
        "trade/goods/0/value",  # goods traded value (filter by good)
    ]] + [f"{S}/pop_statistics/{x}" for x in POP_STATS + ["wage"]]
        + [f"{S}/state_building_budget/{x}" for x in INC + EXP]),
    ("Building (filter by building type; roll up ViaState)", [f"{B}/{x}" for x in [
        "levels", "staffing", "hiring_rate", "salary_rate", "profit_after_reserves",
        "profit_after_investments", "income_taxes", "government_dividends",
        "cash_reserves", "throughput", "goods_cost", "goods_sales", "dividends",
        "dividends_taxes", "trade_revenue", "tolls", "ownership_income",
        "subventions", "tariffs", "balance_subsidies", "government_reinvestment",
        "produced_supply", "slave_upkeep", "other_building_dividends", "assets",
        "input_goods_shortage",
        "input_goods/goods/0/value", "output_goods/goods/0/value",  # per-good (filter)
    ]]),
    ("Pops (aggregate; filter by pop type / culture / religion)", [
        f"pops/database/<pop_id>/{x}" for x in [
            "workforce", "dependents", "wealth", "num_literate", "political_strength",
            "job_satisfaction", "weekly_budget", "previous_quality_of_life",
            "loyalists_and_radicals", "food_security/value",
        ]]),
    ("Interest groups", [f"interest_groups/database/<interest_group_id>/{x}" for x in [
        "political_strength", "radicals_political_strength",
        "loyalists_political_strength", "clout", "approval",
    ]]),
    ("Companies", ["companies/database/<company_id>/prosperity"]),
    ("Power blocs", [f"power_bloc_manager/database/<power_bloc_id>/{x}"
                     for x in ["cohesion", "mandate_progress"]]),
    ("Political movements", ["political_movement_manager/database/<political_movement_id>/radicalism"]),
    ("Cultures", [f"cultures/database/<culture_id>/{x}"
                  for x in ["current_fervor", "casualties_from_wars"]]),
    ("Cultural communities", ["cultural_communities/database/<cultural_community_id>/acceptance_delta"]),
    ("Institutions (filter by institution)", [
        f"institutions/database/<institution_id>/{x}" for x in ["investment", "growth"]]),
    ("Technology", ["technology/database/<technology_id>/acquired_technologies"]),
    ("Diplomacy — relations", [f"relations/database/<relation_id>/{x}"
                               for x in ["relations", "tension", "hostility"]]),
    ("Diplomacy — plays", [f"diplomatic_plays/database/<diplomatic_play_id>/{x}" for x in [
        "escalation", "country_records/0/materiel_cost_of_war",
        "country_records/0/wage_cost_of_war",
    ]]),
    ("Civil wars", [f"civil_war/database/<civil_war_id>/{x}"
                    for x in ["progress", "conscription_rate"]]),
    ("Elections", [f"election_manager/database/<election_id>/{x}" for x in [
        "electoral_confidence", "votes/0/raw_votes", "votes/0/raw_num_voters",
        "votes/0/momentum",
    ]]),
    ("Wars", [f"war_manager/database/<war_id>/{x}" for x in [
        "days_since_exhaustion", "war_participants/0/war_support",
        "war_participants/0/initial_war_support",
    ]]),
    ("Battles (discrete events)", [f"battle_manager/database/<battle_id>/{x}" for x in [
        "attacker_start_battalions", "defender_start_battalions",
        "attacker_ending_battalions", "defender_ending_battalions",
        "attacker_starting_manpower", "defender_starting_manpower",
        "attacker_ending_manpower", "defender_ending_manpower",
        "attacker_starting_morale", "defender_starting_morale",
        "initial_power_ratio", "num_captured_provinces",
    ]]),
    ("Military formations", [f"military_formation_manager/database/<military_formation_id>/{x}"
                            for x in ["organization", "supply", "demobilization_value"]]),
    ("Famine", [f"famine_manager/database/<famine_id>/{x}"
                for x in ["num_births", "num_deaths"]]),
    ("Harvest conditions", ["harvest_condition_manager/database/<harvest_condition_id>/province_sets/0/intensity"]),
    ("Market — goods prices (world; filter by good)", ["market_manager/world_market/price_trend"]),
    ("World counters", [f"counters/{x}" for x in [
        "num_countries", "wars", "markets", "num_power_blocs",
        "diplomatic_play_participants", "front_provinces", "harvest_conditions",
    ]]),
]


def main() -> None:
    existing = set(SRC.read_text(encoding="utf-8").splitlines())
    out_lines = [
        "# Curated chartable metrics for the graph builder y-axis.",
        "# Derived from the full gamestate field dump; see curate_fields.py for the",
        "# keep rule. Paths use <id> for database collections and /0 for the",
        "# filterable sub-dimension (good / building / pop_type / culture / party).",
        "",
    ]
    missing = []
    kept = 0
    for header, paths in GROUPS:
        out_lines.append(f"# {header}")
        for p in paths:
            if p not in existing:
                missing.append(p)
            out_lines.append(p)
            kept += 1
        out_lines.append("")

    if missing:
        print("WARNING: these keep-paths were NOT found in fields.txt:")
        for m in missing:
            print("  ", m)
    print(f"kept {kept} paths ({len(missing)} missing) out of {len(existing)} source lines")
    SRC.write_text("\n".join(out_lines).rstrip() + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
