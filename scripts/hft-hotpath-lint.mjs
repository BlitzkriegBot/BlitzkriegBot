#!/usr/bin/env node
/**
 * HFT hot-path static lint gate.
 *
 * Enforces four mechanical invariants on trading hot paths:
 *   1. No raw `tokio::time::sleep` / `std::thread::sleep` in order-egress
 *      executors or core hot-path service modules unless explicitly marked
 *      with `// hft-allow-sleep:` (for physical rate-limit backoff).
 *   2. Every venue executor that drains `take_pending_orders` must wire
 *      event-driven wakeup (`wait_order_activity` + `tokio::select!`) so
 *      placements never wait on a fixed polling interval.
 *   3. Every trading REST `reqwest::Client::builder()` in `extensions/`
 *      (excluding `net_check.rs` and tests) must explicitly enable
 *      `.tcp_nodelay(true)`.
 *   4. The launcher must not wire synchronous `std::io::stderr` directly
 *      into `tracing_subscriber::fmt()`.
 *
 * Usage:
 *   node scripts/hft-hotpath-lint.mjs
 *   node scripts/hft-hotpath-lint.mjs --self-test
 */

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, "..");

const SLEEP_RE = /\b(?:tokio::time::sleep|std::thread::sleep)\s*\(/;
const ALLOW_SLEEP_RE = /hft-allow-sleep:/;

/** Strip `#[cfg(test)]` tail from a Rust source file. */
function prodSlice(src) {
  const idx = src.indexOf("#[cfg(test)]");
  return idx === -1 ? src : src.slice(0, idx);
}

/** Check rule 1: no unannotated sleep in hot-path files. */
export function checkNoHotpathSleep(relPath, src) {
  const violations = [];
  const lines = prodSlice(src).split("\n");
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const trimmed = line.trim();
    if (trimmed.startsWith("//")) continue;
    if (SLEEP_RE.test(line)) {
      const prev = i > 0 ? lines[i - 1] : "";
      if (!ALLOW_SLEEP_RE.test(line) && !ALLOW_SLEEP_RE.test(prev)) {
        violations.push(`${relPath}:${i + 1}: unannotated sleep on hot path (add // hft-allow-sleep: <reason> only for rate-limit backoff)`);
      }
    }
  }
  return violations;
}

/** Check rule 2: executors draining pending orders must be event-driven. */
export function checkExecutorEventDriven(relPath, src) {
  const prod = prodSlice(src);
  if (!prod.includes("take_pending_orders")) return [];
  const violations = [];
  if (!prod.includes("wait_order_activity") || !prod.includes("tokio::select!")) {
    violations.push(`${relPath}: executor drains take_pending_orders without wait_order_activity + tokio::select!`);
  }
  return violations;
}

/** Check rule 3: trading REST Client::builder() must enable tcp_nodelay(true). */
export function checkTcpNodelay(relPath, src) {
  const prod = prodSlice(src);
  const violations = [];
  const lines = prod.split("\n");
  for (let i = 0; i < lines.length; i++) {
    if (lines[i].includes("reqwest::Client::builder()")) {
      const window = lines.slice(i, Math.min(i + 10, lines.length)).join("\n");
      if (!window.includes("tcp_nodelay(true)")) {
        violations.push(`${relPath}:${i + 1}: reqwest::Client::builder() missing .tcp_nodelay(true)`);
      }
    }
  }
  return violations;
}

/** Check rule 4: launcher must use non-blocking log writer. */
export function checkNonBlockingLogging(relPath, src) {
  const prod = prodSlice(src);
  if (prod.includes(".with_writer(std::io::stderr)")) {
    return [`${relPath}: tracing_subscriber uses synchronous std::io::stderr instead of NonBlockingStderr`];
  }
  return [];
}

