#!/usr/bin/env node
/**
 * Static guardrail: Trading kernel subsystems MUST remain mode-agnostic.
 *
 * `Mode::Live`, `Mode::Dry`, `Mode::ReadOnly`, `.settles_locally()`,
 * `.readonly()`, `.may_trade()`, `dry_seed_balance`, and `dry_redeem_*` are
 * only permitted at the composition boundary (boot, RPC/query, backtest
 * harness, policy builder). Kernel subsystems read zero-cost `Copy`
 * `KernelPolicies` composed once at boot.
 */
import fs from "node:fs";
import path from "node:path";

const ROOT = process.cwd();
const SRC_ROOT = path.join(ROOT, "core/blitzkrieg_core/src");

// Kernel directories that MUST contain zero mode branches.
const KERNEL_DIRS = [
  "ome",
  "risk",
  "ledger",
  "position",
  "exit_policy",
  "spot_panic",
  "engine",
  "reconcile",
  "service/risk_admission",
  "service/settlement_orders",
  "service/engine_cycle",
  "service/accounts",
];

// Individual kernel files in `service/` that must also be mode-agnostic.
const KERNEL_FILES = [
  "service/trading_reset.rs",
];

const BANNED_PATTERNS = [
  { name: "Mode::Live", re: /\bMode::Live\b/ },
  { name: "Mode::Dry", re: /\bMode::Dry\b/ },
  { name: "Mode::ReadOnly", re: /\bMode::ReadOnly\b/ },
  { name: "settles_locally()", re: /\.settles_locally\s*\(/ },
  { name: "mode.readonly()", re: /\.mode\.readonly\s*\(/ },
  { name: "mode.may_trade()", re: /\.mode\.may_trade\s*\(/ },
  { name: "dry_seed_balance", re: /\bdry_seed_balance\b/ },
  { name: "dry_redeem_fail", re: /\bdry_redeem_fail\b/ },
  { name: "dry_redeem_manual", re: /\bdry_redeem_manual\b/ },
];

function walkRsFiles(dir) {
  const out = [];
  if (!fs.existsSync(dir)) return out;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...walkRsFiles(full));
    } else if (entry.isFile() && entry.name.endsWith(".rs")) {
      // Skip dedicated unit test files.
      if (
        entry.name === "tests.rs" ||
        entry.name.startsWith("tests_") ||
        entry.name.endsWith("_tests.rs")
      ) {
        continue;
      }
      out.push(full);
    }
  }
  return out;
}

function stripTestModuleAndComments(source) {
  const lines = source.split("\n");
  const kept = [];
  let inCfgTest = false;
  for (let i = 0; i < lines.length; i++) {
    const raw = lines[i];
    const trimmed = raw.trim();
    if (trimmed.startsWith("#[cfg(test)]")) {
      inCfgTest = true;
    }
    if (inCfgTest) {
      kept.push("");
      continue;
    }
    if (trimmed.startsWith("//")) {
      kept.push("");
      continue;
    }
    // Strip trailing inline line comment (simple heuristic, good enough for Rust code)
    const commentIdx = raw.indexOf("//");
    kept.push(commentIdx >= 0 ? raw.slice(0, commentIdx) : raw);
  }
  return kept;
}

const files = new Set();
for (const rel of KERNEL_DIRS) {
  for (const f of walkRsFiles(path.join(SRC_ROOT, rel))) {
    files.add(f);
  }
}
for (const rel of KERNEL_FILES) {
  const full = path.join(SRC_ROOT, rel);
  if (fs.existsSync(full)) files.add(full);
}

const violations = [];
for (const file of [...files].sort()) {
  const src = fs.readFileSync(file, "utf8");
  const lines = stripTestModuleAndComments(src);
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (!line) continue;
    for (const pat of BANNED_PATTERNS) {
      if (pat.re.test(line)) {
        violations.push({
          file: path.relative(ROOT, file),
          line: i + 1,
          pattern: pat.name,
          code: line.trim(),
        });
      }
    }
  }
}

if (violations.length > 0) {
  console.error(
    `mode-decouple-check FAILED: found ${violations.length} mode-coupled kernel branch(es):`
  );
  for (const v of violations) {
    console.error(`  ${v.file}:${v.line} [${v.pattern}] ${v.code}`);
  }
  process.exit(1);
}

console.log(
  `mode-decouple-check OK: scanned ${files.size} kernel files — 0 mode branches.`
);
