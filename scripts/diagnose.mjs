#!/usr/bin/env node
/**
 * BlitzkriegBot 一键实盘/VPS 全链路零交易与拒单诊断脚本。
 *
 * 用法：
 *   node scripts/diagnose.mjs [--account default] [--socket /path/to.sock] [--json] [--export-signals [out.json]]
 *
 * 零外部依赖（仅用 Node.js 内置模块），自动探测运行中的内核 Unix Socket，
 * 读取 `engine.stats`（含内核权威 `diagnostics`、`funnel`、`lastError`、`probe`）
 * 与 `account.list`，输出 7 层排障报告与安全修复建议。
 */

import fs from 'node:fs';
import net from 'node:net';
import path from 'node:path';
import { execFileSync } from 'node:child_process';

const args = process.argv.slice(2);
let accountId = null;
let explicitSocket = process.env.BLITZKRIEG_SOCKET || process.env.BK_CORE_SOCKET || null;
let jsonOut = false;
let exportSignalsPath = null;

for (let i = 0; i < args.length; i += 1) {
  if (args[i] === '--account' && args[i + 1]) {
    accountId = args[++i];
  } else if (args[i] === '--socket' && args[i + 1]) {
    explicitSocket = args[++i];
  } else if (args[i] === '--json') {
    jsonOut = true;
  } else if (args[i] === '--export-signals') {
    if (args[i + 1] && !args[i + 1].startsWith('--')) {
      exportSignalsPath = args[++i];
    } else {
      exportSignalsPath = 'AUTO';
    }
  }
}

function findSocketCandidates() {
  const candidates = [];
  if (explicitSocket) candidates.push(explicitSocket);
  const dirs = [
    path.resolve(process.cwd(), 'data'),
    path.resolve(process.cwd(), 'data/runtime'),
    '/tmp',
    '/run',
  ];
  const fixed = [
    path.resolve(process.cwd(), 'data/blitzkrieg-core.sock'),
    path.resolve(process.cwd(), 'data/core.sock'),
    '/tmp/blitzkrieg-core.sock',
    '/tmp/blitzkrieg.sock',
    '/run/blitzkrieg-core.sock',
  ];
  for (const p of fixed) candidates.push(p);
  for (const dir of dirs) {
    try {
      for (const entry of fs.readdirSync(dir)) {
        if (entry.endsWith('.sock') && entry.toLowerCase().includes('blitz')) {
          candidates.push(path.join(dir, entry));
        }
      }
    } catch {
      // Directory missing or unreadable.
    }
  }
  return [...new Set(candidates)].filter((p) => {
    try {
      return fs.statSync(p).isSocket();
    } catch {
      return false;
    }
  });
}

function rpcCall(sockPath, method, params = {}) {
  return new Promise((resolve, reject) => {
    const client = net.createConnection(sockPath);
    let buf = '';
    const timer = setTimeout(() => {
      client.destroy();
      reject(new Error(`RPC ${method} timed out on ${sockPath}`));
    }, 4000);
    client.on('connect', () => {
      const payload = JSON.stringify({ jsonrpc: '2.0', id: 1, method, params }) + '\n';
      client.write(payload);
    });
    client.on('data', (chunk) => {
      buf += chunk.toString('utf8');
      const nl = buf.indexOf('\n');
      if (nl !== -1) {
        clearTimeout(timer);
        client.end();
        try {
          const parsed = JSON.parse(buf.slice(0, nl));
          if (parsed.error) {
            reject(new Error(`${method}: ${parsed.error.message || JSON.stringify(parsed.error)}`));
          } else {
            resolve(parsed.result);
          }
        } catch (e) {
          reject(e);
        }
      }
    });
    client.on('error', (err) => {
      clearTimeout(timer);
      reject(err);
    });
  });
}

function readSqliteFallback() {
  const dbPath = path.resolve(process.cwd(), 'data/blitzkrieg.sqlite');
  if (!fs.existsSync(dbPath)) return null;
  try {
    const out = execFileSync(
      'python3',
      [
        '-c',
        `import sqlite3, json, sys
con = sqlite3.connect(sys.argv[1])
accts = [dict(zip(["id","status","venue","trading_enabled","rounds"], r)) for r in con.execute("SELECT id,status,venue,trading_enabled,rounds_json FROM accounts")]
keys = ("trading_assets","strategies","strategy.auto_route","round.duration_sec","engine.min_shares","engine.max_shares","BK_SIZE_PCT","runtime.close_only","runtime.max_slippage_tolerance")
ph = ",".join("?" for _ in keys)
settings = {}
for a, k, v in con.execute(f"SELECT account_id,key,value FROM account_settings WHERE key IN ({ph})", keys):
    settings.setdefault(a, {})[k] = v
print(json.dumps({"accounts": accts, "settings": settings}))`,
        dbPath,
      ],
      { encoding: 'utf8', timeout: 4000 },
    );
    return JSON.parse(out);
  } catch {
    return null;
  }
}

