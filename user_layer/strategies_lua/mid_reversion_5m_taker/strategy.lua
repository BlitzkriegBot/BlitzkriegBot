-- mid_reversion_5m_taker — Spot-Reclaim & Fair-Value Lag Contrarian 5m Taker.
-- Regime: ChopWhipsaw & CalmRange (tl 70-230s, px 0.42-0.58, Range token books).
-- Never catches underwater falling knives: enters ONLY AFTER underlying :RAW spot has
-- already reclaimed positive strike momentum (s_open >= +3 bps, r15 >= +7 bps, r5 >= +2.5 bps,
-- BTC aligned >= +3 bps) while the binary ask still lags >= 8c below calibrated Parkinson
-- Black-Scholes fair probability.
--
-- THESIS DEATH DECLARATION:
--   entry_thesis: Underlying spot has reclaimed positive strike momentum (sop >= +3 bps,
--                 r15 >= +7 bps, r5 >= +2.5 bps, BTC aligned) while the binary ask lags
--                 fair probability by >= 8c in the 0.42-0.58 convexity band.
--   death_rule:   Underlying spot collapses back below round strike (sop * dir <= -5.0 * scale bps)
--                 with >= 30s remaining.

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
local open_spot = {}
local spot_hist = {}
local tok_mid_hist = {}
local total_round_filled = 0
local last_global_attempt_ms = 0

local function num_param(params, key, fallback)
    local v = params and tonumber(params[key]) or nil
    return v ~= nil and v or fallback
end

local function int_param_num(params, key, fallback)
    local v = params and tonumber(params[key]) or nil
    return v ~= nil and math.floor(v) or fallback
end

local function asset_allowed(asset, csv)
    if asset == nil then return false end
    local up = string.upper(tostring(asset))
    if csv == nil or csv == "" or string.upper(csv) == "ALL" then return true end
    for tok in string.gmatch(string.upper(csv), "[^,%s]+") do
        if tok == up then return true end
    end
    return false
end

local function strict_taker_px(ask, max_px, slip_ticks)
    local cap = math.min(0.99, max_px)
    local p = math.min(cap, ask + 0.01 * math.max(0, slip_ticks))
    local clamped = math.max(0.01, math.min(0.99, p))
    return string.format("%.2f", math.floor(clamped * 100.0 + 0.5) / 100.0)
end

local function read_spot_num(asset)
    if bk.spot == nil or asset == nil then return nil end
    local raw = bk.spot(asset .. ":RAW")
    if raw ~= nil then
        local v = tonumber(raw)
        if v ~= nil and v > 0 then return v end
    end
    local s = bk.spot(asset)
    if s ~= nil then
        local v = tonumber(s)
        if v ~= nil and v > 0 then return v end
    end
    return nil
end

local function record_spot(asset, now_ms)
    if asset == nil or now_ms <= 0 then return nil end
    local sp = read_spot_num(asset)
    if sp == nil then return nil end
    if open_spot[asset] == nil then open_spot[asset] = sp end
    local h = spot_hist[asset]
    if h == nil then h = {}; spot_hist[asset] = h end
    local n = #h
    if n == 0 or (now_ms - h[n].t) >= 1000 then
        h[n + 1] = { t = now_ms, p = sp }
        local cutoff = now_ms - 125000
        while #h > 2 and h[1].t < cutoff do
            table.remove(h, 1)
        end
    else
        h[n].p = sp
    end
    return sp
end

local function spot_open_ret_bps(asset, cur_sp)
    local op = open_spot[asset]
    if op == nil or op <= 0 or cur_sp == nil or cur_sp <= 0 then return nil end
    return ((cur_sp - op) / op) * 10000.0
end

local function spot_ret_bps(asset, cur_sp, now_ms, win_ms)
    local h = spot_hist[asset]
    if h == nil or #h < 2 or cur_sp == nil or cur_sp <= 0 then return 0.0 end
    local ref = h[1].p
    for i = #h, 1, -1 do
        if (now_ms - h[i].t) >= win_ms then
            ref = h[i].p
            break
        end
    end
    if ref == nil or ref <= 0 then return 0.0 end
    return ((cur_sp - ref) / ref) * 10000.0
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

local function held_index()
    local map = {}
    local hs = bk.holdings and bk.holdings() or {}
    if type(hs) ~= "table" then return map end
    for i = 1, #hs do
        local h = hs[i]
        if type(h) == "table" and type(h.token_id) == "string" then
            map[h.token_id] = h
        end
    end
    return map
end

