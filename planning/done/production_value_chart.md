# Production value by good type (global + national)

**Status**: done
**Date opened**: 2026-07-03
**Opened by**: Chris (via Claude)

## What & Why
A new chart: **production value by good type**, shown both **global** (world total) and
**national** (per selected country), one series per good. Value = each building's output
quantity of a good × that good's **base price**. Lets you see what an economy actually
*produces* (weighted by good importance), split by good — complementing the existing
market-price and building-profit charts.

## Discovery findings (validated on `input_saves/campaign_1/autosave_1/gamestate`, 2026-07-03)
- Each building in `building_manager.database[*]` carries **`output_goods.goods.<idx>.value`**
  = the output **quantity** of goods channel `<idx>` (already the net of all the building's
  active production methods — no PM-definition math needed). Confirmed structure:
  `output_goods = { behavior=… goods = { 51 = { value=16.592 prestige_goods={ 0 0 0 } } … } }`.
  (`prestige_goods` is a scalar **array** → must `skip_container`, not `next_entry`.)
- The building also has scalar `goods_sales` (= output valued at **market** price) — not used
  here since the request specifies **base** price, but it's the natural source if a "market
  value" variant is ever wanted.
- **Base price** = a good's `cost` in `common/goods/*.txt`, which `gamefiles::parse_goods`
  ALREADY parses into `GoodsDef.cost` (Phase 1) — it's just not persisted yet.
- `extract_buildings` already iterates `building_manager.database` and has `state` per building;
  it currently `skip_container`s every object child (including `output_goods`).

## Acceptance Criteria
- [ ] New metrics in the dashboard catalog: `g_production_value_goods` (Global · Goods) and
      `n_production_value_goods` (National · Goods, one country), selectable like other Goods
      breakdowns, series labeled with real good names (via Phase-1 `dim_goods`/`dim_loc`).
- [ ] Values = Σ(output quantity × base price) per good, per rep-snapshot bucket; national rolls
      up per-state output to the country via `fact_state`.
- [ ] `dim_goods.base_price` populated by `gamedata` (from the already-parsed `cost`).
- [ ] `cargo build --release` clean; `cargo test` green; smoke load + `sql` spot-check + live chart.

## Plan

### Goal
Extract per-(state, good) output quantity from `output_goods`, store it, and add global +
national "production value by good" metrics (quantity × base price) to the dashboard.

### What exists
- `src/extract.rs` `extract_buildings` (iterates buildings, has `state`, skips objects) +
  `BuildingAgg`; `SaveData.buildings`. `fact_state(snapshot_id, state_id, country_id)` for the
  per-country rollup. `fact_building` is the existing per-(state, building_type) grain.
- `src/gamefiles.rs` `GoodsDef.cost` (parsed, unused). `src/db.rs` `write_gamedata` (writes
  `dim_goods`), `MIGRATIONS`. `src/dashboard.rs` `catalog()` metrics, `keyed_chart` Goods
  breakdown (`Brk::Goods`, key `f.goods_id`), `dim_goods`/`dim_loc` labeling.

### What changes
- **`src/extract.rs`**: descend `output_goods → goods → <idx>.value` in `extract_buildings`
  (or a focused pass), accumulating a `Vec<StateGoodsOutput{ state_id, goods_id, output }>` on
  `SaveData`. New record struct.
- **`schema/schema.sql`**: `fact_building_output(snapshot_id, state_id, goods_id, output REAL,
  PRIMARY KEY(snapshot_id, state_id, goods_id)) WITHOUT ROWID`.
- **`src/db.rs`**: write the new fact rows in `write_save`; add migration
  `ALTER TABLE dim_goods ADD COLUMN base_price REAL`; store `GoodsDef.cost` in `write_gamedata`.
- **`src/dashboard.rs`**: two `m(...)` catalog lines; teach the `Brk::Goods` branch of
  `keyed_chart` to `JOIN dim_goods g ON g.goods_id = f.goods_id` so the metric `expr` can be
  `SUM(f.output * g.base_price)`. (Harmless to the existing `g_price_goods`, which won't use `g`.)

### Design decisions
- **Store raw quantity, multiply by base price at query time** (via the `dim_goods` join), not
  baked at load — keeps the fact independent of whether `gamedata` ran, and matches the
  "expr is the only source of aggregate SQL" dashboard rule. `base_price` lives on `dim_goods`
  (global, like the rest of Phase 1).
- **Per-(state, goods) grain**, mirroring `fact_building`, so National rolls up through the
  existing `fact_state` join exactly like the other pop/building breakdowns; Global just sums.
- **No production-method modeling** — `output_goods` already nets all active PMs per building,
  so the user's "output of each PM" is captured without parsing PM defs (deferred unless a
  per-PM split is later wanted).
