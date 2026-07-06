# Game-file reference data (`gamedata` subcommand)

**Status**: done
**Date opened**: 2026-07-03
**Opened by**: Chris (via Claude)

## What & Why
The ETL reads only the binary save, so every entity is a raw code or numeric index:
goods show as `#<id>`, and country/building/culture/law/IG/company/pop-type codes are
un-localized. Victoria 3's human names and static definitions live in the **game & mod
files**, not the save (confirmed in memory: goods names "not fixable from saves").

Add a **`gamedata`** subcommand (the `popstrata` pattern) that parses the mod + base-game
files into campaign-scoped reference tables, so the dashboard can label every chart with
real names and the `dim_goods` index gap is closed. Run **before `load`** so any field that
must be *derived* from game data (today: the goods index→name map) has its reference ready.

Paths (this machine):
- RoE mod: `C:\Program Files (x86)\Steam\steamapps\workshop\content\529340\3279217222`
- Base game: `C:\Program Files (x86)\Steam\steamapps\common\Victoria 3\game`

## Discovery findings (validated against the actual files, 2026-07-03)
- **Goods index = load order. CONFIRMED.** Base `common/goods/00_goods.txt` defines **53**
  goods in file order; mod `common/goods/roe_goods.txt` uses `REPLACE:aeroplanes/opium/services`
  (in-place, keep base index) and appends **15 new** goods. 53 + 15 = **68 = the save's
  `price_trend` channel indices 0–67**. So `goods_id` = first-seen order across (base file,
  then mod file), and the parser **must honor `REPLACE:`** (replace in place, do not allocate
  a new index).
- **Localization is simple line format, not real YAML.** `localization/<lang>/*_l_english.yml`:
  a `l_english:` header then ` key:N "Text"` (the `:N` version number is optional). A ~15-line
  hand parser handles it; mod loc + the `localization/replace/` folder override base. No YAML dep.
- **Structure.** Base and mod both have parallel `common/<entity>/` trees and `localization/`.
  For most entities we only need **code → display name** (from loc). Only **goods** needs the
  def-file load-order parse (for the index). A few static attrs (goods `category`/`cost`) are
  shallow `key = { … }` reads if we later want them.
- **Existing dims/facts.** `dim_goods(goods_id PK, code)` exists but is **empty**.
  `dim_country(country_id,tag,name)` / `dim_building_type(code,category)` / `dim_culture(culture_id,code)`
  exist. Laws/IGs/companies/pop-types/institutions/budget-items are stored as **raw TEXT codes**
  in their fact tables (no dim table) → they localize via a general code→name lookup, not a dim.

## Acceptance Criteria
- [ ] `gamedata <campaign_id> <mod_dir> <base_dir>` populates reference tables for that campaign
      without a save reload (reference data only, `popstrata`-style).
- [ ] `dim_goods` is filled campaign-scoped with `goods_id` (0..67) → code, matching the save's
      channel indices, `REPLACE:` honored. Verified: index 0 = `ammunition`, count = 68.
- [ ] A `dim_loc(campaign_id, key, name)` table holds localized names for goods, country tags,
      buildings, cultures, laws, interest groups, companies, pop types, government types (and any
      other code shown on an existing chart).
- [ ] Dashboard shows real names wherever it currently shows a raw code / `#<id>`:
      goods series, country/building/culture labels, law/IG/company/pop-type members.
- [ ] Loc name missing → falls back to the raw code (never a blank label).
- [ ] `cargo build --release` clean; smoke: `gamedata … ` then `sql` spot-checks pass.

## Plan

### Goal
One `gamedata` subcommand parses mod+base loc and goods-order into campaign-scoped reference
tables so every existing chart is localized and `dim_goods` is populated — no save reload.

