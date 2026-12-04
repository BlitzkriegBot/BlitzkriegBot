-- panic_tail_scalp — Long-Volatility Panic Tail Reversal Scalper
--
-- Inverse of late_favorite: during high-volatility / crash regimes, underdog
-- binary contracts priced at 0.10-0.22 severely underprice sudden short-term
-- spot rebounds. Instead of gambling on full $1 settlement, this scalper
-- captures +60% price bounces (e.g. 0.15 -> 0.24) and enforces a strict -35%
-- stop-loss and 90-second time stop.

local spot_hist = {}     -- asset -> { { t = ms, p = num } }
local entry_at = {}      -- token -> first observed hold timestamp (ms)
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
    if asset == nil or bk.spot == nil then return nil end
    local sp = tonumber(bk.spot(asset))
    if sp == nil or sp <= 0 then return nil end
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
    return sp
end

-- Returns (1m range bps, 5s directional bounce bps for this leg)
local function spot_vol_and_bounce(asset, is_up, cur_sp, now_ms)
    local h = spot_hist[asset]
    if h == nil or #h < 2 or cur_sp == nil or cur_sp <= 0 then
        return 0, 0
    end
    local hi, lo = cur_sp, cur_sp
    local ref_5s = nil
    for i = 1, #h do
        local p = h[i].p
        if p > hi then hi = p end
        if p < lo then lo = p end
        local age = now_ms - h[i].t
        if age >= 2500 and age <= 6000 then
            ref_5s = p
        end
    end
    local range_bps = (lo > 0) and ((hi - lo) / lo * 10000) or 0
    local bounce_bps = 0
    if ref_5s ~= nil and ref_5s > 0 then
        if is_up then
            bounce_bps = (cur_sp - ref_5s) / ref_5s * 10000
        else
            bounce_bps = (ref_5s - cur_sp) / ref_5s * 10000
        end
    end
    return range_bps, bounce_bps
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

function bk_on_round(round)
    if round ~= nil and round.slot ~= nil and round.slot ~= slot_seen then
        entry_at = {}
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
        round_entries = {}
        slot_seen = round.slot
    end

    local now_ms = bk.now_ms and bk.now_ms() or 0
    local params = bk.params() or {}
    local min_px = num_param(params, "min_px", 0.10)
    local max_px = num_param(params, "max_px", 0.22)
    local min_vol = num_param(params, "min_spot_vol_bps", 18)
    local min_bounce = num_param(params, "min_bounce_bps", 3)
    local tp_pct = num_param(params, "tp_pct", 60)
    local sl_pct = num_param(params, "sl_pct", 35)
    local max_hold_ms = int_param(params, "max_hold_sec", 90) * 1000
    local min_tl = int_param(params, "min_time_left", 120)
    local max_tl = int_param(params, "max_time_left", 360)
    local max_spread = num_param(params, "max_spread", 0.03)
    local max_entries = int_param(params, "max_entries_per_round", 2)

    local held = held_index()
    for tok in pairs(entry_at) do
        if held[tok] == nil then
            entry_at[tok] = nil
        end
    end

    -- 1) Strict scalp exits: +tp_pct / -sl_pct / time stop
    for tok, row in pairs(held) do
        if entry_at[tok] == nil then
            entry_at[tok] = now_ms
        end
        local entry_px = tonumber(row.entry_price)
        local book = bk.book(tok)
        local bid = (book ~= nil and book.fresh == true) and tonumber(book.best_bid) or nil
        if entry_px ~= nil and entry_px > 0 and bid ~= nil and bid > 0 then
            local pnl_pct = (bid - entry_px) / entry_px * 100
            if pnl_pct >= tp_pct then
                out.exits[#out.exits + 1] = { token = tok, reason = "take_profit", use_maker = true }
            elseif pnl_pct <= -sl_pct then
                out.exits[#out.exits + 1] = { token = tok, reason = "stop_loss" }
            elseif max_hold_ms > 0 and (now_ms - entry_at[tok]) >= max_hold_ms then
                out.exits[#out.exits + 1] = { token = tok, reason = "time_exit" }
            elseif round.time_left_sec <= 60 then
                out.exits[#out.exits + 1] = { token = tok, reason = "time_exit" }
            end
        end
    end

    -- 2) Entries only in high-vol regime during the mid-to-late reversal window
    if round.time_left_sec < min_tl or round.time_left_sec > max_tl then
        return out
    end

    for _, market in ipairs(bk.markets()) do
        local sp = record_spot(market.asset, now_ms)
        local cond = market.condition_id
        local used = (cond ~= nil and round_entries[cond]) or 0
        local up_held = market.up_token ~= nil and held[market.up_token] ~= nil
        local dn_held = market.down_token ~= nil and held[market.down_token] ~= nil
        if cond ~= nil and used < max_entries and not up_held and not dn_held then
            local legs = {
                { token = market.up_token, is_up = true },
                { token = market.down_token, is_up = false },
            }
            for i = 1, #legs do
                local tok = legs[i].token
                local is_up = legs[i].is_up
                local book = tok ~= nil and bk.book(tok) or nil
                if book ~= nil and book.fresh == true then
                    local bid = tonumber(book.best_bid)
                    local ask = tonumber(book.best_ask)
                    if bid ~= nil and ask ~= nil and bid >= min_px and bid <= max_px then
                        local spread = ask - bid
                        local range_bps, bounce_bps = spot_vol_and_bounce(market.asset, is_up, sp, now_ms)
                        if spread >= 0 and spread <= max_spread
                            and range_bps >= min_vol
                            and bounce_bps >= min_bounce
                        then
                            round_entries[cond] = used + 1
                            out.entries[#out.entries + 1] = {
                                token = tok,
                                price = fmt_px(bid),
                                reason = "panic-tail-maker",
                            }
                            break
                        end
                    end
                end
            end
        end
    end

    return out
end
