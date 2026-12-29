-- mined_panic_flight_winner_g1_1 — Favorite-Anchor 5m Maker Hold-to-Settlement
-- 30d strict OOS verified: px [0.78, 0.85] early / <= 0.90 late, tl [30, 240]s, spread <= 0.045, s_open >= 22 bps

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

-- Favorite-Anchor 5m Maker (30d strict OOS verified: px [0.78, 0.85] early / <= 0.90 late, tl [30, 240]s, spread <= 0.045, s_open >= 22 bps)
local DEC_ZERO = { m = 0, s = 0 }
local DEC_ONE = { m = 1, s = 0 }
local DEC_TICK = { m = 1, s = 2 }
local DEC_MIN_CLAMP = { m = 1, s = 2 }
local DEC_MAX_CLAMP = { m = 99, s = 2 }
local DEC_LATE_MAX_PX = { m = 90, s = 2 }
local DEC_THESIS_DEATH_BPS = { m = -10, s = 0 }
local DEC_SAFE_I64 = 9000000000000000000

local DEF_MIN_PX = { m = 78, s = 2 }
local DEF_MAX_PX = { m = 85, s = 2 }
local DEF_MAX_SPREAD = { m = 45, s = 3 }
local DEF_MIN_ASK_DEPTH = { m = 200, s = 0 }
local DEF_MIN_SOP = { m = 22, s = 0 }
local DEF_ALT_SOP_SCALE = { m = 15, s = 1 }
local DEF_BTC_ALIGN_BPS = { m = 6, s = 0 }

local function dec_trim(d)
    local m, s = d.m, d.s
    if m == 0 then return DEC_ZERO end
    while s > 0 and (m % 10) == 0 do
        m = m // 10
        s = s - 1
    end
    return { m = m, s = s }
end

local function dec_parse_any(v)
    if type(v) == "string" then
        local d = dec_parse(v)
        return d and dec_trim(d) or nil
    end
    if type(v) == "number" and v == v and v ~= math.huge and v ~= -math.huge then
        local d = dec_parse(string.format("%.15g", v))
        return d and dec_trim(d) or nil
    end
    return nil
end

local function dec_param_any(params, key, fallback)
    if params == nil then return fallback end
    local d = dec_parse_any(params[key])
    return d or fallback
end

local function dec_mul_pow10(d, exp)
    if d.m == 0 then return DEC_ZERO end
    if d.s >= exp then
        return dec_trim({ m = d.m, s = d.s - exp })
    end
    local shift = exp - d.s
    return { m = d.m * POW10[shift], s = 0 }
end

