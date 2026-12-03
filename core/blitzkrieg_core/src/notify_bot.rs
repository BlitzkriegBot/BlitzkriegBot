//! Platform-agnostic interactive bot command router and basic chat responder
//! shared by all bidirectional [`blitzkrieg_market_api::NotifyPlugin`] channels
//! (Telegram, Weixin ClawBot, and any future notification plugin).

use crate::model::Mode;
use crate::service::Core;
use blitzkrieg_market_api::InboundChatMessage;
use blitzkrieg_market_api::net::now_ms;
use rust_decimal::Decimal;
use std::sync::Arc;
use tokio::sync::Mutex as AsyncMutex;

/// Strongly-typed commands supported across all notification channels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotCommand {
    Help,
    Ping,
    Status,
    Positions,
    Pnl,
    Risk,
    Rounds,
    Logs {
        limit: usize,
    },
    Freeze {
        account: String,
        reason: Option<String>,
    },
    Unfreeze {
        account: String,
        clear_kill: bool,
    },
    Kill {
        confirmed: bool,
    },
}

/// Parse an inbound chat text into a [`BotCommand`].
/// Supports slash commands (`/status`, `/status@MyBot`, `/pause acct reason`,
/// `/kill confirm`, `/logs 10`) as well as common Chinese/English shortcuts.
pub fn parse_bot_command(raw: &str) -> Option<BotCommand> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }

    if let Some(rest) = text.strip_prefix('/') {
        let mut parts = rest.split_whitespace();
        let head = parts
            .next()?
            .split('@')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let args: Vec<&str> = parts.collect();
        return match head.as_str() {
            "help" | "start" | "menu" | "h" => Some(BotCommand::Help),
            "ping" => Some(BotCommand::Ping),
            "status" | "s" => Some(BotCommand::Status),
            "pos" | "positions" | "p" => Some(BotCommand::Positions),
            "pnl" | "profit" => Some(BotCommand::Pnl),
            "risk" | "gates" => Some(BotCommand::Risk),
            "rounds" | "round" | "r" => Some(BotCommand::Rounds),
            "logs" | "log" | "alerts" => {
                let limit = args
                    .first()
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(5)
                    .clamp(1, 20);
                Some(BotCommand::Logs { limit })
            }
            "freeze" | "pause" => {
                let account = args
                    .first()
                    .copied()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("default")
                    .to_string();
                let reason = if args.len() > 1 {
                    Some(args[1..].join(" "))
                } else {
                    None
                };
                Some(BotCommand::Freeze { account, reason })
            }
            "unfreeze" | "resume" => {
                let clear_kill = head == "resume" && args.is_empty();
                let account = args
                    .first()
                    .copied()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("default")
                    .to_string();
                Some(BotCommand::Unfreeze {
                    account,
                    clear_kill,
                })
            }
            "kill" => {
                let confirmed = args
                    .first()
                    .map(|s| s.eq_ignore_ascii_case("confirm"))
                    .unwrap_or(false);
                Some(BotCommand::Kill { confirmed })
            }
            _ => None,
        };
    }

    let lower = text.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "help" | "帮助" | "菜单" | "命令" | "?" | "？"
    ) {
        return Some(BotCommand::Help);
    }
    if matches!(
        lower.as_str(),
        "ping" | "hi" | "hello" | "在吗" | "在么" | "你好" | "您好"
    ) {
        return Some(BotCommand::Ping);
    }
    if text.contains("持仓") || lower == "pos" || lower == "positions" {
        return Some(BotCommand::Positions);
    }
    if text.contains("盈亏")
        || text.contains("收益")
        || text.contains("亏了")
        || text.contains("赚了")
        || lower == "pnl"
    {
        return Some(BotCommand::Pnl);
    }
    if text.contains("轮次") || text.contains("倒计时") || lower == "rounds" {
        return Some(BotCommand::Rounds);
    }
    if text.contains("日志") || text.contains("最近告警") || lower == "logs" {
        return Some(BotCommand::Logs { limit: 5 });
    }
    if text.contains("风控") || text.contains("熔断") || text.contains("冻结") || lower == "risk"
    {
        return Some(BotCommand::Risk);
    }
    if text.contains("状态") || text.contains("余额") || lower == "status" {
        return Some(BotCommand::Status);
    }

    None
}

