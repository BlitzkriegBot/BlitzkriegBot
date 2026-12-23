-- sol_xrp_conviction_drift — Dedicated SOL/XRP Late-Window Conviction Drift 5m Maker.
-- Calibrated on 19.42d 4-asset L2 replay (SOL/XRP only, zero BTC/ETH trades):
-- N=122, WR=89.3%, Net=+$269.07 (+$277.77 w/ rebate), PF=1.710, MaxDD=$128.3 (9.2%), 5/6 blocks positive.
-- Two conviction bands: deep-lag (0.04-0.20, tl <= 120s, sop >= 15 bps) and late-conviction (0.84-0.89, tl <= 180s, sop >= 12/25 bps).

-- BEGIN common/decimal.lua
-- common/decimal.lua — the ONE exact-decimal helper block for every Lua
-- strategy package (#439 candidate 2).
--
-- A decimal is `{ m = mantissa, s = scale }` meaning m / 10^s. Mantissas stay
-- far inside 64-bit integers for every value these strategies handle: prices
-- ≤ 1.0 with ≤ 10 decimals, and host-derived division results capped at 18
-- significant digits on parse (see dec_parse).
--
-- The block each package embeds is the text BETWEEN its
-- `-- BEGIN common/decimal.lua` and `-- END common/decimal.lua` markers —
-- byte-for-byte THIS file. The Lua sandbox has no require/dofile (poisoned in
-- user_layer/lua_runtime/src/sandbox.rs), so packages cannot share code at
-- runtime; the loader contract (§6.4: manifest.sha256 covers the whole entry)
-- means a loader-side injection would change a frozen contract. Embedding +
-- `scripts/lua-decimal-check.mjs` (byte-identity gate) is the honest middle:
-- one source of truth, ten verbatim copies, a gate that refuses divergence.
--
-- EDIT THIS FILE, then run `node scripts/lua-decimal-sync.mjs --apply` — it
-- re-embeds every package and re-signs each manifest's sha256. Never edit a
-- copy inside a package: the gate reds on the next CI run.
--
-- Provenance of the hardened variants (the 2026-09-30 rust_decimal 28-digit
-- mantissa incident, #94233fb9): the host's derived fields (mid/obi/
-- spread_pct are rust_decimal DIVISION results) can carry up to 28
-- significant digits. The pre-hardening copies either indexed POW10 past its
-- 18 entries (dec_cmp/dec_round2 → nil arithmetic → the adapter swallowed the
-- crashed evaluation as "no intents") or parsed the mantissa as a float.
-- dec_parse caps at 18 significant digits, dec_rescale truncates toward -inf
-- when the target scale is BELOW the value's, dec_cmp caps the common scale,
-- and dec_round2/dec_floor2 fall back to float exponentiation only past the
-- POW10 table. For every input with ≤ 18 significant digits — the entire
-- domain these strategies were written for — all functions are bit-identical
-- to the pre-hardening copies.

local POW10 = { [0] = 1 }
for i = 1, 18 do POW10[i] = POW10[i - 1] * 10 end

--- Parse a canonical decimal string ("0.4123", "-0.5", "0"). `nil` on
--- anything else — the caller's nil-guard mirrors the Rust `dec()?` chain.
local function dec_parse(str)
  if type(str) ~= "string" then return nil end
  local t = str:match("^%s*(.-)%s*$")
  if t == "" then return nil end
  local neg = false
  local c = t:sub(1, 1)
  if c == "-" then neg = true; t = t:sub(2)
  elseif c == "+" then t = t:sub(2) end
  local int_part, frac_part = t:match("^(%d*)%.?(%d*)$")
  if not int_part or (int_part == "" and frac_part == "") then return nil end
  -- Host decimals can carry up to 28 significant digits (rust_decimal
  -- division output — obi/spread_pct). Keep the mantissa inside i64 by
  -- capping significant digits at 18: drop frac digits beyond what the
  -- integer part leaves room for. The 1e-12-scale wobble this can add is
  -- orders of magnitude below every threshold compared here.
  local keep = 18 - #int_part
  if #frac_part > keep then frac_part = frac_part:sub(1, keep) end
  local m = tonumber(int_part .. frac_part)
  if m == nil then return nil end
  local s = #frac_part
  if neg and m ~= 0 then m = -m end
  return { m = m, s = s }
end

--- rust_decimal `Display`: scale preserved exactly (zero included).
local function dec_fmt(d)
  local m, s = d.m, d.s
  local neg = m < 0
  if neg then m = -m end
  local digits = tostring(m)
  if s > 0 then
    if #digits <= s then digits = string.rep("0", s - #digits + 1) .. digits end
    return (neg and "-" or "") .. digits:sub(1, #digits - s) .. "." .. digits:sub(#digits - s + 1)
  end
  return (neg and "-" or "") .. digits
end

--- The shared alignment cap of dec_add/dec_sub/dec_cmp. The fee curve is the
--- live path here: `fee_per_share` MULTIPLIES scales (rate.s + 2·2·p.s), so a
--- 4-decimal ask (the venues' real quote grid, e.g. 0.3450) against the
--- legacy rate's 3 puts the fee at scale 19 and an unclamped alignment would
--- rescale both operands past POW10[18] — the mantissa wraps NEGATIVE
--- (9.9e18 > i64 max) before `POW10[total.s]` is even indexed, and the
--- wrapped total would slip every `< max_pair_cost` test. Truncation past
--- the 18th significant digit costs at most 1e-18 USD — orders of magnitude
--- below every threshold compared here (the tightest sits at the 3rd
--- decimal, max_pair_cost = 0.995).
local DEC_MAX_SCALE = 18

local function dec_rescale(d, s)
  -- Total: the host's rust_decimal fields (obi, spread_pct, depth sums) are
  -- DIVISION results carrying up to 28 significant digits, so s can sit
  -- BELOW d.s. Truncate toward -inf in that direction (an 1e-18-scale wobble
  -- is orders of magnitude below every threshold compared here); the
  -- multiply path stays exact while the shift fits POW10.
  if s >= d.s then return d.m * POW10[s - d.s] end
  return d.m // POW10[d.s - s]
end

local function dec_add(a, b)
  local s = math.max(math.min(a.s, DEC_MAX_SCALE), math.min(b.s, DEC_MAX_SCALE))
  return { m = dec_rescale(a, s) + dec_rescale(b, s), s = s }
end

local function dec_sub(a, b)
  local s = math.max(math.min(a.s, DEC_MAX_SCALE), math.min(b.s, DEC_MAX_SCALE))
  return { m = dec_rescale(a, s) - dec_rescale(b, s), s = s }
end

local function dec_mul(a, b)
  return { m = a.m * b.m, s = a.s + b.s }
end

local function dec_cmp(a, b)
  -- Cap the common scale (DEC_MAX_SCALE above): aligning a 28-digit obi
  -- against a 2-digit threshold would want POW10[26], which does not exist.
  -- Truncation past the 18th significant digit cannot flip a comparison
  -- whose tightest threshold sits at the 2nd decimal.
  local s = math.max(math.min(a.s, DEC_MAX_SCALE), math.min(b.s, DEC_MAX_SCALE))
  local am, bm = dec_rescale(a, s), dec_rescale(b, s)
  if am < bm then return -1 elseif am > bm then return 1 else return 0 end
end

--- Floor to the venue's 0.01 share grid (sizes are positive; integer
--- division floors).
local function dec_floor2(d)
  if d.s <= 2 then return { m = d.m * POW10[2 - d.s], s = 2 } end
  local div = POW10[d.s - 2] or 10 ^ (d.s - 2)
  return { m = d.m // div, s = 2 }
end

--- rust_decimal `round_dp(2)` — MidpointNearestEven, the exact `round2`.
--- The kernel's derived fields (mid/obi are rust_decimal RATIOS) can carry
--- up to 28 significant decimals, whose mantissa overflows Lua integers and
--- parses as a float — coerce the tiny result mantissa back to an integer so
--- dec_fmt never prints a float ("93.0").
local function dec_round2(d)
  if d.s <= 2 then return { m = d.m * POW10[2 - d.s], s = 2 } end
  local div = POW10[d.s - 2] or 10 ^ (d.s - 2)
  local q = d.m // div
  local r = d.m - q * div
  local twice = r * 2
  if twice > div or (twice == div and q % 2 == 1) then q = q + 1 end
  q = math.tointeger(q) or q
  return { m = q, s = 2 }
end

local function dec_param(params, name, fallback)
  local raw = params[name]
  if type(raw) ~= "string" then return fallback end
  local d = dec_parse(raw)
  return d or fallback
end

local function int_param(params, name, fallback)
  local raw = params[name]
  if type(raw) ~= "string" then return fallback end
  local n = tonumber(raw)
  if n == nil or n ~= math.floor(n) then return fallback end
  return math.floor(n)
end

-- END common/decimal.lua

-- THESIS DEATH DECLARATION
--   entry thesis : SOL/XRP late-window spot drift in deep-lag (0.04-0.20) or high-conviction (0.84-0.89) bands
--   death cond 1 : spot reverses <= td_rev_bps (-15 bps) against held direction with >= td_min_tl (30s) remaining
--   enforcement  : exits on spot reversal >= 30s before expiry; final 30s rides to 0%-fee settlement

local slot_seen = nil
local filled_cond = {}
local last_attempt_ms = {}
local attempt_cnt = {}
local spot_open = {}
local spot_hist = {}

local function num_param(params, key, fallback)
    local raw = params[key]
    if raw == nil then return fallback end
    local v = tonumber(raw)
    if v == nil then return fallback end
    return v
end

local function int_param_num(params, key, fallback)
    return math.floor(num_param(params, key, fallback) + 0.5)
end

local function str_param(params, key, fallback)
    local raw = params[key]
    if raw == nil or raw == "" then return fallback end
    return tostring(raw)
end

local function asset_allowed(asset, csv)
    if asset == nil then return false end
    local target = string.upper(tostring(asset))
    for part in string.gmatch(csv, "[^,]+") do
        local clean = string.upper(string.match(part, "^%s*(.-)%s*$"))
        if clean == target or clean == "ALL" then return true end
    end
    return false
end

local function fmt_px(v)
    local c = math.floor(v * 100.0 + 0.5) / 100.0
    if c < 0.01 then c = 0.01 end
    if c > 0.99 then c = 0.99 end
    return string.format("%.2f", c)
end

local function passive_maker_px(bb, ba)
    if ba > bb then
        local q = ba - 0.01
        if bb < q then return bb end
        return q
    end
    return bb
end

local function read_spot_num(sym)
    if bk.spot == nil then return nil end
    local s = bk.spot(sym)
    if s == nil then return nil end
    local v = tonumber(s)
    if v == nil or v <= 0 then return nil end
    return v
end

local function record_spot(asset, now_ms)
    local raw = read_spot_num(asset .. ":RAW") or read_spot_num(asset)
    if raw ~= nil then
        if spot_open[asset] == nil then spot_open[asset] = raw end
        local h = spot_hist[asset]
        if h == nil then h = {}; spot_hist[asset] = h end
        local n = #h
        if n == 0 or (now_ms - h[n].t) >= 1000 then
            h[n + 1] = { t = now_ms, p = raw }
            if #h > 180 then table.remove(h, 1) end
        else
            h[n].p = raw
        end
    end
    return raw
end

local function spot_from_open_bps(asset)
    local op = spot_open[asset]
    local h = spot_hist[asset]
    if op == nil or op <= 0 or h == nil or #h == 0 then return nil end
    local cur = h[#h].p
    if cur == nil or cur <= 0 then return nil end
    return ((cur - op) / op) * 10000.0
end

local function spot_ret_bps(asset, now_ms, win_ms)
    local h = spot_hist[asset]
    if h == nil or #h < 2 then return 0.0 end
    local cur = h[#h].p
    local ref = h[1].p
    for i = #h, 1, -1 do
        if (now_ms - h[i].t) >= win_ms then
            ref = h[i].p
            break
        end
    end
    if ref == nil or ref <= 0 or cur == nil or cur <= 0 then return 0.0 end
    return ((cur - ref) / ref) * 10000.0
end

local function spot_vol3_bps(asset, now_ms)
    local h = spot_hist[asset]
    if h == nil or #h < 2 then return 0.0 end
    local cutoff = now_ms - 180000
    local lo, hi = nil, nil
    for i = 1, #h do
        local pt = h[i]
        if pt.t >= cutoff and pt.p > 0 then
            if lo == nil or pt.p < lo then lo = pt.p end
            if hi == nil or pt.p > hi then hi = pt.p end
        end
    end
    if lo == nil or hi == nil or lo <= 0 then return 0.0 end
    return ((hi - lo) / lo) * 10000.0
end

local function reset_slot(slot)
    if slot_seen ~= slot then
        filled_cond = {}
        last_attempt_ms = {}
        attempt_cnt = {}
        spot_open = {}
        slot_seen = slot
    end
end

function bk_on_round(round)
    if round == nil or round.slot == nil then return end
    reset_slot(round.slot)
end

function bk_on_book(_update) end

function bk_evaluate()
    local out = { entries = {}, exits = {}, breaks = {} }
    local round = bk.round()
    if round == nil or round.slot == nil or round.time_left_sec == nil then return out end
    reset_slot(round.slot)
    local now_ms = (bk.now_ms and bk.now_ms()) or tonumber(round.now_ms) or 0
    if now_ms <= 0 then return out end

    local hs = bk.holdings() or {}
    local held_map = {}
    for _, h in ipairs(hs) do
        if h.condition_id ~= nil then
            held_map[h.condition_id] = true
            filled_cond[h.condition_id] = true
        end
    end

    local params = bk.params() or {}
    local assets_csv = str_param(params, "assets", "SOL,XRP")
    local min_tl = int_param_num(params, "min_tl", 15)
    local max_tl_lo = int_param_num(params, "max_tl_lo", 120)
    local max_tl_hi = int_param_num(params, "max_tl_hi", 180)
    local min_sop_lo = num_param(params, "min_sop_lo", 15.0)
    local min_sop_hi = num_param(params, "min_sop_hi", 15.0)
    local early_sop_hi = num_param(params, "early_sop_hi", 25.0)
    local max_v3 = num_param(params, "max_v3", 180.0)
    local lo_min = num_param(params, "lo_min", 0.04)
    local lo_max = num_param(params, "lo_max", 0.20)
    local hi_min = num_param(params, "hi_min", 0.84)
    local hi_max = num_param(params, "hi_max", 0.89)
    local max_spread = num_param(params, "max_spread", 0.04)
    local min_sr15 = num_param(params, "min_sr15", 1.0)
    local retry_ms = int_param_num(params, "retry_ms", 20000)
    local max_att = int_param_num(params, "max_att", 5)

    local markets = bk.markets()
    if markets == nil then return out end
    for _, m in ipairs(markets) do
        if m.asset ~= nil then record_spot(string.upper(tostring(m.asset)), now_ms) end
    end

    for _, market in ipairs(markets) do
        local asset = market.asset and string.upper(tostring(market.asset)) or nil
        local cid = market.condition_id
        local att = attempt_cnt[cid] or 0
        local last_t = last_attempt_ms[cid] or 0
        if asset_allowed(asset, assets_csv) and cid ~= nil
            and not filled_cond[cid] and not held_map[cid]
            and att < max_att and (att == 0 or (now_ms - last_t) >= retry_ms)
        then
            local m_tl = (market.expires_at_ms ~= nil and market.expires_at_ms > 0)
                and ((market.expires_at_ms - now_ms) / 1000)
                or round.time_left_sec
            local max_tl = math.max(max_tl_lo, max_tl_hi)
            if m_tl >= min_tl and m_tl <= max_tl then
                local sop = spot_from_open_bps(asset)
                local v3 = spot_vol3_bps(asset, now_ms)
                if sop ~= nil and v3 ~= nil and v3 <= max_v3 then
                    local abs_sop = math.abs(sop)
                    local is_up = sop > 0
                    local dir_sign = is_up and 1.0 or -1.0
                    local sr15 = spot_ret_bps(asset, now_ms, 15000) * dir_sign
                    local sr60 = spot_ret_bps(asset, now_ms, 60000) * dir_sign
                    if math.max(sr15, sr60) >= min_sr15 then
                        local tok = is_up and market.up_token or market.down_token
                        if tok ~= nil then
                            local b = bk.book(tok)
                            if b ~= nil and b.fresh == true then
                                local bb = tonumber(b.best_bid)
                                local ba = tonumber(b.best_ask)
                                if bb ~= nil and ba ~= nil and bb > 0 and ba >= bb and (ba - bb) <= max_spread then
                                    local px = passive_maker_px(bb, ba)
                                    local in_lo = (m_tl <= max_tl_lo and abs_sop >= min_sop_lo and px >= lo_min and px <= lo_max)
                                    local req_hi_sop = (m_tl > 120) and early_sop_hi or min_sop_hi
                                    local in_hi = (m_tl <= max_tl_hi and abs_sop >= req_hi_sop and px >= hi_min and px <= hi_max)
                                    if in_lo or in_hi then
                                        attempt_cnt[cid] = att + 1
                                        last_attempt_ms[cid] = now_ms
                                        out.entries[#out.entries + 1] = {
                                            token = tok,
                                            price = fmt_px(px),
                                            reason = in_lo and "sol-xrp-lag-drift" or "sol-xrp-late-conv",
                                        }
                                    end
                                end
                            end
                        end
                    end
                end
            end
        end
    end
    return out
end

function bk_thesis_death(h)
    if type(h) ~= "table" or type(h.token_id) ~= "string" or type(h.condition_id) ~= "string" then
        return false
    end
    local params = bk.params() or {}
    local td_min_tl = int_param_num(params, "td_min_tl", 30)
    local td_rev_bps = num_param(params, "td_rev_bps", -10.0)
    local round = bk.round()
    if round == nil or type(round.time_left_sec) ~= "number" or round.time_left_sec < td_min_tl then
        return false
    end
    local markets = bk.markets() or {}
    local asset, dir_sign = nil, nil
    for _, m in ipairs(markets) do
        if m.condition_id == h.condition_id then
            asset = m.asset and string.upper(tostring(m.asset)) or nil
            if m.up_token == h.token_id then dir_sign = 1.0
            elseif m.down_token == h.token_id then dir_sign = -1.0 end
            break
        end
    end
    if asset == nil or dir_sign == nil then return false end
    local sop = spot_from_open_bps(asset)
    if sop == nil then return false end
    return (sop * dir_sign) <= td_rev_bps
end
