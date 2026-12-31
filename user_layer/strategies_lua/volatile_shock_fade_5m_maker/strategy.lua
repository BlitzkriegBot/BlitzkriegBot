-- volatile_shock_fade_5m_maker — Non-trending Volatile-Regime Shock-Fade 5m Maker.
-- Fills the MarketRegime::Volatile blind spot (token 120s MAD >= 0.014 ticks, |eff| < 0.55,
-- with 180s spot range v3 in 18..320 bps) using 0%-fee passive inside-spread Maker BUY quotes
-- after short-term book/spot dislocation rebounds, with strike-anchored thesis-death exits.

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
--   entry thesis : non-trending Volatile regime (mad >= min_tok_mad, |eff| < max_abs_eff) with spot shock stabilization & passive inside-spread Maker fill
--   death cond 1 : spot reverses <= td_rev_bps (-6.0 bps) against held direction with >= td_min_tl (25s) remaining
--   enforcement  : exits promptly on spot reversal >= 25s before expiry; final 25s rides to 0%-fee settlement

local slot_seen = nil
local filled_cond = {}
local attempt_cond = {}
local spot_open = {}
local spot_hist = {}
local tok_mid_hist = {}

local function num_param(params, key, fallback)
    local raw = params[key]
    if raw == nil then return fallback end
    local v = tonumber(raw)
    if v == nil then return fallback end
    return v
end

local function int_param_num(params, key, fallback)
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
        if clean == target or clean == "ALL" or clean == "*" then return true end
    end
    return false
end

local function fmt_px(px)
    local rounded = math.floor(px * 100.0 + 0.5) / 100.0
    if rounded < 0.01 then rounded = 0.01 end
    if rounded > 0.99 then rounded = 0.99 end
    return string.format("%.2f", rounded)
end

local function read_spot_num(sym)
    if bk.spot == nil then return nil end
    local s = bk.spot(sym)
    if s == nil then return nil end
    local v = tonumber(s)
    if v == nil or v <= 0 then return nil end
    return v
end

local function record_spot(asset, now_ms)
    local raw = read_spot_num(asset .. ":RAW") or read_spot_num(asset)
    if raw ~= nil and now_ms > 0 then
        if spot_open[asset] == nil then spot_open[asset] = raw end
        local h = spot_hist[asset]
        if h == nil then h = {}; spot_hist[asset] = h end
        local n = #h
        if n == 0 or (now_ms - h[n].t) >= 500 then
            h[n + 1] = { t = now_ms, p = raw }
            local cutoff = now_ms - 240000
            while #h > 2 and h[1].t < cutoff do
                table.remove(h, 1)
            end
        end
    end
    return raw
end

local function spot_at(asset, target_ms, max_stale_ms)
    local h = spot_hist[asset]
    if h == nil or #h == 0 then return nil end
    local best = nil
    for i = #h, 1, -1 do
        if h[i].t <= target_ms then
            best = h[i]
            break
        end
    end
    if best == nil then return nil end
    if (target_ms - best.t) > max_stale_ms then return nil end
    return best.p
end

