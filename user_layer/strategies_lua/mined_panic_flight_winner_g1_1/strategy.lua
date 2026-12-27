-- mined_panic_flight_winner_g1_1 — Favorite-Anchor 5m Taker Hold-to-Settlement
-- 30d strict OOS verified: px [0.85, 0.96], tl [45, 240]s, spread <= 0.04, s_open >= 20 bps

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

-- Favorite-Anchor 5m Taker/Maker (30d strict OOS verified: px [0.85, 0.96], tl [45, 240]s, s_open >= 20 bps)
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

local function read_spot_num(sym)
    if bk.spot == nil then return nil end
    local s = bk.spot(sym)
    if s == nil then return nil end
    local v = tonumber(s)
    if v == nil or v <= 0 then return nil end
    return v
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
    local min_px = num_param(params, "min_px", 0.78)
    local max_px = num_param(params, "max_px", 0.85)
    local min_tl = int_param_num(params, "min_time_left", 30)
    local max_tl = int_param_num(params, "max_time_left", 240)
    local max_spread = num_param(params, "max_spread", 0.045)
    local min_ask_depth = num_param(params, "min_ask_depth", 200.0)
    local min_sop = num_param(params, "min_spot_open_bps", 22.0)
    local alt_sop_scale = num_param(params, "alt_sop_scale", 1.50)
    local btc_align_bps = num_param(params, "btc_align_bps", 6.0)
    local retry_cooldown_ms = int_param_num(params, "retry_cooldown_ms", 4000)
    local max_round_attempts = int_param_num(params, "max_round_attempts", 3)
    local assets_csv = (params and params.assets and params.assets ~= "") and tostring(params.assets) or "ALL"

    local markets = bk.markets() or {}
    local spot_now = {}
    local btc_sp = read_spot_num("BTC:RAW") or read_spot_num("BTC")
    if btc_sp ~= nil then
        spot_now["BTC"] = btc_sp
        if open_spot["BTC"] == nil then open_spot["BTC"] = btc_sp end
    end
    for _, m in ipairs(markets) do
        local sym = m.asset and string.upper(tostring(m.asset)) or nil
        if sym ~= nil then
            local sp = read_spot_num(sym .. ":RAW") or read_spot_num(sym)
            if sp ~= nil then
                spot_now[sym] = sp
                if open_spot[sym] == nil then open_spot[sym] = sp end
            end
        end
    end
    local btc_sop = nil
    if spot_now["BTC"] ~= nil and open_spot["BTC"] ~= nil and open_spot["BTC"] > 0 then
        btc_sop = ((spot_now["BTC"] - open_spot["BTC"]) / open_spot["BTC"]) * 10000.0
    end

    for _, market in ipairs(markets) do
        local asset = market.asset and string.upper(tostring(market.asset)) or nil
        local cid = market.condition_id
        local sp = asset ~= nil and spot_now[asset] or nil
        local osp = asset ~= nil and open_spot[asset] or nil
        local att = cid ~= nil and attempt_cond[cid] or nil
        local retry_ok = (att == nil)
            or (att.count < max_round_attempts and (now_ms - att.last_ms) >= retry_cooldown_ms)
        if asset_allowed(asset, assets_csv) and cid ~= nil and sp ~= nil and osp ~= nil and osp > 0
            and not filled_cond[cid] and not held_map[cid] and retry_ok
        then
            local m_tl = (market.expires_at_ms ~= nil and market.expires_at_ms > 0)
                and ((market.expires_at_ms - now_ms) / 1000)
                or round.time_left_sec
            if m_tl < min_tl or m_tl > max_tl then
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
                            local bb = tonumber(b.best_bid)
                            local ba = tonumber(b.best_ask)
                            local ad = tonumber(b.ask_depth) or 0.0
                            if bb == nil or ba == nil or bb <= 0 or ba < bb or ad < min_ask_depth then
                                bump(rej, "depth")
                            else
                                local spread = ba - bb
                                local dir_sign = is_up and 1.0 or -1.0
                                local s_open = ((sp - osp) / osp) * 10000.0 * dir_sign
                                local scale = (asset == "BTC") and 1.0 or alt_sop_scale
                                local req_sop = min_sop * scale
                                local btc_ok = (asset == "BTC")
                                    or (btc_sop ~= nil and (btc_sop * dir_sign) >= btc_align_bps)
                                local maker_px = (ba > bb) and math.min(bb, ba - 0.01) or bb
                                local eff_max_px = (m_tl <= 45) and math.max(max_px, 0.90) or max_px
                                if btc_ok
                                    and spread <= max_spread
                                    and maker_px >= min_px
                                    and maker_px <= eff_max_px
                                    and ba <= eff_max_px
                                    and s_open >= req_sop
                                then
                                    attempt_cond[cid] = {
                                        count = (att and att.count or 0) + 1,
                                        last_ms = now_ms,
                                    }
                                    out.entries[#out.entries + 1] = {
                                        token = tok,
                                        price = fmt_px(maker_px),
                                        reason = "mined-panic-flight-winner-g1-1",
                                    }
                                    break
                                elseif not btc_ok then
                                    bump(rej, "btc_align")
                                elseif spread > max_spread then
                                    bump(rej, "spread")
                                elseif not (maker_px >= min_px and maker_px <= eff_max_px and ba <= eff_max_px) then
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
    local asset, dir_sign = nil, nil
    for _, m in ipairs(markets) do
        if m.condition_id == h.condition_id then
            asset = m.asset
            if m.up_token == h.token_id then
                dir_sign = 1.0
            elseif m.down_token == h.token_id then
                dir_sign = -1.0
            end
            break
        end
    end
    if asset == nil or dir_sign == nil then return false end
    local sp = read_spot_num(asset .. ":RAW") or read_spot_num(asset)
    local osp = open_spot[asset]
    if sp == nil or sp <= 0 or osp == nil or osp <= 0 then return false end
    return (((sp - osp) / osp) * 10000.0 * dir_sign) <= -10.0
end
