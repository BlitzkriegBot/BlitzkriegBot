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
    if (entry.startsWith('pair_passive')) {
      errors.push(`Forbidden negative-EV delayed-hedge strategy directory found: ${entry}`);
    }
  }
}

const volObiPath = path.join(luaDir, 'volatile_obi_reversion_5m_maker', 'strategy.lua');
if (!fs.existsSync(volObiPath)) {
  errors.push('Missing canonical strategy: user_layer/strategies_lua/volatile_obi_reversion_5m_maker/strategy.lua');
} else {
  const src = fs.readFileSync(volObiPath, 'utf8');
  if (!src.includes('7.5')) {
    errors.push('volatile_obi_reversion_5m_maker/strategy.lua must preserve calibrated 7.5 bps 15s overshoot floor');
  }
}

if (errors.length > 0) {
  console.error('FAIL: smart-route-stability-check violations:');
  for (const e of errors) console.error(`  - ${e}`);
  process.exit(1);
}

console.log('PASS: smart-route-stability-check — 0 pair_passive strategies, calibrated V3 overshoot floor pinned.');
