# Per-campaign goods names, derived during load from a config

**Status**: done
**Date opened**: 2026-07-06
**Opened by**: Chris (via Claude)

## What & Why
Goods reference (`dim_goods`, `dim_loc`) is currently **global** — one set from a single
`gamedata <mod> <base>` run. But different campaigns use different mod sets (each save's
`meta_data.mods` lists ~20+ mods; submods like "Economic Imperialism"/"Trade Partners" can
add/reorder goods), so a global table mislabels campaigns whose goods **channel-index order**
differs. The save carries goods **codes** (`traded_goods`) but NOT the index→code order, so the
mapping still needs each campaign's mod files (load order). Make goods **campaign-scoped**,
derived **during `load`** from a config that maps each campaign folder → its mod dir(s).

## Design (chosen mechanism: auto-during-load via config)
- **Config** `gamedata.json` (project root): `{ base_dir, campaigns: { "<folder>": ["<mod dir>", …] } }`.
  Key = top-level `input_saves/` folder (= the campaign, matches `dim_campaign.name`). Value =
  mod dirs in **load order** (goods/loc parsed base_dir first, then each mod).
- **Schema:** `dim_goods` PK → `(campaign_id, goods_id)` (+ code/name/category/base_price);
  `dim_loc` PK → `(campaign_id, key)`. Both campaign-scoped (destructive → fresh reload).
- **Load:** `Db` holds the parsed config; when `write_save` creates a **new campaign**, derive its
  folder from `source_file`, and if the config has it, parse that campaign's goods+loc (via
  `gamefiles`, generalized to a list of roots) and write campaign-scoped `dim_goods`/`dim_loc`
  rows once. No mod parsing in the hot parse loop (once per campaign, on the writer).
- **`gamedata` subcommand** repurposed: read the config and (re)populate scoped goods/loc for
  campaigns already in the DB (resolve folder→campaign_id via `dim_campaign.name`) — updates
  labels without a reload.
- **Dashboard:** thread `campaign` into `goods_names`/`loc_names`/`company_names`/`labels_for`,
  the `Brk::Goods` `dim_goods` join (`g.campaign_id = ?`), and the `market` members query.

## Acceptance Criteria
- [ ] `dim_goods`/`dim_loc` campaign-scoped; each campaign's goods labeled from its own mods.
- [ ] `load` derives goods/loc per campaign from `gamedata.json` as campaigns are ingested.
- [ ] Dashboard labels goods/codes using the **current campaign's** rows; no cross-campaign bleed.
- [ ] `cargo build --release` clean; fresh reload; live-verified per campaign.

## Resolution
**Closed**: 2026-07-06
**Branch**: chris_rust
**Files changed**: `gamedata.json` (new config, gitignored), `.gitignore`, `src/gamefiles.rs`
(roots-list `parse_localization`/`collect_goods_files`; `GamedataConfig` + `parse_reference`),
`src/db.rs` (`gamedata_config` field + `set_gamedata_config`; `write_save` derives goods on new
campaign; `write_campaign_reference`/`insert_reference`; `apply_gamedata_config` replaces global
`write_gamedata`), `src/main.rs` (load reads `gamedata.json`; `gamedata` subcommand = apply-config),
`schema/schema.sql` (`dim_goods`/`dim_loc` PK gains `campaign_id`), `src/dashboard.rs`
(`goods_names`/`loc_names`/`company_names`/`labels_for` + `Brk::Goods` join + market members all
scoped `WHERE campaign_id = ?`; goods join made LEFT so unmatched goods still chart), `CLAUDE.md`,
`memory.md`.
**Verified**: `load 3` sanity (campaign 1 → 68 goods derived during load); **full reload 1740 loaded /
0 failed**; both campaigns have their own scoped 68 goods (all named) + 134k loc each; fact goods stay
≤67 (within dim_goods). API + live: goods labeled per campaign (campaign 1 Luxury Potions price 79.4
vs campaign 2 89.8 — distinct data, correct labels), switching campaign relabels from that campaign's
`dim_goods`, production charts work, no console errors. Old DB at `analysis.db.pre_percampaign_bak`.
**Test-branch staged**: `gamedata.json` has a `campaign_roe_testbranch` entry pointing at the local
`…/mod/realms-of-exether` (distinct from the Steam workshop dir); when that campaign's saves land in
`input_saves/campaign_roe_testbranch/`, `load` derives its goods from the test branch independently.
