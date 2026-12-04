-- fresh_breakout — late-mid breakout favorite on 5m binary rounds.
-- Observes fresh quotes throughout the round and records any leg that trades
-- at or below `neutral_cap` (default 0.55). During `min_time_left..max_time_left`
-- (default 45-60s), buys a leg priced inside `min_px..max_px` (default 0.94-0.97)
-- ONLY if that leg was previously seen <= `neutral_cap` earlier in the same
-- round AND has stayed continuously inside `min_px..max_px` for at least
-- `breakout_confirm_ms` (default 4000ms) to filter single-tick wick reversals.
--
-- One attempt per condition per round; holds to settlement.
--
-- THESIS DEATH DECLARATION (#961)
--   entry thesis : late-round favorite holds directional edge into settlement
--   enforcement  : bk_thesis_death returns false; near-settlement breakout positions hold to settlement

local thesis_breach_since = {}
local thesis_slot_seen = nil

function bk_thesis_death(h)
    local params = bk.params and bk.params() or {}
    local exit_bid = tonumber(params["thesis_exit_bid"])
    if exit_bid == nil then exit_bid = 0 end
    local drop_pct = tonumber(params["thesis_exit_drop_pct"])
    if drop_pct == nil then drop_pct = 35 end
    if h == nil or h.token_id == nil then
        return false
    end
    local floor_px = (exit_bid > 0) and exit_bid or 0
    local entry_px = tonumber(h.entry_price)
    if drop_pct > 0 and entry_px ~= nil and entry_px > 0 then
        local rel_floor = entry_px * (1 - drop_pct / 100)
        if rel_floor > floor_px then
            floor_px = rel_floor
        end
    end
    if floor_px <= 0 then
        return false
    end
    local round = bk.round and bk.round() or nil
    if round ~= nil and round.slot ~= nil and round.slot ~= thesis_slot_seen then
        thesis_breach_since = {}
        thesis_slot_seen = round.slot
    end
    local book = bk.book and bk.book(h.token_id) or nil
    if book == nil or book.fresh ~= true then
        return false
    end
    local bid = tonumber(book.best_bid)
    local mid = tonumber(book.mid)
    local has_bid = bid ~= nil and bid > 0
    local has_mid = mid ~= nil and mid > 0
    if not has_bid and not has_mid then
        return false
    end
    local breached = false
    if has_bid and has_mid then
        breached = (bid <= floor_px) and (mid <= floor_px)
    elseif has_mid then
        breached = (mid <= floor_px)
    else
        breached = (bid <= floor_px)
    end
    if not breached then
        thesis_breach_since[h.token_id] = nil
        return false
    end
    local confirm_ms = tonumber(params["thesis_exit_confirm_ms"])
    if confirm_ms == nil then confirm_ms = 0 end
    local now_ms = bk.now_ms and bk.now_ms() or nil
    if confirm_ms <= 0 or now_ms == nil then
        return true
    end
    local since = thesis_breach_since[h.token_id]
    if since == nil then
        thesis_breach_since[h.token_id] = now_ms
        return false
    end
    return (now_ms - since) >= confirm_ms
end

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

local quoted = {}
local seen_low = {}
local breakout_since = {}
local breakout_peak = {}
local slot_seen = nil

local spot_open = {}
local spot_hist = {}

local function observe_spot(asset)
    if asset == nil or bk.spot == nil then return nil, nil end
    local sp = tonumber(bk.spot(asset))
    if sp == nil or sp <= 0 then return nil, nil end
    if spot_open[asset] == nil then
        spot_open[asset] = sp
    end
    local now_ms = bk.now_ms and bk.now_ms() or nil
    if now_ms ~= nil then
        local h = spot_hist[asset]
        if h == nil then
            h = {}
            spot_hist[asset] = h
        end
        local last = h[#h]
        if last == nil or (now_ms - last.t) >= 500 then
            h[#h + 1] = { t = now_ms, p = sp }
            while #h > 1 and (now_ms - h[1].t) > 60000 do
                table.remove(h, 1)
            end
        end
    end
    return sp, spot_open[asset]
end

local function spot_range_60s_bps(asset)
    local h = spot_hist[asset]
    if h == nil or #h < 2 then return 0 end
    local hi, lo = h[1].p, h[1].p
    for i = 2, #h do
        local p = h[i].p
        if p > hi then hi = p end
        if p < lo then lo = p end
    end
    if lo <= 0 then return 0 end
    return (hi - lo) / lo * 10000
end

local function spot_slope_ok(asset, is_up, sp)
    local now_ms = bk.now_ms and bk.now_ms() or nil
    local h = spot_hist[asset]
    if now_ms == nil or h == nil or #h == 0 then return true end
    local ref = nil
    for i = 1, #h do
        local age = now_ms - h[i].t
        if age >= 1500 and age <= 5000 then
            ref = h[i].p
            break
        end
    end
    if ref == nil or ref <= 0 then return true end
    local slope_bps = is_up and ((sp - ref) / ref * 10000) or ((ref - sp) / ref * 10000)
    return slope_bps >= -1.0
end

local function spot_buffer_ok(asset, is_up, min_bps, max_vol_60s)
    local sp, so = observe_spot(asset)
    if sp == nil or so == nil or so <= 0 then
        return true
    end
    local vol60 = spot_range_60s_bps(asset)
    if max_vol_60s > 0 and vol60 >= max_vol_60s then
        return false
    end
    local req_bps = math.max(min_bps, vol60 * 0.5)
    if req_bps <= 0 then return true end
    local bps = is_up and ((sp - so) / so * 10000) or ((so - sp) / so * 10000)
    if bps < req_bps then return false end
    return spot_slope_ok(asset, is_up, sp)
end

local function micro_ok(book, min_obi, min_bid_depth)
    if min_obi ~= nil and book.obi ~= nil then
        local obi = tonumber(book.obi)
        if obi ~= nil and obi < min_obi then return false end
    end
    if min_bid_depth > 0 and book.bid_depth ~= nil then
        local bd = tonumber(book.bid_depth)
        if bd ~= nil and bd < min_bid_depth then return false end
    end
    return true
end


local function int_p(params, name, fallback)
    local n = tonumber(params[name])
    if n == nil then return fallback end
    return math.floor(n)
end

local function num_p(params, name, fallback)
    local n = tonumber(params[name])
    if n == nil then return fallback end
    return n
end

local function key_of(slot, id)
    return tostring(slot) .. "\0" .. (id or "")
end

local function held_index()
    local map = {}
    local hs = bk.holdings and bk.holdings() or {}
    if type(hs) ~= "table" then return map end
    for i = 1, #hs do
        local h = hs[i]
        if type(h) == "table" and type(h.token_id) == "string" then
            map[h.token_id] = true
        end
    end
    return map
end

function bk_on_round(round)
    if round ~= nil and round.slot ~= nil and round.slot ~= slot_seen then
        quoted = {}
        seen_low = {}
        breakout_since = {}
        breakout_peak = {}
        spot_open = {}
        spot_hist = {}
        slot_seen = round.slot
    end
end

local function spread_ok_for(book, max_spread, zero_dec)
    if max_spread == nil or zero_dec == nil or dec_cmp(max_spread, zero_dec) <= 0 then
        return true
    end
    local bid_d = dec_parse(book.best_bid)
    local ask_d = dec_parse(book.best_ask)
    if bid_d == nil or ask_d == nil then
        return false
    end
    local sp = dec_sub(ask_d, bid_d)
    return dec_cmp(sp, zero_dec) >= 0 and dec_cmp(sp, max_spread) <= 0
end

function bk_evaluate()
    local out = { entries = {}, exits = {}, breaks = {} }
    local round = bk.round()
    if round == nil or round.time_left_sec == nil or round.slot == nil then
        return out
    end
    if slot_seen ~= round.slot then
        quoted = {}
        seen_low = {}
        breakout_since = {}
        breakout_peak = {}
        spot_open = {}
        spot_hist = {}
        slot_seen = round.slot
    end

    local params = bk.params()
    local maker = int_p(params, "maker_entry", 0) == 1
    local cap = num_p(params, "neutral_cap", 0.55)
    local lo = num_p(params, "min_px", 0.85)
    local hi = num_p(params, "max_px", 0.92)
    local t_min = int_p(params, "min_time_left", 30)
    local t_max = int_p(params, "max_time_left", 60)
    local confirm_ms = int_p(params, "breakout_confirm_ms", 3000)
    local min_spot_bps = num_p(params, "min_spot_buffer_bps", 10)
    local max_vol_60s = num_p(params, "max_spot_vol_60s_bps", 45)
    local min_obi = num_p(params, "min_obi", 0.15)
    local min_bid_depth = num_p(params, "min_bid_depth", 50)
    local max_spread_raw = (params ~= nil and params["max_spread"] ~= nil) and tostring(params["max_spread"]) or "0.03"
    local max_spread = dec_parse(max_spread_raw) or dec_parse("0.03")
    local zero_dec = dec_parse("0")
    local now_ms = bk.now_ms and bk.now_ms() or nil
    local tl = round.time_left_sec
    local in_window = tl >= t_min and tl <= t_max
    local held = held_index()

    for _, market in ipairs(bk.markets()) do
        local cond = market.condition_id
        if cond ~= nil then
            observe_spot(market.asset)
            -- Observe neutral-zone touches across the round, but only accumulate
            -- breakout dwell inside the active entry window with valid spread,
            -- spot buffer/slope, and non-reversing book price.
            local legs = { market.up_token, market.down_token }
            for i = 1, #legs do
                local tok = legs[i]
                local tok_key = tok ~= nil and key_of(round.slot, tok) or nil
                local book = tok ~= nil and bk.book(tok) or nil
                if book ~= nil and book.fresh == true then
                    local ask_n = tonumber(book.best_ask)
                    if ask_n ~= nil and ask_n <= cap then
                        seen_low[tok_key] = true
                    end
                    local px_n = tonumber(maker and book.best_bid or book.best_ask)
                    local dwell_ok = in_window
                        and seen_low[tok_key] == true
                        and px_n ~= nil and px_n >= lo and px_n <= hi
                        and spread_ok_for(book, max_spread, zero_dec)
                        and micro_ok(book, min_obi, min_bid_depth)
                        and spot_buffer_ok(market.asset, i == 1, min_spot_bps, max_vol_60s)
                    if dwell_ok then
                        local prev_peak = breakout_peak[tok_key]
                        if prev_peak ~= nil and (prev_peak - px_n) > 0.02 then
                            -- Falling knife inside band: reset dwell timer.
                            breakout_since[tok_key] = now_ms
                            breakout_peak[tok_key] = px_n
                        else
                            if now_ms ~= nil and breakout_since[tok_key] == nil then
                                breakout_since[tok_key] = now_ms
                            end
                            if prev_peak == nil or px_n > prev_peak then
                                breakout_peak[tok_key] = px_n
                            end
                        end
                    else
                        breakout_since[tok_key] = nil
                        breakout_peak[tok_key] = nil
                    end
                elseif tok_key ~= nil then
                    breakout_since[tok_key] = nil
                    breakout_peak[tok_key] = nil
                end
            end

            local k = key_of(round.slot, cond)
            local st = quoted[k]
            local up_held = market.up_token ~= nil and held[market.up_token]
            local dn_held = market.down_token ~= nil and held[market.down_token]
            if st ~= nil and st.token ~= nil and held[st.token] then
                st.filled = true
            end
            if tl < t_min or tl > t_max then
                if maker and st ~= nil and st.token ~= nil and not st.filled and not st.cancelled then
                    out.breaks[#out.breaks + 1] = {
                        token = st.token,
                        broken_price = st.price,
                    }
                    st.cancelled = true
                end
            elseif st == nil and not up_held and not dn_held then
                local best = nil
                for i = 1, #legs do
                    local token = legs[i]
                    local tok_key = token ~= nil and key_of(round.slot, token) or nil
                    local confirmed = confirm_ms <= 0
                        or (now_ms ~= nil
                            and tok_key ~= nil
                            and breakout_since[tok_key] ~= nil
                            and (now_ms - breakout_since[tok_key]) >= confirm_ms)
                    if token ~= nil and seen_low[tok_key] == true and confirmed and spot_buffer_ok(market.asset, i == 1, min_spot_bps, max_vol_60s) then
                        local book = bk.book(token)
                        if book ~= nil and book.fresh == true and spread_ok_for(book, max_spread, zero_dec) and micro_ok(book, min_obi, min_bid_depth) then
                            local px = maker and book.best_bid or book.best_ask
                            local n = tonumber(px)
                            if n ~= nil and n >= lo and n <= hi and (best == nil or n > best.n) then
                                best = { token = token, price = px, n = n }
                            end
                        end
                    end
                end
                if best ~= nil then
                    quoted[k] = { token = best.token, price = best.price, filled = false, cancelled = false }
                    out.entries[#out.entries + 1] = {
                        token = best.token,
                        price = best.price,
                        reason = maker and "late-maker" or "late-taker",
                    }
                end
            end
        end
    end
    return out
end
