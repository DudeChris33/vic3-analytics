# Multi-Campaign Support + Delete-After-Ingest

**Status**: done
**Date opened**: 2026-06-24
**Opened by**: Chris (planning session)

## What & Why

Today `analysis.db` holds exactly one campaign's worth of data and there is no way to
tell campaigns apart — `snapshots.source_file` (e.g. `autosave_137`) is globally `UNIQUE`,
so ingesting a second playthrough would collide on that key (and `ingest_manifest`, keyed
on `source_file` alone, would treat Campaign B's `autosave_1` as "already done" and skip
it). Even forced past those constraints, every query would silently **conflate** campaigns.

The goal is two-fold:
1. **Compare metrics across multiple campaigns** in one DB (e.g. GDP-over-time for "my GBR
   in run A" vs "run B").
2. **Delete a campaign's savegames after a successful ingest** to reclaim disk
   (`input_saves/` is ~182 GB). Once a save is `done` in `ingest_manifest`, the file is no
   longer needed by the pipeline — the manifest, not the file, is the record of ingest.

The enabler is that each save already carries a stable campaign identity: a top-level
`playthrough_id` UUID (confirmed present at `.playthrough_id` on the binary save via the
`find` discovery subcommand, and resolvable — `playthrough_id` is in `tokens.json`). It is
constant across every autosave of one playthrough and unique per playthrough. So campaign
identity is **derived from the save**, never typed by the user.

## Acceptance Criteria

### Extraction (`src/extract.rs`)
- [ ] Capture the top-level `playthrough_id` scalar (a UUID string) into `SaveData`,
      alongside `game_date`/`game_year`. Read it via the existing `nav` primitives at the
      top level — do not hand-roll a token loop.
- [ ] Also capture `meta_data.version` (e.g. `"1.13.8"`) and the `meta_data.mods` list
      (e.g. `"Realms of Exether"`) for campaign self-description. (`save_version` is already
      a `write_save` parameter but is currently passed `None` — populate it from here.)
- [ ] `playthrough_id` must be present and non-empty; a save without one is a `failed`
      ingest (recorded to the manifest, run continues — same as the existing
      `observer_1178_01_01` "no top-level date" failure).

### Schema (`schema/schema.sql`)
- [ ] New `dim_campaign(campaign_id INTEGER PRIMARY KEY, playthrough_id TEXT NOT NULL
      UNIQUE, name TEXT, mod_name TEXT, mod_version TEXT, first_ingested TEXT, ...)`.
      `playthrough_id` is the natural key; `name` is optional/user-editable.
- [ ] `snapshots` gains `campaign_id INTEGER NOT NULL REFERENCES dim_campaign(campaign_id)`.
- [ ] Change snapshot uniqueness from `source_file UNIQUE` to a composite
      `UNIQUE(campaign_id, source_file)`. `content_hash` stays globally `UNIQUE` (true
      content dedupe across everything).
- [ ] Index for per-campaign time scans: `(campaign_id, game_year)` (or campaign_id added
      to the existing `ix_snapshots_year`).
- [ ] No fact-table changes: facts hang off `snapshot_id`, which now carries the campaign.

### Manifest / resume (`schema/schema.sql`, `src/main.rs`, `src/db.rs`)
- [ ] **`source_file` becomes the path relative to `input_saves/`** (e.g.
      `run2/autosave_1` instead of bare `autosave_1`). This keeps the resume key globally
      unique across campaign sub-folders **without needing `campaign_id` at skip time**
      (which is unavailable pre-parse). `ingest_manifest` therefore stays single-keyed on
      `source_file`; it is NOT re-keyed to include `campaign_id`.
- [ ] Discovery in `load` ([main.rs:875](../../src/main.rs)) walks `input_saves/`
      recursively for any directory containing a `gamestate`, and computes each save's
      `name` as its path relative to `input_saves/`.
- [ ] Backward compatible: for the current flat layout, the relative path of
      `input_saves/autosave_1` is still `autosave_1`, so the existing 931 `done` manifest
      rows remain valid and are **not** re-ingested.

### Loading / orchestration (`src/db.rs`, `src/main.rs`)
- [ ] The writer resolves/creates the campaign from `data.playthrough_id` via an in-memory
      `playthrough_id -> campaign_id` cache (same pattern as the `country_ids` /
      `building_type_ids` caches in `Db::open`), inserting a `dim_campaign` row on first
      sight and stamping `mod_name`/`mod_version`/`first_ingested`.
- [ ] On first sight, default `name` to the mod name plus a per-mod counter (e.g.
      `"Realms of Exether #1"`, `"Realms of Exether #2"`) so every campaign has a non-null
      label out of the box; the user can rename later. **[DECIDED 2026-06-24]**
- [ ] `write_save` inserts the resolved `campaign_id` into the `snapshots` row.
- [ ] `load` stays argument-light: **no campaign name argument** — campaigns self-bucket by
      `playthrough_id`. Multiple campaigns may coexist in `input_saves/` (in sub-folders or
      flat) and separate automatically.

### Additive-migration runner (`src/db.rs`) — relaxes CLAUDE.md rule #4
- [ ] After `include_str!(schema.sql)` in `Db::open`, run an idempotent list of
      `ALTER TABLE ... ADD COLUMN` statements, each tolerant of the "duplicate column name"
      error (or gated on `PRAGMA table_info`). New `fact_*` tables continue to use
      `CREATE TABLE IF NOT EXISTS`.
- [ ] This makes **additive** schema growth safe against an existing DB (so new metrics can
      be added to a DB whose campaigns' saves are already deleted — old campaigns simply
      carry NULLs for the new columns). **Destructive** changes (drop/rename/retype a
      column) still require a fresh DB rebuilt from saves — and are the one thing that
      becomes impossible once a campaign's saves are deleted. This tradeoff is accepted.

### Dashboard (`src/dashboard.rs`, `dashboard/index.html`) — separate follow-up
- [ ] (Deferred to Phase 5) Add a campaign selector and key `/api/chart` series by
      `(campaign, tag)` so campaigns can be compared on one chart. Out of scope for the
      first cut; the data-side phases (above) land first and are verified before the UI.

## Design Decisions

- **`playthrough_id` is the single source of truth for campaign identity.** It is intrinsic
  to the save, stable across a playthrough, and unique per playthrough — so identity never
  depends on folder names or user input. `dim_campaign.playthrough_id` is the natural key.
- **`source_file` relative path resolves the resume-vs-campaign-key tension.** Fast-resume
  decides to skip a save by a cheap `stat` (size+mtime) keyed on `source_file`, *before*
  reading/parsing the payload — so it cannot see `playthrough_id` for skipped files. Making
  `source_file` a path relative to `input_saves/` keeps that key unique across campaigns at
  the filesystem level, so the manifest stays single-keyed and the pre-parse skip path is
  unchanged. `campaign_id` lives on `snapshots` (post-parse), where the real identity is.
- **Additive-only migrations** (relaxing rule #4) is the agreed way to keep adding metrics
  after saves are deleted. Chosen over "finalize schema then freeze" and "archive saves
  instead of deleting."
- **Campaign auto-creation in the writer**, mirroring the existing dim caches, keeps all
  DB-mutating logic on the single writer thread (rule #5: single-writer DB).

## Edge Cases

- **Save missing `playthrough_id`** → `failed` manifest row, run continues (no panic).
- **Same playthrough ingested from two different folders** → different `source_file`
  relative paths, so the manifest sees two files; both parse, but identical content
  collapses via the global-`UNIQUE` `content_hash` (confirm `INSERT OR IGNORE`/`REPLACE`
  semantics handle this without aborting the transaction — `write_save` currently does
  `INSERT OR REPLACE INTO snapshots`).
- **Existing 931-row DB**: this schema change adds a `campaign_id` column and a new
  `dim_campaign` table. There are no migrations for the *first* introduction of these, so
  it requires a **one-time fresh `analysis.db` rebuilt from the current saves** (the saves
  still exist). Do this rebuild *before* deleting any saves. After that, additive growth is
  safe. Call this out explicitly to the user.
- **Deleting saves mid-flight**: a deleted `done` save is simply absent from the folder
  walk → neither skipped nor reprocessed → stays `done` forever. Safe by construction.

## Verification (no test suite exists)
Smoke loop per CLAUDE.md:
- [ ] `cargo build --release` — clean, no new warnings.
- [ ] Fresh DB rebuild, then `victoria3-etl load 3` → `victoria3-etl query`.
- [ ] `sql "SELECT campaign_id, playthrough_id, name FROM dim_campaign"` shows the campaign.
- [ ] `sql "SELECT DISTINCT campaign_id FROM snapshots"` — single campaign for the current
      saves; ingest a second playthrough's saves (or a copy under a second folder) and
      confirm two distinct `campaign_id`s with no `source_file` collision.
- [ ] Re-run `load` and confirm all prior saves are `Skipped` (resume intact after the
      relative-path change).

## Docs Affected
- **CLAUDE.md** — rule #4 ("no migrations; column changes need a fresh DB") relaxed to
  "additive migrations (ADD COLUMN / new tables) are applied idempotently in `Db::open`;
  destructive column changes still need a fresh DB." Add a `dim_campaign` / multi-campaign
  note to the Project Map and State→Country-style convention section.
- **memory.md** — record the multi-campaign decision and the additive-migration policy.
- **Layer Conventions** — document the campaign-resolution cache pattern in the writer and
  the `source_file`-relative-path convention.

## Resolved Decisions (2026-06-24)
- **Fresh-DB rebuild approved.** The schema change lands without a bespoke migration for the
  existing 931 rows: wipe `analysis.db` and re-`load` all current saves under the new schema
  (saves are still present). Do this *before* deleting any saves.
- **Campaign name auto-derived.** Default `dim_campaign.name` to the mod name + a per-mod
  counter (e.g. "Realms of Exether #1"); `mod_name`/`mod_version` come from `meta_data`. User
  can rename later.

## Open Questions
- None blocking. Ready to build pending sign-off.

## Resolution
**Closed**: 2026-06-24
**Branch**: chris_rust
**Files changed**:
- `schema/schema.sql` — new `dim_campaign`; `snapshots` gains `campaign_id` (FK) and
  `UNIQUE(campaign_id, source_file)` (was global `source_file UNIQUE`); `source_file` is now
  an `input_saves/`-relative path; `ix_snapshots_year` → `(campaign_id, game_year)`.
- `src/nav.rs` — new `read_string_array` primitive (scalar arrays like `meta_data.mods`).
- `src/extract.rs` — `SaveData` gains `playthrough_id`/`save_version`/`mods`; top-level
  `playthrough_id` captured (required, fail-soft); new `extract_meta` descends `meta_data`
  for `version`/`mods`.
- `src/db.rs` — `campaign_ids` cache (warmed in `open`); `MIGRATIONS` + `apply_migrations`
  additive-migration runner; `write_save` resolves/creates the campaign (auto-name
  `"<last mod> #<n>"`) and stamps `campaign_id` on the snapshot; dropped the redundant
  `save_version` param (now read from `data.save_version`).
- `src/main.rs` — recursive `discover_saves`/`collect_saves` + `save_order`; `load` walks
  `input_saves/` recursively with relative, forward-slashed `source_file`; `write_save` call
  updated.
- `CLAUDE.md` — rule #4 relaxed (additive migrations); Project Map + Loading conventions note
  campaigns/recursive discovery. `memory.md` — decision recorded.

**Tests added**: none (no suite — CLAUDE.md convention). Verified via smoke loop:
`cargo build --release` clean (0 warnings); fresh `load 3` auto-created campaign
"Realms of Exether #1" (mod_version 1.13.8) with all snapshots on `campaign_id 1`; re-run
skipped 3 (resume intact post relative-path change); isolated nested-layout test confirmed
`run2/autosave_7` discovered with forward-slash relative key and deduped to the same campaign
with no resume-key collision; full fresh rebuild = 931 done / 2 failed, 1 campaign, years
1178–1258 (matches pre-change counts). Old DB preserved at `analysis.db.old_schema_bak`.

**Follow-up flagged (out of scope, separate work):**
1. **Phase 5 — dashboard cross-campaign compare**: `/api/chart` series are keyed by country
   `tag` only; comparing campaigns needs a campaign selector and `(campaign, tag)` series keys.
   `dashboard.rs` SQL currently has no `campaign_id` filter, so it implicitly spans all
   campaigns — fine for one campaign, must be addressed before a second is ingested.
2. The auto-name uses the **last** entry of `meta_data.mods` as the primary mod (heuristic:
   total-conversions load last). Revisit if a future save orders mods differently.