async function main() {
  const sockets = findSocketCandidates();
  let connectedSock = null;
  let stats = null;
  let signalLog = null;
  let accountsDoc = null;
  let rpcErr = null;

  for (const sock of sockets) {
    try {
      accountsDoc = await rpcCall(sock, 'account.list', {});
      const targetAcct =
        accountId ||
        accountsDoc?.displayAccount ||
        accountsDoc?.activeAccount ||
        'default';
      stats = await rpcCall(sock, 'engine.stats', { accountId: targetAcct });
      try {
        signalLog = await rpcCall(sock, 'engine.signal_log', {
          accountId: targetAcct,
          limit: exportSignalsPath ? 2000 : 30,
        });
      } catch {
        signalLog = null;
      }
      accountId = targetAcct;
      connectedSock = sock;
      break;
    } catch (e) {
      rpcErr = e instanceof Error ? e.message : String(e);
    }
  }

  const sqlite = readSqliteFallback();
  const report = {
    generatedAt: new Date().toISOString(),
    socket: connectedSock,
    socketCandidates: sockets,
    rpcError: connectedSock ? null : rpcErr || '未发现运行中的内核 Unix Socket',
    accountId: accountId || 'default',
    diagnostics: stats?.diagnostics || null,
    funnel: stats?.funnel || null,
    lastError: stats?.lastError || null,
    probe: stats?.probe || null,
    totals: stats
      ? {
          books: stats.books,
          spots: stats.spots,
          rounds: stats.rounds,
          evaluations: stats.evaluations,
          signals: stats.signals,
          placeRejected: stats.placeRejected,
          venueRejected: stats.venueRejected,
        }
      : null,
    signalLog,
    sqliteFallback: sqlite,
  };

  if (exportSignalsPath && signalLog) {
    const stamp = new Date().toISOString().replace(/[:.]/g, '-').slice(0, 19);
    const scope = (accountId || 'default').replace(/[^a-zA-Z0-9_-]/g, '_');
    const outFile =
      exportSignalsPath === 'AUTO'
        ? path.resolve(process.cwd(), `blitzkrieg-signal-log-${scope}-${stamp}.json`)
        : path.resolve(process.cwd(), exportSignalsPath);
    fs.writeFileSync(outFile, JSON.stringify(signalLog, null, 2) + '\n', 'utf8');
    if (!jsonOut) {
      console.log(`[EXPORT] 已导出脱敏信号/拒单日志 -> ${outFile} (${signalLog.events?.length ?? 0} 条)`);
    }
  }

  if (jsonOut) {
    process.stdout.write(JSON.stringify(report, null, 2) + '\n');
    return;
  }

  console.log('============================================================');
  console.log(' BlitzkriegBot 实盘 / VPS 全链路诊断报告');
  console.log('============================================================');
  console.log(`时间      : ${report.generatedAt}`);
  console.log(`目标账户  : ${report.accountId}`);
  console.log(`内核通信  : ${connectedSock ? `已连接 (${connectedSock})` : `未连接 (${report.rpcError})`}`);

  if (report.diagnostics) {
    const d = report.diagnostics;
    const cfg = d.configSnapshot || {};
    console.log(`运行档位  : ${d.hostProfile} | 模式: ${d.mode} | 综合状态: ${String(d.status).toUpperCase()} (阻断=${d.blockerCount}, 警告=${d.warnCount})`);
    console.log(`综合结论  : ${d.summary}`);
    console.log('\n--- [1] 关键配置快照（SQLite 真源） ---');
    console.log(`  交易所=${cfg.venue || '(未绑定)'} | 交易开关=${cfg.tradingEnabled} | CloseOnly=${cfg.closeOnly} | 智能路由=${cfg.autoRoute}`);
    console.log(`  轮次周期=${cfg.roundDurationSec}s (${cfg.roundDurationSource}) | 活跃策略数=${cfg.enabledStrategiesCount} | 在途持仓=${cfg.openPositions}`);
    console.log(`  交易币对=[${(cfg.tradingAssets || []).join(', ')}]`);
    console.log(`  仓位参数: min_shares=${cfg.minShares}, max_shares=${cfg.maxShares}, BK_SIZE_PCT=${cfg.sizePct}%, max_slippage=${cfg.maxSlippageTolerance}`);

    console.log('\n--- [2] 诊断发现项 ---');
    if (!d.items || d.items.length === 0) {
      console.log('  [OK] 无阻断项与警告项');
    } else {
      for (const item of d.items) {
        const tag = item.severity === 'blocker' ? 'BLOCKER' : 'WARN';
        console.log(`  [${tag}] (${item.layer}/${item.code}) ${item.title}`);
        console.log(`         ${item.detail}`);
        if (item.fixAction) {
          console.log(`         -> 可用安全修复(${item.fixAction.safeLevel}): ${item.fixAction.label}`);
        }
      }
    }

    if (d.topRejectionCauses && d.topRejectionCauses.length > 0) {
      console.log('\n--- [3] 高频拒单原因 Top ---');
      for (const row of d.topRejectionCauses) {
        console.log(`  ${String(row.count).padStart(4)}x  ${row.cause}  (${row.strategy})`);
      }
    }
  } else if (sqlite) {
    console.log('\n--- [离线 SQLite 静态体检] ---');
    const acctSettings = sqlite.settings[report.accountId] || sqlite.settings.default || {};
    console.log('  accounts:', JSON.stringify(sqlite.accounts));
    console.log('  settings:', JSON.stringify(acctSettings));
    const maxS = Number(acctSettings['engine.max_shares'] || 0);
    const minS = Math.max(Number(acctSettings['engine.min_shares'] || 5), 5);
    if (maxS > 0 && maxS * 0.3 < minS) {
      console.log(`  [BLOCKER] 检测到缩仓死锁: engine.max_shares=${maxS} * 0.30 = ${(maxS * 0.3).toFixed(2)} < ${minS}`);
    }
  }

  if (report.funnel) {
    const ef = report.funnel.engine || {};
    const af = report.funnel.admission || {};
    const t = report.totals || {};
    console.log('\n--- [4] 全链路交易漏斗 ---');
    console.log(`  行情到达  : books=${t.books ?? 0}  spots=${t.spots ?? 0}  rounds=${t.rounds ?? 0}`);
    console.log(`  策略评估  : evalCycles=${ef.evalCycles ?? 0}  zeroActive=${ef.zeroActiveStrategyCycles ?? 0}  strategyCalls=${ef.strategyCalls ?? 0}`);
    console.log(`  候选过滤  : raw=${ef.rawCandidates ?? 0}  blockedWin=${ef.blockedWindow ?? 0}  blockedTime=${ef.blockedTiming ?? 0}  blockedMom=${ef.blockedMomentum ?? 0}  emitted=${ef.ordersEmitted ?? 0}`);
    console.log(`  5阶段准入 : attempts=${af.entryAttempts ?? 0}  admitted=${af.entryAdmitted ?? 0}  fills(M/T)=${af.entryMakerFills ?? 0}/${af.entryTakerFills ?? 0}`);
    console.log(`  分阶段拒单: S1预检=${af.rejectedStage1Preflight ?? 0}  S2账户=${af.rejectedStage2AccountVenue ?? 0}  S3风控路由=${af.rejectedStage3RiskRoute ?? 0}  S4流动性=${af.rejectedStage4Liquidity ?? 0}  S5提交=${af.rejectedStage5Submit ?? 0}`);
  }

  if (report.lastError?.message) {
    console.log('\n--- [5] 最近错误 ---');
    console.log(`  [${report.lastError.code || 'ERROR'}] ${report.lastError.message}`);
  }
  if (signalLog?.events?.length) {
    const tail = signalLog.events.slice(-15);
    console.log(`\n--- [6] 近期信号 / 拒单明细 (最新 ${tail.length} / 缓冲 ${signalLog.summary?.bufferedCount ?? tail.length} 条) ---`);
    for (const ev of tail) {
      const ts = new Date(ev.tsMs).toISOString().slice(11, 23);
      const rep = ev.repeatCount > 1 ? ` x${ev.repeatCount}` : '';
      console.log(
        `  [${ts}] ${ev.outcome.toUpperCase().padEnd(8)} ${ev.stage.padEnd(14)} ${ev.strategy} ${ev.asset} ${ev.direction} @${ev.price} sz=${ev.requestedSize} | ${ev.cause}${rep}: ${ev.detail}`,
      );
    }
  }
  console.log('============================================================');
}

main().catch((err) => {
  console.error('diagnose failed:', err instanceof Error ? err.message : String(err));
  process.exitCode = 1;
});