local function record_tok_mid(tok, now_ms, bb, ba)
    if tok == nil or bb == nil or ba == nil or bb <= 0 or ba < bb then return end
    local mid = 0.5 * (bb + ba)
    local h = tok_mid_hist[tok]
    if h == nil then h = {}; tok_mid_hist[tok] = h end
    local n = #h
    if n == 0 or (now_ms - h[n].t) >= 1000 then
        h[n + 1] = { t = now_ms, p = mid }
        local cutoff = now_ms - 30000
        while #h > 2 and h[1].t < cutoff do
            table.remove(h, 1)
        end
    else
        h[n].p = mid
    end
end

local function tok_mid_mad(tok, now_ms, win_ms)
    local h = tok_mid_hist[tok]
    if h == nil or #h < 3 then return 0.0 end
    local cutoff = now_ms - win_ms
    local prev, sum_d, cnt = nil, 0.0, 0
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

local function pm_taker_fee(p)
    return 0.07 * p * (1.0 - p)
end

local function reset_slot(slot)
    if slot ~= nil and slot ~= slot_seen then
        open_spot = {}
        tok_mid_hist = {}
        filled_cond = {}
        attempt_cond = {}
        total_round_filled = 0
        last_global_attempt_ms = 0
        slot_seen = slot
    end
end

local function bump(t, k) t[k] = (t[k] or 0) + 1 end