fn help_text() -> String {
    [
        "BlitzkriegBot 交互指令（全通知通道通用）：",
        "• /status（或发「状态/余额」）：运行模式、余额与持仓概览",
        "• /pos（或发「持仓」）：当前开仓列表与现价浮盈",
        "• /pnl（或发「盈亏/收益」）：已平仓胜率与净盈亏",
        "• /rounds（或发「轮次」）：当前 5m/15m 轮次倒计时与可交易状态",
        "• /risk（或发「风控/熔断」）：急停与账户冻结门禁状态",
        "• /logs [n]（或发「日志」）：拉取最近 n 条系统告警（默认 5，上限 20）",
        "• /pause [账户] [原因]（同 /freeze）：暂停指定账户开新仓（保留平仓）",
        "• /resume [账户]（同 /unfreeze）：恢复指定账户（无参数时同时解除急停）",
        "• /kill confirm：触发全局急停（KillSwitch，需带 confirm 二次确认）",
        "• /ping（或发「在吗」）：连通性测试 | /help：本帮助",
    ]
    .join("\n")
}

fn format_duration_label(sec: i64) -> String {
    match sec {
        300 => "5m".to_string(),
        900 => "15m".to_string(),
        3600 => "1h".to_string(),
        86400 => "1d".to_string(),
        other => format!("{other}s"),
    }
}

