#!/usr/bin/env node
/**
 * Market-Agnostic Core static gate.
 *
 * Verifies two architectural invariants from the homepage product contract:
 * 1. `core/blitzkrieg_core/Cargo.toml` links ZERO concrete market-venue
 *    extension crates (polymarket, kalshi, predictfun, polysimulator, binance).
 * 2. Core fee/simulation modules (`capacity_sim.rs`, `exit_fees.rs`) contain
 *    ZERO venue-specific function symbols or brand source strings.
 */

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const ROOT = path.resolve(__dirname, '..');

const errors = [];

// 1. Check Cargo.toml for concrete market extension dependencies.
const cargoPath = path.join(ROOT, 'core', 'blitzkrieg_core', 'Cargo.toml');
const cargoText = fs.readFileSync(cargoPath, 'utf8');
const forbiddenDeps = [
  'extensions/polymarket',
  'extensions/kalshi',
  'extensions/predictfun',
  'extensions/polysimulator',
  'extensions/binance',
  'blitzkrieg-polymarket',
  'blitzkrieg-kalshi',
  'blitzkrieg-predictfun',
  'blitzkrieg-polysimulator',
  'blitzkrieg-binance',
];
for (const dep of forbiddenDeps) {
  if (cargoText.includes(dep)) {
    errors.push(`core/blitzkrieg_core/Cargo.toml must not depend on concrete venue crate: ${dep}`);
  }
}

// 2. Check fee/capacity simulation modules for venue-specific symbols/brands.
const feeFiles = [
  {
    rel: 'core/blitzkrieg_core/src/capacity_sim.rs',
    patterns: [/\bpolymarket_taker_fee_rate\b/, /\bpolymarket_fee_usd\b/, /\bkalshi_/, /\bbinance_/],
  },
  {
    rel: 'core/blitzkrieg_core/src/exit_fees.rs',
    patterns: [/"Polymarket docs,/],
  },
];

for (const check of feeFiles) {
  const fullPath = path.join(ROOT, check.rel);
  const text = fs.readFileSync(fullPath, 'utf8');
  const lines = text.split('\n');
  lines.forEach((line, idx) => {
    for (const rx of check.patterns) {
      if (rx.test(line)) {
        errors.push(`${check.rel}:${idx + 1} matched forbidden venue-specific pattern ${rx}`);
      }
    }
  });
}

if (errors.length > 0) {
  console.error('FAIL: core-agnostic-gate violations detected:');
  for (const err of errors) {
    console.error(`  - ${err}`);
  }
  process.exit(1);
}

console.log(
  'PASS: core-agnostic-gate — zero concrete market-venue deps in blitzkrieg-core Cargo.toml and zero venue fee symbol leaks.'
);