function bk_on_round(round)
    if round ~= nil and round.slot ~= nil then
        reset_slot(round.slot)
    end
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

    local params = bk.params() or {}
    local min_px = num_param(params, "min_px", 0.42)
    local max_px = num_param(params, "max_px", 0.58)
    local min_tl = int_param_num(params, "min_time_left", 70)
    local max_tl = int_param_num(params, "max_time_left", 230)
    local min_reclaim_open_bps = num_param(params, "min_reclaim_open_bps", 3.0)
    local max_reclaim_open_bps = num_param(params, "max_reclaim_open_bps", 32.0)
    local min_spot_ret15_bps = num_param(params, "min_spot_ret15_bps", 7.0)
    local min_spot_ret5_bps = num_param(params, "min_spot_ret5_bps", 2.5)
    local min_bs_edge = num_param(params, "min_bs_edge", 0.08)
    local max_tok_mad = num_param(params, "max_tok_mad", 9.0)
    local btc_align_bps = num_param(params, "btc_align_bps", 3.0)
    local max_vol60_bps = num_param(params, "max_vol60_bps", 45.0)
    local max_spread = num_param(params, "max_spread", 0.03)
    local min_ask_depth = num_param(params, "min_ask_depth", 30.0)
    local max_pair_sum = num_param(params, "max_pair_sum", 1.04)
    local max_entries = int_param_num(params, "max_entries_per_round", 1)
    local taker_slip_ticks = int_param_num(params, "taker_slip_ticks", 1)
    local retry_cooldown_ms = int_param_num(params, "retry_cooldown_ms", 5000)
    local max_round_attempts = int_param_num(params, "max_round_attempts", 2)
    local assets_csv = (params and params.assets and params.assets ~= "") and tostring(params.assets) or "ALL"

    local markets = bk.markets()
    if markets == nil then out.rejects = rej; return out end
    local spot_now = {}
    local btc_sp = record_spot("BTC", now_ms)
    if btc_sp ~= nil then spot_now["BTC"] = btc_sp end
    for _, m in ipairs(markets) do
        local sym = m.asset and string.upper(tostring(m.asset)) or nil
        if sym ~= nil and spot_now[sym] == nil then
            spot_now[sym] = record_spot(sym, now_ms)
        end
        for _, tok in ipairs({ m.up_token, m.down_token }) do
            if tok ~= nil then
                local bk_m = bk.book(tok)
                if bk_m ~= nil and bk_m.fresh == true then
                    record_tok_mid(tok, now_ms, tonumber(bk_m.best_bid), tonumber(bk_m.best_ask))
                end
            end
        end
    end
    btc_sp = spot_now["BTC"]

    if round.time_left_sec < min_tl or round.time_left_sec > max_tl then
        bump(rej, "tl_window")
        out.rejects = rej
        return out
    end

    local held = held_index()
    for _, h in pairs(held) do
        if type(h) == "table" and h.condition_id ~= nil and not filled_cond[h.condition_id] then
            filled_cond[h.condition_id] = true
            total_round_filled = total_round_filled + 1
        end
    end
    if total_round_filled >= max_entries then
        out.rejects = rej
        return out
    end
    if last_global_attempt_ms > 0 and (now_ms - last_global_attempt_ms) < retry_cooldown_ms then
        out.rejects = rej
        return out
    end

    for _, market in ipairs(markets) do
        local asset = market.asset and string.upper(tostring(market.asset)) or nil
        local sp = asset ~= nil and spot_now[asset] or nil
        local cond = market.condition_id
        local att = cond ~= nil and attempt_cond[cond] or nil
        local retry_ok = (att == nil)
            or (att.count < max_round_attempts and (now_ms - att.last_ms) >= retry_cooldown_ms)
        local up_held = market.up_token ~= nil and held[market.up_token] ~= nil
        local dn_held = market.down_token ~= nil and held[market.down_token] ~= nil
        if asset_allowed(asset, assets_csv) and cond ~= nil and sp ~= nil
            and not filled_cond[cond] and retry_ok and not up_held and not dn_held
        then
            local m_tl = (market.expires_at_ms ~= nil and market.expires_at_ms > 0)
                and ((market.expires_at_ms - now_ms) / 1000)
                or round.time_left_sec
            local vol60 = spot_range_bps(asset, now_ms, 60000)
            if m_tl < min_tl or m_tl > max_tl then
                bump(rej, "tl_window")
            elseif vol60 > max_vol60_bps then
                bump(rej, "vol60")
            else
                local sop = spot_open_ret_bps(asset, sp)
                local sr15_raw = spot_ret_bps(asset, sp, now_ms, 15000)
                local sr5_raw = spot_ret_bps(asset, sp, now_ms, 5000)
                local btc_sop = (btc_sp ~= nil) and spot_open_ret_bps("BTC", btc_sp) or nil
                if sop == nil then
                    bump(rej, "no_spot")
                else
                    local legs = {
                        { token = market.up_token, opp = market.down_token, ds = 1.0 },
                        { token = market.down_token, opp = market.up_token, ds = -1.0 },
                    }
                    for i = 1, #legs do
                        local tok = legs[i].token
                        local opp_tok = legs[i].opp
                        local ds = legs[i].ds
                        local s_signed = sop * ds
                        local sr15 = sr15_raw * ds
                        local sr5 = sr5_raw * ds
                        local btc_ok = (asset == "BTC")
                            or (btc_sop ~= nil and (btc_sop * ds) >= btc_align_bps)
                        if tok ~= nil then
                            if not (s_signed >= min_reclaim_open_bps and s_signed <= max_reclaim_open_bps) then
                                bump(rej, "sop_band")
                            elseif not (sr15 >= min_spot_ret15_bps) then
                                bump(rej, "r15")
                            elseif not (sr5 >= min_spot_ret5_bps) then
                                bump(rej, "r5")
                            elseif not btc_ok then
                                bump(rej, "btc_align")
                            else
                                local book = bk.book(tok)
                                local obook = opp_tok and bk.book(opp_tok) or nil
                                if book == nil or book.fresh ~= true then
                                    bump(rej, "book_stale")
                                else
                                    local bid = tonumber(book.best_bid)
                                    local ask = tonumber(book.best_ask)
                                    local ad = tonumber(book.ask_depth) or 0.0
                                    local oask = (obook and obook.fresh) and tonumber(obook.best_ask) or nil
                                    if bid == nil or ask == nil or bid <= 0 or ask < bid then
                                        bump(rej, "book_stale")
                                    elseif not (ask >= min_px and ask <= max_px) then
                                        bump(rej, "px_band")
                                    elseif (ask - bid) > (max_spread + 1e-9) then
                                        bump(rej, "spread")
                                    elseif oask ~= nil and (ask + oask) > max_pair_sum then
                                        bump(rej, "pair_sum")
                                    elseif ad < min_ask_depth then
                                        bump(rej, "depth")
                                    elseif tok_mid_mad(tok, now_ms, 20000) > max_tok_mad then
                                        bump(rej, "mad")
                                    else
                                        local fp = bs_fair_prob(s_signed, vol60, m_tl)
                                        if (fp - ask - pm_taker_fee(ask)) >= min_bs_edge then
                                            attempt_cond[cond] = {
                                                count = (att and att.count or 0) + 1,
                                                last_ms = now_ms,
                                            }
                                            last_global_attempt_ms = now_ms
                                            out.entries[#out.entries + 1] = {
                                                token = tok,
                                                price = strict_taker_px(ask, max_px, taker_slip_ticks),
                                                reason = "mid-reversion-5m-taker",
                                            }
                                            out.rejects = rej
                                            return out
                                        else
                                            bump(rej, "bs_edge")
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
    local td_min_tl = int_param_num(params, "td_min_tl", 30)
    local td_rev_bps = num_param(params, "td_rev_bps", -5.0)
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
    local sp = read_spot_num(asset)
    if sp == nil then return false end
    local s_open = spot_open_ret_bps(asset, sp)
    if s_open == nil then return false end
    local td_scale = (asset == "BTC") and 1.0 or 1.4
    return (s_open * dir_sign) <= (td_rev_bps * td_scale)
end
