# Production-chart variants (value/market-price/quantity × global/national/market)

**Status**: done
**Date opened**: 2026-07-05
**Opened by**: Chris (via Claude)

## What & Why
Add 7 new charts over `fact_building_output`: value at world **market price** and raw
**quantity** (alongside the existing base-price value), for **global**, **national**, and a new
**per-market** scope. Full plan: `~/.claude/plans/alright-in-that-case-bright-rocket.md`.

## Acceptance Criteria
- [ ] 7 new metrics in catalog: `g_production_value_goods_market`, `g_production_qty_goods`,
      `n_production_value_goods_market`, `n_production_qty_goods`, `m_production_value_goods`,
      `m_production_value_goods_market`, `m_production_qty_goods`.
- [ ] New `Scope::Market` charts one selected market (series per good), via a market picker.
- [ ] `fact_country.market_id`/`market_capital_id` extracted; markets labeled by capital name.
- [ ] Market-price value = Σ(output × world price); quantity = Σ(output); base = Σ(output × base_price).
- [ ] `cargo build --release` clean; full reload; live-verified.

See the plan file for the detailed design and verification steps.

## Resolution
**Closed**: 2026-07-06
**Branch**: chris_rust
**Files changed**: `src/extract.rs` (country `market`/`market_capital`), `src/db.rs`
(`fact_country.market_id`/`market_capital_id` migrations + write, capital via `ref_to_id`),
`src/dashboard.rs` (`Scope::Market`, `Metric.join` + `mj()`, `keyed_chart` market branch + appended
join, `market` param, `api_members` market source labeled by largest member, `needs_market`, 7 catalog
metrics), `dashboard/index.html` (market picker mirroring the country picker + title/hash), `CLAUDE.md`,
`memory.md`, `chris_testing/wanted_charts.md`.
**Verified**: build clean (via `vcvars64` — see toolchain note); **full fresh reload 1743 loaded / 0 failed**
(campaign_1 dropped per user since its saves were deleted; now campaign_2_06_28_26 + campaign_3_07_06_26);
`popstrata` per campaign. All 9 production metrics present; API + live: market picker lists 525 markets by
member country, market charts render (58 goods for Varinath), containment national⊆market⊆global holds,
implied prices ≈ base/market. No console errors.
**Gotcha**: a Rust string `\` line-continuation stripped the space → `f.state_idJOIN` SQL syntax error;
fixed by putting a space before the backslash.
**Follow-up (out of scope, noted)**: `market_capital` resolves inconsistently (may be a state id, not a
country ref) — worked around by labeling markets via largest-economy member; revisit if a true capital
label is wanted. Market/national breakdowns are a few seconds on cold cache (3-table join over 1743 saves);
frontend cache makes re-views instant.
