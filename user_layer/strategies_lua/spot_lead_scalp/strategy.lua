-- spot_lead_scalp — Spot-Impulse Second-Order Momentum Scalper
--
-- Targets the 0.35-0.65 high-Gamma zone when Binance spot prints a clean 3s
-- impulse (>= min_spot_impulse_bps) while binary spread remains tight.
-- Exits immediately on 2-tick trailing giveback, 2s spot-slope flip,
-- hard -sl_ticks stop, or max_hold_sec time stop.

BK_THESIS_DEATH_ENABLE = true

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

local spot_hist = {}     -- asset -> { { t = ms, p = num } }
local entry_at = {}      -- token -> ms
local peak_bid = {}      -- token -> best bid seen while held
local last_entry = {}    -- token -> ms
local last_exit = {}     -- token -> ms
local round_entries = {} -- condition_id -> count
local slot_seen = nil

local function num_param(params, key, fallback)
    local v = params and tonumber(params[key]) or nil
    return v ~= nil and v or fallback
end

local function int_param(params, key, fallback)
    local v = params and tonumber(params[key]) or nil
    return v ~= nil and math.floor(v) or fallback
end

local function fmt_px(p)
    local clamped = math.max(0.01, math.min(0.99, p))
    return string.format("%.2f", math.floor(clamped * 100 + 0.5) / 100)
end

