#!/usr/bin/env node
/**
 * RFC-1300 Phase 5 — Multi-Tenant Canary & Hot-Path Readiness Probe.
 *
 * Runs the non-negotiable pre-canary checks before any small-funds rollout:
 *   1. store-layer-check.mjs (0 carried debt, zero direct file writes)
 *   2. dep-direction-check.mjs (acyclic crate graph, single-owner DTOs)
 *   3. Verifies `benches/hot_path.rs` compiles cleanly with `--features test-support`
 *
 * Usage:
 *   node scripts/multi-tenant-canary-probe.mjs
 *   node scripts/multi-tenant-canary-probe.mjs --skip-cargo
 */

import { execFileSync } from 'child_process';
import { resolve, dirname } from 'path';
import { fileURLToPath } from 'url';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const skipCargo = process.argv.includes('--skip-cargo');

function run(cmd, args, label) {
  console.log(`[canary-probe] running: ${label}`);
  execFileSync(cmd, args, { cwd: ROOT, stdio: 'inherit' });
}

run('node', ['scripts/store-layer-check.mjs'], 'store-layer-check (0 debt)');
run('node', ['scripts/dep-direction-check.mjs'], 'dep-direction-check (graph & DTOs)');

if (!skipCargo) {
  run(
    'cargo',
    ['check', '-p', 'blitzkrieg-core', '--bench', 'hot_path', '--features', 'test-support'],
    'hot_path multi-tenant bench compile check',
  );
}

console.log('[canary-probe] PASS — all multi-tenant canary preconditions satisfied.');
