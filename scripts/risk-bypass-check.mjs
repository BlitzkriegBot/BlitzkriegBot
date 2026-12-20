#!/usr/bin/env node
/**
 * Static Risk-First bypass gate.
 *
 * Verifies that 100% of production `ome.submit(...)` order-submission sites in
 * `core/blitzkrieg_core/src`, `ui/`, and `extensions/` reside inside the
 * audited risk-admission or restart-recovery paths — never bypassed by
 * strategies, plugins, or UI handlers.
 */
import fs from 'node:fs'
import path from 'node:path'

const ROOT = process.cwd()

const ALLOWED_OME_SUBMIT_FILES = new Set([
  'core/blitzkrieg_core/src/service/risk_admission/admission/mod.rs',
  'core/blitzkrieg_core/src/service/settlement_orders/orders.rs',
])

const SCAN_DIRS = [
  'core/blitzkrieg_core/src',
  'extensions',
  'ui/ui_kit/src',
  'ui/ui_kit_panel/src',
]

function walkRsFiles(dir) {
  const full = path.join(ROOT, dir)
  if (!fs.existsSync(full)) return []
  const out = []
  for (const entry of fs.readdirSync(full, { withFileTypes: true })) {
    const abs = path.join(full, entry.name)
    const rel = path.relative(ROOT, abs).split(path.sep).join('/')
    if (entry.isDirectory()) {
      if (entry.name === 'tests' || entry.name === 'target') continue
      out.push(...walkRsFiles(rel))
    } else if (entry.isFile() && entry.name.endsWith('.rs')) {
      if (entry.name.endsWith('_tests.rs') || entry.name.startsWith('tests_')) continue
      out.push(rel)
    }
  }
  return out
}

function stripCfgTest(source) {
  const idx = source.indexOf('#[cfg(test)]')
  return idx === -1 ? source : source.slice(0, idx)
}

const violations = []
let scanned = 0
let auditedSubmitCalls = 0

for (const dir of SCAN_DIRS) {
  for (const rel of walkRsFiles(dir)) {
    scanned += 1
    const raw = fs.readFileSync(path.join(ROOT, rel), 'utf8')
    const prod = stripCfgTest(raw)
    const lines = prod.split('\n')
    for (let i = 0; i < lines.length; i += 1) {
      const line = lines[i]
      if (line.trim().startsWith('//')) continue
      if (/\.ome\.submit\s*\(/.test(line)) {
        if (ALLOWED_OME_SUBMIT_FILES.has(rel)) {
          auditedSubmitCalls += 1
        } else {
          violations.push(`${rel}:${i + 1}: unauthorized direct ome.submit() outside risk_admission`)
        }
      }
    }
  }
}

if (violations.length > 0) {
  console.error('risk-bypass-check: FAIL — unauthorized order submission path(s) detected:')
  for (const v of violations) console.error(`  - ${v}`)
  process.exit(1)
}

if (auditedSubmitCalls === 0) {
  console.error('risk-bypass-check: FAIL — expected at least one audited ome.submit() call')
  process.exit(1)
}

console.log(
  `risk-bypass-check: PASS — scanned ${scanned} production .rs files; ` +
    `${auditedSubmitCalls} audited ome.submit() site(s), 0 unauthorized bypasses`
)