local function spot_from_open_bps(asset)
    local op = spot_open[asset]
    local h = spot_hist[asset]
    if op == nil or op <= 0 or h == nil or #h == 0 then return nil end
    local cur = h[#h].p
    return ((cur - op) / op) * 10000.0
end

local function spot_ret_bps(asset, now_ms, win_ms)
    local h = spot_hist[asset]
    if h == nil or #h < 2 then return nil end
    local cur = h[#h].p
    local prev = spot_at(asset, now_ms - win_ms, 25000)
    if prev == nil or prev <= 0 then return nil end
    return ((cur - prev) / prev) * 10000.0
end

local function spot_vol3_bps(asset, now_ms)
    local h = spot_hist[asset]
    if h == nil or #h < 2 then return 0.0 end
    local cutoff = now_ms - 180000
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
        local cutoff = now_ms - 180000
        while #h > 2 and h[1].t < cutoff do
            table.remove(h, 1)
        end
    else
        h[n].p = mid
    end
end

-- Volatile regime stats aligned with MarketRegime::Volatile (mad >= 0.015, non-trending |eff| < 0.50).
local function tok_volatile_stats(tok, now_ms, win_ms, min_samples)
    local h = tok_mid_hist[tok]
    if h == nil then return nil end
    local cutoff = now_ms - win_ms
    local first_p, last_p, prev_p = nil, nil, nil
    local path, cnt = 0.0, 0
    local hi_p = nil
    for i = 1, #h do
        local pt = h[i]
        if pt.t >= cutoff then
            if first_p == nil then first_p = pt.p end
            if prev_p ~= nil then path = path + math.abs(pt.p - prev_p) end
            if hi_p == nil or pt.p > hi_p then hi_p = pt.p end
            prev_p = pt.p
            last_p = pt.p
            cnt = cnt + 1
        end
    end
    if cnt < min_samples or first_p == nil or last_p == nil or cnt < 2 then return nil end
    local net = last_p - first_p
    local mad = path / (cnt - 1)
    local eff = (path > 1e-12) and (net / path) or 0.0
    local pullback = (hi_p ~= nil) and (hi_p - last_p) or 0.0
    return { mad = mad, eff = eff, net = net, pullback = pullback, samples = cnt }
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

local function reset_slot(slot)
    if slot ~= slot_seen then
        slot_seen = slot
        filled_cond = {}
        attempt_cond = {}
        spot_open = {}
        tok_mid_hist = {}
    end
end

function bk_on_round(round)
    if round ~= nil and round.slot ~= nil then
        reset_slot(round.slot)
    end
end

function bk_on_book(_update) end

local function bump(t, k) t[k] = (t[k] or 0) + 1 end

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
    local assets_csv = str_param(params, "assets", "BTC,ETH,SOL,XRP,DOGE")
    local min_tl = int_param_num(params, "min_tl", 35)
    local max_tl = int_param_num(params, "max_tl", 230)
    local min_v3 = num_param(params, "min_v3", 18.0)
    local max_v3 = num_param(params, "max_v3", 320.0)
    local min_tok_mad = num_param(params, "min_tok_mad", 0.014)
    local max_abs_eff = num_param(params, "max_abs_eff", 0.55)
    local min_book_samples = int_param_num(params, "min_book_samples", 4)
    local min_pullback = num_param(params, "min_pullback", 0.04)
    local min_r5_rebound = num_param(params, "min_r5_rebound", 1.0)
    local min_sop_floor = num_param(params, "min_sop_floor", -8.0)
    local min_bs_edge = num_param(params, "min_bs_edge", -1.0)
    local px_min = num_param(params, "px_min", 0.35)
    local px_max = num_param(params, "px_max", 0.78)
    local min_spread = num_param(params, "min_spread", 0.02)
    local max_spread = num_param(params, "max_spread", 0.08)
    local min_ask_depth = num_param(params, "min_ask_depth", 15.0)
    local retry_cooldown_ms = int_param_num(params, "retry_cooldown_ms", 4000)
    local max_round_attempts = int_param_num(params, "max_round_attempts", 4)

    local markets = bk.markets()
    if markets == nil then out.rejects = rej; return out end
    for _, m in ipairs(markets) do
        if m.asset ~= nil then record_spot(string.upper(tostring(m.asset)), now_ms) end
        for _, tok in ipairs({ m.up_token, m.down_token }) do
            if tok ~= nil then
                local bk_m = bk.book(tok)
                if bk_m ~= nil and bk_m.fresh == true then
                    record_tok_mid(tok, now_ms, tonumber(bk_m.best_bid), tonumber(bk_m.best_ask))
                end
            end
        end
    end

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
                local sop = spot_from_open_bps(asset)
                local v3 = spot_vol3_bps(asset, now_ms)
                local v60 = spot_range_bps(asset, now_ms, 60000)
                local r5 = spot_ret_bps(asset, now_ms, 5000)
                if sop == nil or v3 == nil or r5 == nil then
                    bump(rej, "no_spot")
                elseif v3 < min_v3 or v3 > max_v3 then
                    bump(rej, "v3_band")
                else
                    -- Check both legs: fade whichever leg suffered a sharp dislocation pullback
                    -- in a non-trending Volatile book while spot stabilizes in its favor.
                    for _, leg in ipairs({ { tok = market.up_token, sign = 1.0 }, { tok = market.down_token, sign = -1.0 } }) do
                        local tok = leg.tok
                        local dir_sign = leg.sign
                        if tok ~= nil then
                            local vs = tok_volatile_stats(tok, now_ms, 120000, min_book_samples)
                            if vs == nil then
                                bump(rej, "warmup")
                            elseif vs.mad < min_tok_mad or math.abs(vs.eff) >= max_abs_eff then
                                bump(rej, "not_volatile")
                            elseif vs.pullback < min_pullback then
                                bump(rej, "no_pullback")
                            elseif (sop * dir_sign) < min_sop_floor or (r5 * dir_sign) < min_r5_rebound then
                                bump(rej, "no_rebound")
                            else
                                local b = bk.book(tok)
                                if b == nil or b.fresh ~= true then
                                    bump(rej, "book_stale")
                                else
                                    local bb = tonumber(b.best_bid)
                                    local ba = tonumber(b.best_ask)
                                    local ad = tonumber(b.ask_depth) or 0.0
                                    if bb == nil or ba == nil or bb <= 0 or ba <= bb or ad < min_ask_depth then
                                        bump(rej, "depth")
                                    else
                                        local spread = ba - bb
                                        if spread < (min_spread - 1e-9) or spread > (max_spread + 1e-9) then
                                            bump(rej, "spread")
                                        else
                                            local qpx = math.min(bb + 0.01, ba - 0.01)
                                            qpx = math.floor(qpx * 100.0 + 0.5) / 100.0
                                            if not (qpx < (ba - 1e-9) and qpx >= (px_min - 1e-9) and qpx <= (px_max + 1e-9)) then
                                                bump(rej, "px_band")
                                            elseif (bs_fair_prob(sop * dir_sign, v60, m_tl) - qpx) < min_bs_edge then
                                                bump(rej, "bs_edge")
                                            else
                                                attempt_cond[cid] = {
                                                    count = (att and att.count or 0) + 1,
                                                    last_ms = now_ms,
                                                }
                                                out.entries[#out.entries + 1] = {
                                                    token = tok,
                                                    price = fmt_px(qpx),
                                                    reason = "volatile-shock-fade-5m-maker",
                                                }
                                                break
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
    out.rejects = rej
    return out
end

function bk_thesis_death(h)
    if type(h) ~= "table" or type(h.token_id) ~= "string" or type(h.condition_id) ~= "string" then
        return false
    end
    local params = bk.params() or {}
    local td_min_tl = int_param_num(params, "td_min_tl", 25)
    local td_rev_bps = num_param(params, "td_rev_bps", -6.0)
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
    local sop = spot_from_open_bps(asset)
    if sop == nil then return false end
    return (sop * dir_sign) <= td_rev_bps
end
