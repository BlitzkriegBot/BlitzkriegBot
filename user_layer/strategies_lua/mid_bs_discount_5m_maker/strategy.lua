-- mid_bs_discount_5m_maker — Mid-Band BS-Discount 5m Maker.
-- Regime: Normal/Elevated macro x (CalmRange | TrendClean | VolExpansion | ChopWhipsaw) x (DeadCalm | Active | HighVol) x (Range | TrendUp | Volatile)
-- Mid-Band BS-Discount 5m Maker: passive maker quoting 0.48-0.65 early in 5m rounds across BTC, ETH, SOL, XRP, DOGE, and BNB (sop >= 6 bps, bs_edge >= 0.05, spread <= 0.04, mad <= 0.025).
--
-- THESIS DEATH DECLARATION:
--   entry_thesis: Enter undervalued 0.48-0.65 side as 0%-fee Maker early in 5m round (tl 120-280s) when Black-Scholes fair prob exceeds passive quote by >= 0.05, holding to settlement.
--   death_rule:   Underlying spot reverses <= -4.0 bps or 15s return <= -8.0 bps with >= 240s remaining.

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

local slot_seen = nil
local filled_cond = {}
local attempt_cond = {}
local spot_open = {}
local spot_hist = {}
local tok_mid_hist = {}

local function num_param(params, key, fallback)
    local v = params and tonumber(params[key]) or nil
    return v ~= nil and v or fallback
end

local function int_param_num(params, key, fallback)
    return math.floor(num_param(params, key, fallback) + 0.5)
end

local function str_param(params, key, fallback)
    local v = params and params[key] or nil
    if v == nil or tostring(v) == "" then return fallback end
    return tostring(v)
end

local function asset_allowed(asset, csv)
    if asset == nil then return false end
    local target = string.upper(tostring(asset))
    for part in string.gmatch(csv, "[^,]+") do
        local clean = string.upper(string.match(part, "^%s*(.-)%s*$"))
        if clean == target or clean == "ALL" or clean == "*" then return true end
    end
    return false
end

local function fmt_px(p)
    local clamped = math.max(0.01, math.min(0.99, p))
    return string.format("%.2f", math.floor(clamped * 100.0 + 0.5) / 100.0)
end

local function marketable_taker_px(ba, px_max, slip_ticks)
    local ceil_c = math.ceil(ba * 100.0 - 1e-9) / 100.0
    local ticks = tonumber(slip_ticks) or 1
    if ticks < 0 then ticks = 0 end
    if ticks > 5 then ticks = 5 end
    local lim = ceil_c + (ticks * 0.01)
    if lim > px_max then lim = px_max end
    if lim < 0.01 then lim = 0.01 end
    if lim > 0.99 then lim = 0.99 end
    return string.format("%.2f", lim)
end

local function read_spot(asset)
    if bk.spot == nil or asset == nil then return nil end
    local raw = bk.spot(asset .. ":RAW")
    if raw ~= nil then
        local v = tonumber(raw)
        if v ~= nil and v > 0 then return v end
    end
    local sp = bk.spot(asset)
    if sp ~= nil then
        local v = tonumber(sp)
        if v ~= nil and v > 0 then return v end
    end
    return nil
end

local function record_spot(asset, now_ms)
    if asset == nil or now_ms <= 0 then return nil end
    local sp = read_spot(asset)
    if sp == nil then return nil end
    if spot_open[asset] == nil then spot_open[asset] = sp end
    local h = spot_hist[asset]
    if h == nil then h = {}; spot_hist[asset] = h end
    local n = #h
    if n == 0 or (now_ms - h[n].t) >= 1000 then
        h[n + 1] = { t = now_ms, p = sp }
        local cutoff = now_ms - 190000
        while #h > 2 and h[1].t < cutoff do
            table.remove(h, 1)
        end
    else
        h[n].p = sp
    end
    return sp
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

