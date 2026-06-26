# Dashboard Cross-Campaign Compare (Phase 5)

**Status**: done
**Date opened**: 2026-06-24
**Opened by**: Chris

## What & Why

Multi-campaign ingest now landed ([planning/done/multi_campaign_support.md](../done/multi_campaign_support.md)),
so one `analysis.db` can hold several playthroughs. But the dashboard
(`dashboard.rs` + `dashboard/index.html`) has **no campaign awareness**: every
`/api/*` query spans all campaigns, so with two campaigns it would silently
conflate them (e.g. two different "GBR" GDP series merged). This phase adds a
campaign selector and makes `/api/chart` produce **one series per (campaign,
country)**, so campaigns can be scoped to or overlaid against each other.

## Acceptance Criteria

### API (`src/dashboard.rs`)
- [ ] New `/api/campaigns` → `[{ id, name, mod_version, year_min, year_max, snapshots }]`
      (ordered by `campaign_id`).
- [ ] `/api/chart` accepts `campaigns` (CSV of `campaign_id`s). When present it filters
      `s.campaign_id IN (…)`; when absent it spans all campaigns (so a single-campaign DB
      keeps working with no param). IDs are parsed to integers and **bound**, never inlined.
- [ ] `/api/chart` series identity becomes `(campaign_id, tag)`: each series object gains
      `campaign` (id) and `campaign_name`, keeping `tag`. World metrics → one series per
      campaign (tag = "World"). Buckets stay keyed on `game_date`/`game_year`, so campaigns
      on the same in-game timeline align on the shared `dates` array.
- [ ] `/api/tags` scopes to the selected campaigns: union of tags present at **each selected
      campaign's latest snapshot**, ranked by best GDP, first 12 flagged `top12`. Accepts the
      same `campaigns` param.
- [ ] `/api/summary` reports the campaign count.
- [ ] Scatter (`raw`) metrics also honor the `campaigns` filter.
- [ ] Metric whitelist + bind-only discipline unchanged — no request text reaches SQL except
      via `chart_metric` and bound params.

### Frontend (`dashboard/index.html`)
- [ ] A **Campaigns** picker (checkbox list, like the country picker), populated from
      `/api/campaigns`, all checked by default. Changing it reloads the country picker
      (tags are campaign-scoped) and re-renders.
- [ ] `render()` sends `&campaigns=<ids>`; the country list and chart fetch use it.
- [ ] Series labels/legend: when >1 campaign is selected, label series `"<tag> · <campaign>"`
      (and color per series as today); with one campaign, just `<tag>` (unchanged look).
- [ ] No external JS/CSS dependencies (existing constraint).

## Design Decisions
- **Series key = (campaign, tag).** The unified `{dates, series}` payload already supports
  arbitrary series; we just widen the identity and let buckets (in-game date) align
  campaigns. No new chart-type code needed — line/stacked/stream/scatter all consume series.
- **`campaigns` absent = all campaigns.** Keeps the endpoint backward-compatible and a
  single-campaign DB behaves exactly as before (one campaign → labels collapse to `tag`).
- **Tags are campaign-scoped** because different playthroughs have different countries;
  ranking by GDP at each campaign's *own* latest snapshot avoids a global-snapshot skew.

## Edge Cases
- Single campaign (current DB): no `campaigns` param needed; labels show bare tags; behaves
  as pre-change. This is the only case testable live right now.
- Campaign selected but a chosen tag absent in it → that (campaign, tag) series simply has no
  data and is dropped (existing `any` filter).
- Stacking (stacked_area/stream) across campaigns is mathematically fine (all series stack);
  semantically a compare-overlay is usually `line`, but no special-casing needed.

## Verification (smoke loop; no test suite)
- [ ] `cargo build --release` clean, no new warnings.
- [ ] `dashboard <port>`; `/api/campaigns` returns the one campaign; `/api/chart` for `gdp`
      returns series with `campaign`/`campaign_name` set; `/api/tags` unchanged for one
      campaign; page renders and the Campaigns picker shows "Realms of Exether #1".
- [ ] Simulate two campaigns by `UPDATE`-ing a copy is out of scope; full visual two-campaign
      verification happens when a second real playthrough is ingested (documented).

## Docs Affected
- CLAUDE.md Dashboard convention — note the campaign dimension + `/api/campaigns`.
- `memory.md` — record Phase 5 done.

## Resolution
**Closed**: 2026-06-24
**Branch**: chris_rust
**Files changed**:
- `src/dashboard.rs` — `selected_campaigns`/`campaign_clause` helpers; new `api_campaigns`
  (`/api/campaigns`); `api_summary` reports campaign count; `api_tags` takes params and scopes
  to each selected campaign's latest snapshot (CTE); `api_chart` filters `s.campaign_id IN (…)`
  (bound), joins `dim_campaign`, and emits one series per `(campaign_id, tag)` with
  `campaign`/`campaign_name`; `api_scatter` honors the campaign filter; `/api/campaigns` routed.
- `dashboard/index.html` — Campaigns checklist panel (all checked) in a new `.leftcol`;
  `loadCampaigns`/`loadTags` (country picker reloads on campaign toggle); `render` sends
  `&campaigns=` and labels series `"<tag> · <campaign>"` only when >1 campaign; Campaigns stat card.
- `.claude/launch.json` — preview-server config for the dashboard (dev convenience).
- CLAUDE.md (Dashboard convention) + `memory.md` updated.

**Tests added**: none (no suite). Verified via smoke loop: `cargo build --release` clean (0
warnings); `dashboard 8799` live checks — `/api/summary` `campaigns:1`; `/api/campaigns`
returns the campaign w/ year span; `/api/chart?metric=gdp&tags=DUM&campaigns=1` series carries
`campaign`/`campaign_name`, 80 yearly buckets; no-`campaigns` param spans all; World metric
(`global_wars`) series tagged "World" w/ campaign; `/api/tags?campaigns=1` scoped. Browser
preview eval confirmed the page renders: campaign picker (1), country picker scoped (282, 12
checked), 12 line paths drawn, legend bare tags (single campaign), Campaigns stat = 1.

**Follow-up (out of scope):** full two-campaign *visual* compare (overlaid series + `· campaign`
labels) is exercised only when a second real playthrough is ingested; the code path is in place
and unit-correct (label `multi` flag, `(campaign, tag)` series) but not yet seen with live data.
