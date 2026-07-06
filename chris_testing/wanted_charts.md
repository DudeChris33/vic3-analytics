# Wanted Charts — dashboard catalog spec

This file is the **single source of truth for which charts the dashboard should offer**.
The dashboard `catalog()` must contain exactly the buildable charts below — add the ones
listed here, remove anything not listed. All charts are **time series** (x = save date).

---

## How to read this file

Each chart maps onto one dashboard `Metric{ scope, brk, table, expr, xform }`
(see `src/dashboard.rs`). The vocabulary below matches that model:

- **Scope**
  - **Global** — one series aggregated across all countries (SUM or AVG, noted per metric).
    Some globals are not stored natively and must be **derived by summing/averaging all
    countries' values**.
  - **National** — one series per country. By default *all* countries are charted, with
    these filters available: **tag / country**, **country rank**, **rank-within-category
    (top-X at any given time)**. A **global-average overlay line** is an optional toggle.
  - **Market** — like National, but the unit is an **economic market** (a group of countries
    sharing a market, labeled by its capital country). Pick one market; its member states'
    facts roll up via `fact_state → fact_country.market_id`. NOTE: the save stores only a
    single **world** price per good (no per-market local prices), so any "market price"
    valuation uses that world price.

- **Compare campaigns** (dashboard feature, not a separate chart): any single-line metric
  (Global scope, no breakdown) offers an opt-in toggle to plot **one line per campaign**
  instead of one world line — for cross-playthrough comparison, aligned on calendar date.

- **Breakdown** (`brk`) — splits one metric into multiple series. Where a metric lists
  "Breakdowns: …", each named dimension is a separate chart variant:
  - **Culture**, **Religion**, **PopType**, **Strata**,
    **InterestGroupSupport** (series per IG, by pop support fraction),
    **PoliticalMovementSupport** (series per movement, by pop support fraction),
    **Goods**, **EmploymentStatus** (salaried / subsisting / unemployed / government /
    military / laborer).

- **Derivation** (`xform` or post-processing) — a "% growth" / "% change" variant means the
  period-over-period percent change of the base metric (`Xform::GrowthPct`). "per capita"
  = metric ÷ population. "% of total" = metric ÷ total population.

- **Status tag** on each chart:
  - `[ready]` — data is in the DB; dashboard-only work.
  - `[derived]` — computed from `[ready]` data via dashboard math (growth %, per-capita, % of total).
  - `[extract]` — needs new/fixed extraction + a DB reload before it can be built.
    Omit `[extract]` charts from the catalog until their data exists (no broken charts).

---

## 1. Global charts (one series, aggregated over all countries)

### GDP
- `[ready]`   Global GDP (SUM)
- `[derived]` Global GDP — % growth

### GDP per capita
- `[derived]` Global GDP per capita (global GDP ÷ global population)
- `[derived]` Global GDP per capita — % growth

### Literacy rate
- `[ready]`   Global literacy rate (AVG)
- `[derived]` Global literacy rate — % change
- Breakdowns: Culture, Religion, PopType, Strata, InterestGroupSupport

### Standard of Living (SoL)
- `[ready]`   Global average SoL (AVG)
- `[derived]` Global average SoL — % change
- Breakdowns: Culture, Religion, PopType, Strata, InterestGroupSupport

### Population
- `[ready]`   Global population (SUM)
- `[derived]` Global population — % growth
- Breakdowns: Culture, Religion, Strata, InterestGroupSupport, PoliticalMovementSupport

### Technology
- `[ready]`   Average tech count (AVG over countries)
- `[ready]`   Highest tech count (MAX over countries)

### Conflict
- `[ready]`   Active wars (count of in-progress wars per snapshot)
- `[ready]`   Battles
- `[ready]`   Casualties
- Breakdowns (casualties): Culture

### World market  — one series per goods type unless noted
- `[ready]`   Price of each goods type
- `[derived]` Price — % difference from base price, per goods type
- `[extract]` Buy orders, per goods type
- `[extract]` Sell orders, per goods type

### Production  — one series per goods type (over `fact_building_output`)
Production of a good = Σ over all buildings of that good's `output_goods` quantity, valued three ways:
- `[ready]`   Production value by good — **base price** (Σ output × goods base price)
- `[ready]`   Production value by good — **world market price** (Σ output × current market price)
- `[ready]`   Production quantity by good (Σ output; unweighted)

### World counters
- `[ready]`   Number of living countries (`counters/num_countries`)
- `[derived]` Number of living countries — % growth
- `[derived]` Number of living countries — Δ (net formed − annexed per period)
- `[ready]`   Number of power blocs (`counters/num_power_blocs`)
- `[extract]` # countries per country_type / per government type (COUNT; brk: CountryType, Government)
  - ⚠️ NOTE (revisit): likely needs refining once outputs are seen — the right grouping
    (country_type vs government vs both, and which member values matter) is unclear until charted.