/// Dispatch one authenticated inbound message against [`Core`] and return the
/// human-readable reply text.
pub async fn handle_inbound_message(
    core: &Arc<AsyncMutex<Core>>,
    msg: &InboundChatMessage,
) -> String {
    let Some(cmd) = parse_bot_command(&msg.text) else {
        return format!(
            "收到消息，但未识别为指令。发送 /help 查看可用命令，或直接发送「状态」「持仓」「盈亏」「轮次」「风控」「日志」。\n（通道：{}）",
            msg.channel
        );
    };

    match cmd {
        BotCommand::Help => help_text(),
        BotCommand::Ping => {
            let guard = core.lock().await;
            let mode = format!("{:?}", guard.mode());
            let open_cnt = guard.positions().open_positions().len();
            format!("在线正常（模式：{mode}，当前持仓：{open_cnt} 笔）。发送 /help 查看全部命令。")
        }
        BotCommand::Status => {
            let guard = core.lock().await;
            let mode = format!("{:?}", guard.mode());
            let ledger = guard.ledger();
            let balance = ledger.balance().round_dp(2);
            let reserved = ledger.reserved().round_dp(2);
            let available = ledger.available().round_dp(2);
            let open_cnt = guard.positions().open_positions().len();
            let killed = guard.is_killed();
            let notify_status = guard.notify_dispatcher().status();
            let channels = if notify_status.mounted_plugins.is_empty() {
                "无".to_string()
            } else {
                notify_status.mounted_plugins.join(", ")
            };
            format!(
                "【系统状态】\n模式：{mode} | 全局急停：{}\n余额：${balance}（可用 ${available}，冻结 ${reserved}）\n当前持仓：{open_cnt} 笔\n已挂载通知通道：{channels}",
                if killed { "已触发" } else { "正常" }
            )
        }
        BotCommand::Positions => {
            let guard = core.lock().await;
            let positions = guard.positions().open_positions();
            if positions.is_empty() {
                return "【当前持仓】暂无未平仓位。".to_string();
            }
            let mut lines = vec![format!("【当前持仓】共 {} 笔：", positions.len())];
            for pos in positions.iter().take(10) {
                let entry = pos.entry_price.round_dp(4);
                let shares = pos.shares.round_dp(2);
                let (cur_str, pct) = match pos.mark() {
                    Some(cur) if cur > Decimal::ZERO => {
                        let p = if pos.entry_price > Decimal::ZERO {
                            let val = ((cur - pos.entry_price) / pos.entry_price
                                * Decimal::ONE_HUNDRED)
                                .round_dp(2);
                            format!("{val:+}%")
                        } else {
                            "—".to_string()
                        };
                        (cur.round_dp(4).to_string(), p)
                    }
                    _ => ("未报价".to_string(), "—".to_string()),
                };
                lines.push(format!(
                    "• [{}] {} {} {}股 | 均价 {} → 现价 {} ({})",
                    pos.account_id,
                    pos.asset,
                    pos.direction.as_str(),
                    shares,
                    entry,
                    cur_str,
                    pct
                ));
            }
            if positions.len() > 10 {
                lines.push(format!(
                    "… 其余 {} 笔请前往 WebUI 查看",
                    positions.len() - 10
                ));
            }
            lines.join("\n")
        }
        BotCommand::Pnl => {
            let guard = core.lock().await;
            let summary = guard.trade_summary(None);
            let total = summary["totalTrades"].as_u64().unwrap_or(0);
            let wins = summary["wins"].as_u64().unwrap_or(0);
            let losses = summary["losses"].as_u64().unwrap_or(0);
            let win_rate = summary["winRate"].as_f64().unwrap_or(0.0);
            let net_pnl = summary["attributedNetPnl"].as_f64().unwrap_or(0.0);
            let fees = summary["totalFees"].as_f64().unwrap_or(0.0);
            let balance = guard.ledger().balance().round_dp(2);
            format!(
                "【已平仓盈亏统计】\n总成交：{total} 笔（胜 {wins} / 负 {losses}，胜率 {win_rate:.1}%）\n净盈亏：${net_pnl:+.2} | 手续费：${fees:.2}\n当前现金余额：${balance}"
            )
        }
        BotCommand::Rounds => {
            let guard = core.lock().await;
            let rounds = guard.current_rounds_view(now_ms());
            if rounds.is_empty() {
                return "【当前轮次】暂无活跃轮次视图（引擎未启动或无活跃账户）。".to_string();
            }
            let mut lines = vec![format!("【当前轮次】共 {} 个账户视图：", rounds.len())];
            for r in rounds.iter().take(10) {
                let dur = format_duration_label(r.duration_sec);
                let venue = if r.venue.is_empty() {
                    "default"
                } else {
                    r.venue.as_str()
                };
                let tradable = if r.can_trade {
                    "可交易"
                } else {
                    "等待/禁开"
                };
                lines.push(format!(
                    "• [{}] {venue} {dur} | 剩余 {}s | 标的 {} 个 | {tradable}",
                    r.account_id,
                    r.time_left_sec,
                    r.prices.len()
                ));
            }
            lines.join("\n")
        }
        BotCommand::Logs { limit } => {
            let guard = core.lock().await;
            let alerts = guard.notify_dispatcher().recent_alerts(limit);
            if alerts.is_empty() {
                return "【最近系统告警】当前进程启动以来暂无告警记录。".to_string();
            }
            let mut lines = vec![format!("【最近 {} 条系统告警】", alerts.len())];
            for ev in alerts {
                let scope = ev.account_id.as_deref().unwrap_or("global");
                lines.push(format!(
                    "• [{:?}] {:?} ({scope})：{}",
                    ev.level, ev.event_type, ev.message
                ));
            }
            lines.join("\n")
        }
        BotCommand::Risk => {
            let guard = core.lock().await;
            let killed = guard.is_killed();
            let stats = guard.engine_stats();
            let mut lines = vec![format!(
                "【风控与冻结状态】\n全局急停（KillSwitch）：{}",
                if killed { "已触发" } else { "未触发" }
            )];
            if let Some(dl) = stats.get("dailyLoss").and_then(|v| v.as_object()) {
                let tripped = dl
                    .get("anyTripped")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let realized = dl
                    .get("realizedPnlUsd")
                    .and_then(|v| v.as_str())
                    .unwrap_or("0");
                let limit = dl.get("limitUsd").and_then(|v| v.as_str()).unwrap_or("—");
                lines.push(format!(
                    "当日已实现盈亏：${realized} / 熔断线 ${limit}（{}）",
                    if tripped { "已熔断" } else { "正常" }
                ));
            }
            let blocked: Vec<String> = stats
                .get("accountGates")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter(|g| g.get("blocked").and_then(|b| b.as_bool()).unwrap_or(false))
                        .map(|g| {
                            let acc = g
                                .get("account")
                                .and_then(|v| v.as_str())
                                .unwrap_or("unknown");
                            let reason =
                                g.get("reason").and_then(|v| v.as_str()).unwrap_or("frozen");
                            format!("• {acc}：{reason}")
                        })
                        .collect()
                })
                .unwrap_or_default();
            if blocked.is_empty() {
                lines.push("账户开仓门禁：全部正常".to_string());
            } else {
                lines.push("已冻结/拦截账户：".to_string());
                lines.extend(blocked);
            }
            lines.join("\n")
        }
        BotCommand::Freeze { account, reason } => {
            let mut guard = core.lock().await;
            if guard.mode() == Mode::ReadOnly {
                return "当前内核运行在只读模式（ReadOnly），拒绝执行暂停/冻结操作。".to_string();
            }
            let why = reason.unwrap_or_else(|| format!("manual freeze via {} bot", msg.channel));
            guard.freeze_account_manual(&account, why.clone());
            format!("已暂停/冻结账户 `{account}` 开新仓（平仓不受影响）。原因：{why}")
        }
        BotCommand::Unfreeze {
            account,
            clear_kill,
        } => {
            let mut guard = core.lock().await;
            if guard.mode() == Mode::ReadOnly {
                return "当前内核运行在只读模式（ReadOnly），拒绝执行恢复/解冻操作。".to_string();
            }
            let mut notes = Vec::new();
            if clear_kill && guard.is_killed() {
                guard.resume();
                notes.push("已解除全局急停（KillSwitch）".to_string());
            }
            let actor = format!("notify-bot:{}", msg.channel);
            match guard.unfreeze_account(&account, &actor, now_ms()) {
                Ok(res) => {
                    notes.push(format!(
                        "账户 `{account}` 解冻完成（unfrozen={}，当前允许开仓={}）",
                        res.unfrozen, res.entries_allowed
                    ));
                    notes.join("；")
                }
                Err(e) => {
                    notes.push(format!("解冻账户 `{account}` 失败：{e}"));
                    notes.join("；")
                }
            }
        }
        BotCommand::Kill { confirmed } => {
            if !confirmed {
                return "⚠️ 危险操作：/kill 将立即触发全局急停（KillSwitch），阻断所有账户开新仓。\n如确认执行，请发送：/kill confirm".to_string();
            }
            let mut guard = core.lock().await;
            if guard.mode() == Mode::ReadOnly {
                return "当前内核运行在只读模式（ReadOnly），拒绝执行急停操作。".to_string();
            }
            let reason = format!("manual kill via {} bot", msg.channel);
            guard.kill(reason.clone());
            format!(
                "🚨 已触发全局急停（KillSwitch）：{reason}\n所有账户新开仓已阻断，如需恢复请发送 /resume。"
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_bot_command_handles_slash_mentions_and_chinese_shortcuts() {
        assert_eq!(parse_bot_command("/help"), Some(BotCommand::Help));
        assert_eq!(
            parse_bot_command("/status@BlitzkriegBot"),
            Some(BotCommand::Status)
        );
        assert_eq!(parse_bot_command("/pos"), Some(BotCommand::Positions));
        assert_eq!(
            parse_bot_command("现在持仓有多少"),
            Some(BotCommand::Positions)
        );
        assert_eq!(parse_bot_command("今天亏了多少"), Some(BotCommand::Pnl));
        assert_eq!(parse_bot_command("在吗"), Some(BotCommand::Ping));
        assert_eq!(parse_bot_command("风控状态"), Some(BotCommand::Risk));
        assert_eq!(parse_bot_command("/rounds"), Some(BotCommand::Rounds));
        assert_eq!(parse_bot_command("当前轮次"), Some(BotCommand::Rounds));
        assert_eq!(
            parse_bot_command("/logs 12"),
            Some(BotCommand::Logs { limit: 12 })
        );
        assert_eq!(
            parse_bot_command("/logs 99"),
            Some(BotCommand::Logs { limit: 20 })
        );
        assert_eq!(
            parse_bot_command("/pause live-1 异常波动暂停"),
            Some(BotCommand::Freeze {
                account: "live-1".to_string(),
                reason: Some("异常波动暂停".to_string()),
            })
        );
        assert_eq!(
            parse_bot_command("/resume"),
            Some(BotCommand::Unfreeze {
                account: "default".to_string(),
                clear_kill: true,
            })
        );
        assert_eq!(
            parse_bot_command("/unfreeze live-1"),
            Some(BotCommand::Unfreeze {
                account: "live-1".to_string(),
                clear_kill: false,
            })
        );
        assert_eq!(
            parse_bot_command("/kill"),
            Some(BotCommand::Kill { confirmed: false })
        );
        assert_eq!(
            parse_bot_command("/kill confirm"),
            Some(BotCommand::Kill { confirmed: true })
        );
        assert_eq!(parse_bot_command("随便聊聊别的"), None);
    }
}
