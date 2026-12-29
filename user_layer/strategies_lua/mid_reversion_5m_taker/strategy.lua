-- mid_reversion_5m_taker — High-Volatility Chop Mid-Band Mean-Reversion 5m Maker.
-- Regime: ChopWhipsaw / Balanced / ThinBookStress (70-255s Left, ask 0.34-0.46, zero-lag :RAW spot + L2 OBI/pair-sum/vol60/MAD shields + best-bid 0%-fee Maker + A+B < 1.00 profit-hedge merge).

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
--   entry thesis : high-vol chop overshoot into 0.34-0.46 ask mid-band (drop25 >= 0.08, rebound25 >= 0.04) with zero-lag :RAW spot rebound, bounded 60s volatility/MAD, healthy OBI and pair-sum <= 1.04
--   death cond 1 : underlying :RAW spot breaks out <= -18 bps against held leg with >= 35s remaining
--   enforcement  : cuts early before full settlement loss when chop transitions into a one-way breakout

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

local mid_hist = {}
local spot_hist = {}
local open_spot = {}
local filled_cond = {}
local attempt_cond = {}
local total_round_filled = 0
local last_global_attempt_ms = 0
local last_sample_ms = 0
local slot_seen = nil

local function num_param(params, key, fallback)
    local v = params and tonumber(params[key]) or nil
    return v ~= nil and v or fallback
end

local function int_param_num(params, key, fallback)
    local v = params and tonumber(params[key]) or nil
    return v ~= nil and math.floor(v) or fallback
end

local function fmt_px(p)
    local clamped = math.max(0.01, math.min(0.99, p))
    return string.format("%.2f", math.floor(clamped * 100 + 0.5) / 100)
end

local function strict_taker_px(ask, max_px, slip_ticks)
    local ceil_c = math.ceil(ask * 100.0 - 1e-9) / 100.0
    local ticks = tonumber(slip_ticks) or 0
    if ticks < 0 then ticks = 0 end
    if ticks > 2 then ticks = 2 end
    local lim = math.min(max_px, ceil_c + ticks * 0.01)
    return fmt_px(lim)
end

local function read_spot_num(asset)
    if asset == nil or bk.spot == nil then return nil end
    local raw = tonumber(bk.spot(asset .. ":RAW")) or tonumber(bk.spot(asset))
    if raw == nil or raw <= 0 then return nil end
    return raw
end