local function spot_range_bps(asset, now_ms, win_ms)
    local h = spot_hist[asset]
    if h == nil or #h < 2 then return 0.0 end
    local cutoff = now_ms - win_ms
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

local function record_tok_mid(tok, now_ms, bb, ba)
    if tok == nil or bb == nil or ba == nil or bb <= 0 or ba < bb then return end
    local mid = 0.5 * (bb + ba)
    local h = tok_mid_hist[tok]
    if h == nil then h = {}; tok_mid_hist[tok] = h end
    local n = #h
    if n == 0 or (now_ms - h[n].t) >= 1000 then
        h[n + 1] = { t = now_ms, p = mid }
        local cutoff = now_ms - 35000
        while #h > 2 and h[1].t < cutoff do
            table.remove(h, 1)
        end
    else
        h[n].p = mid
    end
end

local function tok_mid_mad(tok, now_ms, win_ms)
    local h = tok_mid_hist[tok]
    if h == nil or #h < 2 then return 0.0 end
    local cutoff = now_ms - win_ms
    local prev = nil
    local sum_d = 0.0
    local cnt = 0
    for i = 1, #h do
        local pt = h[i]
        if pt.t >= cutoff then
            if prev ~= nil then
                sum_d = sum_d + math.abs(pt.p - prev)
                cnt = cnt + 1
            end
            prev = pt.p
        end
    end
    if cnt < 2 then return 0.0 end
    return sum_d / cnt
end

local function norm_cdf(x)
    local sign = 1.0
    if x < 0 then sign = -1.0; x = -x end
    local t = 1.0 / (1.0 + 0.2316419 * x)
    local poly = t * (0.319381530 + t * (-0.356563782 + t * (1.781477937 + t * (-1.821255978 + t * 1.330274429))))
    local pdf = 0.3989422804014327 * math.exp(-0.5 * x * x)
    local cdf = 1.0 - pdf * poly
    return (sign > 0) and cdf or (1.0 - cdf)
end

local function bs_fair_prob(signed_sop_bps, v60_range_bps, tl_sec)
    if tl_sec <= 0 then
        return (signed_sop_bps > 0) and 1.0 or 0.0
    end
    local sigma_1m = math.max(v60_range_bps / 1.67, 3.0)
    local sigma_rem = sigma_1m * math.sqrt(tl_sec / 60.0)
    return norm_cdf(signed_sop_bps / math.max(sigma_rem, 1e-6))
end

local function pm_taker_fee(p)
    return 0.07 * p * (1.0 - p)
end

local function reset_slot(slot)
    if slot_seen ~= slot then
        filled_cond = {}
        attempt_cond = {}
        spot_open = {}
        tok_mid_hist = {}
        slot_seen = slot
    end
end

local function bump(t, k) t[k] = (t[k] or 0) + 1 end

function bk_on_round(round)
    if round == nil or round.slot == nil then return end
    reset_slot(round.slot)
end

function bk_on_book(_update) end