local function dec_mul_safe(a, b)
    local a0, b0 = dec_trim(a), dec_trim(b)
    if a0.m == 0 or b0.m == 0 then return DEC_ZERO end
    local neg = (a0.m < 0) ~= (b0.m < 0)
    local am, as = math.abs(a0.m), a0.s
    local bm, bs = math.abs(b0.m), b0.s
    while am > (DEC_SAFE_I64 // bm) do
        if as >= bs and as > 0 then
            am = am // 10
            as = as - 1
        elseif bs > 0 then
            bm = bm // 10
            bs = bs - 1
        else
            break
        end
        if am == 0 or bm == 0 then return DEC_ZERO end
    end
    local prod = am * bm
    return dec_trim({ m = neg and -prod or prod, s = as + bs })
end

local function dec_cmp_safe(a, b)
    local a0, b0 = dec_trim(a), dec_trim(b)
    local s = math.max(a0.s, b0.s)
    if s <= DEC_MAX_SCALE then
        local sa, sb = s - a0.s, s - b0.s
        local a_ok = (sa == 0) or (math.abs(a0.m) <= (DEC_SAFE_I64 // POW10[sa]))
        local b_ok = (sb == 0) or (math.abs(b0.m) <= (DEC_SAFE_I64 // POW10[sb]))
        if a_ok and b_ok then
            local am = a0.m * POW10[sa]
            local bm = b0.m * POW10[sb]
            if am < bm then return -1 elseif am > bm then return 1 else return 0 end
        end
    end
    local a_neg, b_neg = a0.m < 0, b0.m < 0
    if a_neg ~= b_neg then return a_neg and -1 or 1 end
    local am, bm = math.abs(a0.m), math.abs(b0.m)
    local ad = (a0.s <= 18) and POW10[a0.s] or (10 ^ a0.s)
    local bd = (b0.s <= 18) and POW10[b0.s] or (10 ^ b0.s)
    local ai, ar = am // ad, am % ad
    local bi, br = bm // bd, bm % bd
    local cmp = 0
    if ai < bi then
        cmp = -1
    elseif ai > bi then
        cmp = 1
    else
        local fa, fb = ar / ad, br / bd
        if fa < fb then cmp = -1 elseif fa > fb then cmp = 1 end
    end
    return a_neg and -cmp or cmp
end

local function dec_bps_cmp(sp_d, osp_d, is_up, thresh_bps_d)
    local delta = is_up and dec_sub(sp_d, osp_d) or dec_sub(osp_d, sp_d)
    local lhs = dec_mul_pow10(dec_trim(delta), 4)
    local rhs = dec_mul_safe(thresh_bps_d, osp_d)
    return dec_cmp_safe(lhs, rhs)
end

local function asset_allowed(asset, csv)
    if asset == nil then return false end
    local target = string.upper(tostring(asset))
    for part in string.gmatch(csv, "[^,]+") do
        local clean = string.upper(string.match(part, "^%s*(.-)%s*$"))
        if clean == target or clean == "ALL" then
            return true
        end
    end
    return false
end

local open_spot = {}
local filled_cond = {}
local attempt_cond = {}
local slot_seen = nil

local function int_param_num(params, key, fallback)
    local v = params and tonumber(params[key]) or nil
    return v ~= nil and math.floor(v) or fallback
end

local function fmt_px_dec(d)
    local clamped = d
    if dec_cmp_safe(clamped, DEC_MIN_CLAMP) < 0 then
        clamped = DEC_MIN_CLAMP
    elseif dec_cmp_safe(clamped, DEC_MAX_CLAMP) > 0 then
        clamped = DEC_MAX_CLAMP
    end
    return dec_fmt(dec_round2(clamped))
end

local function read_spot_dec(sym)
    if bk.spot == nil then return nil end
    local s = bk.spot(sym)
    if s == nil then return nil end
    local d = dec_parse_any(s)
    if d == nil or dec_cmp_safe(d, DEC_ZERO) <= 0 then return nil end
    return d
end

local function held_condition(cond_id)
    local hs = bk.holdings and bk.holdings() or nil
    if hs == nil then return false end
    for _, h in ipairs(hs) do
        if h.condition_id == cond_id then return true end
    end
    return false
end

function bk_on_round(round)
    if round ~= nil and round.slot ~= nil and round.slot ~= slot_seen then
        open_spot = {}
        filled_cond = {}
        attempt_cond = {}
        slot_seen = round.slot
    end
end

function bk_on_book(_update)
end

-- reject counters: funnel observability only, never gates entries
local function bump(t, k) t[k] = (t[k] or 0) + 1 end

function bk_evaluate()
    local out = { entries = {}, exits = {}, breaks = {} }
    local rej = {}
    local round = bk.round()
    if round == nil or round.slot == nil or round.time_left_sec == nil then out.rejects = rej; return out end
    if slot_seen ~= round.slot then
        open_spot = {}
        filled_cond = {}
        attempt_cond = {}
        slot_seen = round.slot
    end
    local now_ms = (bk.now_ms and bk.now_ms()) or tonumber(round.now_ms) or 0
    if now_ms <= 0 then out.rejects = rej; return out end

    local hs = bk.holdings and bk.holdings() or {}
    local held_map = {}
    for _, h in ipairs(hs) do
        if h.condition_id ~= nil then
            held_map[h.condition_id] = true
            filled_cond[h.condition_id] = true
        end
    end

    local params = bk.params() or {}
    local min_px = dec_param_any(params, "min_px", DEF_MIN_PX)
    local max_px = dec_param_any(params, "max_px", DEF_MAX_PX)
    local min_tl = int_param_num(params, "min_time_left", 30)
    local max_tl = int_param_num(params, "max_time_left", 240)
    local max_spread = dec_param_any(params, "max_spread", DEF_MAX_SPREAD)
    local min_ask_depth = dec_param_any(params, "min_ask_depth", DEF_MIN_ASK_DEPTH)
    local min_sop = dec_param_any(params, "min_spot_open_bps", DEF_MIN_SOP)
    local alt_sop_scale = dec_param_any(params, "alt_sop_scale", DEF_ALT_SOP_SCALE)
    local btc_align_bps = dec_param_any(params, "btc_align_bps", DEF_BTC_ALIGN_BPS)
    local retry_cooldown_ms = int_param_num(params, "retry_cooldown_ms", 4000)
    local max_round_attempts = int_param_num(params, "max_round_attempts", 3)
    local assets_csv = (params and params.assets and params.assets ~= "") and tostring(params.assets) or "ALL"

    local markets = bk.markets() or {}
    local spot_now = {}
    local btc_sp = read_spot_dec("BTC:RAW") or read_spot_dec("BTC")
    if btc_sp ~= nil then
        spot_now["BTC"] = btc_sp
        if open_spot["BTC"] == nil then open_spot["BTC"] = btc_sp end
    end
    for _, m in ipairs(markets) do
        local sym = m.asset and string.upper(tostring(m.asset)) or nil
        if sym ~= nil then
            local sp = read_spot_dec(sym .. ":RAW") or read_spot_dec(sym)
            if sp ~= nil then
                spot_now[sym] = sp
                if open_spot[sym] == nil then open_spot[sym] = sp end
            end
        end
    end
    local btc_now_d = spot_now["BTC"]
    local btc_osp_d = open_spot["BTC"]

    for _, market in ipairs(markets) do
        local asset = market.asset and string.upper(tostring(market.asset)) or nil
        local cid = market.condition_id
        local sp = asset ~= nil and spot_now[asset] or nil
        local osp = asset ~= nil and open_spot[asset] or nil
        local att = cid ~= nil and attempt_cond[cid] or nil
        local retry_ok = (att == nil)
            or (att.count < max_round_attempts and (now_ms - att.last_ms) >= retry_cooldown_ms)
        if asset_allowed(asset, assets_csv) and cid ~= nil and sp ~= nil and osp ~= nil
            and dec_cmp_safe(osp, DEC_ZERO) > 0
            and not filled_cond[cid] and not held_map[cid] and retry_ok
        then
            local tl_ok
            local is_late
            if market.expires_at_ms ~= nil and market.expires_at_ms > 0 then
                local m_tl_ms = market.expires_at_ms - now_ms
                tl_ok = m_tl_ms >= (min_tl * 1000) and m_tl_ms <= (max_tl * 1000)
                is_late = m_tl_ms <= 45000
            else
                local m_tl = round.time_left_sec
                tl_ok = m_tl >= min_tl and m_tl <= max_tl
                is_late = m_tl <= 45
            end
            if not tl_ok then
                bump(rej, "tl_window")
            else
                local legs = {
                    { token = market.up_token, is_up = true },
                    { token = market.down_token, is_up = false },
                }
                for i = 1, #legs do
                    local tok = legs[i].token
                    local is_up = legs[i].is_up
                    if tok ~= nil then
                        local b = bk.book(tok)
                        if b == nil or b.fresh ~= true then
                            bump(rej, "book_stale")
                        else
                            local bb = dec_parse_any(b.best_bid)
                            local ba = dec_parse_any(b.best_ask)
                            local ad = dec_parse_any(b.ask_depth) or DEC_ZERO
                            if bb == nil or ba == nil
                                or dec_cmp_safe(bb, DEC_ZERO) <= 0
                                or dec_cmp_safe(ba, bb) < 0
                                or dec_cmp_safe(ad, min_ask_depth) < 0
                            then
                                bump(rej, "depth")
                            else
                                local spread = dec_sub(ba, bb)
                                local req_sop = (asset == "BTC")
                                    and min_sop
                                    or dec_mul_safe(min_sop, alt_sop_scale)
                                local btc_ok = (asset == "BTC")
                                    or (btc_now_d ~= nil and btc_osp_d ~= nil
                                        and dec_cmp_safe(btc_osp_d, DEC_ZERO) > 0
                                        and dec_bps_cmp(btc_now_d, btc_osp_d, is_up, btc_align_bps) >= 0)
                                local ba_minus_tick = dec_sub(ba, DEC_TICK)
                                local maker_px = (dec_cmp_safe(ba, bb) > 0 and dec_cmp_safe(ba_minus_tick, bb) < 0)
                                    and ba_minus_tick
                                    or bb
                                local eff_max_px = (is_late and dec_cmp_safe(max_px, DEC_LATE_MAX_PX) < 0)
                                    and DEC_LATE_MAX_PX
                                    or max_px
                                local spread_ok = dec_cmp_safe(spread, max_spread) <= 0
                                local px_ok = dec_cmp_safe(maker_px, min_px) >= 0
                                    and dec_cmp_safe(maker_px, eff_max_px) <= 0
                                    and dec_cmp_safe(ba, eff_max_px) <= 0
                                local sop_ok = dec_bps_cmp(sp, osp, is_up, req_sop) >= 0
                                if btc_ok and spread_ok and px_ok and sop_ok then
                                    attempt_cond[cid] = {
                                        count = (att and att.count or 0) + 1,
                                        last_ms = now_ms,
                                    }
                                    out.entries[#out.entries + 1] = {
                                        token = tok,
                                        price = fmt_px_dec(maker_px),
                                        reason = "mined-panic-flight-winner-g1-1",
                                    }
                                    break
                                elseif not btc_ok then
                                    bump(rej, "btc_align")
                                elseif not spread_ok then
                                    bump(rej, "spread")
                                elseif not px_ok then
                                    bump(rej, "px_band")
                                else
                                    bump(rej, "sop_band")
                                end
                            end
                        end
                    end
                end
            end
        elseif asset_allowed(asset, assets_csv) and cid ~= nil
            and not filled_cond[cid] and not held_map[cid] and retry_ok
        then
            bump(rej, "no_spot")
        end
    end
    out.rejects = rej
    return out
end

function bk_thesis_death(h)
    if type(h) ~= "table" or type(h.token_id) ~= "string" or type(h.condition_id) ~= "string" then
        return false
    end
    local round = bk.round()
    if round == nil or type(round.time_left_sec) ~= "number" or round.time_left_sec < 30 then
        return false
    end
    local markets = bk.markets() or {}
    local asset, is_up = nil, nil
    for _, m in ipairs(markets) do
        if m.condition_id == h.condition_id then
            asset = m.asset and string.upper(tostring(m.asset)) or nil
            if m.up_token == h.token_id then
                is_up = true
            elseif m.down_token == h.token_id then
                is_up = false
            end
            break
        end
    end
    if asset == nil or is_up == nil then return false end
    local sp = read_spot_dec(asset .. ":RAW") or read_spot_dec(asset)
    local osp = open_spot[asset]
    if sp == nil or osp == nil or dec_cmp_safe(osp, DEC_ZERO) <= 0 then return false end
    return dec_bps_cmp(sp, osp, is_up, DEC_THESIS_DEATH_BPS) <= 0
end
