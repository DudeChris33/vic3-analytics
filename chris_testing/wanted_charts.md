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

### Technology
- `[ready]`   Tech count

### Companies  — one series per company within the country
- `[extract]` Cumulative profit, per company
- `[extract]` Number of buildings owned, per company