function bk_evaluate()
    local out = { entries = {}, exits = {}, breaks = {} }
    local rej = {}
    local round = bk.round()
    if round == nil or round.slot == nil or round.time_left_sec == nil then out.rejects = rej; return out end
    reset_slot(round.slot)
    local now_ms = (bk.now_ms and bk.now_ms()) or tonumber(round.now_ms) or 0
    if now_ms <= 0 then out.rejects = rej; return out end

    local hs = bk.holdings() or {}
    local held_map = {}
    for _, h in ipairs(hs) do
        if h.condition_id ~= nil then
            held_map[h.condition_id] = true
            filled_cond[h.condition_id] = true
        end
    end

    local params = bk.params() or {}
    local assets_csv = str_param(params, "assets", "BTC,ETH,SOL,XRP,DOGE,BNB")
    local min_tl = int_param_num(params, "min_tl", 120)
    local max_tl = int_param_num(params, "max_tl", 280)
    local min_sop = num_param(params, "min_sop", 6.0)
    local btc_align_bps = num_param(params, "btc_align_bps", 2.0)
    local min_btc_sop = num_param(params, "min_btc_sop", 0.0)
    local min_btc_r15 = num_param(params, "min_btc_r15", -100.0)
    local min_r15 = num_param(params, "min_r15", 0.0)
    local min_r30 = num_param(params, "min_r30", -100.0)
    local min_r5 = num_param(params, "min_r5", -100.0)
    local px_min = num_param(params, "px_min", 0.48)
    local px_max = num_param(params, "px_max", 0.65)
    local max_spread = num_param(params, "max_spread", 0.04)
    local min_ask_depth = num_param(params, "min_ask_depth", 15.0)
    local max_tok_mad = num_param(params, "max_tok_mad", 0.025)
    local min_bs_edge = num_param(params, "min_bs_edge", 0.05)
    local taker_slip_ticks = int_param_num(params, "taker_slip_ticks", 0)
    local retry_cooldown_ms = int_param_num(params, "retry_cooldown_ms", 3500)
    local max_round_attempts = int_param_num(params, "max_round_attempts", 4)
    local is_maker = true
    local exclude_btc = false
    local use_btc_lead = false

    local markets = bk.markets()
    if markets == nil then out.rejects = rej; return out end
    record_spot("BTC", now_ms)
    for _, m in ipairs(markets) do
        if m.asset ~= nil then record_spot(string.upper(tostring(m.asset)), now_ms) end
        for _, tok in ipairs({ m.up_token, m.down_token }) do
            if tok ~= nil then
                local bm = bk.book(tok)
                if bm ~= nil and bm.fresh == true then
                    record_tok_mid(tok, now_ms, tonumber(bm.best_bid), tonumber(bm.best_ask))
                end
            end
        end
    end
    local btc_sop = spot_from_open_bps("BTC")
    local btc_r15 = spot_ret_bps("BTC", now_ms, 15000)

    for _, market in ipairs(markets) do
        local asset = market.asset and string.upper(tostring(market.asset)) or nil
        local cid = market.condition_id
        local att = cid ~= nil and attempt_cond[cid] or nil
        local retry_ok = (att == nil)
            or (att.count < max_round_attempts and (now_ms - att.last_ms) >= retry_cooldown_ms)
        if asset ~= nil and not (exclude_btc and asset == "BTC")
            and asset_allowed(asset, assets_csv) and cid ~= nil
            and not filled_cond[cid] and not held_map[cid] and retry_ok
        then
            local m_tl = (market.expires_at_ms ~= nil and market.expires_at_ms > 0)
                and ((market.expires_at_ms - now_ms) / 1000)
                or round.time_left_sec
            if m_tl < min_tl or m_tl > max_tl then
                bump(rej, "tl_window")
            else
                local sop = spot_from_open_bps(asset)
                if sop == nil then
                    bump(rej, "no_spot")
                elseif math.abs(sop) < min_sop then
                    bump(rej, "sop_band")
                else
                    local is_up = sop > 0
                    local dir_sign = is_up and 1.0 or -1.0
                    local btc_ok = true
                    if use_btc_lead then
                        btc_ok = (btc_sop ~= nil)
                            and ((btc_sop * dir_sign) >= min_btc_sop)
                            and ((btc_r15 * dir_sign) >= min_btc_r15)
                    elseif asset ~= "BTC" then
                        btc_ok = (btc_sop ~= nil) and ((btc_sop * dir_sign) >= btc_align_bps)
                    end
                    if not btc_ok then
                        bump(rej, "btc_align")
                    else
                        local r5 = spot_ret_bps(asset, now_ms, 5000) * dir_sign
                        local r15 = spot_ret_bps(asset, now_ms, 15000) * dir_sign
                        local r30 = spot_ret_bps(asset, now_ms, 30000) * dir_sign
                        if r5 < min_r5 or r15 < min_r15 or r30 < min_r30 then
                            bump(rej, "momentum")
                        else
                            local tok = is_up and market.up_token or market.down_token
                            local b = tok and bk.book(tok) or nil
                            if b == nil or b.fresh ~= true then
                                bump(rej, "book_stale")
                            else
                                local bb = tonumber(b.best_bid)
                                local ba = tonumber(b.best_ask)
                                local ad = tonumber(b.ask_depth) or 0.0
                                if bb == nil or ba == nil or bb <= 0 or ba <= bb then
                                    bump(rej, "book_stale")
                                elseif (ba - bb) > (max_spread + 1e-9) then
                                    bump(rej, "spread")
                                elseif ad < min_ask_depth then
                                    bump(rej, "depth")
                                elseif tok_mid_mad(tok, now_ms, 20000) > max_tok_mad then
                                    bump(rej, "mad")
                                else
                                    local v60 = spot_range_bps(asset, now_ms, 60000)
                                    local fair = bs_fair_prob(math.abs(sop), v60, m_tl)
                                    if is_maker then
                                        local qpx = ((ba - bb) >= 0.02 - 1e-9)
                                            and math.min(bb + 0.01, ba - 0.01)
                                            or bb
                                        qpx = math.floor(qpx * 100.0 + 0.5) / 100.0
                                        if not (qpx < (ba - 1e-9) and qpx >= (px_min - 1e-9) and qpx <= (px_max + 1e-9)) then
                                            bump(rej, "px_band")
                                        elseif (fair - qpx) < min_bs_edge then
                                            bump(rej, "bs_edge")
                                        else
                                            attempt_cond[cid] = {
                                                count = (att and att.count or 0) + 1,
                                                last_ms = now_ms,
                                            }
                                            out.entries[#out.entries + 1] = {
                                                token = tok,
                                                price = fmt_px(qpx),
                                                reason = "mid-bs-discount-5m-maker",
                                            }
                                        end
                                    else
                                        if not (ba >= (px_min - 1e-9) and ba <= (px_max + 1e-9)) then
                                            bump(rej, "px_band")
                                        elseif (fair - ba - pm_taker_fee(ba)) < min_bs_edge then
                                            bump(rej, "bs_edge")
                                        else
                                            attempt_cond[cid] = {
                                                count = (att and att.count or 0) + 1,
                                                last_ms = now_ms,
                                            }
                                            out.entries[#out.entries + 1] = {
                                                token = tok,
                                                price = marketable_taker_px(ba, px_max, taker_slip_ticks),
                                                reason = "mid-bs-discount-5m-maker",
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
    end
    out.rejects = rej
    return out
end

function bk_thesis_death(h)
    if type(h) ~= "table" or type(h.token_id) ~= "string" or type(h.condition_id) ~= "string" then
        return false
    end
    local params = bk.params() or {}
    local td_min_tl = int_param_num(params, "td_min_tl", 240)
    local td_rev_bps = num_param(params, "td_rev_bps", -4.0)
    local td_r15_bps = num_param(params, "td_r15_bps", -8.0)
    local td_check_btc = false
    local td_btc_rev_bps = num_param(params, "td_btc_rev_bps", -4.0)
    local round = bk.round()
    if round == nil or type(round.time_left_sec) ~= "number" or round.time_left_sec < td_min_tl then
        return false
    end
    local now_ms = (bk.now_ms and bk.now_ms()) or tonumber(round.now_ms) or 0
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
    if (sop * dir_sign) <= td_rev_bps then return true end
    if td_check_btc then
        local btc_sop = spot_from_open_bps("BTC")
        if btc_sop ~= nil and (btc_sop * dir_sign) <= td_btc_rev_bps then return true end
    elseif now_ms > 0 and td_r15_bps > -99.0 then
        local r15 = spot_ret_bps(asset, now_ms, 15000)
        if (r15 * dir_sign) <= td_r15_bps then return true end
    end
    return false
end
