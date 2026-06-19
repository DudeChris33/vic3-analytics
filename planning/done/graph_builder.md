# Graph Builder — Replace Dashboard with Interactive Chart Tool

**Status**: done
**Date opened**: 2026-06-18
**Opened by**: Chris (brainstorming session)

## What & Why

Replace the current fixed-panel dashboard (`dashboard/index.html` + `dashboard.rs`)
with a single interactive graph builder. The existing panels (static rankings, military
bar charts, etc.) are useful for a snapshot view but don't support the main use case:
exploring how metrics change over time across countries.

The graph builder lets the user pick chart type, y-axis metric, time frequency, and
countries, then renders the result. All controls are dropdowns; the metric sub-dropdowns
(pop type, religion, IG name, etc.) are populated dynamically from the DB at page load.

## Acceptance Criteria

### API (dashboard.rs)
- [ ] Remove all existing `/api/*` endpoints except `/api/summary` and `/api/tags`
- [ ] Add `/api/filters` — returns lists of distinct values for filterable dimensions
      (pop_types, religions, ig_types, building_types, goods_codes, strait_names)
      so the frontend can populate sub-dropdowns without hardcoding
- [ ] Add `/api/chart` — unified endpoint accepting:
      `metric`, `tags` (comma-separated country tags), `freq` (monthly/yearly/5yearly),
      and optional filter params (`pop_type`, `religion`, `ig_type`, `building_type`, etc.)
      Returns `{ dates: ["YYYY-MM-DD", ...], series: [{ tag: "GBR", values: [f64|null, ...] }, ...] }`
      All series share the same `dates` array (bucketed by `freq`).
- [ ] `/api/chart` routes `metric` through the appropriate SQL query using the
      `country_metric_col` / `military_metric_col` whitelists (extended for new metrics).
      Never interpolate raw query parameters into SQL.
- [ ] Frequency bucketing is done in SQL via `strftime` grouping on `game_date`:
      - monthly: `strftime('%Y-%m', game_date)`
      - yearly:  `strftime('%Y', game_date)`
      - 5-yearly: `CAST(game_year/5 AS INTEGER)*5`
      Aggregate function within each bucket: AVG (for rates/ratios) or MAX (for stocks like GDP)
      — document which is used per metric in a comment.
- [ ] `/api/tags` updated to return all country tags (not just top 12), with a `top12` flag
      so the frontend can pre-select sensibly.

### Frontend (dashboard/index.html)
- [ ] Existing dashboard panels (rankings, military, industrialization, demographics) removed
- [ ] Single graph builder layout:
      - **Controls row**: Chart type | Y-axis | Sub-filter (conditional) | Frequency | [Render button]
      - **Country picker**: scrollable checklist of all country tags, top-12 pre-checked
      - **Chart area**: renders the SVG chart
      - **Legend**: colored tags below chart
- [ ] Chart type dropdown: `line` | `stacked_area` | `stream`
- [ ] Y-axis dropdown groups (using `<optgroup>`):

      Country
        GDP, Population, Literacy, Prestige, Gold reserves, Standard of living,
        State count, Industry ratio, Military strength index

      Military
        Army units, Navy units, Army power, Navy power

      Population  ← shows pop_type sub-dropdown when selected
        Pop size, Literate count, Pop count, Literacy rate

      Interest Groups  ← shows ig_type sub-dropdown when selected
        IG clout, IG political strength, IG approval, IGs in government (count)

      Buildings  ← shows building_type sub-dropdown when selected
        Building levels, Building count

      Markets  ← shows goods_type sub-dropdown when selected
        World goods price

      Straits  ← shows strait_name sub-dropdown when selected
        Toll rate (side 1), Toll rate (side 2)

- [ ] Sub-filter dropdowns are hidden unless a metric that needs them is selected;
      populated from `/api/filters` on page load
- [ ] Frequency dropdown: `Monthly` | `Yearly` | `5-Yearly`
- [ ] Line chart: multi-series, one line per country tag (existing implementation reused/adapted)
- [ ] Stacked area chart: stacks countries bottom-up; each country fills its band
- [ ] Stream chart: symmetrical stacking (Wiggle baseline) around the horizontal center axis;
      country bands flow organically. All three are hand-rolled SVG — no CDN.
- [ ] Country picker order: top-12 by latest GDP first, then alphabetical for the rest
- [ ] Header retains the summary stats bar (snapshots, year range, country count)
- [ ] No external JS/CSS dependencies (same constraint as existing dashboard)

