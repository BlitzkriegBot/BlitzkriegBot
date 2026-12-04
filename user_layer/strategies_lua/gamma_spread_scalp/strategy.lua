-- gamma_spread_scalp — High-Gamma (0.30-0.70) Maker Spread Scalper
--
-- Harvests widened 2-6 tick spreads in the highest-liquidity mid-probability
-- band via pure post-only Maker bids. Protects against adverse selection by
-- exiting immediately if Binance spot moves against the held leg >=
-- adverse_spot_bps or if inventory is held longer than max_hold_sec.

local entry_meta = {}    -- token -> { at_ms = num, spot = num, is_up = bool }
local last_exit = {}     -- token -> ms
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

local function market_for_token(token)
    for _, m in ipairs(bk.markets()) do
        if m.up_token == token then return m, true end
        if m.down_token == token then return m, false end
    end
    return nil, true
end

function bk_on_round(round)
    if round ~= nil and round.slot ~= nil and round.slot ~= slot_seen then
        entry_meta = {}
        last_exit = {}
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
        entry_meta = {}
        last_exit = {}
        slot_seen = round.slot
    end

    local now_ms = bk.now_ms and bk.now_ms() or 0
    local params = bk.params() or {}
    local min_px = num_param(params, "min_px", 0.30)
    local max_px = num_param(params, "max_px", 0.70)
    local min_spread = num_param(params, "min_spread", 0.02)
    local max_spread = num_param(params, "max_spread", 0.06)
    local tp_ticks = num_param(params, "tp_ticks", 0.02)
    local sl_ticks = num_param(params, "sl_ticks", 0.03)
    local adverse_bps = num_param(params, "adverse_spot_bps", 8)
    local max_hold_ms = int_param(params, "max_hold_sec", 25) * 1000
    local min_tl = int_param(params, "min_time_left", 180)
    local cooldown_ms = int_param(params, "cooldown_sec", 10) * 1000

    local held = held_index()
    for tok in pairs(entry_meta) do
        if held[tok] == nil then
            entry_meta[tok] = nil
            last_exit[tok] = now_ms
        end
    end

    -- 1) Manage held inventory: fast TP, adverse-spot abort, SL, or 25s time stop
    for tok, row in pairs(held) do
        local m, is_up = market_for_token(tok)
        local cur_sp = (m ~= nil and bk.spot ~= nil) and tonumber(bk.spot(m.asset)) or nil
        if entry_meta[tok] == nil then
            entry_meta[tok] = { at_ms = now_ms, spot = cur_sp, is_up = is_up }
        end
        local meta = entry_meta[tok]
        local entry_px = tonumber(row.entry_price)
        local book = bk.book(tok)
        local bid = (book ~= nil and book.fresh == true) and tonumber(book.best_bid) or nil
        if entry_px ~= nil and entry_px > 0 and bid ~= nil and bid > 0 then
            local adverse = false
            if adverse_bps > 0 and cur_sp ~= nil and meta.spot ~= nil and meta.spot > 0 then
                local move_bps = meta.is_up
                    and ((meta.spot - cur_sp) / meta.spot * 10000)
                    or ((cur_sp - meta.spot) / meta.spot * 10000)
                adverse = move_bps >= adverse_bps
            end
            if bid >= entry_px + tp_ticks then
                out.exits[#out.exits + 1] = { token = tok, reason = "take_profit", use_maker = true }
                last_exit[tok] = now_ms
            elseif adverse or bid <= entry_px - sl_ticks then
                out.exits[#out.exits + 1] = { token = tok, reason = "stop_loss" }
                last_exit[tok] = now_ms
            elseif max_hold_ms > 0 and (now_ms - meta.at_ms) >= max_hold_ms then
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

    -- 2) Quote Maker bid on the stronger OBI side in 0.30-0.70 when spread >= min_spread
    for _, market in ipairs(bk.markets()) do
        local up_held = market.up_token ~= nil and held[market.up_token] ~= nil
        local dn_held = market.down_token ~= nil and held[market.down_token] ~= nil
        if not up_held and not dn_held then
            local best_leg = nil
            local legs = { market.up_token, market.down_token }
            for i = 1, #legs do
                local tok = legs[i]
                local cooled = last_exit[tok] == nil or (now_ms - last_exit[tok]) >= cooldown_ms
                if tok ~= nil and cooled then
                    local book = bk.book(tok)
                    if book ~= nil and book.fresh == true then
                        local bid = tonumber(book.best_bid)
                        local ask = tonumber(book.best_ask)
                        local obi = tonumber(book.obi) or 0
                        if bid ~= nil and ask ~= nil and bid >= min_px and bid <= max_px then
                            local spread = ask - bid
                            if spread >= min_spread and spread <= max_spread and obi >= -0.15 then
                                if best_leg == nil or obi > best_leg.obi then
                                    best_leg = { token = tok, bid = bid, obi = obi }
                                end
                            end
                        end
                    end
                end
            end
            if best_leg ~= nil then
                out.entries[#out.entries + 1] = {
                    token = best_leg.token,
                    price = fmt_px(best_leg.bid),
                    reason = "gamma-spread-maker",
                }
            end
        end
    end

    return out
end
