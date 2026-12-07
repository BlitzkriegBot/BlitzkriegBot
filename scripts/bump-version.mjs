#!/usr/bin/env node
/**
 * One-command workspace version bump (single source of truth: root Cargo.toml).
 *
 * Usage:
 *   node scripts/bump-version.mjs <new-version>
 *   e.g. node scripts/bump-version.mjs 0.4.6
 *
 * Updates `[workspace.package].version` in root `Cargo.toml`, syncs all local
 * workspace crates (blocks without a `source =` line) across root `Cargo.lock`
 * and every excluded nested workspace's `Cargo.lock`, then verifies with
 * `scripts/version-guard.mjs --manifest-only`.
 */
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const nextVersion = (process.argv[2] ?? '').trim();

if (!/^\d+\.\d+\.\d+(-rc\.\d+)?$/.test(nextVersion)) {
  console.error('Usage: node scripts/bump-version.mjs <major.minor.patch[-rc.N]>');
  process.exit(2);
}

const rootManifestPath = join(ROOT, 'Cargo.toml');
const rootManifest = readFileSync(rootManifestPath, 'utf8');
const wsMatch = rootManifest.match(/^(\[workspace\.package\][\s\S]*?^\s*version\s*=\s*")([^"]+)(")/m);
if (!wsMatch) {
  console.error('ERROR: [workspace.package].version not found in root Cargo.toml');
  process.exit(1);
}
const prevVersion = wsMatch[2];

// Collect all local workspace crate names that inherit version.workspace = true.
const members = [
  ...rootManifest.matchAll(/^\s*"((?:core|ui|extensions|user_layer)\/[\w\-/]+)",\s*(?:#.*)?$/gm),
].map((m) => m[1]);

const localCrates = new Set();
for (const member of members) {
  const mPath = join(ROOT, member, 'Cargo.toml');
  if (!existsSync(mPath)) continue;
  const text = readFileSync(mPath, 'utf8');
  if (!/^\s*version\.workspace\s*=\s*true\b/m.test(text)) continue;
  const name = text.match(/^\s*name\s*=\s*"([^"]+)"/m)?.[1];
  if (name) localCrates.add(name);
}

// 1. Update root Cargo.toml
const updatedManifest = rootManifest.replace(
  /^(\[workspace\.package\][\s\S]*?^\s*version\s*=\s*")([^"]+)(")/m,
  `$1${nextVersion}$3`,
);
writeFileSync(rootManifestPath, updatedManifest, 'utf8');

// 2. Sync root Cargo.lock + every excluded nested workspace Cargo.lock
const excluded =
  rootManifest
    .match(/^\s*exclude\s*=\s*\[([^\]]*)\]/m)?.[1]
    .match(/"([^"]+)"/g)
    ?.map((s) => s.slice(1, -1)) ?? [];

const lockPaths = [
  join(ROOT, 'Cargo.lock'),
  ...excluded.map((dir) => join(ROOT, dir, 'Cargo.lock')),
].filter((p) => existsSync(p));

for (const lockPath of lockPaths) {
  const raw = readFileSync(lockPath, 'utf8');
  const blocks = raw.split('\n[[package]]\n');
  let count = 0;
  const rebuilt = [blocks[0]];
  for (let i = 1; i < blocks.length; i++) {
    let block = blocks[i];
    const name = block.match(/^name = "([^"]+)"/m)?.[1];
    const hasSource = /^source = /m.test(block);
    if (name && !hasSource && localCrates.has(name)) {
      const next = block.replace(/^version = "[^"]+"/m, `version = "${nextVersion}"`);
      if (next !== block) {
        block = next;
        count++;
      }
    }
    rebuilt.push(block);
  }
  writeFileSync(lockPath, rebuilt.join('\n[[package]]\n'), 'utf8');
  const rel = lockPath.slice(ROOT.length + 1);
  console.log(`  sync ${rel} (${count} crate(s) -> ${nextVersion})`);
}

console.log(`\nBumped workspace version: ${prevVersion} -> ${nextVersion}`);

// 3. Run version-guard --manifest-only immediately so CI mismatches fail fast locally
execFileSync(process.execPath, [join(ROOT, 'scripts', 'version-guard.mjs'), '--manifest-only'], {
  stdio: 'inherit',
});
