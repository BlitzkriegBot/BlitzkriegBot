//! Progressive 0%-fee post-only Maker SELL profit-harvesting loop.
//!
//! Extracted from `exit_jobs.rs` to keep file sizes bounded. Harvests partial
//! dust-free (`>= 5` share) tranches passively when a directional position
//! visits genuinely profitable or overpriced levels, leaving remaining shares
//! free to ride to `$1.00` settlement (0% fee) without triggering the E31-b
//! residual `ForceExit` backstop.

use super::*;
use crate::position::OpenPosition;

impl Core {
    /// Progressive 0%-fee post-only Maker SELL profit-harvesting loop.
    ///
    /// Works for ALL open directional positions (including `holds_to_settlement`
    /// and `>= 0.80` entries) using dust-free Polymarket `>= 5`-share tranches:
    /// - `>= 15` shares: up to 3 tranches (`>= 5` each, leaving `>= 5`)
    /// - `10..15` shares: 2 tranches (`5` + remainder `>= 5`)
    /// - `5..10` shares: 1 tranche (only in `CeilingOnly` mode)
    ///
    /// Never escalates to a fee-paying Taker (`timeout = -1`) and is cancelled
    /// immediately by `submit_exit_jobs` whenever an emergency exit fires.
    pub(crate) fn sync_maker_profit_harvest_orders(&mut self, now_ms: i64) {
        let mode = crate::exit_policy::MakerHarvestMode::active();
        if mode == crate::exit_policy::MakerHarvestMode::Off {
            return;
        }
        const MIN_REQUOTE_MS: i64 = 1_500;
        const MIN_TL_MS: i64 = 20_000;
        const PULLBACK_MIN_TL_MS: i64 = 25_000;
        const CANCEL_TL_MS: i64 = 15_000;
        let one_cent = Decimal::new(1, 2);
        let two_cent = Decimal::new(2, 2);
        let three_cent = Decimal::new(3, 2);
        let five_cent = Decimal::new(5, 2);
        let max_px = Decimal::new(99, 2);
        let ceil_px = Decimal::new(97, 2);

        let open_snapshot: Vec<OpenPosition> = self.positions.open_positions().to_vec();

        // Pass 1: cancel stale, near-expiry, paired, or drifted harvest orders.
        let stale_ids: Vec<(String, String)> = self
            .ome
            .live_orders()
            .into_iter()
            .filter(|o| {
                o.status.is_live()
                    && !o.cancel_requested
                    && o.side == Side::Sell
                    && o.internal_key.starts_with("exit-harvest-maker:")
                    && !o.internal_key.starts_with("exit-harvest-maker:sdare:")
            })
            .filter_map(|o| {
                let Some(pos) = open_snapshot.iter().find(|p| {
                    p.account_id == o.account_id
                        && p.token_id == o.token_id
                        && p.shares > Decimal::ZERO
                }) else {
                    return Some((o.order_id.clone(), String::new()));
                };
                if self.is_already_paired_hedge_exit_position(pos) {
                    return Some((o.order_id.clone(), pos.id.clone()));
                }
                let tl_ms = if pos.expires_at_ms > 0 {
                    pos.expires_at_ms.saturating_sub(now_ms)
                } else {
                    i64::MAX
                };
                if tl_ms < CANCEL_TL_MS {
                    return Some((o.order_id.clone(), pos.id.clone()));
                }
                let Some(book) = self.books.get(&pos.token_id) else {
                    return Some((o.order_id.clone(), pos.id.clone()));
                };
                let bid = book.best_bid().unwrap_or(Decimal::ZERO);
                // Pull back cleanly if market dropped >= 3c below our resting limit
                // (never chase down into a falling knife or leave stale quotes).
                if bid <= Decimal::ZERO || (o.price - bid) >= three_cent {
                    return Some((o.order_id.clone(), pos.id.clone()));
                }
                if now_ms.saturating_sub(o.submitted_at_ms) >= 4_000
                    && (o.price - bid) >= two_cent
                    && bid < Decimal::new(95, 2)
                {
                    return Some((o.order_id.clone(), pos.id.clone()));
                }
                None
            })
            .collect();
        for (oid, pid) in stale_ids {
            if self.cancel(&oid, now_ms).is_ok() && !pid.is_empty() {
                self.maker_harvest_cooldown_ms.insert(pid, now_ms);
            }
        }

        // Pass 2: track live profit peaks and rest dust-free post-only Maker SELLs.
        for pos in open_snapshot {
            if self.sdare_governs_position(&pos) {
                continue;
            }
            if pos.shares < Decimal::from(5)
                || pos.entry_price <= Decimal::ZERO
                || pos.entry_price >= max_px
                || crate::position::is_hedge_strategy(&pos.strategy)
                || pos.strategy.starts_with("pair_")
                || self.is_already_paired_hedge_exit_position(&pos)
            {
                continue;
            }
            let Some(book) = self.books.get(&pos.token_id) else {
                continue;
            };
            let exit_cfg = self.exit_config_for(&pos.account_id);
            if exit_cfg.max_book_age_sec > 0
                && book.received_ms > 0
                && now_ms.saturating_sub(book.received_ms) > exit_cfg.max_book_age_sec * 1_000
            {
                continue;
            }
            let Some(bid) = book.best_bid().filter(|px| *px > Decimal::ZERO) else {
                continue;
            };
            let ask = book.best_ask().filter(|px| *px > Decimal::ZERO);
            let peak_bid = {
                let entry = self
                    .maker_harvest_peak_bid
                    .entry(pos.id.clone())
                    .or_insert(pos.entry_price);
                if bid > *entry {
                    *entry = bid;
                }
                *entry
            };

            let tl_ms = if pos.expires_at_ms > 0 {
                pos.expires_at_ms.saturating_sub(now_ms)
            } else {
                i64::MAX
            };
            if tl_ms < MIN_TL_MS {
                continue;
            }
            if self
                .maker_harvest_cooldown_ms
                .get(&pos.id)
                .is_some_and(|&last| now_ms.saturating_sub(last) < MIN_REQUOTE_MS)
            {
                continue;
            }
            // Do not compete with any already-live SELL on this token/account.
            let has_live_sell = self
                .ome
                .live_for(&pos.token_id, Side::Sell)
                .into_iter()
                .any(|o| o.status.is_live() && o.account_id == pos.account_id);
            if has_live_sell {
                continue;
            }

            let naked = self.naked_shares_for_position(&pos).trunc();
            if naked < Decimal::from(5) {
                continue;
            }
            let opened = pos.flows.opened_shares.max(pos.shares);
            let sold_frac = if opened > Decimal::ZERO {
                ((opened - pos.shares) / opened).max(Decimal::ZERO)
            } else {
                Decimal::ZERO
            };
            let remaining_upside = Decimal::ONE - pos.entry_price;
            let u_peak = if remaining_upside > Decimal::ZERO {
                (peak_bid - pos.entry_price) / remaining_upside
            } else {
                Decimal::ZERO
            };

            // Post-only safe passive SELL price strictly above best_bid (or joining
            // best_ask on a 1c spread).
            let post_only_px = match ask {
                Some(a) if a > bid + one_cent => (bid + one_cent).min(a - one_cent),
                Some(a) if a > bid => a,
                _ => bid + one_cent,
            }
            .min(max_px);

            let (want_px, is_ceiling, tag) = match mode {
                crate::exit_policy::MakerHarvestMode::Off => continue,
                crate::exit_policy::MakerHarvestMode::CeilingOnly => {
                    if bid >= Decimal::new(96, 2) && pos.entry_price < ceil_px {
                        (ceil_px.max(post_only_px).min(max_px), true, "ceil")
                    } else {
                        continue;
                    }
                }
                crate::exit_policy::MakerHarvestMode::Ladder => {
                    // Progressive 1/3 at u=0.40, 1/3 at u=0.70, final 1/3 runner
                    // rides free to `$1.00` settlement (no unconditional 0.97 dump).
                    if sold_frac < Decimal::new(20, 2) && naked >= Decimal::from(10) {
                        let t1 = (pos.entry_price + Decimal::new(40, 2) * remaining_upside)
                            .round_dp_with_strategy(2, rust_decimal::RoundingStrategy::AwayFromZero)
                            .max(pos.entry_price + one_cent)
                            .min(ceil_px);
                        if bid >= t1 - two_cent {
                            (t1.max(post_only_px).min(max_px), false, "u40")
                        } else {
                            continue;
                        }
                    } else if sold_frac < Decimal::new(55, 2) && naked >= Decimal::from(10) {
                        let t2 = (pos.entry_price + Decimal::new(70, 2) * remaining_upside)
                            .round_dp_with_strategy(2, rust_decimal::RoundingStrategy::AwayFromZero)
                            .max(pos.entry_price + one_cent)
                            .min(ceil_px);
                        if bid >= t2 - two_cent {
                            (t2.max(post_only_px).min(max_px), false, "u70")
                        } else {
                            continue;
                        }
                    } else {
                        continue;
                    }
                }
                crate::exit_policy::MakerHarvestMode::FvOnly => {
                    if post_only_px >= pos.entry_price + one_cent
                        && sold_frac < Decimal::new(65, 2)
                        && naked >= Decimal::from(10)
                    {
                        let dur_sec = self.position_eff_round_sec(pos.account_id.as_str(), &pos);
                        let eff_dur = if dur_sec > 0 {
                            dur_sec
                        } else {
                            crate::fair_value::DEFAULT_ROUND_SEC
                        };
                        let fv_overpriced = self
                            .fair_value_engine
                            .estimate_fair_prob_for_duration(
                                &pos.asset,
                                pos.direction == SignalDirection::Up,
                                pos.round_slot,
                                eff_dur,
                                tl_ms / 1_000,
                                now_ms,
                            )
                            .is_some_and(|est| post_only_px >= est.fair_prob + three_cent);
                        if fv_overpriced {
                            (post_only_px, false, "fv")
                        } else {
                            continue;
                        }
                    } else {
                        continue;
                    }
                }
                crate::exit_policy::MakerHarvestMode::FvPullback => {
                    if post_only_px >= pos.entry_price + one_cent
                        && sold_frac < Decimal::new(65, 2)
                        && naked >= Decimal::from(10)
                    {
                        let dur_sec = self.position_eff_round_sec(pos.account_id.as_str(), &pos);
                        let eff_dur = if dur_sec > 0 {
                            dur_sec
                        } else {
                            crate::fair_value::DEFAULT_ROUND_SEC
                        };
                        let fv_overpriced = self
                            .fair_value_engine
                            .estimate_fair_prob_for_duration(
                                &pos.asset,
                                pos.direction == SignalDirection::Up,
                                pos.round_slot,
                                eff_dur,
                                tl_ms / 1_000,
                                now_ms,
                            )
                            .is_some_and(|est| post_only_px >= est.fair_prob + three_cent);
                        let peak_pullback = tl_ms >= PULLBACK_MIN_TL_MS
                            && (u_peak >= Decimal::new(35, 2)
                                || (peak_bid - pos.entry_price) >= five_cent)
                            && (peak_bid - bid) >= two_cent
                            && bid > pos.entry_price + one_cent
                            && post_only_px > pos.entry_price + one_cent;
                        if fv_overpriced {
                            (post_only_px, false, "fv")
                        } else if peak_pullback && sold_frac < Decimal::new(55, 2) {
                            (post_only_px, false, "pb")
                        } else {
                            continue;
                        }
                    } else {
                        continue;
                    }
                }
            };

            if want_px <= pos.entry_price || want_px <= bid || want_px > max_px {
                continue;
            }
            // Dust-free Polymarket tranche size (`>= 5` shares, leaving `>= 5` or `0`).
            let tranche_size = if is_ceiling {
                naked
            } else if naked >= Decimal::from(15) {
                let third = (naked / Decimal::from(3)).trunc().max(Decimal::from(5));
                if naked - third >= Decimal::from(5) {
                    third
                } else {
                    continue;
                }
            } else if naked >= Decimal::from(10) {
                Decimal::from(5)
            } else {
                continue;
            };

            let seq = self
                .maker_harvest_tranches_done
                .get(&pos.id)
                .copied()
                .unwrap_or(0)
                .saturating_add(1);
            let req = OrderRequest {
                token_id: pos.token_id.clone(),
                condition_id: pos.condition_id.clone(),
                side: Side::Sell,
                mode: FillPolicy::Maker,
                price: want_px,
                size: tranche_size,
                internal_key: format!(
                    "exit-harvest-maker:{}:{}:{tag}:{seq}",
                    pos.account_id.as_str(),
                    pos.id,
                ),
                strategy: pos.strategy.clone(),
                asset: pos.asset.clone(),
                direction: pos.direction.as_str().to_string(),
                round_slot: pos.round_slot,
                account_id: pos.account_id.clone(),
            };
            self.note_exit_reason(&pos.token_id, ExitReason::TakeProfit);
            if self.place(req, -1, now_ms).is_ok() {
                self.maker_harvest_tranches_done.insert(pos.id.clone(), seq);
            }
            self.maker_harvest_cooldown_ms
                .insert(pos.id.clone(), now_ms);
        }
    }
}
