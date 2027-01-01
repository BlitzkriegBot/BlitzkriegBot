-- kline_structure_edge_5m_maker — K-Line Structure + Binary Mispricing 5m Maker.
-- First strategy built on the unified `bk.features(asset)` Market Feature Interface.
-- Combines synthetic 1m/5m K-line structure (Kaufman trend efficiency, candle body/wick
-- geometry, 30m VWAP proxy, ATR squeeze) with realized-vol binary fair-probability
-- mispricing (`book_mispricing_bps`) and L2 OBI skew (`obi_skew`), entering passively
-- as a 0%-fee Maker and exiting via strike-anchored `bk_thesis_death`.
--
-- THESIS DEATH DECLARATION:
--   entry_thesis: Asset exhibits clean 1m/5m K-line directional structure aligned with
--                 30m VWAP while the Polymarket L2 book underprices binary fair value
--                 (`book_mispricing_bps * dir >= min_mispricing_bps`).
--   death_rule:   Underlying spot reverses through round strike
--                 (`f.spot_from_open_bps * dir <= td_rev_bps * scale`) with >= td_min_tl remaining.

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
    if v == nil or tostring(v) == "" then return fallback end
    return tostring(v)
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

local function fmt_px(p)
    local clamped = math.max(0.01, math.min(0.99, p))
    return string.format("%.2f", math.floor(clamped * 100.0 + 0.5) / 100.0)
end

local function reset_slot(slot)
    if slot_seen ~= slot then
        filled_cond = {}
        attempt_cond = {}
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
    if bk.features == nil then out.rejects = rej; return out end

    local round = bk.round()
    if round == nil or round.slot == nil or round.time_left_sec == nil then
        out.rejects = rej
        return out
    end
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
    local assets_csv = str_param(params, "assets", "BTC,ETH,SOL,XRP")
    local min_tl = int_param(params, "min_tl", 25)
    local max_tl = int_param(params, "max_tl", 130)
    local min_bars_1m = int_param(params, "min_bars_1m", 3)
    local min_sop = num_param(params, "min_sop", 8.0)
    local alt_sop_scale = num_param(params, "alt_sop_scale", 1.35)
    local btc_align_bps = num_param(params, "btc_align_bps", 2.0)
    local min_eff = num_param(params, "min_eff", 0.40)
    local min_cur_body = num_param(params, "min_cur_body", -1.0)
    local max_adv_wick = num_param(params, "max_adv_wick", 0.55)
    local min_vwap_bps = num_param(params, "min_vwap_bps", 0.0)
    local max_vol_squeeze = num_param(params, "max_vol_squeeze", 2.2)
    local min_mispricing_bps = num_param(params, "min_mispricing_bps", -500.0)
    local min_obi_skew = num_param(params, "min_obi_skew", -1.0)
    local px_min = num_param(params, "px_min", 0.70)
    local px_max = num_param(params, "px_max", 0.88)
    local max_spread = num_param(params, "max_spread", 0.05)
    local min_ask_depth = num_param(params, "min_ask_depth", 15.0)
    local retry_cooldown_ms = int_param(params, "retry_cooldown_ms", 4500)
    local max_round_attempts = int_param(params, "max_round_attempts", 3)

    local markets = bk.markets()
    if markets == nil then out.rejects = rej; return out end

    local btc_f = bk.features("BTC")
    local btc_sop = btc_f and btc_f.spot_from_open_bps or nil

    for _, market in ipairs(markets) do
        local asset = market.asset and string.upper(tostring(market.asset)) or nil
        local cid = market.condition_id
        local att = cid ~= nil and attempt_cond[cid] or nil
        local retry_ok = (att == nil)
            or (att.count < max_round_attempts and (now_ms - att.last_ms) >= retry_cooldown_ms)

        if asset_allowed(asset, assets_csv) and cid ~= nil
            and not filled_cond[cid] and not held_map[cid] and retry_ok
        then
            local m_tl = (market.expires_at_ms ~= nil and market.expires_at_ms > 0)
                and ((market.expires_at_ms - now_ms) / 1000)
                or round.time_left_sec
            if m_tl < min_tl or m_tl > max_tl then
                bump(rej, "tl_window")
            else
                local f = bk.features(asset)
                if f == nil or (f.bar_count_1m or 0) < min_bars_1m then
                    bump(rej, "warmup")
                else
                    local sop = f.spot_from_open_bps or 0.0
                    local scale = (asset == "BTC") and 1.0 or alt_sop_scale
                    if math.abs(sop) < (min_sop * scale) then
                        bump(rej, "sop_band")
                    else
                        local is_up = sop > 0
                        local dir = is_up and 1.0 or -1.0
                        local btc_ok = (asset == "BTC")
                            or (btc_sop ~= nil and (btc_sop * dir) >= btc_align_bps)
                        local adv_wick = is_up
                            and (f.upper_wick_ratio_1m or 0.0)
                            or (f.lower_wick_ratio_1m or 0.0)
                        local cur_body = (f.cur_body_ratio_1m or 0.0) * dir
                        local eff = f.trend_efficiency_5m or 0.0
                        local vwap_align = (f.vwap_dist_bps or 0.0) * dir
                        local vol_sq = f.vol_squeeze_ratio or 1.0
                        local misp = (f.book_mispricing_bps or 0.0) * dir
                        local obi = (f.obi_skew or 0.0) * dir

                        if not btc_ok then
                            bump(rej, "btc_align")
                        elseif eff < min_eff then
                            bump(rej, "low_eff")
                        elseif cur_body < min_cur_body then
                            bump(rej, "weak_body")
                        elseif adv_wick > max_adv_wick then
                            bump(rej, "adv_wick")
                        elseif vwap_align < min_vwap_bps then
                            bump(rej, "vwap_against")
                        elseif vol_sq > max_vol_squeeze then
                            bump(rej, "vol_spike")
                        elseif misp < min_mispricing_bps then
                            bump(rej, "no_edge")
                        elseif obi < min_obi_skew then
                            bump(rej, "obi_against")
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
                                else
                                    local qpx = ((ba - bb) >= 0.02 - 1e-9)
                                        and math.min(bb + 0.01, ba - 0.01)
                                        or bb
                                    qpx = math.floor(qpx * 100.0 + 0.5) / 100.0
                                    if qpx < (ba - 1e-9) and qpx >= (px_min - 1e-9) and qpx <= (px_max + 1e-9) then
                                        attempt_cond[cid] = {
                                            count = (att and att.count or 0) + 1,
                                            last_ms = now_ms,
                                        }
                                        out.entries[#out.entries + 1] = {
                                            token = tok,
                                            price = fmt_px(qpx),
                                            reason = "kline-structure-edge-5m-maker",
                                        }
                                    else
                                        bump(rej, "px_band")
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
    if bk.features == nil then return false end
    local params = bk.params() or {}
    local td_min_tl = int_param(params, "td_min_tl", 25)
    local td_rev_bps = num_param(params, "td_rev_bps", -3.0)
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
    local f = bk.features(asset)
    if f == nil or f.spot_from_open_bps == nil then return false end
    local scale = (asset == "BTC") and 1.0 or 1.5
    return (f.spot_from_open_bps * dir_sign) <= (td_rev_bps * scale)
end
