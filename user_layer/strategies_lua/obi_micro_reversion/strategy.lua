-- obi_micro_reversion — Crash/Panic Orderbook Overshoot Micro-Reversion Scalper
--
-- Profits from temporary liquidity vacuums caused by panic market orders
-- sweeping a binary orderbook >= drop_ticks within 3 seconds while Binance
-- spot did not fall proportionally. Rests a Maker bid at best_bid + 0.01
-- (capped below best_ask so it never crosses as taker) once OBI stabilizes.
--
-- Strict HFT Scalping Discipline:
--   * Take profit: +tp_ticks (default +0.04)
--   * Hard stop-loss: -sl_ticks (default -0.03)
--   * Time stop: max_hold_sec (default 45s) — never held to settlement.

local mid_hist = {}      -- token -> { { t = ms, p = num } }
local spot_hist = {}     -- asset -> { { t = ms, p = num } }
local entry_at = {}      -- token -> first observed hold timestamp (ms)
local last_exit = {}     -- token -> last exit timestamp (ms)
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
        while #h > 1 and (now_ms - h[1].t) > 5000 do
            table.remove(h, 1)
        end
    end
    return sp
end

local function spot_drop_bps(asset, is_up, cur_sp, now_ms)
    local h = spot_hist[asset]
    if h == nil or #h == 0 or cur_sp == nil or cur_sp <= 0 then return 0 end
    local ref = h[1].p
    for i = 1, #h do
        if (now_ms - h[i].t) <= 3500 then
            ref = h[i].p
            break
        end
    end
    if ref == nil or ref <= 0 then return 0 end
    if is_up then
        return (ref - cur_sp) / ref * 10000
    else
        return (cur_sp - ref) / ref * 10000
    end
end

local function record_mid(token, mid, now_ms)
    local h = mid_hist[token]
    if h == nil then
        h = {}
        mid_hist[token] = h
    end
    local last = h[#h]
    if last == nil or (now_ms - last.t) >= 250 then
        h[#h + 1] = { t = now_ms, p = mid }
        while #h > 1 and (now_ms - h[1].t) > 4000 do
            table.remove(h, 1)
        end
    end
end

local function recent_peak_mid(token, now_ms)
    local h = mid_hist[token]
    if h == nil then return nil end
    local peak = nil
    for i = 1, #h do
        if (now_ms - h[i].t) <= 3500 then
            if peak == nil or h[i].p > peak then
                peak = h[i].p
            end
        end
    end
    return peak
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
        mid_hist = {}
        entry_at = {}
        last_exit = {}
        slot_seen = round.slot
    end
end

function bk_on_book(update)
    if update == nil or update.symbol == nil or update.mid == nil then return end
    local m = tonumber(update.mid)
    local t = tonumber(update.ts_ms) or (bk.now_ms and bk.now_ms() or 0)
    if m ~= nil and m > 0 and t > 0 then
        record_mid(update.symbol, m, t)
    end
end

function bk_evaluate()
    local out = { entries = {}, exits = {}, breaks = {} }
    local round = bk.round()
    if round == nil or round.slot == nil or round.time_left_sec == nil then
        return out
    end
    if slot_seen ~= round.slot then
        mid_hist = {}
        entry_at = {}
        last_exit = {}
        slot_seen = round.slot
    end

    local now_ms = bk.now_ms and bk.now_ms() or 0
    local params = bk.params() or {}
    local min_px = num_param(params, "min_px", 0.20)
    local max_px = num_param(params, "max_px", 0.75)
    local drop_ticks = num_param(params, "drop_ticks", 0.04)
    local max_spot_drop = num_param(params, "max_spot_drop_bps", 20)
    local min_obi = num_param(params, "min_obi", -0.35)
    local tp_ticks = num_param(params, "tp_ticks", 0.04)
    local sl_ticks = num_param(params, "sl_ticks", 0.03)
    local max_hold_ms = int_param(params, "max_hold_sec", 45) * 1000
    local min_tl = int_param(params, "min_time_left", 180)
    local max_tl = int_param(params, "max_time_left", 780)
    local max_spread = num_param(params, "max_spread", 0.04)
    local cooldown_ms = int_param(params, "cooldown_sec", 20) * 1000

    local held = held_index()

    -- Clean up timestamps for closed positions
    for tok in pairs(entry_at) do
        if held[tok] == nil then
            entry_at[tok] = nil
            last_exit[tok] = now_ms
        end
    end

    -- 1) Evaluate exits on all held positions (TP / SL / Time Stop)
    for tok, row in pairs(held) do
        if entry_at[tok] == nil then
            entry_at[tok] = now_ms
        end
        local entry_px = tonumber(row.entry_price)
        local book = bk.book(tok)
        local bid = (book ~= nil and book.fresh == true) and tonumber(book.best_bid) or nil
        if entry_px ~= nil and entry_px > 0 and bid ~= nil and bid > 0 then
            if bid >= entry_px + tp_ticks then
                out.exits[#out.exits + 1] = { token = tok, reason = "take_profit", use_maker = true }
                last_exit[tok] = now_ms
            elseif bid <= entry_px - sl_ticks then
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

    -- 2) Entries only inside safe mid-round window
    if round.time_left_sec < min_tl or round.time_left_sec > max_tl then
        return out
    end

    for _, market in ipairs(bk.markets()) do
        local sp = record_spot(market.asset, now_ms)
        local up_held = market.up_token ~= nil and held[market.up_token] ~= nil
        local dn_held = market.down_token ~= nil and held[market.down_token] ~= nil
        if not up_held and not dn_held then
            local legs = {
                { token = market.up_token, is_up = true },
                { token = market.down_token, is_up = false },
            }
            for i = 1, #legs do
                local tok = legs[i].token
                local is_up = legs[i].is_up
                local cooled = last_exit[tok] == nil or (now_ms - last_exit[tok]) >= cooldown_ms
                if tok ~= nil and cooled then
                    local book = bk.book(tok)
                    if book ~= nil and book.fresh == true then
                        local bid = tonumber(book.best_bid)
                        local ask = tonumber(book.best_ask)
                        local mid = tonumber(book.mid)
                        local obi = tonumber(book.obi) or 0
                        if bid ~= nil and ask ~= nil and mid ~= nil and bid >= min_px and bid <= max_px then
                            record_mid(tok, mid, now_ms)
                            local spread = ask - bid
                            local peak = recent_peak_mid(tok, now_ms)
                            local drop = peak ~= nil and (peak - mid) or 0
                            local sp_drop = spot_drop_bps(market.asset, is_up, sp, now_ms)
                            if spread >= 0 and spread <= max_spread
                                and drop >= drop_ticks
                                and sp_drop <= max_spot_drop
                                and obi >= min_obi
                            then
                                -- Step 1 tick ahead of best_bid while staying strictly below best_ask (Maker)
                                local quote = (ask - bid >= 0.02) and (bid + 0.01) or bid
                                out.entries[#out.entries + 1] = {
                                    token = tok,
                                    price = fmt_px(quote),
                                    reason = "obi-reversion-maker",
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
