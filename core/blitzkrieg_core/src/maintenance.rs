//! Scheduled venue maintenance-window guard (Dec 14 CLOB upgrade readiness).
//!
//! Configured via read-only `.env` / process env variables:
//! - `BK_MAINTENANCE_WINDOWS`: comma- or semicolon-separated ISO-8601 intervals
//!   `START/END` (e.g. `2026-12-14T10:00-05:00/2026-12-14T11:00-05:00`,
//!   supporting `Z`, `+HH:MM`, `-HH:MM`, `ET`/`EST` = `-05:00`, `EDT` = `-04:00`).
//! - `BK_MAINTENANCE_PRE_DRAIN_SECS`: seconds before each window to enter
//!   pre-drain (default `300` = 5 min).
//! - `BK_MAINTENANCE_POST_COOLDOWN_SECS`: seconds after each window to hold
//!   entries while the post-maintenance book stabilizes (default `60`).
//!
//! Safety doctrine:
//! - Opening entries (`Side::Buy`, non-close) are refused during `PreDrain`,
//!   `InWindow`, and `PostCooldown`.
//! - Closing/exit orders are NEVER blocked so existing exposure is never trapped.
//! - Entering `PreDrain` / `InWindow` fires a one-shot drain signal per window so
//!   `Core::tick` actively cancels resting opening BUY orders before the venue
//!   drops offline.

use std::collections::HashSet;