function collectHotpathFiles() {
  const sleepFiles = [];
  const executorFiles = [];
  const restClientFiles = [];

  const extDir = path.join(REPO_ROOT, "extensions");
  if (fs.existsSync(extDir)) {
    for (const entry of fs.readdirSync(extDir, { withFileTypes: true })) {
      if (!entry.isDirectory()) continue;
      const srcDir = path.join(extDir, entry.name, "src");
      if (!fs.existsSync(srcDir)) continue;
      for (const name of ["executor.rs", "live.rs"]) {
        const full = path.join(srcDir, name);
        if (fs.existsSync(full)) {
          const rel = path.relative(REPO_ROOT, full);
          sleepFiles.push(rel);
          executorFiles.push(rel);
        }
      }
      for (const name of ["rest.rs", "http.rs", "venue.rs"]) {
        const full = path.join(srcDir, name);
        if (fs.existsSync(full)) {
          restClientFiles.push(path.relative(REPO_ROOT, full));
        }
      }
    }
  }

  for (const rel of [
    "core/blitzkrieg_core/src/market/host.rs",
    "core/blitzkrieg_core/src/service/risk_admission/admission.rs",
    "core/blitzkrieg_core/src/service/risk_admission/exits.rs",
    "core/blitzkrieg_core/src/service/engine_cycle/evaluate.rs",
    "core/blitzkrieg_core/src/engine/evaluate.rs",
  ]) {
    if (fs.existsSync(path.join(REPO_ROOT, rel))) {
      sleepFiles.push(rel);
    }
  }

  return { sleepFiles, executorFiles, restClientFiles };
}

function runSelfTest() {
  const badSleep = checkNoHotpathSleep("a.rs", "fn f() { tokio::time::sleep(d).await; }");
  if (badSleep.length !== 1) throw new Error("self-test failed: expected sleep violation");
  const okSleep = checkNoHotpathSleep(
    "a.rs",
    "fn f() {\n// hft-allow-sleep: rate-limit-backoff\ntokio::time::sleep(d).await;\n}"
  );
  if (okSleep.length !== 0) throw new Error("self-test failed: expected annotated sleep to pass");

  const badExec = checkExecutorEventDriven("e.rs", "loop { tick.tick().await; host.take_pending_orders(\"x\").await; }");
  if (badExec.length !== 1) throw new Error("self-test failed: expected executor polling violation");
  const okExec = checkExecutorEventDriven(
    "e.rs",
    "loop { tokio::select! { _ = tick.tick() => {}, _ = host.wait_order_activity().unwrap() => {} }; host.take_pending_orders(\"x\").await; }"
  );
  if (okExec.length !== 0) throw new Error("self-test failed: expected event-driven executor to pass");

  const badNoDelay = checkTcpNodelay("r.rs", "let c = reqwest::Client::builder().timeout(t).build();");
  if (badNoDelay.length !== 1) throw new Error("self-test failed: expected tcp_nodelay violation");
  const okNoDelay = checkTcpNodelay("r.rs", "let c = reqwest::Client::builder().tcp_nodelay(true).build();");
  if (okNoDelay.length !== 0) throw new Error("self-test failed: expected tcp_nodelay to pass");

  const badLog = checkNonBlockingLogging("m.rs", "tracing_subscriber::fmt().with_writer(std::io::stderr).init();");
  if (badLog.length !== 1) throw new Error("self-test failed: expected sync stderr violation");
  console.log("hft-hotpath-lint: self-test OK");
}

function main() {
  if (process.argv.includes("--self-test")) {
    runSelfTest();
    return;
  }
  const { sleepFiles, executorFiles, restClientFiles } = collectHotpathFiles();
  const violations = [];
  for (const rel of sleepFiles) {
    violations.push(...checkNoHotpathSleep(rel, fs.readFileSync(path.join(REPO_ROOT, rel), "utf8")));
  }
  for (const rel of executorFiles) {
    violations.push(...checkExecutorEventDriven(rel, fs.readFileSync(path.join(REPO_ROOT, rel), "utf8")));
  }
  for (const rel of restClientFiles) {
    violations.push(...checkTcpNodelay(rel, fs.readFileSync(path.join(REPO_ROOT, rel), "utf8")));
  }
  const launcherRel = "core/blitzkrieg_launcher/src/main.rs";
  if (fs.existsSync(path.join(REPO_ROOT, launcherRel))) {
    violations.push(...checkNonBlockingLogging(launcherRel, fs.readFileSync(path.join(REPO_ROOT, launcherRel), "utf8")));
  }
  if (violations.length > 0) {
    console.error("hft-hotpath-lint FAILED:");
    for (const v of violations) console.error(`  - ${v}`);
    process.exit(1);
  }
  console.log(
    `hft-hotpath-lint OK (checked ${sleepFiles.length} hot-path files, ${executorFiles.length} executors, ${restClientFiles.length} REST clients)`
  );
}

main();
