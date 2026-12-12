-- fv_dislocation_5m_maker — Long-Gamma Fast-vs-TWAP Dislocation 5m Maker.
-- Captures positive convexity (0.25-0.65) when zero-lag raw CEX spot (`ASSET:RAW`)
-- breaks ahead of the 60-second settlement TWAP (`ASSET`) while binary orderbooks lag.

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

BK_THESIS_DEATH_ENABLE = true

local slot_seen = nil
local round_traded = false
local open_twap = {}
local spot_hist = {}

local function num_param(params, key, fallback)
    local raw = params[key]
    if raw == nil then return fallback end
    local v = tonumber(raw)
    if v == nil then return fallback end
    return v
end

local function int_param(params, key, fallback)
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
        if clean == target or clean == "ALL" then
            return true
        end
    end
    return false
end

local function dir_allowed(is_up, dir)
    local d = string.upper(dir)
    if d == "BOTH" or d == "ALL" then return true end
    if d == "UP" then return is_up end
    if d == "DOWN" then return not is_up end
    return true
end

local function fmt_px(v)
    local c = math.floor(v * 100.0 + 0.5) / 100.0
    if c < 0.01 then c = 0.01 end
    if c > 0.99 then c = 0.99 end
    return string.format("%.2f", c)
end

local function read_spot_num(sym)
    local s = bk.spot(sym)
    if s == nil then return nil end
    local v = tonumber(s)
    if v == nil or v <= 0 then return nil end
    return v
end

local function record_spot(asset, now_ms)
    local twap = read_spot_num(asset)
    local raw = read_spot_num(asset .. ":RAW") or twap
    if twap ~= nil and open_twap[asset] == nil then
        open_twap[asset] = twap
    elseif raw ~= nil and open_twap[asset] == nil then
        open_twap[asset] = raw
    end
    if raw ~= nil then
        local h = spot_hist[asset]
        if h == nil then
            h = {}
            spot_hist[asset] = h
        end
        local n = #h
        if n == 0 or (now_ms - h[n].t) >= 1000 then
            h[n + 1] = { t = now_ms, p = raw }
            if #h > 64 then table.remove(h, 1) end
        else
            h[n].p = raw
        end
    end
    return raw, twap
end

local function held_any()
    local hs = bk.holdings()
    if hs == nil then return false end
    for _ in pairs(hs) do
        return true
    end
    return false
end

local function resolve_holding_asset(h)
    if h == nil then return nil end
    if h.asset ~= nil and h.asset ~= "" then return h.asset end
    local markets = bk.markets()
    if markets == nil then return nil end
    for _, m in ipairs(markets) do
        if (h.token_id ~= nil and (m.up_token == h.token_id or m.down_token == h.token_id))
            or (h.condition_id ~= nil and m.condition_id == h.condition_id)
        then
            return m.asset
        end
    end
    return nil
end

-- THESIS DEATH DECLARATION:
-- The dislocation entry thesis dies when zero-lag raw CEX spot reverses
-- decisively through both the 60s settlement TWAP (<= -15 bps) and the round
-- open strike (<= -5 bps), preventing twitchy 1s noise dumps into thin bids.
function bk_thesis_death(h)
    local asset = resolve_holding_asset(h)
    if asset == nil then return false end
    local raw = read_spot_num(asset .. ":RAW")
    local twap = read_spot_num(asset)
    if raw == nil or twap == nil or twap <= 0 then return false end
    local is_up = (string.upper(tostring(h.direction or "UP")) == "UP")
    local dir_sign = is_up and 1.0 or -1.0
    local disloc_bps = ((raw - twap) / twap) * 10000.0 * dir_sign
    local op = open_twap[asset]
    local open_bps = (op ~= nil and op > 0) and (((raw - op) / op) * 10000.0 * dir_sign) or disloc_bps
    if disloc_bps <= -15.0 and open_bps <= -5.0 then
        return true, "dislocation_reversed_against_twap"
    end
    return false
end

-- Realized 1-second log-return volatility from rolling raw spot observations,
-- bounded to [0.00010, 0.00300] (~1-30 bps/sqrt(s)) with conservative prior.
local function estimate_sigma_1s(asset)
    local h = spot_hist[asset]
    if h == nil or #h < 4 then return 0.00018 end
    local sum_sq = 0.0
    local n = 0
    for i = 2, #h do
        local p0 = h[i - 1].p
        local p1 = h[i].p
        local dt = (h[i].t - h[i - 1].t) / 1000.0
        if p0 ~= nil and p1 ~= nil and p0 > 0 and p1 > 0 and dt >= 0.25 and dt <= 30.0 then
            local r = (p1 - p0) / p0
            sum_sq = sum_sq + (r * r) / dt
            n = n + 1
        end
    end
    if n < 3 then return 0.00018 end
    local sig = math.sqrt(sum_sq / n)
    if sig < 0.00010 then sig = 0.00010 end
    if sig > 0.00300 then sig = 0.00300 end
    return sig
end