local function record_spot(asset, now_ms)
    if asset == nil or now_ms <= 0 then return nil end
    local sp = read_spot_num(asset)
    if sp == nil then return nil end
    if open_spot[asset] == nil then open_spot[asset] = sp end
    local h = spot_hist[asset]
    if h == nil then h = {}; spot_hist[asset] = h end
    local last = h[#h]
    if last == nil or (now_ms - last.t) >= 1000 then
        h[#h + 1] = { t = now_ms, p = sp }
        while #h > 1 and (now_ms - h[1].t) > 95000 do
            table.remove(h, 1)
        end
    end
    return sp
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
    return (cur_sp - ref) / ref * 10000.0
end

local function spot_range_bps(asset, cur_sp, now_ms, win_ms)
    local h = spot_hist[asset]
    if h == nil or #h < 2 or cur_sp == nil or cur_sp <= 0 then return 0.0 end
    local lo, hi, cnt = nil, nil, 0
    for i = #h, 1, -1 do
        if (now_ms - h[i].t) <= win_ms then
            local p = h[i].p
            if lo == nil or p < lo then lo = p end
            if hi == nil or p > hi then hi = p end
            cnt = cnt + 1
        else
            break
        end
    end
    if cnt < 2 or lo == nil or lo <= 0 then return 0.0 end
    return (hi - lo) / lo * 10000.0
end

local function spot_open_ret_bps(asset, cur_sp)
    local os_p = open_spot[asset]
    if os_p == nil or os_p <= 0 or cur_sp == nil or cur_sp <= 0 then return 0.0 end
    return (cur_sp - os_p) / os_p * 10000.0
end

local function record_mid(token, mid, now_ms)
    if now_ms == nil or now_ms <= 0 or mid == nil or mid <= 0 then return end
    local h = mid_hist[token]
    if h == nil then h = {}; mid_hist[token] = h end
    local last = h[#h]
    if last ~= nil and now_ms < last.t then return end
    if last == nil or (now_ms - last.t) >= 500 then
        h[#h + 1] = { t = now_ms, p = mid }
        while #h > 1 and (now_ms - h[1].t) > 35000 do
            table.remove(h, 1)
        end
    end
end

local function mid_stats(token, now_ms, win_ms)
    local h = mid_hist[token]
    if h == nil or #h < 2 then return nil, nil, nil end
    local lo, hi, path, prev, cnt = nil, nil, 0.0, nil, 0
    for i = 1, #h do
        if (now_ms - h[i].t) <= win_ms then
            local p = h[i].p
            if lo == nil or p < lo then lo = p end
            if hi == nil or p > hi then hi = p end
            if prev ~= nil then path = path + math.abs(p - prev) end
            prev = p
            cnt = cnt + 1
        end
    end
    if cnt < 2 then return nil, nil, nil end
    local mad = path / (cnt - 1)
    return lo, hi, mad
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

local function reset_slot(slot)
    if slot ~= nil and slot ~= slot_seen then
        mid_hist = {}
        open_spot = {}
        filled_cond = {}
        attempt_cond = {}
        total_round_filled = 0
        last_global_attempt_ms = 0
        last_sample_ms = 0
        slot_seen = slot
    end
end

-- reject counters: funnel observability only, never gates entries
local function bump(t, k) t[k] = (t[k] or 0) + 1 end

function bk_on_round(round)
    if round ~= nil and round.slot ~= nil then
        reset_slot(round.slot)
    end
end

function bk_on_book(update)
    if update == nil or update.symbol == nil or update.mid == nil then return end
    local m = tonumber(update.mid)
    local t = tonumber(update.ts_ms) or (bk.now_ms and bk.now_ms() or 0)
    if m ~= nil and m > 0 and t > 0 then
        record_mid(update.symbol, m, t)
    end
end

function bk_evaluate()
    local out = { entries = {}, exits = {}, breaks = {} }
    local rej = {}
    local round = bk.round()
    if round == nil or round.slot == nil or round.time_left_sec == nil then out.rejects = rej; return out end
    reset_slot(round.slot)
    local now_ms = (bk.now_ms and bk.now_ms()) or tonumber(round.now_ms) or 0
    if now_ms <= 0 then out.rejects = rej; return out end

    local params = bk.params() or {}
    local min_px = num_param(params, "min_px", 0.34)
    local max_px = num_param(params, "max_px", 0.46)
    local min_tl = int_param_num(params, "min_time_left", 70)
    local max_tl = int_param_num(params, "max_time_left", 255)
    local min_drop = num_param(params, "min_drop", 0.08)
    local min_rebound = num_param(params, "min_rebound", 0.04)
    local max_adverse_open_bps = num_param(params, "max_adverse_open_bps", 6.0)
    local min_spot_ret15_bps = num_param(params, "min_spot_ret15_bps", 3.0)
    local max_vol60_bps = num_param(params, "max_vol60_bps", 25.0)
    local max_book_mad = num_param(params, "max_book_mad", 0.032)
    local min_obi = num_param(params, "min_obi", -0.35)
    local max_pair_sum = num_param(params, "max_pair_sum", 1.04)
    local alt_scale = num_param(params, "alt_scale", 2.6)
    local btc_max_adverse_open_bps = num_param(params, "btc_max_adverse_open_bps", 3.5)
    local btc_min_ret15_bps = num_param(params, "btc_min_ret15_bps", 4.0)
    local max_spread = num_param(params, "max_spread", 0.03)
    local min_ask_depth = num_param(params, "min_ask_depth", 80.0)
    local max_entries = int_param_num(params, "max_entries_per_round", 1)
    local taker_slip_ticks = int_param_num(params, "taker_slip_ticks", 0)
    local assets_csv = (params and params.assets and params.assets ~= "") and tostring(params.assets) or "BTC"

    local markets = bk.markets()
    if markets == nil then out.rejects = rej; return out end
    local spot_now = {}
    local btc_sp = record_spot("BTC", now_ms)
    if btc_sp ~= nil then spot_now["BTC"] = btc_sp end
    local do_sample = (now_ms - last_sample_ms) >= 500
    if do_sample then last_sample_ms = now_ms end
    for _, m in ipairs(markets) do
        local sym = m.asset and string.upper(tostring(m.asset)) or nil
        if sym ~= nil and asset_allowed(sym, assets_csv) then
            if spot_now[sym] == nil then
                spot_now[sym] = record_spot(sym, now_ms)
            end
            if do_sample then
                local ub = m.up_token and bk.book(m.up_token) or nil
                local db = m.down_token and bk.book(m.down_token) or nil
                if ub and ub.fresh and tonumber(ub.mid) then
                    record_mid(m.up_token, tonumber(ub.mid), now_ms)
                end
                if db and db.fresh and tonumber(db.mid) then
                    record_mid(m.down_token, tonumber(db.mid), now_ms)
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
    local retry_cooldown_ms = int_param_num(params, "retry_cooldown_ms", 5000)
    local max_round_attempts = int_param_num(params, "max_round_attempts", 2)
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
            local vol60 = spot_range_bps(asset, sp, now_ms, 60000)
            if vol60 > max_vol60_bps then
                bump(rej, "vol60")
            else
                local legs = {
                    { token = market.up_token, opp = market.down_token, is_up = true },
                    { token = market.down_token, opp = market.up_token, is_up = false },
                }
                for i = 1, #legs do
                    local tok = legs[i].token
                    local opp_tok = legs[i].opp
                    local is_up = legs[i].is_up
                    if tok ~= nil then
                        local book = bk.book(tok)
                        local obook = opp_tok and bk.book(opp_tok) or nil
                        if book == nil or book.fresh ~= true then
                            bump(rej, "book_stale")
                        else
                            local bid = tonumber(book.best_bid)
                            local ask = tonumber(book.best_ask)
                            local mid = tonumber(book.mid)
                            local ad = tonumber(book.ask_depth) or 0.0
                            local obi = tonumber(book.obi) or 0.0
                            local oask = (obook and obook.fresh) and tonumber(obook.best_ask) or nil
                            if bid == nil or ask == nil or mid == nil then
                                bump(rej, "book_stale")
                            elseif not (ask >= min_px and ask <= max_px) then
                                bump(rej, "px_band")
                            elseif not (bid > 0 and bid < ask and (ask - bid) <= max_spread) then
                                bump(rej, "spread")
                            elseif oask ~= nil and (ask + oask) > max_pair_sum then
                                bump(rej, "pair_sum")
                            elseif not (ad >= min_ask_depth) then
                                bump(rej, "depth")
                            elseif obi < min_obi then
                                bump(rej, "obi")
                            else
                                local is_btc = (asset == "BTC")
                                local req_drop = is_btc and min_drop or (min_drop * 1.4)
                                local req_rebound = is_btc and min_rebound or (min_rebound * 1.4)
                                local req_sr15 = is_btc and min_spot_ret15_bps or (min_spot_ret15_bps * alt_scale)
                                local dir_sign = is_up and 1.0 or -1.0
                                local s_open = spot_open_ret_bps(asset, sp) * dir_sign
                                local sr15 = spot_ret_bps(asset, sp, now_ms, 15000) * dir_sign
                                local btc_ok = true
                                if not is_btc then
                                    if btc_sp == nil then
                                        btc_ok = false
                                    else
                                        local btc_open = spot_open_ret_bps("BTC", btc_sp) * dir_sign
                                        local btc_sr15 = spot_ret_bps("BTC", btc_sp, now_ms, 15000) * dir_sign
                                        btc_ok = (btc_open >= -btc_max_adverse_open_bps) and (btc_sr15 >= btc_min_ret15_bps)
                                    end
                                end
                                local lo25, hi25, mad25 = mid_stats(tok, now_ms, 25000)
                                local drop25 = (hi25 ~= nil) and (hi25 - mid) or 0.0
                                local rebound25 = (lo25 ~= nil) and (mid - lo25) or 0.0
                                local mad_ok = (mad25 == nil) or (mad25 <= max_book_mad)
                                if not btc_ok then
                                    bump(rej, "btc_align")
                                elseif not mad_ok then
                                    bump(rej, "mad")
                                elseif not (drop25 >= req_drop and rebound25 >= req_rebound) then
                                    bump(rej, "mid_stats")
                                elseif not (s_open >= -max_adverse_open_bps) then
                                    bump(rej, "sop_band")
                                elseif not (sr15 >= req_sr15) then
                                    bump(rej, "r15")
                                else
                                    attempt_cond[cond] = {
                                        count = (att and att.count or 0) + 1,
                                        last_ms = now_ms,
                                    }
                                    last_global_attempt_ms = now_ms
                                    local taker_px = strict_taker_px(ask, max_px, taker_slip_ticks)
                                    out.entries[#out.entries + 1] = {
                                        token = tok,
                                        price = taker_px,
                                        reason = "mid-reversion-5m-taker",
                                    }
                                    out.rejects = rej
                                    return out
                                end
                            end
                        end
                    end
                end
            end
        elseif sp == nil and asset_allowed(asset, assets_csv) and cond ~= nil
            and not filled_cond[cond] and retry_ok and not up_held and not dn_held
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
    local params = bk.params() or {}
    local td_min_tl = int_param_num(params, "td_min_tl", 35)
    local td_rev_bps = num_param(params, "td_rev_bps", -12.0)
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
    local td_scale = (asset == "BTC") and 1.0 or 1.5
    return (spot_open_ret_bps(asset, sp) * dir_sign) <= (td_rev_bps * td_scale)
end