- `[extract]` Active diplomatic plays (`counters/diplomatic_play_participants` / active plays)
- `[extract]` Active harvest-condition events (`counters/harvest_conditions`)
- `[extract]` Total constructions in progress (`counters/constructions_progressed` / construction queues)

---

## 2. National charts (one series per country; filters: tag/country, rank, category-rank; optional global-average overlay)

### Scalar indicators (single value per country)
- `[ready]`   Prestige
- `[ready]`   Infamy
- `[ready]`   Legitimacy
- `[extract]` veil_damage — stored as a **country variable**, not a plain key:
  `country_manager.database.<id>.variables.data[*]` where `flag == "veil_damage"`; the
  value is in that entry's adjacent `data {}` block (confirm its exact field by discovery
  on the save before extracting — the discovery subcommands collapse the `data` block).

### Budget
- `[ready]`   Expense
- `[ready]`   Income
- `[ready]`   Base wage
- `[ready]`   Average productivity
- `[ready]`   Money in treasury (debt shown as a negative number)
  - NOTE: this is the canonical "debt" view — a separate principal/debt chart was
    deliberately NOT added; treasury going negative represents debt here.
- `[derived]` Net balance (Income − Expense); also Global SUM
- `[extract]` Income by source — brk: IncomeSource (income_taxes, poll_taxes, dividends_taxes,
    government_share_dividends, tariffs). Extract from `country_building_budget/incomes/<cat>`
    (see potential_charts.txt Appendix Index-decode, not the positional array).
- `[extract]` Expenses by source — brk: ExpenseSource (government_goods/wages, military_goods/wages,
    subsidies, subventions, construction_goods, government_share_losses). Extract from
    `country_building_budget/expenses/<cat>`.
- `[extract]` Budget by BuildingType — gov-goods / wages / subsidies / income-tax / dividends spend
    per building type — brk: BuildingType (from `country_building_budget/{expenses,incomes}/<cat>/values/<building>`).

### GDP
- `[ready]`   National GDP
- `[derived]` National GDP — % growth

### GDP per capita
- `[derived]` National GDP per capita
- `[derived]` National GDP per capita — % growth

### Literacy rate
- `[ready]`   National literacy rate
- `[derived]` National literacy rate — % change
- Breakdowns: Culture, Religion, PopType, Strata, InterestGroupSupport

### Standard of Living (SoL)
- `[ready]`   National average SoL
- `[derived]` National average SoL — % change
- Breakdowns: Culture, Religion, PopType, Strata, InterestGroupSupport

### Population
- `[ready]`   National population
- `[derived]` National population — % growth
- Breakdowns: Strata, PopType, Religion, Culture, EmploymentStatus,
  InterestGroupSupport, PoliticalMovementSupport
- `[derived]` Radicalism — radicals as a negative count, loyalists as a positive count,
  displayed as **% of total population**.
- `[extract]` Net radicalization flow — radicals_increase − radicals_decrease (weekly), per country
  (pop_radicals_and_loyalists_statistics).

### Wealth & welfare (pop_statistics)
- `[extract]` Total wealth — National + Global SUM
- `[derived]` Wealth per capita — total_wealth ÷ population
- `[extract]` Wealth — Breakdowns: Strata, PopType, Culture, Religion, EmploymentStatus,
  InterestGroupSupport, PoliticalMovementSupport (the full pop-breakdown set — match Population's
  dims and add every other breakdown the pop facts support)
- `[derived]` Political participation rate — population_political_participants ÷ population
- `[derived]` Unemployment rate — population_unemployed ÷ workforce
- `[extract]` Slave population (+ % of total) and slave standard of living
- `[extract]` Primary-culture population share and primary-culture standard of living

### Technology
- `[ready]`   Tech count

### Territory
- `[ready]`   Number of states owned — National + Global SUM (via fact_state)

### Companies  — one series per company within the country
- `[extract]` Cumulative profit, per company
- `[extract]` Number of buildings owned, per company

### Production  — one series per goods type (this country's states, via `fact_state`)
- `[ready]`   Production value by good — base price
- `[ready]`   Production value by good — world market price
- `[ready]`   Production quantity by good

---

## 3. Market charts (one series per goods type; pick one economic market, labeled by capital country)

Aggregates the selected market's member states via `fact_state → fact_country.market_id`.
"Market price" valuation uses the single world price (no per-market local price exists in the save).

### Production  — one series per goods type
- `[ready]`   Production value by good — base price
- `[ready]`   Production value by good — world market price
- `[ready]`   Production quantity by good
