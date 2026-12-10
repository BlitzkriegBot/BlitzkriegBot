-- elevated_dual_5m_maker — Elevated-Vol 5m Maker (Major Dual Momentum): enters 0.80-0.94 during 20-105s left when vol60 >= 18.0 and btc_sr60 >= 4.0 and eth_sr60 >= 4.0.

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

-- Pure 0%-fee Maker-Entry + Hold-to-Settlement strategy:
-- thesis-death is explicitly opted out so binary contracts settle at $1.00/$0.00
-- without paying taker exit fees or getting whipsawed by mid-round noise.
function bk_thesis_death(_pos, _ctx)
    return false
end

local round_hi = {}
local round_lo = {}
local spot_hist = {}
local open_spot = {}
local round_traded = false
local slot_seen = nil

local function num_param(params, key, fallback)
    local v = params and tonumber(params[key]) or nil
    return v ~= nil and v or fallback
end

local function int_param(params, key, fallback)
    local v = params and tonumber(params[key]) or nil
    return v ~= nil and math.floor(v) or fallback
end

local function str_param(params, key, fallback)
    local v = params and params[key] or nil
    if type(v) == "string" and v ~= "" then return v end
    return fallback
end

local function asset_allowed(asset, assets_csv)
    if assets_csv == nil or assets_csv == "" or assets_csv == "*" or assets_csv == "ALL" then
        return true
    end
    local target = string.upper(tostring(asset or ""))
    for token in string.gmatch(string.upper(assets_csv), "[^,%s;]+") do
        if token == target then return true end
    end
    return false
end

local function dir_allowed(is_up, direction)
    local d = string.upper(tostring(direction or "BOTH"))
    if d == "UP" then return is_up == true end
    if d == "DOWN" or d == "DN" then return is_up == false end
    return true
end

local function fmt_px(p)
    local clamped = math.max(0.01, math.min(0.99, p))
    return string.format("%.2f", math.floor(clamped * 100 + 0.5) / 100)
end