### What exists
- `src/main.rs` — subcommand dispatch; `populate_pop_strata` (the "aux command → dim table"
  precedent). Add module + subcommand here (rule #1).
- `src/db.rs` — single-writer, dim caches, `MIGRATIONS` list for additive columns.
- `schema/schema.sql` — `dim_goods` (empty), other dims, fact tables with TEXT codes.
- `src/dashboard.rs` — `Dim`/`Brk` own their label SQL; `members_sql` builds goods label as
  `'goods #' || f.goods_id`; series labels come from `key_expr`/members.
- `src/nav.rs` — binary-save parsing ONLY; game-file (text/YAML) parsing does **not** go here.

### What changes
- **New `src/gamefiles.rs`** (declared `mod gamefiles;` in `main.rs`): pure parsers —
  (a) `parse_localization(dirs) -> HashMap<String,String>` (line parser, mod overrides base);
  (b) `parse_goods_order(base_file, mod_files) -> Vec<(index, code, category, cost)>`
  (brace-depth scanner honoring `REPLACE:`). No `nav.rs`, no new crate deps.
- **`schema/schema.sql`**: add `dim_loc(campaign_id, key, name, PRIMARY KEY(campaign_id,key))`.
  Re-scope `dim_goods` to `(campaign_id, goods_id)` PK + add `name`, `category` cols.
- **`src/db.rs`**: `Db::write_gamedata(campaign_id, goods, loc)` — one txn, `INSERT OR REPLACE`
  into `dim_goods`/`dim_loc` (upsert; re-runnable). No writes to fact/snapshot tables.
- **`src/main.rs`**: `"gamedata"` arm → parse via `gamefiles`, resolve campaign, call
  `write_gamedata`. Args: `<campaign_id> <mod_dir> <base_dir>`.
- **`src/dashboard.rs`**: LEFT JOIN `dim_loc` (campaign-bound) wherever a raw code/index is
  shown — goods `members_sql` + `key_expr`, and country/building/culture/law/IG/company/pop-type
  labels. `COALESCE(loc.name, <code>)` fallback.

### Design decisions
- **Campaign-scoped, keyed by explicit `campaign_id` arg.** RoE is present in both campaigns but
  campaign 2 layers extra mods → goods **load order can differ**, so index→code MUST be per
  campaign. `gamedata` reads mod *dirs* (not a save with a `playthrough_id`), so the user passes
  `campaign_id` explicitly (find it via `query`/`sql`). Loc is scoped too for consistency/safety.
- **One general `dim_loc` lookup** instead of a `name` column on every dim: most localizable
  entities (laws, IGs, companies, pop types) have **no dim table** — they're TEXT codes in facts.
  A single code→name table covers all of them uniformly and keeps the dashboard change to a JOIN.
- **Load order base→mod, `REPLACE:` honored** — required for the 68-index alignment.
- **No save reload.** Reference tables are independent of snapshots (like `popstrata`); only a
  one-time `DROP TABLE dim_goods` is needed on the existing DB because it's re-scoped (the table
  is currently empty, and facts store the raw `goods_id`, so nothing is lost).
- **Parsing lives in `gamefiles.rs`, not `nav.rs`** — nav.rs is binary-save-only (rule #2).

### Edge cases
- `REPLACE:` mishandled → every goods index after the first replace is off by N. (Test guards this.)
- BOM / blank lines / comments / escaped quotes in loc files.
- Loc key present for a code not in this save (harmless) / code in save with no loc (fallback to code).
- Mod that adds goods beyond RoE in campaign 2 → count ≠ 68; the per-campaign scan handles it,
  but campaign 2's exact mod set / paths are not yet provided (see open questions).
- Re-running `gamedata` for a campaign must be idempotent (upsert).

### Tests needed (first tests in the repo)
- `#[cfg(test)]` in `gamefiles.rs`: loc parser (version/no-version, comment, override precedence);
  goods-order parser (base 53 → +15 mod = 68; `REPLACE:` keeps index; index 0 = `ammunition`).
- Smoke: `gamedata <cid> <mod> <base>` then `sql "SELECT code FROM dim_goods WHERE goods_id=0"`
  → `ammunition`; `SELECT COUNT(*) FROM dim_goods` → 68; a few `dim_loc` names; dashboard spot-check.

### Docs affected
- `CLAUDE.md`: new `gamedata` subcommand + `gamefiles.rs` module + pipeline order
  (`gamedata` → `load` → `popstrata` → `dashboard`); note game-file parsing is NOT via `nav.rs`.
- `memory.md`: decision + resolve the `dim_goods` `#<id>` / "goods names not fixable from saves"
  Watch-List item.

## Open questions — RESOLVED
1. **Campaign binding** → moot. User confirmed both campaigns are RoE-only for categorization, so the
   reference data is identical across campaigns → tables are **GLOBAL**, no `campaign_id` needed. Final CLI:
   `gamedata <mod_dir> <base_dir>`. This also made the whole change purely additive (no `dim_goods` PK
   reshape, no fresh DB).
2. **Phase scope** → Phase 1 (localization + `dim_goods`) shipped. No existing chart/field needed a
   game-file-*derived* value beyond goods labels, so static attrs (goods cost is captured but unused;
   building/PM attrs) stay Phase 2, to be scoped if a specific field ever needs them.
3. **Campaign 2's mods** → user: total conversions are the only mods that matter; treat both campaigns as
   RoE-only. Verified: both campaigns' `fact_market_price.goods_id` stay within 0–67, confirming both saves
   are RoE-only-indexed, so the global table is correct for both.

## Resolution
**Closed**: 2026-07-03
**Branch**: chris_rust
**Files changed**: `src/gamefiles.rs` (new — text-file parsers + tests), `src/main.rs` (`gamedata`
subcommand + `mod gamefiles`), `src/db.rs` (`write_gamedata`; `dim_goods` name/category MIGRATIONS),
`schema/schema.sql` (`dim_loc`), `src/dashboard.rs` (`labels_for`/`loc_names`/`goods_names`/`company_names`;
localized rail + legend), `CLAUDE.md`, `memory.md`.
**Tests added**: `gamefiles.rs` `#[cfg(test)]` — loc-line variants; goods index-order + `REPLACE:` slot
keeping; comment/nested tolerance (first unit tests in the repo).
**Verified**: `cargo build --release` clean (no warnings); `cargo test` green; `gamedata` on real files →
68 goods (0=ammunition), 134078 loc entries; `sql` + live dashboard show localized goods/countries in rail
and legend; both campaigns' goods indices ≤67.
