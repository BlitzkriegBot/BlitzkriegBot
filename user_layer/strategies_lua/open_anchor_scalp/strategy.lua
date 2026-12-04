-- open_anchor_scalp — Fresh-Round Opening Anchor Reversion Scalper
--
-- During the first 5-60 seconds of a new round, carryover panic from the
-- previous round often misprices a flat-spot binary market to 0.43/0.57.
-- Enters Maker on the discounted side (<= max_entry_px) while spot remains
-- anchored (< max_spot_drift_bps) and exits at target_px (0.50), -sl_ticks,
-- or max_hold_sec (90s).

local round_open_spot = {} -- asset -> opening spot for current slot
local round_first_tl = nil -- initial time_left_sec observed for current slot
local entry_at = {}        -- token -> ms
local traded_cond = {}     -- condition_id -> true (max 1 trade per round)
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
        round_open_spot = {}
        round_first_tl = round.time_left_sec
        entry_at = {}
        traded_cond = {}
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
        round_open_spot = {}
        round_first_tl = round.time_left_sec
        entry_at = {}
        traded_cond = {}
        slot_seen = round.slot
    end
    if round_first_tl == nil or round.time_left_sec > round_first_tl then
        round_first_tl = round.time_left_sec
    end

    local now_ms = bk.now_ms and bk.now_ms() or 0
    local params = bk.params() or {}
    local min_px = num_param(params, "min_entry_px", 0.35)
    local max_px = num_param(params, "max_entry_px", 0.45)
    local target_px = num_param(params, "target_px", 0.50)
    local sl_ticks = num_param(params, "sl_ticks", 0.03)
    local max_drift = num_param(params, "max_spot_drift_bps", 4)
    local open_win = int_param(params, "open_window_sec", 60)
    local max_hold_ms = int_param(params, "max_hold_sec", 90) * 1000
    local max_spread = num_param(params, "max_spread", 0.04)

    local held = held_index()
    for tok in pairs(entry_at) do
        if held[tok] == nil then
            entry_at[tok] = nil
        end
    end

    -- 1) Manage held exits: target reversion / SL / 90s time stop
    for tok, row in pairs(held) do
        if entry_at[tok] == nil then entry_at[tok] = now_ms end
        local entry_px = tonumber(row.entry_price)
        local book = bk.book(tok)
        local bid = (book ~= nil and book.fresh == true) and tonumber(book.best_bid) or nil
        if entry_px ~= nil and entry_px > 0 and bid ~= nil and bid > 0 then
            if bid >= target_px then
                out.exits[#out.exits + 1] = { token = tok, reason = "take_profit_price", use_maker = true }
            elseif bid <= entry_px - sl_ticks then
                out.exits[#out.exits + 1] = { token = tok, reason = "stop_loss" }
            elseif max_hold_ms > 0 and (now_ms - entry_at[tok]) >= max_hold_ms then
                out.exits[#out.exits + 1] = { token = tok, reason = "time_exit" }
            end
        end
    end

    -- 2) Only enter inside the first 5..open_win seconds of the round
    local elapsed = round_first_tl - round.time_left_sec
    if elapsed < 5 or elapsed > open_win then
        return out
    end

    for _, market in ipairs(bk.markets()) do
        local sp = (bk.spot ~= nil and market.asset ~= nil) and tonumber(bk.spot(market.asset)) or nil
        if sp ~= nil and sp > 0 and round_open_spot[market.asset] == nil then
            round_open_spot[market.asset] = sp
        end
        local cond = market.condition_id
        local up_held = market.up_token ~= nil and held[market.up_token] ~= nil
        local dn_held = market.down_token ~= nil and held[market.down_token] ~= nil
        if cond ~= nil and not traded_cond[cond] and not up_held and not dn_held and sp ~= nil then
            local open_sp = round_open_spot[market.asset]
            local drift_bps = (open_sp ~= nil and open_sp > 0)
                and (math.abs(sp - open_sp) / open_sp * 10000)
                or 999
            if drift_bps <= max_drift then
                local legs = { market.up_token, market.down_token }
                for i = 1, #legs do
                    local tok = legs[i]
                    local book = tok ~= nil and bk.book(tok) or nil
                    if book ~= nil and book.fresh == true then
                        local bid = tonumber(book.best_bid)
                        local ask = tonumber(book.best_ask)
                        if bid ~= nil and ask ~= nil and bid >= min_px and bid <= max_px then
                            local spread = ask - bid
                            if spread >= 0 and spread <= max_spread then
                                traded_cond[cond] = true
                                out.entries[#out.entries + 1] = {
                                    token = tok,
                                    price = fmt_px(bid),
                                    reason = "open-anchor-maker",
                                }
                                break
                            end
                        end
                    end
                end
            end
        end
    end

    return out
end