pub const DEFAULT_PRE_DRAIN_SECS: i64 = 300;
pub const DEFAULT_POST_COOLDOWN_SECS: i64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaintenanceWindow {
    pub start_ms: i64,
    pub end_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaintenancePhase {
    Normal,
    PreDrain {
        window_start_ms: i64,
        window_end_ms: i64,
        secs_until_start: i64,
    },
    InWindow {
        window_start_ms: i64,
        window_end_ms: i64,
        secs_remaining: i64,
    },
    PostCooldown {
        window_end_ms: i64,
        secs_remaining: i64,
    },
}

#[derive(Debug, Clone, Default)]
pub struct MaintenanceGuard {
    windows: Vec<MaintenanceWindow>,
    pre_drain_ms: i64,
    post_cooldown_ms: i64,
    drained_starts: HashSet<i64>,
}

impl MaintenanceGuard {
    pub fn disabled() -> Self {
        Self::default()
    }

    pub fn new(
        mut windows: Vec<MaintenanceWindow>,
        pre_drain_secs: i64,
        post_cooldown_secs: i64,
    ) -> Self {
        windows.retain(|w| w.end_ms > w.start_ms);
        windows.sort_by_key(|w| w.start_ms);
        Self {
            windows,
            pre_drain_ms: pre_drain_secs.max(0).saturating_mul(1_000),
            post_cooldown_ms: post_cooldown_secs.max(0).saturating_mul(1_000),
            drained_starts: HashSet::new(),
        }
    }

    /// Build from an env lookup closure (`process env > .env`).
    /// Invalid window tokens are logged loudly and skipped rather than panicking
    /// on a typo, while valid windows remain armed.
    pub fn from_env_lookup<F>(lookup: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let raw = lookup("BK_MAINTENANCE_WINDOWS").unwrap_or_default();
        if raw.trim().is_empty() {
            return Self::disabled();
        }
        let pre_drain_secs = lookup("BK_MAINTENANCE_PRE_DRAIN_SECS")
            .and_then(|v| v.trim().parse::<i64>().ok())
            .filter(|&v| v >= 0)
            .unwrap_or(DEFAULT_PRE_DRAIN_SECS);
        let post_cooldown_secs = lookup("BK_MAINTENANCE_POST_COOLDOWN_SECS")
            .and_then(|v| v.trim().parse::<i64>().ok())
            .filter(|&v| v >= 0)
            .unwrap_or(DEFAULT_POST_COOLDOWN_SECS);

        let mut windows = Vec::new();
        for token in raw.split([',', ';']) {
            let trimmed = token.trim();
            if trimmed.is_empty() {
                continue;
            }
            match parse_window_interval(trimmed) {
                Ok(w) => windows.push(w),
                Err(err) => {
                    tracing::warn!(
                        raw = %trimmed,
                        reason = %err,
                        "ignoring invalid BK_MAINTENANCE_WINDOWS entry"
                    );
                }
            }
        }
        Self::new(windows, pre_drain_secs, post_cooldown_secs)
    }

    pub fn is_armed(&self) -> bool {
        !self.windows.is_empty()
    }

    pub fn window_count(&self) -> usize {
        self.windows.len()
    }

    pub fn phase(&self, now_ms: i64) -> MaintenancePhase {
        // Priority: InWindow > PreDrain > PostCooldown > Normal.
        for w in &self.windows {
            if now_ms >= w.start_ms && now_ms < w.end_ms {
                return MaintenancePhase::InWindow {
                    window_start_ms: w.start_ms,
                    window_end_ms: w.end_ms,
                    secs_remaining: (w.end_ms - now_ms + 999) / 1_000,
                };
            }
        }
        for w in &self.windows {
            let drain_at = w.start_ms.saturating_sub(self.pre_drain_ms);
            if now_ms >= drain_at && now_ms < w.start_ms {
                return MaintenancePhase::PreDrain {
                    window_start_ms: w.start_ms,
                    window_end_ms: w.end_ms,
                    secs_until_start: (w.start_ms - now_ms + 999) / 1_000,
                };
            }
        }
        for w in &self.windows {
            let resume_at = w.end_ms.saturating_add(self.post_cooldown_ms);
            if now_ms >= w.end_ms && now_ms < resume_at {
                return MaintenancePhase::PostCooldown {
                    window_end_ms: w.end_ms,
                    secs_remaining: (resume_at - now_ms + 999) / 1_000,
                };
            }
        }
        MaintenancePhase::Normal
    }

    /// Returns `Some(reason)` when opening entries must be refused.
    pub fn blocks_new_entries(&self, now_ms: i64) -> Option<String> {
        match self.phase(now_ms) {
            MaintenancePhase::Normal => None,
            MaintenancePhase::PreDrain {
                secs_until_start, ..
            } => Some(format!(
                "maintenance_window_pre_drain: venue maintenance starts in {secs_until_start}s — new entries paused"
            )),
            MaintenancePhase::InWindow { secs_remaining, .. } => Some(format!(
                "maintenance_window_active: venue maintenance in progress ({secs_remaining}s remaining) — new entries paused"
            )),
            MaintenancePhase::PostCooldown { secs_remaining, .. } => Some(format!(
                "maintenance_window_post_cooldown: waiting {secs_remaining}s for post-maintenance orderbook stabilization"
            )),
        }
    }

    /// Edge-triggered once per scheduled window when entering `PreDrain` or `InWindow`.
    /// Callers cancel resting opening BUY orders when this returns `Some(window_start_ms)`.
    pub fn take_due_drain(&mut self, now_ms: i64) -> Option<MaintenanceWindow> {
        let active = match self.phase(now_ms) {
            MaintenancePhase::PreDrain {
                window_start_ms,
                window_end_ms,
                ..
            }
            | MaintenancePhase::InWindow {
                window_start_ms,
                window_end_ms,
                ..
            } => MaintenanceWindow {
                start_ms: window_start_ms,
                end_ms: window_end_ms,
            },
            MaintenancePhase::Normal | MaintenancePhase::PostCooldown { .. } => return None,
        };
        if self.drained_starts.insert(active.start_ms) {
            Some(active)
        } else {
            None
        }
    }

    pub fn next_window(&self, now_ms: i64) -> Option<MaintenanceWindow> {
        self.windows
            .iter()
            .copied()
            .find(|w| w.end_ms.saturating_add(self.post_cooldown_ms) > now_ms)
    }
}

/// Parse `START/END` (e.g. `2026-12-14T10:00-05:00/2026-12-14T11:00-05:00`).
pub fn parse_window_interval(raw: &str) -> Result<MaintenanceWindow, String> {
    let (lhs, rhs) = raw
        .split_once('/')
        .ok_or_else(|| "expected START/END separated by '/'".to_string())?;
    let start_ms = parse_timestamp_ms(lhs.trim())?;
    let end_ms = parse_timestamp_ms(rhs.trim())?;
    if end_ms <= start_ms {
        return Err("window end must be strictly after start".to_string());
    }
    Ok(MaintenanceWindow { start_ms, end_ms })
}

/// Parse an ISO-8601 timestamp with `Z`, `+HH:MM`, `-HH:MM`, `ET`/`EST` (`-05:00`), or `EDT` (`-04:00`).
pub fn parse_timestamp_ms(raw: &str) -> Result<i64, String> {
    let s = raw.trim();
    if s.len() < 17 {
        return Err(format!("timestamp too short: {s}"));
    }
    let (dt_part, offset_secs) = if let Some(prefix) = s.strip_suffix('Z') {
        (prefix, 0i64)
    } else if let Some(prefix) = s.strip_suffix('z') {
        (prefix, 0i64)
    } else if let Some(prefix) = s.strip_suffix("EST") {
        (prefix.trim_end(), -5 * 3600)
    } else if let Some(prefix) = s.strip_suffix("EDT") {
        (prefix.trim_end(), -4 * 3600)
    } else if let Some(prefix) = s.strip_suffix("ET") {
        (prefix.trim_end(), -5 * 3600)
    } else {
        // Expect trailing +HH:MM or -HH:MM (6 bytes)
        let split_at = s
            .len()
            .checked_sub(6)
            .ok_or_else(|| format!("missing timezone offset in {s}"))?;
        let (prefix, tz) = s.split_at(split_at);
        let sign = match tz.as_bytes().first().copied() {
            Some(b'+') => 1i64,
            Some(b'-') => -1i64,
            _ => return Err(format!("invalid timezone offset '{tz}' in {s}")),
        };
        let (hh, mm) = tz[1..]
            .split_once(':')
            .ok_or_else(|| format!("invalid timezone offset '{tz}' in {s}"))?;
        let h: i64 = hh
            .parse()
            .map_err(|_| format!("invalid timezone hour in {s}"))?;
        let m: i64 = mm
            .parse()
            .map_err(|_| format!("invalid timezone minute in {s}"))?;
        if !(0..=23).contains(&h) || !(0..=59).contains(&m) {
            return Err(format!("timezone offset out of range in {s}"));
        }
        (prefix, sign * (h * 3600 + m * 60))
    };

    let (date_str, time_str) = dt_part
        .split_once('T')
        .or_else(|| dt_part.split_once(' '))
        .ok_or_else(|| format!("missing 'T' separator in {s}"))?;
    let mut d_parts = date_str.split('-');
    let year: i64 = d_parts
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("invalid year in {s}"))?;
    let month: u32 = d_parts
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("invalid month in {s}"))?;
    let day: u32 = d_parts
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("invalid day in {s}"))?;
    if d_parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return Err(format!("invalid date in {s}"));
    }

    let mut t_parts = time_str.split(':');
    let hour: u32 = t_parts
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("invalid hour in {s}"))?;
    let minute: u32 = t_parts
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("invalid minute in {s}"))?;
    let second: u32 = match t_parts.next() {
        Some(sec) => sec.parse().map_err(|_| format!("invalid second in {s}"))?,
        None => 0,
    };
    if t_parts.next().is_some() || hour > 23 || minute > 59 || second > 59 {
        return Err(format!("invalid time in {s}"));
    }

    let days = days_from_civil(year, month, day);
    let local_secs =
        days * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second);
    let utc_secs = local_secs - offset_secs;
    Ok(utc_secs * 1_000)
}