local function record_spot(asset, now_ms)
    if asset == nil or bk.spot == nil or now_ms <= 0 then return nil end
    local sp = tonumber(bk.spot(asset))
    if sp == nil or sp <= 0 then return nil end
    local h = spot_hist[asset]
    if h == nil then
        h = {}
        spot_hist[asset] = h
    end
    local last = h[#h]
    if last == nil or (now_ms - last.t) >= 250 then
        h[#h + 1] = { t = now_ms, p = sp }
        while #h > 1 and (now_ms - h[1].t) > 5000 do
            table.remove(h, 1)
        end
    end
    return sp
end

local function spot_move_bps(asset, window_ms, cur_sp, now_ms)
    local h = spot_hist[asset]
    if h == nil or #h < 2 or cur_sp == nil or cur_sp <= 0 then return 0 end
    local ref = nil
    for i = 1, #h do
        if (now_ms - h[i].t) <= window_ms then
            ref = h[i].p
            break
        end
    end
    if ref == nil or ref <= 0 then return 0 end
    return (cur_sp - ref) / ref * 10000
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

local function market_for_token(token)
    for _, m in ipairs(bk.markets()) do
        if m.up_token == token then return m, true end
        if m.down_token == token then return m, false end
    end
    return nil, true
end

function bk_on_round(round)
    if round ~= nil and round.slot ~= nil and round.slot ~= slot_seen then
        entry_at = {}
        peak_bid = {}
        last_entry = {}
        last_exit = {}
        round_entries = {}
        slot_seen = round.slot
    end
end

function bk_evaluate()
    local out = { entries = {}, exits = {}, breaks = {} }
    local round = bk.round()
    if round == nil or round.slot == nil or round.time_left_sec == nil then
        return out
    end
    if slot_seen ~= round.slot then
        entry_at = {}
        peak_bid = {}
        last_entry = {}
        last_exit = {}
        round_entries = {}
        slot_seen = round.slot
    end

    local now_ms = (bk.now_ms and bk.now_ms()) or tonumber(round.now_ms) or 0
    if now_ms <= 0 then
        return out
    end
    local params = bk.params() or {}
    local min_px = num_param(params, "min_px", 0.35)
    local max_px = num_param(params, "max_px", 0.65)
    local min_impulse = num_param(params, "min_spot_impulse_bps", 15)
    local max_spread = num_param(params, "max_spread", 0.02)
    local trail_arm = num_param(params, "trail_arm_ticks", 0.03)
    local trail_give = num_param(params, "trail_giveback_ticks", 0.02)
    local sl_ticks = num_param(params, "sl_ticks", 0.03)
    local max_hold_ms = int_param(params, "max_hold_sec", 40) * 1000
    local min_tl = int_param(params, "min_time_left", 150)
    local cooldown_ms = int_param(params, "cooldown_sec", 20) * 1000
    local max_entries = int_param(params, "max_entries_per_round", 4)

    local held = held_index()
    for tok in pairs(entry_at) do
        if held[tok] == nil then
            entry_at[tok] = nil
            peak_bid[tok] = nil
            last_exit[tok] = now_ms
        end
    end

    -- 1) Fast trailing + slope-reversal exits
    for tok, row in pairs(held) do
        if entry_at[tok] == nil then entry_at[tok] = now_ms end
        local m, is_up = market_for_token(tok)
        local cur_sp = m ~= nil and record_spot(m.asset, now_ms) or nil
        local entry_px = tonumber(row.entry_price)
        local book = bk.book(tok)
        local bid = (book ~= nil and book.fresh == true) and tonumber(book.best_bid) or nil
        if entry_px ~= nil and entry_px > 0 and bid ~= nil and bid > 0 then
            if peak_bid[tok] == nil or bid > peak_bid[tok] then
                peak_bid[tok] = bid
            end
            local slope_2s = (m ~= nil) and spot_move_bps(m.asset, 2000, cur_sp, now_ms) or 0
            local slope_flipped = (is_up and slope_2s <= -5) or ((not is_up) and slope_2s >= 5)
            local trail_hit = (peak_bid[tok] >= entry_px + trail_arm)
                and (peak_bid[tok] - bid >= trail_give)
            if trail_hit then
                out.exits[#out.exits + 1] = { token = tok, reason = "trailing_stop", use_maker = true }
                last_exit[tok] = now_ms
            elseif bid <= entry_px - sl_ticks or slope_flipped then
                out.exits[#out.exits + 1] = { token = tok, reason = "stop_loss" }
                last_exit[tok] = now_ms
            elseif max_hold_ms > 0 and (now_ms - entry_at[tok]) >= max_hold_ms then
                out.exits[#out.exits + 1] = { token = tok, reason = "time_exit" }
                last_exit[tok] = now_ms
            elseif round.time_left_sec <= 90 then
                out.exits[#out.exits + 1] = { token = tok, reason = "time_exit" }
                last_exit[tok] = now_ms
            end
        end
    end

    if round.time_left_sec < min_tl then
        return out
    end

    -- 2) Enter on clean 3s spot impulse in 0.35-0.65 high-Gamma band
    for _, market in ipairs(bk.markets()) do
        local sp = record_spot(market.asset, now_ms)
        local cond = market.condition_id
        local used = (cond ~= nil and round_entries[cond]) or 0
        local up_held = market.up_token ~= nil and held[market.up_token] ~= nil
        local dn_held = market.down_token ~= nil and held[market.down_token] ~= nil
        if cond ~= nil and used < max_entries and not up_held and not dn_held and sp ~= nil then
            local mv_3s = spot_move_bps(market.asset, 3200, sp, now_ms)
            local target_tok = nil
            if mv_3s >= min_impulse then
                target_tok = market.up_token
            elseif mv_3s <= -min_impulse then
                target_tok = market.down_token
            end
            local exit_cooled = target_tok ~= nil
                and (last_exit[target_tok] == nil or (now_ms - last_exit[target_tok]) >= cooldown_ms)
            local entry_cooled = target_tok ~= nil
                and (last_entry[target_tok] == nil or (now_ms - last_entry[target_tok]) >= cooldown_ms)
            if target_tok ~= nil and exit_cooled and entry_cooled then
                local book = bk.book(target_tok)
                if book ~= nil and book.fresh == true then
                    local bid = tonumber(book.best_bid)
                    local ask = tonumber(book.best_ask)
                    if bid ~= nil and ask ~= nil and ask >= min_px and ask <= max_px then
                        local spread = ask - bid
                        if spread >= 0 and spread <= max_spread then
                            last_entry[target_tok] = now_ms
                            round_entries[cond] = used + 1
                            out.entries[#out.entries + 1] = {
                                token = target_tok,
                                price = fmt_px(ask),
                                reason = "spot-lead-scalp",
                            }
                        end
                    end
                end
            end
        end
    end

    return out
end
