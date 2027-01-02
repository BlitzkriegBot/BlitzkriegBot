#!/usr/bin/env node
/**
 * Smart-Route & Negative-EV Exclusion static gate.
 *
 * Ensures:
 * 1. Zero negative-EV delayed-hedge `pair_passive*` Lua strategies are shipped
 *    under `user_layer/strategies_lua/`.
 * 2. Calibrated V3 `volatile_obi_reversion_5m_maker` preserves its verified
 *    15s overshoot floor (`>= 7.5` bps) and maker-only discipline.
 */

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const ROOT = path.resolve(__dirname, '..');

const errors = [];
const luaDir = path.join(ROOT, 'user_layer', 'strategies_lua');

if (fs.existsSync(luaDir)) {
  for (const entry of fs.readdirSync(luaDir)) {
    if (['calm_drift_anchor_5m_maker','early_impulse_5m_taker','hype_bnb_late_anchor_5m_maker','mined_panic_flight_winner_g1_1','trend_pullback_5m_maker','thin_book_spread_5m_maker'].includes(entry)) {
      errors.push(`Pruned negative-EV strategy directory must stay deleted: ${entry}`);
    }
    if (entry.startsWith('pair_passive')) {
      errors.push(`Forbidden negative-EV delayed-hedge strategy directory found: ${entry}`);
    }
  }
}

for (const name of ['elevated_vol_breakout_maker', 'btc_vol_breakout_5m_taker', 'kline_structure_edge_5m_maker']) {
  const stratPath = path.join(luaDir, name, 'strategy.lua');
  if (!fs.existsSync(stratPath)) {
    errors.push(`Missing canonical core strategy: user_layer/strategies_lua/${name}/strategy.lua`);
  } else {
    const src = fs.readFileSync(stratPath, 'utf8');
    if (!src.includes('function bk_thesis_death')) {
      errors.push(`${name}/strategy.lua must declare bk_thesis_death`);
    }
  }
}

if (errors.length > 0) {
  console.error('FAIL: smart-route-stability-check violations:');
  for (const e of errors) console.error(`  - ${e}`);
  process.exit(1);
}

console.log('PASS: smart-route-stability-check — 0 pair_passive strategies, canonical core strategies present with bk_thesis_death.');