### Metrics in scope for this request (IN DB — no extraction changes needed)
These map to existing `fact_country` or `fact_military` columns and work immediately:
- GDP, Population, Literacy, Prestige, Gold reserves, Standard of living
- State count, Industry ratio, Military strength index
- Army units, Navy units, Army power, Navy power

Pop/building/IG/market/strait metrics require either new extractions (Phase 2) or
are global-only (no per-country breakdown); include them in the Y-axis dropdown but
return an informative error from `/api/chart` if they are not yet extractable per-country.
The `/api/filters` endpoint can still populate their sub-dropdowns from existing fact_pop
and fact_building data for global-aggregate views.

### Out of scope for this request
- New field extraction (pop_statistics block, budget block, state→country map, IG fields,
  company fields, etc.) — tracked separately as Phase 2
- Any schema changes to `fact_country`, `fact_pop`, or `fact_building`
- Per-country breakdown of pop/building metrics (requires Phase 2 state→country extraction)

## Design Notes

### Architecture decision: Option B (full dashboard replacement)
Chosen over tab navigation or extending the existing panel. The fixed panels don't serve
the exploratory use case and were dropped entirely.

### Stacked area vs stream SVG math
Stacked area: for N countries and T time points, compute cumulative sums at each T.
  `y_base[i][t] = sum(values[0..i][t])` — straightforward.
Stream (Wiggle): shift the entire stack so the center of mass sits on the horizontal axis.
  `baseline[t] = -0.5 * sum(values[*][t])` then add each band's cumulative offset.
Both use SVG `<path>` with cubic bezier handles for smooth curves (same approach as the
existing line chart but filling the area between two y-paths).

### Frequency bucketing in SQL
Done server-side so the response payload stays small. The grouping key doubles as the
`dates` array returned to the frontend. AVG is used for intensive variables (literacy,
SoL, ratios); MAX/LAST is used for stock variables (GDP, population) where the last
snapshot in the bucket is most representative.

### Toll rate encoding
Strait toll rates are ordinal strings in the save (`no_tolls`, `low_tolls`, `medium_tolls`,
`high_tolls`). Encode as 0/1/2/3 in the SQL query so they chart as a step function.
These are stored in a new `fact_strait` table (Phase 2), not yet extracted.

### Metric whitelist security
`/api/chart` must route through a match-arm whitelist for the metric name before
constructing any SQL. The existing `country_metric_col` and `military_metric_col`
functions in `dashboard.rs` are the pattern — extend them, never bypass them.

### Y-axis fields reference
Full list of all chartable fields (including Phase 2 candidates) is in:
`fields.txt`

## Resolution
**Closed**: 2026-06-18
**Branch**: chris_rust
**Files changed**:
- `src/dashboard.rs` — replaced `country_metric_col`/`military_metric_col` with a single
  `MetricSpec` whitelist (`chart_metric`); dropped `/api/timeline`, `/api/rankings`,
  `/api/industrialization`, `/api/demographics`, `/api/military`; added `/api/filters` and
  the unified `/api/chart` (SQL freq-bucketing via `bucket_expr`, backend pivot to a shared
  `{dates, series}` payload); `/api/tags` now returns all tags with a `top12` flag.
- `dashboard/index.html` — full rewrite as a graph builder: chart-type / y-axis (grouped
  `<optgroup>`) / conditional sub-filter / frequency controls, scrollable country picker
  (top-12-by-GDP then alphabetical), and three hand-rolled SVG renderers (line, stacked
  area, stream — Wiggle baseline). No external JS/CSS.
**Tests added**: none (no suite). Verified via smoke loop: `cargo build --release` (clean),
`load 3` (216 already loaded), `dashboard 8799` + endpoint checks — `/api/chart` returns
aligned N×T series for all freqs, 5-yearly bucketing correct, Phase-2 metrics return the
informative error, unknown metric errors.

**Follow-up flagged (out of scope, new work):**
1. `fact_country.state_count`, `.industry_ratio`, `.mil_strength` are NULL in every row —
   the extractor never populates these derived columns. The request assumed they were
   chart-ready; they need an extraction fix. Dashboard handles them gracefully ("no data").
2. Phase-2: state→country extraction to unlock per-country pop/building/IG/market/strait
   metrics (currently error out of `/api/chart`).
