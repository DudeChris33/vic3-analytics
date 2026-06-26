# Dashboard Layer Rebuild (from scratch)

**Status**: done
**Date opened**: 2026-06-24
**Opened by**: Chris (via Claude)

## What & Why
The current dashboard is clunky and treats non-country metrics as second-class:
a "series" is always `(campaign, country tag)`, so world/market/pop-type/building/
culture data is shoehorned in as a flat "World" line or a single-value filter pick.
Rebuild both `dashboard.rs` and `dashboard/index.html` from scratch around one
abstraction — a per-metric **breakdown dimension** — so country and non-country
metrics are charted identically. Keep it simple: line chart only.

## Acceptance Criteria
- [ ] `dashboard.rs` rewritten: `Dim` enum (World/Country/PopType/BuildingType/
      Goods/Culture) + slim `Metric { id, label, group, dim, table, expr }` catalog.
- [ ] Endpoints: `/api/metrics` (catalog, single source of truth), `/api/members`
      (selectable members for a dim, campaign-scoped), `/api/campaigns`,
      `/api/chart` → `{ dates, series:[{key,label,values}] }`.
- [ ] Whitelist invariant kept: column/expr text only from the catalog; request
      input is bound, never interpolated.
- [ ] `index.html` rewritten: campaign dropdown (single-select), metric dropdown
      built from `/api/metrics`, member multi-select repopulated from `/api/members`
      on metric change, frequency, Render → one SVG line chart + legend. No stat
      cards, no multi-campaign overlay, no extra chart types.
- [ ] Catalog ships a representative set across ALL six dimensions.
- [ ] Smoke loop clean: `cargo build --release` (no warnings) → `dashboard` serves
      → each dimension renders live.
- [ ] `CLAUDE.md` Dashboard convention block + `memory.md` updated.

## Design Notes
- Series model = generalized breakdown dimension (approved). Each metric has ONE
  dim; series are the selected members of that dim. World = single line.
- Deferred (approved): per-country pop/building rollups — v1 aggregates pop/
  building metrics world-wide by pop_type/building_type, so NO `ViaState` join.
- Single-campaign scope (multi-campaign overlay dropped): a `campaign` param,
  default = MIN(campaign_id).
- Data layer (schema/db/extract) untouched — presentation rebuild only.

## Resolution
**Closed**: 2026-06-24
**Branch**: chris_rust
**Files changed**: `src/dashboard.rs` (full rewrite — `Dim` enum + `catalog()`),
`dashboard/index.html` (full rewrite — line-only graph builder), `CLAUDE.md`
(Dashboard convention block + State→Country ViaState note), `memory.md` (Current Focus).
**Tests added**: none (no suite). Verified via smoke loop: `cargo build --release` clean
(no warnings); `dashboard 8799` serves; live preview eval confirmed country/goods/world
dims render with correct series counts, friendly labels, and no console errors; curl
confirmed every dim + edge cases (empty members → empty series, bad metric → error).