local function record_spot(asset, now_ms)
    if asset == nil or bk.spot == nil or now_ms <= 0 then return nil end
    local sp = tonumber(bk.spot(asset))
    if sp == nil or sp <= 0 then return nil end
    if open_spot[asset] == nil then open_spot[asset] = sp end
    local h = spot_hist[asset]
    if h == nil then h = {}; spot_hist[asset] = h end
    local last = h[#h]
    if last == nil or (now_ms - last.t) >= 1000 then
        h[#h + 1] = { t = now_ms, p = sp }
        while #h > 1 and (now_ms - h[1].t) > 190000 do
            table.remove(h, 1)
        end
    end
    return sp
end

local function spot_ret_bps(asset, cur_sp, now_ms, win_ms)
    local h = spot_hist[asset]
    if h == nil or #h < 2 or cur_sp == nil or cur_sp <= 0 then return 0 end
    local ref = h[1].p
    for i = #h, 1, -1 do
        if (now_ms - h[i].t) >= win_ms then
            ref = h[i].p
            break
        end
    end
    if ref == nil or ref <= 0 then return 0 end
    return (cur_sp - ref) / ref * 10000
end

local function spot_open_ret_bps(asset, cur_sp)
    local os_p = open_spot[asset]
    if os_p == nil or os_p <= 0 or cur_sp == nil or cur_sp <= 0 then return 0 end
    return (cur_sp - os_p) / os_p * 10000
end

local function spot_vol_bps(asset, now_ms, win_ms)
    local h = spot_hist[asset]
    if h == nil or #h < 3 then return 0 end
    local lo, hi = nil, nil
    for i = #h, 1, -1 do
        if (now_ms - h[i].t) <= win_ms then
            local p = h[i].p
            if lo == nil or p < lo then lo = p end
            if hi == nil or p > hi then hi = p end
        else
            break
        end
    end
    if lo == nil or hi == nil or lo <= 0 then return 0 end
    return (hi - lo) / lo * 10000
end

local function record_round_px(token, mid)
    if token == nil or mid == nil or mid <= 0 then return end
    if round_hi[token] == nil or mid > round_hi[token] then round_hi[token] = mid end
    if round_lo[token] == nil or mid < round_lo[token] then round_lo[token] = mid end
end

local function held_any()
    local hs = bk.holdings and bk.holdings() or {}
    if type(hs) ~= "table" then return false end
    return #hs > 0
end

function bk_on_round(round)
    if round ~= nil and round.slot ~= nil and round.slot ~= slot_seen then
        round_hi = {}
        round_lo = {}
        open_spot = {}
        round_traded = false
        slot_seen = round.slot
    end
end

function bk_on_book(update)
    if update == nil or update.symbol == nil or update.mid == nil then return end
    local m = tonumber(update.mid)
    if m ~= nil and m > 0 then
        record_round_px(update.symbol, m)
    end
end

function bk_evaluate()
    local out = { entries = {}, exits = {}, breaks = {} }
    local round = bk.round()
    if round == nil or round.slot == nil or round.time_left_sec == nil then return out end
    if slot_seen ~= round.slot then
        round_hi = {}
        round_lo = {}
        open_spot = {}
        round_traded = false
        slot_seen = round.slot
    end
    local now_ms = (bk.now_ms and bk.now_ms()) or tonumber(round.now_ms) or 0
    if now_ms <= 0 then return out end

    local params = bk.params() or {}
    local min_px = num_param(params, "min_px", 0.80)
    local max_px = num_param(params, "max_px", 0.94)
    local min_tl = int_param(params, "min_time_left", 20)
    local max_tl = int_param(params, "max_time_left", 105)
    local max_spread = num_param(params, "max_spread", 0.03)
    local assets_csv = str_param(params, "assets", "BTC,ETH,SOL,XRP")
    local direction = str_param(params, "direction", "BOTH")

    local markets = bk.markets()
    local spot_now = {}
    for _, m in ipairs(markets) do
        spot_now[m.asset] = record_spot(m.asset, now_ms)
        local ub = m.up_token and bk.book(m.up_token) or nil
        local db = m.down_token and bk.book(m.down_token) or nil
        if ub and ub.fresh and tonumber(ub.mid) then record_round_px(m.up_token, tonumber(ub.mid)) end
        if db and db.fresh and tonumber(db.mid) then record_round_px(m.down_token, tonumber(db.mid)) end
    end

    if round_traded or held_any() then return out end
    if round.time_left_sec < min_tl or round.time_left_sec > max_tl then return out end

    local up_ag5, dn_ag5 = 0, 0
    for _, a in ipairs({"BTC", "ETH", "SOL", "XRP"}) do
        local r = spot_open_ret_bps(a, spot_now[a])
        if r >= 5.0 then up_ag5 = up_ag5 + 1 end
        if r <= -5.0 then dn_ag5 = dn_ag5 + 1 end
    end

    local best_cand = nil
    for _, market in ipairs(markets) do
        local asset = market.asset
        if asset_allowed(asset, assets_csv) then
            local sp = spot_now[asset]
            local cond = market.condition_id
            local m_tl = (market.expires_at_ms ~= nil and market.expires_at_ms > 0) and ((market.expires_at_ms - now_ms) / 1000) or round.time_left_sec
            if cond ~= nil and sp ~= nil and m_tl >= min_tl and m_tl <= max_tl then
                local legs = {
                    { token = market.up_token, is_up = true },
                    { token = market.down_token, is_up = false },
                }
                for i = 1, #legs do
                    local tok = legs[i].token
                    local is_up = legs[i].is_up
                    if tok ~= nil and dir_allowed(is_up, direction) then
                        local book = bk.book(tok)
                        if book ~= nil and book.fresh == true then
                            local bid = tonumber(book.best_bid)
                            local ask = tonumber(book.best_ask)
                            local mid = tonumber(book.mid)
                            local eff_max_px = (m_tl > 45 and max_px > 0.94) and 0.94 or max_px
                            if bid ~= nil and ask ~= nil and mid ~= nil and bid >= min_px and bid <= eff_max_px and bid >= 0.02 and bid < ask then
                                local spread = ask - bid
                                if spread >= 0 and spread <= max_spread then
                                    local dir_sign = is_up and 1 or -1
                                    local s_open = spot_open_ret_bps(asset, sp) * dir_sign
                                    local sr60 = spot_ret_bps(asset, sp, now_ms, 60000) * dir_sign
                                    local vol60 = spot_vol_bps(asset, now_ms, 180000)
                                    local btc_open = spot_open_ret_bps("BTC", spot_now["BTC"]) * dir_sign
                                    local eth_open = spot_open_ret_bps("ETH", spot_now["ETH"]) * dir_sign
                                    local btc_sr60 = spot_ret_bps("BTC", spot_now["BTC"], now_ms, 60000) * dir_sign
                                    local eth_sr60 = spot_ret_bps("ETH", spot_now["ETH"], now_ms, 60000) * dir_sign
                                    local drop_round = (round_hi[tok] ~= nil) and (round_hi[tok] - mid) or 0
                                    local rebound_round = (round_lo[tok] ~= nil) and (mid - round_lo[tok]) or 0
                                    local snr = s_open / math.max(vol60, 5.0)
                                    local agree5 = is_up and up_ag5 or dn_ag5
                                    local signal_ok = false
                                    -- === STRATEGY SPECIFIC SIGNAL ===
                                    if vol60 >= 18.0 and btc_sr60 >= 4.0 and eth_sr60 >= 4.0 then signal_ok = true end
                                    -- === END SIGNAL ===
                                    if signal_ok then
                                        local score = (1.0 - bid) * 100.0 + s_open * 0.5 + sr60
                                        if best_cand == nil or score > best_cand.score then
                                            best_cand = { token = tok, price = fmt_px(bid), score = score }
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

    if best_cand ~= nil then
        round_traded = true
        out.entries[1] = {
            token = best_cand.token,
            price = best_cand.price,
            reason = "elevated-dual-5m-maker",
        }
    end
    return out
end
