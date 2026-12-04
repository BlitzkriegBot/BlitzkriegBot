-- spot_lead_scalp — Spot-Impulse Second-Order Momentum Scalper
--
-- Targets the 0.35-0.65 high-Gamma zone when Binance spot prints a clean 3s
-- impulse (>= min_spot_impulse_bps) while binary spread remains tight.
-- Exits immediately on 2-tick trailing giveback, 2s spot-slope flip,
-- hard -sl_ticks stop, or max_hold_sec time stop.

local spot_hist = {}     -- asset -> { { t = ms, p = num } }
local entry_at = {}      -- token -> ms
local peak_bid = {}      -- token -> best bid seen while held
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
    if h == nil or #h == 0 or cur_sp == nil or cur_sp <= 0 then return 0 end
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
        entry_at = {}
        peak_bid = {}
        last_exit = {}
        slot_seen = round.slot
    end

    local now_ms = bk.now_ms and bk.now_ms() or 0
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
        local up_held = market.up_token ~= nil and held[market.up_token] ~= nil
        local dn_held = market.down_token ~= nil and held[market.down_token] ~= nil
        if not up_held and not dn_held and sp ~= nil then
            local mv_3s = spot_move_bps(market.asset, 3200, sp, now_ms)
            local target_tok = nil
            if mv_3s >= min_impulse then
                target_tok = market.up_token
            elseif mv_3s <= -min_impulse then
                target_tok = market.down_token
            end
            local cooled = target_tok ~= nil
                and (last_exit[target_tok] == nil or (now_ms - last_exit[target_tok]) >= cooldown_ms)
            if target_tok ~= nil and cooled then
                local book = bk.book(target_tok)
                if book ~= nil and book.fresh == true then
                    local bid = tonumber(book.best_bid)
                    local ask = tonumber(book.best_ask)
                    if bid ~= nil and ask ~= nil and ask >= min_px and ask <= max_px then
                        local spread = ask - bid
                        if spread >= 0 and spread <= max_spread then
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
