# Dashboard Explorer UI (three-pane redesign)

**Status**: done
**Date opened**: 2026-06-26
**Opened by**: Chris (brainstormed → Option B)

## What & Why
The current dashboard is a single-chart "Graph Builder": metric dropdown + series rail +
manual **Render** button + one SVG line chart, single campaign. Three pains (confirmed):
workflow friction, weak visualization, no persistence/sharing. Audience = other players who
run the binary on **their own localhost** (so links are for personal recall / config-passing,
not a hosted server). Redesign into a three-pane Explorer that fixes all three without adding
frontend deps and without writing to the read-only `analysis.db`.

## Acceptance Criteria
- [ ] **Three-pane layout**: left = searchable, grouped metric catalog (built from `/api/metrics`
      `group`, replacing the dropdown); center = chart canvas; right = series/options + saved views.
- [ ] **Live render**: debounced auto-update on any control change; the Render button is gone.
- [ ] **Type-to-filter** box over the metric catalog (filters by label/group, client-side).
- [ ] **Chart types**: line / stacked-area / bar toggle, all consuming the existing
      `/api/chart` `{dates, series}` payload (no new query). Stacked/bar offered only for
      additive metrics (see Design Notes); disabled with a hint otherwise.
- [ ] **Hover readout**: crosshair + tooltip showing the bucket date and every series' value at
      that x; legend entries toggle series visibility.
- [ ] **Deep-link**: full chart state (metric, members, country, freq, campaign, chart-type)
      encoded in the URL hash; refresh/paste restores the exact view. Missing campaign/country in
      a foreign DB falls back to defaults rather than erroring.
- [ ] **Saved views (sidecar JSON)**: name + save the current state to a server-side JSON file;
      list/load/delete saved views from the right pane. Persists across sessions/browsers on that
      instance. No writes to `analysis.db`.
- [ ] Smoke loop clean: `cargo build --release` (no new warnings) → `dashboard` → verify live
      via preview (all three chart types render, hover works, save→reload→view persists).
- [ ] No external JS/CSS deps; SVG stays hand-rolled.

## Design Notes

### Persistence: sidecar JSON, not the DB
- `serve()` keeps its **read-only** DB connection. Saved views live in a JSON file the server
  reads/writes — derived path: sibling of the db, `analysis.db` → `analysis.db.views.json`
  (so `main.rs` / the `dashboard` subcommand signature need not change; `serve` derives it).
- The `tiny_http` server loop is **single-threaded** (`incoming_requests` is sequential), so
  file read-modify-write needs **no locking**. Corrupt/missing file ⇒ treat as empty list.
- A saved view stores: `{ id, name, metric, members[], country, freq, campaign, chart_type }`.

### Method/body-aware request handling (backend's one real change)
- Today `handle(conn, url)` sees only the URL — enough for GETs. Saved-views needs **POST**
  (create) and **DELETE** (remove). Refactor the `serve` loop to pass `req.method()` and the
  request body into `handle`, and thread the sidecar path in. New routes:
  - `GET  /api/views`            → `{ views: [...] }`
  - `POST /api/views`  (body = view JSON) → appends, returns the saved view with its new `id`
  - `DELETE /api/views?id=`      → removes, returns `{ ok: true }`
- Everything else (`/api/metrics|campaigns|members|chart`, static HTML) is unchanged.

### Stackability flag (so stacked/bar are only offered where they mean something)
- Stacking/­bars make sense only for **additive** quantities (population, GDP, casualties), not
  for rates (literacy %, avg SoL), ratios, or `GrowthPct` transforms. Add a derived
  `stackable: bool` to each `/api/metrics` entry — true when `xform == Flat` **and** the metric
  is a sum/count aggregate (a small classification on the `Metric`, e.g. an explicit field or an
  `expr.starts_with("SUM")/("COUNT")` heuristic; explicit field preferred for honesty).
- Frontend disables the stacked/bar toggle (with a tooltip) when `!stackable`.

### Frontend specifics (all hand-rolled SVG)
- **Stacked area**: per-bucket cumulative sums of series in legend order; nulls treated as 0 for
  the stack (documented in the tooltip, which still shows the raw value/"–").
- **Bar**: grouped bars per bucket for ≤ ~12 buckets/few series; auto-thins x-labels. (Could
  fall back to stacked bars for many series — decide during build; default grouped.)
- **Hover**: a vertical crosshair snapped to the nearest bucket index + an HTML tooltip (not SVG
  text) positioned over the canvas; cheap and crisp.
- **Search rail**: render the `/api/metrics` groups as collapsible sections; the filter box does a
  case-insensitive substring match over label+group and hides non-matches.

### What stays the same
- `catalog()` remains the single source of truth; the rail/toggles are presentation over the
  existing API. No new metrics, no schema change, no new chart query shape.

