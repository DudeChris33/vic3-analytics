# Compare campaigns on single-line charts

**Status**: done
**Date opened**: 2026-07-03
**Opened by**: Chris (via Claude)

## What & Why
For metrics that produce **one line** (Global · single-series metrics like Population,
GDP, Living countries…), add an **opt-in** "Compare campaigns" mode: instead of one
world line for the selected campaign, plot **one line per campaign** so playthroughs can
be compared on the same axes. Off by default; only offered for single-line metrics.

> ⚠️ **Reverses a documented decision.** CLAUDE.md's Dashboard section lists "reintroducing
> multi-campaign overlay" as forbidden-without-flagging (the dashboard was deliberately
> single-campaign). This request re-introduces a **narrow, opt-in** overlay — only for
> `Global · None` (single) metrics, never the multi-series ones. Flagging per the contract;
> CLAUDE.md note to be updated.

## Discovery findings (2026-07-03)
- Single-line metrics are exactly those whose `Metric::series_src()` returns **`"single"`**
  (`Scope::Global` + `Brk::None`), already exposed to the frontend as `m.src` in `/api/metrics`
  (~25 metrics, incl. `g_pop`). Multi-series metrics are untouched.
- The chart query centers on a per-campaign **`rep`** subquery (latest snapshot per bucket,
  `WHERE s.campaign_id = ?`) that `keyed_chart` joins facts to. For comparison the rep must
  instead span the chosen campaigns and **carry `campaign_id`**, with the series key = campaign.
- Both campaigns share the RoE fantasy **calendar** and overlap (c1 1178–1258, c2 1188–1248),
  so aligning lines by **calendar-date bucket** (the existing bucketing) is natural — no new
  time model needed.
- The frontend's right-panel machinery (checkbox multi-select, legend toggle, Top-N, hover
  tooltip, URL-hash `members`) is **generic over series keys** — so "campaigns as members"
  reuses all of it. `campaignsList` is already fetched in `init()`.

## Acceptance Criteria
- [ ] A "Compare campaigns" toggle appears **only** for single-line metrics; off by default.
- [ ] When on, the chart shows one line per **selected** campaign (multi-select in the Series
      panel, all on by default), labeled with campaign names; legend/tooltip/Top-N all work.
- [ ] When off, behavior is exactly as today (one world line for the picked campaign).
- [ ] State is deep-linkable/saveable (URL hash + saved views) and restores correctly.
- [ ] Non-single metrics are unaffected; `cargo build --release` clean; live-verified.

## Plan

### Goal
Add an opt-in campaign-overlay path for `Global · None` metrics: a backend
`campaign_compare_chart` (series = campaign) and a frontend toggle that reuses the existing
series machinery by treating campaigns as members.

### What exists
- `src/dashboard.rs`: `api_chart` (builds the per-campaign `rep`, dispatches to
  `keyed_chart`/`cols_chart`), `Metric::series_src()` (`"single"` for Global+None),
  `bucket_expr`, `apply_xform`, `Series` pivot, `placeholders`.
- `dashboard/index.html`: `loadMembers`/`render`/`currentState`/`writeHash`/`readHash`/
  `applyState`, the `m.src === "single"` branch, `campaignsList` (in `init`).

### What changes
- **`src/dashboard.rs`**:
  - New `campaign_compare_chart(conn, metric, bucket, &campaigns)` — rep = `SELECT {bucket} b,
    s.campaign_id cid, MAX(s.snapshot_id) sid FROM snapshots s WHERE s.campaign_id IN (…)
    GROUP BY cid, {bucket}`; select `{expr}` grouped by `(b, cid)`; key = `cid`, label =
    `dim_campaign.name`; pivot + union-of-buckets exactly like `keyed_chart`.
  - `api_chart`: if `compare == "campaigns"` **and** `metric.series_src() == "single"`, parse
    `campaigns=<ids>` (default = all) and use the new fn; else unchanged.
- **`dashboard/index.html`**:
  - Toolbar checkbox `#compareChk` in a `#compareCtl` (shown only when `m.src === "single"`);
    global `compareMode`.
  - `loadMembers`: when single+compare, populate the members list with `campaignsList`
    (key = id, label = name, all checked) and set `memberLabel`; otherwise as today.
  - `render`: when single+compare, fetch `…&compare=campaigns&campaigns=<checked ids>&freq=…`
    (no single `campaign`/`members`/`country`); else as today.
  - `currentState`/`writeHash`/`readHash`/`applyState`: carry a `compare` flag; `members`
    naturally carries the selected campaign ids (reusing the existing field). Restore
    `compareMode` before `loadMembers`.

### Design decisions
- **Calendar-date alignment** (reuse existing buckets); campaigns with differing ranges get
  null-gapped lines. An "elapsed time since start" alignment is deferred (would need a per-
  campaign start-date offset) — noted, not built.
- **Campaigns-as-members** reuses the whole right-panel/legend/Top-N/hover/hash stack instead
  of a parallel UI. The one new backend fn keeps `keyed_chart`'s many branches untouched.
- **Scope guard:** compare only honored for `series_src() == "single"`; any other metric
  ignores the flag (falls through to the normal single-campaign path).

### Edge cases
- 1 campaign selected → 1 line. 0 selected → "Pick at least one campaign." message.
- Growth/Delta xforms → applied per-campaign series (correct).
- Ratio exprs (GDP-per-capita) → computed per `(bucket, campaign)` group (correct).
- A deep-link with `compare=1` opened on a single-campaign DB → one line; harmless.
- Stacked/bar in compare mode is allowed but semantically odd — left to the user (default line).

### Tests needed
- No unit test (dashboard is smoke/live-verified). Live: pick Population, toggle Compare,
  confirm 2 named campaign lines with distinct data; toggle off → single world line; deep-link
  round-trips; a multi-series metric never shows the toggle.

### Docs affected
- `CLAUDE.md`: soften the "no multi-campaign overlay" note to record the opt-in single-line
  exception (`compare=campaigns`).
- `memory.md`: decision.

## Open questions
1. **Alignment:** calendar-date (proposed, reuses bucketing) vs. elapsed-time-since-start? I'll
   build calendar-date unless you prefer elapsed.
2. No reload needed (dashboard-only); frontend change needs rebuild + server restart + hard
   refresh (compiled-in HTML).

## Resolution
**Closed**: 2026-07-03
**Branch**: chris_rust
**Alignment chosen**: calendar-date (user-confirmed).
**Files changed**: `src/dashboard.rs` (`campaign_compare_chart`, `campaign_names`, `all_campaign_ids`;
`api_chart` compare branch), `dashboard/index.html` (`#compareCtl` toggle; `compareMode`/`campaignsList`;
`loadMembers`/`render`/`currentState`/`writeHash`/`readHash`/`applyState`; toggle event), `CLAUDE.md`,
`memory.md`.
**Tests added**: none (dashboard is live-verified).
**Verified**: `cargo build --release` clean. API (curl): 2 campaign series for `g_pop`, calendar-date union
(c1 80/80 buckets, c2 56/80 starting at its 1188 start), default-all when `campaigns` omitted, compare
flag ignored for multi-series metrics. Live (preview browser): toggle appears only for single-line metrics
→ 2 named lines render (2 SVG paths); unchecking a campaign hides it (1 path, no refetch); toggle off →
single "Global" line; deep-link (`compare=1`) restores the 2-campaign view; switching to a multi-series
metric hides the toggle and clears compare mode; no console errors.

**Follow-ups (out of scope):** elapsed-time alignment (turn-N vs turn-N) if calendar comparison proves less
useful; a compare mode for single-country National metrics (blocked on tags differing across campaigns).