- **Base price, not market price** (per request). `goods_sales` (market-valued) noted as the
  drop-in source for a future "market value" variant.

### Edge cases
- `prestige_goods` scalar array inside each good node → `skip_container` (array-vs-array invariant).
- `behavior=keep_zeros` and zero-value outputs → stored as 0 / harmless.
- A building with no `output_goods` (e.g. unique/great buildings) → contributes nothing.
- Goods index with no `dim_goods.base_price` (gamedata not run, or unmatched) → value NULL;
  chart shows nothing for it (documented, not a crash).
- Duplicate goods idx within one building's `goods` object → last-wins is fine (idx unique there).

### Tests needed
- Discovery already confirmed the shape; add no parser unit test (extraction is smoke-verified).
- Smoke: full reload (see cost), then `sql` — e.g. `SELECT goods_id, SUM(output*base_price)
  FROM fact_building_output f JOIN dim_goods g USING(goods_id) … GROUP BY goods_id` sane; live
  chart renders global + national with named goods.

### Docs affected
- `CLAUDE.md`: note `fact_building_output` + the `output_goods` source; `dim_goods.base_price`.
- `memory.md`: decision + the output_goods discovery (value = quantity; goods_sales = market value).

## Open questions / cost
1. **Full reload required.** A new fact populated from saves means re-running `load` over all
   saves (~16 min per the last full reload; saves are present under `input_saves/campaign_{1,2}`).
   OK to spend that, or stage behind a smaller `load N` sanity pass first? (I'd verify on `load 3`
   before committing to the full reload.)
2. **Value confirmation:** I read `output_goods.goods.<idx>.value` as an output *quantity*
   (× base price = value). If you know it's already a value, the base-price multiply is dropped —
   but the market-vs-base distinction and the goods_sales scalar suggest it's a quantity.
3. **Incidental fix included:** `DEFAULT_SAVE` in `main.rs` pointed at the pre-multi-campaign
   `input_saves/autosave_1/gamestate` (deleted), which broke all discovery subcommands; I
   repointed it to `input_saves/campaign_1/autosave_1/gamestate`. Flagging since it's outside
   the chart itself.

## Resolution
**Closed**: 2026-07-03
**Branch**: chris_rust
**Files changed**: `src/extract.rs` (`StateGoodsOutput`, `SaveData.building_output`, `read_output_goods`,
`extract_buildings` output_goods parse), `schema/schema.sql` (`fact_building_output`), `src/db.rs`
(write fact rows; `dim_goods.base_price` migration; store `cost` in `write_gamedata`), `src/dashboard.rs`
(2 catalog metrics; `dim_goods` join for `Brk::Goods`), `src/main.rs` (`DEFAULT_SAVE` repoint — incidental),
`CLAUDE.md`, `memory.md`.
**Tests added**: none new (extraction is smoke-verified; the `gamefiles.rs` unit tests still pass).
**Verified**: `cargo build --release` clean; `cargo test` green (3 pass). Discovery confirmed
`output_goods.goods.<idx>.value` = quantity. Sanity `load 3` → correct extraction; **full fresh reload**
(1540 loaded, 3 skipped, **2 failed = the pre-existing truncated + dateless observer saves**, ~37 min);
`popstrata` re-run for both campaigns (20/21 pop types). `fact_building_output`: 11.0M rows (c1, 63 goods)
+ 8.1M (c2, 64 goods). Live dashboard: both `g_/n_production_value_goods` metrics in the catalog and
rendering — global c1 shows sensible growth (Iron 400k→3.2M over 80 buckets), national c2 correctly scoped,
goods labeled. Old DB backed up at `analysis.db.pre_prodvalue_bak`.

**Follow-ups (out of scope, noted):** a "market value" variant using `goods_sales` (market price) instead
of base price is a one-metric add; the Goods members list is sourced from `fact_market_price`, so a
production-only good absent from the market wouldn't be individually selectable (none observed).
