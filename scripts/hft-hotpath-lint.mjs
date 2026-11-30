#!/usr/bin/env node
/**
 * HFT hot-path static lint gate.
 *
 * Enforces mechanical invariants on trading hot paths:
 *   1. No raw `tokio::time::sleep` / `std::thread::sleep` in order-egress
 *      executors or core hot-path service modules unless explicitly marked
 *      with `// hft-allow-sleep:` (for physical rate-limit backoff).
 *   2. Every venue executor that drains `take_pending_orders` must wire
 *      per-venue zero-lost-wakeup event-driven wakeup (`wait_order_activity_for`
 *      + `tokio::select!`) so placements never wait on a fixed polling interval.
 *   3. Every trading REST `reqwest::Client::builder()` in `extensions/`
 *      (excluding `net_check.rs` and tests) must explicitly enable
 *      `.tcp_nodelay(true)`.
 *   4. The launcher must not wire synchronous `std::io::stderr` directly
 *      into `tracing_subscriber::fmt()`.
 *   5. Venue executors must decouple slow periodic reconciliation (`sweep(` /
 *      `venue.snapshot(`) onto a dedicated background task rather than calling
 *      it inside the order-egress loop that drains `take_pending_orders`.
 *   6. WebSocket connectors in `extensions/<venue>/src/proxy.rs` must use
 *      `connect_async_with_config(..., true)` (disable Nagle) and enable
 *      `set_nodelay(true)` on proxied `TcpStream` tunnels.
 *   7. No raw `std::fs::write` / `OpenOptions` in core hot-path modules
 *      (`service/{risk_admission,engine_cycle,settlement_orders}/`) unless
 *      marked with `// hft-allow-sync-io:`.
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
const SYNC_FS_RE = /\b(?:std::fs::write|OpenOptions::new)\s*\(/;
const ALLOW_SYNC_IO_RE = /hft-allow-sync-io:/;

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

/** Check rule 2: executors draining pending orders must be per-venue event-driven. */
export function checkExecutorEventDriven(relPath, src) {
  const prod = prodSlice(src);
  if (!prod.includes("take_pending_orders")) return [];
  const violations = [];
  if (!prod.includes("wait_order_activity_for") || !prod.includes("tokio::select!")) {
    violations.push(`${relPath}: executor drains take_pending_orders without wait_order_activity_for + tokio::select!`);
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

/** Check rule 5: order-egress loop must not serially invoke sweep() / snapshot() inside the same function. */
export function checkExecutorNoSerialSweep(relPath, src) {
  const prod = prodSlice(src);
  if (!prod.includes("take_pending_orders")) return [];
  const reconcileIdx = prod.search(/\basync fn\s+\w*reconcile_loop\b/);
  if (reconcileIdx === -1) {
    return [`${relPath}: executor must decouple periodic reconciliation into a dedicated async fn *reconcile_loop task`];
  }
  const egressCode = prod
    .slice(0, reconcileIdx)
    .split("\n")
    .filter((l) => !l.trim().startsWith("//"))
    .join("\n");
  if (/(?<![\w_])sweep\s*\(/.test(egressCode)) {
    return [`${relPath}: order-egress task calls sweep() serially instead of delegating to reconcile_loop`];
  }
  return [];
}

/** Check rule 6: WebSocket proxy connectors must disable Nagle (TCP_NODELAY). */
export function checkWsNodelay(relPath, src) {
  const prod = prodSlice(src);
  const violations = [];
  if (/\bconnect_async\s*\(/.test(prod)) {
    violations.push(`${relPath}: uses connect_async() instead of connect_async_with_config(..., true) with disable_nagle=true`);
  }
  if (prod.includes("TcpStream::connect") && !prod.includes("set_nodelay(true)")) {
    violations.push(`${relPath}: TcpStream::connect missing .set_nodelay(true)`);
  }
  return violations;
}

/** Check rule 7: no unannotated sync fs::write / OpenOptions in core hot-path service modules. */
export function checkNoHotpathSyncFs(relPath, src) {
  const violations = [];
  const lines = prodSlice(src).split("\n");
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const trimmed = line.trim();
    if (trimmed.startsWith("//")) continue;
    if (SYNC_FS_RE.test(line)) {
      const prev = i > 0 ? lines[i - 1] : "";
      if (!ALLOW_SYNC_IO_RE.test(line) && !ALLOW_SYNC_IO_RE.test(prev)) {
        violations.push(`${relPath}:${i + 1}: unannotated sync fs write on hot path (move to async worker or mark // hft-allow-sync-io:)`);
      }
    }
  }
  return violations;
}

function collectHotpathFiles() {
  const sleepFiles = [];
  const executorFiles = [];
  const restClientFiles = [];
  const wsProxyFiles = [];
  const syncFsFiles = [];

  const extRoot = path.join(REPO_ROOT, "extensions");
  if (fs.existsSync(extRoot)) {
    for (const venue of fs.readdirSync(extRoot)) {
      const srcDir = path.join(extRoot, venue, "src");
      if (!fs.existsSync(srcDir) || !fs.statSync(srcDir).isDirectory()) continue;
      for (const name of ["executor.rs", "live.rs"]) {
        const full = path.join(srcDir, name);
        if (fs.existsSync(full)) {
          const rel = path.relative(REPO_ROOT, full);
          sleepFiles.push(rel);
          executorFiles.push(rel);
        }
      }
      for (const name of ["rest.rs", "http.rs", "clob.rs", "client.rs"]) {
        const full = path.join(srcDir, name);
        if (fs.existsSync(full)) {
          restClientFiles.push(path.relative(REPO_ROOT, full));
        }
      }
      const proxyPath = path.join(srcDir, "proxy.rs");
      if (fs.existsSync(proxyPath)) {
        wsProxyFiles.push(path.relative(REPO_ROOT, proxyPath));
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

  for (const dirRel of [
    "core/blitzkrieg_core/src/service/risk_admission",
    "core/blitzkrieg_core/src/service/engine_cycle",
    "core/blitzkrieg_core/src/service/settlement_orders",
  ]) {
    const dirFull = path.join(REPO_ROOT, dirRel);
    if (!fs.existsSync(dirFull)) continue;
    for (const entry of fs.readdirSync(dirFull)) {
      if (!entry.endsWith(".rs") || entry.includes("test")) continue;
      const full = path.join(dirFull, entry);
      if (fs.statSync(full).isFile()) {
        syncFsFiles.push(path.relative(REPO_ROOT, full));
      }
    }
  }

  return { sleepFiles, executorFiles, restClientFiles, wsProxyFiles, syncFsFiles };
}

function runSelfTest() {
  const badSleep = checkNoHotpathSleep("a.rs", "fn f() { tokio::time::sleep(d).await; }");
  if (badSleep.length !== 1) throw new Error("self-test failed: expected sleep violation");
  const okSleep = checkNoHotpathSleep(
    "a.rs",
    "fn f() {\n// hft-allow-sleep: rate-limit-backoff\ntokio::time::sleep(d).await;\n}"
  );
  if (okSleep.length !== 0) throw new Error("self-test failed: expected annotated sleep to pass");

  const badExec = checkExecutorEventDriven("e.rs", 'loop { tick.tick().await; host.take_pending_orders("x").await; }');
  if (badExec.length !== 1) throw new Error("self-test failed: expected executor polling violation");
  const okExec = checkExecutorEventDriven(
    "e.rs",
    'loop { tokio::select! { _ = tick.tick() => {}, _ = host.wait_order_activity_for("x").unwrap() => {} }; host.take_pending_orders("x").await; }'
  );
  if (okExec.length !== 0) throw new Error("self-test failed: expected event-driven executor to pass");

  const badNoDelay = checkTcpNodelay("r.rs", "let c = reqwest::Client::builder().timeout(t).build();");
  if (badNoDelay.length !== 1) throw new Error("self-test failed: expected tcp_nodelay violation");
  const okNoDelay = checkTcpNodelay("r.rs", "let c = reqwest::Client::builder().tcp_nodelay(true).build();");
  if (okNoDelay.length !== 0) throw new Error("self-test failed: expected tcp_nodelay to pass");

  const badLog = checkNonBlockingLogging("m.rs", "tracing_subscriber::fmt().with_writer(std::io::stderr).init();");
  if (badLog.length !== 1) throw new Error("self-test failed: expected sync stderr violation");

  const badSweep = checkExecutorNoSerialSweep("e.rs", 'async fn executor_loop() { host.take_pending_orders("x").await; sweep().await; }');
  if (badSweep.length !== 1) throw new Error("self-test failed: expected serial sweep violation");
  const okSweep = checkExecutorNoSerialSweep("e.rs", 'async fn executor_loop() { host.take_pending_orders("x").await; }\nasync fn reconcile_loop() { sweep().await; }');
  if (okSweep.length !== 0) throw new Error("self-test failed: expected decoupled reconcile_loop to pass");

  const badWs = checkWsNodelay("p.rs", "tokio_tungstenite::connect_async(url).await; TcpStream::connect(a).await;");
  if (badWs.length !== 2) throw new Error("self-test failed: expected 2 ws nodelay violations");
  const okWs = checkWsNodelay("p.rs", "tokio_tungstenite::connect_async_with_config(url, None, true).await; TcpStream::connect(a).await; stream.set_nodelay(true);");
  if (okWs.length !== 0) throw new Error("self-test failed: expected ws nodelay to pass");

  const badFs = checkNoHotpathSyncFs("s.rs", "fn f() { std::fs::write(p, b); }");
  if (badFs.length !== 1) throw new Error("self-test failed: expected sync fs violation");
  const okFs = checkNoHotpathSyncFs("s.rs", "fn f() {\n// hft-allow-sync-io: test\nstd::fs::write(p, b);\n}");
  if (okFs.length !== 0) throw new Error("self-test failed: expected annotated sync fs to pass");

  console.log("hft-hotpath-lint: self-test OK");
}

function main() {
  if (process.argv.includes("--self-test")) {
    runSelfTest();
    return;
  }
  const { sleepFiles, executorFiles, restClientFiles, wsProxyFiles, syncFsFiles } = collectHotpathFiles();
  const violations = [];
  for (const rel of sleepFiles) {
    violations.push(...checkNoHotpathSleep(rel, fs.readFileSync(path.join(REPO_ROOT, rel), "utf8")));
  }
  for (const rel of executorFiles) {
    const src = fs.readFileSync(path.join(REPO_ROOT, rel), "utf8");
    violations.push(...checkExecutorEventDriven(rel, src));
    violations.push(...checkExecutorNoSerialSweep(rel, src));
  }
  for (const rel of restClientFiles) {
    violations.push(...checkTcpNodelay(rel, fs.readFileSync(path.join(REPO_ROOT, rel), "utf8")));
  }
  for (const rel of wsProxyFiles) {
    violations.push(...checkWsNodelay(rel, fs.readFileSync(path.join(REPO_ROOT, rel), "utf8")));
  }
  for (const rel of syncFsFiles) {
    violations.push(...checkNoHotpathSyncFs(rel, fs.readFileSync(path.join(REPO_ROOT, rel), "utf8")));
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
    `hft-hotpath-lint OK (checked ${sleepFiles.length} hot-path files, ${executorFiles.length} executors, ${restClientFiles.length} REST clients, ${wsProxyFiles.length} WS proxies, ${syncFsFiles.length} service modules)`
  );
}

main();