/// Howard Hinnant's civil-from-days inverse: days since 1970-01-01.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_utc_and_et_offsets_identically() {
        let utc = parse_timestamp_ms("2026-12-14T15:00:00Z").unwrap();
        let et_num = parse_timestamp_ms("2026-12-14T10:00-05:00").unwrap();
        let et_tag = parse_timestamp_ms("2026-12-14T10:00ET").unwrap();
        assert_eq!(utc, et_num);
        assert_eq!(utc, et_tag);
    }

    #[test]
    fn guard_transitions_through_all_four_phases_and_drains_once() {
        let w = parse_window_interval("2026-12-14T10:00-05:00/2026-12-14T11:00-05:00").unwrap();
        let mut g = MaintenanceGuard::new(vec![w], 300, 60);

        // 10 min before start -> Normal
        assert_eq!(g.phase(w.start_ms - 600_000), MaintenancePhase::Normal);
        assert!(g.blocks_new_entries(w.start_ms - 600_000).is_none());
        assert!(g.take_due_drain(w.start_ms - 600_000).is_none());

        // 2 min before start -> PreDrain (blocks entries + fires drain once)
        let pre = w.start_ms - 120_000;
        assert!(matches!(g.phase(pre), MaintenancePhase::PreDrain { .. }));
        assert!(g.blocks_new_entries(pre).is_some());
        assert_eq!(g.take_due_drain(pre), Some(w));
        assert!(g.take_due_drain(pre + 1_000).is_none());

        // Inside window -> InWindow (still blocked, no duplicate drain)
        let mid = w.start_ms + 1_800_000;
        assert!(matches!(g.phase(mid), MaintenancePhase::InWindow { .. }));
        assert!(g.blocks_new_entries(mid).is_some());
        assert!(g.take_due_drain(mid).is_none());

        // 30s after end -> PostCooldown
        let post = w.end_ms + 30_000;
        assert!(matches!(
            g.phase(post),
            MaintenancePhase::PostCooldown { .. }
        ));
        assert!(g.blocks_new_entries(post).is_some());

        // 61s after end -> Normal again
        let resumed = w.end_ms + 61_000;
        assert_eq!(g.phase(resumed), MaintenancePhase::Normal);
        assert!(g.blocks_new_entries(resumed).is_none());
    }

    #[test]
    fn from_env_lookup_parses_multiple_windows_and_ignores_bad_entries() {
        let g = MaintenanceGuard::from_env_lookup(|k| {
            match k {
            "BK_MAINTENANCE_WINDOWS" => Some(
                "2026-12-14T10:00-05:00/2026-12-14T11:00-05:00, bad-token, 2026-12-15T10:00ET/2026-12-15T11:00ET"
                    .to_string(),
            ),
            "BK_MAINTENANCE_PRE_DRAIN_SECS" => Some("180".to_string()),
            "BK_MAINTENANCE_POST_COOLDOWN_SECS" => Some("90".to_string()),
            _ => None,
        }
        });
        assert!(g.is_armed());
        assert_eq!(g.window_count(), 2);
    }
}