## Edge cases
- Stacked/bar with a member missing in some buckets (null) → 0 for the stack, raw in tooltip.
- Non-additive metric + someone deep-links `chart_type=stacked` → clamp to line, don't error.
- Foreign-DB deep-link/saved view references a campaign/country that doesn't exist → fall back to
  default campaign / clear country; never 500.
- Sidecar file absent on first save (create) / corrupt (reset to empty, log to stderr).
- Single-series metric (Global·None "World") under bar/stacked → one band/bar, fine.
- Very long campaigns under monthly freq → many buckets; bar mode must thin labels (already a
  concern for line; reuse the same label-thinning).

## Tests needed
No suite exists; verify via the smoke loop + preview:
- `cargo build --release` clean (no new warnings).
- `dashboard` up; preview: line/stacked/bar each render for an additive metric (e.g. Population
  by pop type); stacked/bar disabled for a `GrowthPct` metric.
- Hover tooltip shows correct date + per-series values.
- Save a named view → restart `dashboard` → view still listed and loads identically (proves
  sidecar persistence, not localStorage).
- Deep-link: copy URL hash, open in a fresh tab → identical chart.
- Foreign-DB simulation: hand-edit a saved view's campaign to a bogus id → loads with fallback,
  no error.

## Docs affected
- `CLAUDE.md` Dashboard section: new three-pane UI, chart-type toggle, method/body-aware `handle`,
  the `/api/views` endpoints + sidecar JSON file, the `stackable` flag. Note that the read-only-DB
  rule is preserved (views are file-backed, not DB-backed).
- `memory.md` Current Focus: record the redesign decision + sidecar-not-DB rationale.
- Move this file to `planning/done/` on completion.

## Open questions
1. **Sidecar location** — `analysis.db.views.json` (sibling of the DB, travels with it) vs a fixed
   `dashboard_views.json` in the project root. Recommend the DB-sibling so it's per-DB. OK?
2. **Stackability source** — explicit `stackable` field on each `Metric` (honest, ~57 one-word
   edits) vs an `expr.starts_with("SUM"/"COUNT")` heuristic (zero catalog edits, slightly fuzzy).
   Recommend the heuristic to start, with an explicit override field only if it misclassifies.
3. **Bar mode for many series/buckets** — default grouped bars and just cap/thin, or switch to
   stacked bars past a threshold? Recommend grouped + thin for v1; revisit if it looks bad.
4. **Existing in-progress request** — `planning/requests/wanted_charts.md` is still marked
   in-progress (chart/extraction work). This UI request is independent; confirm we run it in
   parallel (two in-progress files) or that charts work is paused.

## Resolution
**Closed**: 2026-06-26
**Branch**: chris_rust

**Decisions taken** (open questions): Q1 sidecar = `<db>.views.json` (DB-sibling). Q2 `stackable`
= heuristic (`Cols` OR `SUM`/`COUNT` expr without `/`); verified it correctly excludes ratio
metrics (gdp_pc, literacy, sol_poptype, price). Q3 bar = grouped + label-thinning. Q4 ran in
parallel with the still-open `wanted_charts.md`.

**Files changed**:
- `dashboard/index.html` — full rewrite: three-pane Explorer (searchable rail / canvas / series+views),
  line/stacked-area/bar toggle, hover crosshair+tooltip, legend-toggle, live render, URL-hash
  deep-link, saved-views UI.
- `src/dashboard.rs` — `handle()` made method+body-aware; `GET/POST/DELETE /api/views` backed by
  sidecar JSON (`read_views`/`write_views`/`views_post`/`views_delete`); `Metric::stackable()` +
  `stackable` on `/api/metrics`. Server kept single-threaded (see below).
- `CLAUDE.md` Dashboard section + `memory.md` (Current Focus + Watch List) updated.
- `.claude/launch.json` already present (preview config, port 8799).

**Verification**: `cargo build --release` clean, no warnings. Live preview eval (single-threaded
build): 57 metrics / 15 groups, searchable rail, all three chart types render (line 8 stroke paths,
stacked 8 area bands, bar 640 rects), hover tooltip (date + 8 series rows), stackable gating
(ratio metric disables stacked/bar & reverts to line), URL-hash sync, and save→reload→load→delete
view round-trip through the real UI + sidecar file on disk. Sequential API smoke on rebuilt binary
green.

**Out-of-scope detour (reverted)**: Verification surfaced that the `tiny_http` server is
single-threaded and stalls under many simultaneous connections on Windows (12 parallel curl →
0/12). Tried an 8-worker `Arc<Server>` pool; it did not reliably fix it and was beyond this
request, so it was reverted. Logged in `memory.md` Watch List as a known limitation (acceptable for
the single-user-localhost design point).

**Tests added**: none (no suite; verified via smoke loop + live preview per CLAUDE.md).