-- Analytical Asian TWAP binary fair probability using closed-form Student-t4 CDF
-- (`F_4(z) = 0.5 + (z / (2 * sqrt(z^2 + 4))) * (1 + 2 / (z^2 + 4))`).
local function estimate_fair_prob(raw, twap, op, time_left_sec, sigma_1s, is_up)
    if raw == nil or twap == nil or op == nil or op <= 0 or time_left_sec <= 0 then
        return nil
    end
    -- Blend 60s Asian settlement TWAP inertia when within the final 60s.
    local twap_w = 0.0
    if time_left_sec < 60.0 then
        twap_w = (60.0 - time_left_sec) / 60.0
    end
    local expected_settle = twap_w * twap + (1.0 - twap_w) * raw
    local eff_tau = time_left_sec
    if eff_tau < 60.0 then
        -- Asian averaging compresses remaining terminal variance near expiry.
        eff_tau = eff_tau * (eff_tau / 60.0) / 3.0
    end
    if eff_tau < 1.0 then eff_tau = 1.0 end
    local denom = sigma_1s * math.sqrt(eff_tau)
    if denom <= 1e-9 then return nil end
    local dir_sign = is_up and 1.0 or -1.0
    local z = (((expected_settle - op) / op) * dir_sign) / denom
    local d = z * z + 4.0
    local prob = 0.5 + (z / (2.0 * math.sqrt(d))) * (1.0 + 2.0 / d)
    if prob < 0.01 then prob = 0.01 end
    if prob > 0.99 then prob = 0.99 end
    return prob
end

function bk_on_round(round)
    if round == nil or round.slot == nil then return end
    if slot_seen ~= round.slot then
        open_twap = {}
        round_traded = false
        slot_seen = round.slot
    end
end

function bk_on_book(_update)
end

function bk_evaluate()
    local out = { entries = {}, exits = {}, breaks = {} }
    local round = bk.round()
    if round == nil or round.slot == nil or round.time_left_sec == nil then return out end
    if slot_seen ~= round.slot then
        open_twap = {}
        round_traded = false
        slot_seen = round.slot
    end
    local now_ms = (bk.now_ms and bk.now_ms()) or tonumber(round.now_ms) or 0
    if now_ms <= 0 then return out end

    local params = bk.params() or {}
    local min_px = num_param(params, "min_px", 0.25)
    local max_px = num_param(params, "max_px", 0.65)
    local min_tl = int_param(params, "min_time_left", 35)
    local max_tl = int_param(params, "max_time_left", 180)
    local min_disloc_bps = num_param(params, "min_disloc_bps", 12.0)
    local min_open_bps = num_param(params, "min_open_bps", 8.0)
    local min_ev_edge = num_param(params, "min_ev_edge", 0.04)
    local max_spread = num_param(params, "max_spread", 0.04)
    local assets_csv = str_param(params, "assets", "BTC,ETH,SOL,XRP")
    local direction = str_param(params, "direction", "BOTH")

    local markets = bk.markets()
    local raw_now = {}
    local twap_now = {}
    for _, m in ipairs(markets) do
        local r, tw = record_spot(m.asset, now_ms)
        raw_now[m.asset] = r
        twap_now[m.asset] = tw
    end

    if round_traded or held_any() then return out end
    if round.time_left_sec < min_tl or round.time_left_sec > max_tl then return out end

    local best_cand = nil
    for _, market in ipairs(markets) do
        local asset = market.asset
        if asset_allowed(asset, assets_csv) then
            local raw = raw_now[asset]
            local twap = twap_now[asset]
            local op = open_twap[asset]
            local m_tl = (market.expires_at_ms ~= nil and market.expires_at_ms > 0)
                and ((market.expires_at_ms - now_ms) / 1000)
                or round.time_left_sec
            if raw ~= nil and twap ~= nil and op ~= nil and twap > 0 and op > 0
                and m_tl >= min_tl and m_tl <= max_tl
            then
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
                            if bid ~= nil and ask ~= nil and bid >= min_px and bid <= max_px and bid < ask then
                                local spread = ask - bid
                                if spread >= 0 and spread <= max_spread then
                                    local dir_sign = is_up and 1.0 or -1.0
                                    local disloc_bps = ((raw - twap) / twap) * 10000.0 * dir_sign
                                    local open_bps = ((raw - op) / op) * 10000.0 * dir_sign
                                    local obi = tonumber(book.obi)
                                    local obi_ok = (obi == nil) or (obi >= -0.60)
                                    if obi_ok and disloc_bps >= min_disloc_bps and open_bps >= min_open_bps then
                                        -- Step one tick inside wide spreads (strictly post-only < ask)
                                        -- to capture genuine repricings rather than only adverse reversals
                                        -- sitting at the back of the best_bid queue.
                                        local quote_px = bid
                                        if spread >= 0.02 and (bid + 0.01) < ask and (bid + 0.01) <= max_px then
                                            quote_px = bid + 0.01
                                        end
                                        local sigma_1s = estimate_sigma_1s(asset)
                                        local fair_prob = estimate_fair_prob(raw, twap, op, m_tl, sigma_1s, is_up)
                                        local ev_edge = (fair_prob ~= nil) and (fair_prob - quote_px) or -1.0
                                        if ev_edge >= min_ev_edge then
                                            local score = ev_edge * 1000.0 + disloc_bps * 2.0 + open_bps
                                            if best_cand == nil or score > best_cand.score then
                                                best_cand = { token = tok, price = fmt_px(quote_px), score = score }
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
    end

    if best_cand ~= nil then
        round_traded = true
        out.entries[1] = {
            token = best_cand.token,
            price = best_cand.price,
            reason = "fv-dislocation-5m-maker",
        }
    end
    return out
end
