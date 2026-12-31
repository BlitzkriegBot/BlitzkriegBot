// #780 — the contiguous tail of `parse_args`'s flag match, extracted
// block-for-block so the parser body fits the 1500-line review budget.
// Every `--flag` string, help line and error message below is byte-identical
// to its original arm; only the `&mut` derefs are new (the locals now live
// in the caller).
use super::bad_value;

#[allow(clippy::too_many_arguments)]
pub(super) fn parse_replay_and_noop_flags(
    a: &str,
    it: &mut impl Iterator<Item = String>,
    backtest_mode: &mut String,
    verify_latency_ms: &mut i64,
    latency_ms: &mut i64,
    taker_latency_ms: &mut i64,
    taker_rtt_ms: &mut i64,
    fill_prob_bps: &mut Option<u32>,
    maker_depth_share_bps: &mut Option<u32>,
    fill_model: &mut Option<String>,
    dry_redeem_fail: &mut u32,
    dry_redeem_manual: &mut bool,
    backtest_profile: &mut bool,
    backtest_jobs: &mut usize,
    backtest_parallel_by: &mut String,
    backtest_warmup_sec: &mut i64,
    backtest_sweeps: &mut Vec<(String, String, Vec<String>)>,
    convert_bkbin: &mut Option<String>,
    dump_bkbin: &mut Option<String>,
    native_strategies: &mut bool,
) -> bool {
    match a {
        "--backtest-profile" => *backtest_profile = true,
        "--native-strategies" => *native_strategies = true,
        "--convert-bkbin" => {
            if let Some(p) = it.next() {
                *convert_bkbin = Some(p);
            } else {
                bad_value("--convert-bkbin", "", "want an output .bkbin file path");
            }
        }
        "--dump-bkbin" => {
            if let Some(p) = it.next() {
                *dump_bkbin = Some(p);
            } else {
                bad_value("--dump-bkbin", "", "want an output .jsonl file path");
            }
        }
        "--backtest-jobs" => {
            let n = num_value!(
                it,
                "--backtest-jobs",
                usize,
                "want a positive integer worker count"
            );
            if n == 0 {
                bad_value(
                    "--backtest-jobs",
                    "0",
                    "want a positive integer worker count (>= 1)",
                );
            }
            *backtest_jobs = n;
        }
        "--backtest-parallel-by" => {
            if let Some(raw) = it.next() {
                match raw.as_str() {
                    "time" | "strategies" | "assets" => *backtest_parallel_by = raw,
                    _ => bad_value(
                        "--backtest-parallel-by",
                        &raw,
                        "want time|strategies|assets (requires --backtest)",
                    ),
                }
            }
        }
        "--backtest-warmup-sec" => {
            let n = num_value!(
                it,
                "--backtest-warmup-sec",
                i64,
                "want a non-negative integer number of seconds"
            );
            if n < 0 {
                bad_value(
                    "--backtest-warmup-sec",
                    &n.to_string(),
                    "want a non-negative integer number of seconds",
                );
            }
            *backtest_warmup_sec = n;
        }
        "--backtest-sweep" => {
            if let Some(spec) = it.next() {
                let Some((left, rhs)) = spec.split_once('=') else {
                    bad_value(
                        "--backtest-sweep",
                        &spec,
                        "want <strategy>:<knob>=<v1>,<v2>,...",
                    );
                };
                let Some((strat, knob)) = left.split_once(':') else {
                    bad_value(
                        "--backtest-sweep",
                        &spec,
                        "want <strategy>:<knob>=<v1>,<v2>,...",
                    );
                };
                let strat = strat.trim();
                let knob = knob.trim();
                let values: Vec<String> = rhs
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect();
                if strat.is_empty() || knob.is_empty() || values.is_empty() {
                    bad_value(
                        "--backtest-sweep",
                        &spec,
                        "strategy, knob, and at least one comma-separated value are required",
                    );
                }
                backtest_sweeps.push((strat.to_string(), knob.to_string(), values));
            } else {
                bad_value(
                    "--backtest-sweep",
                    "",
                    "want <strategy>:<knob>=<v1>,<v2>,...",
                );
            }
        }
        // #351 backtest mode: `mine` (zero latency, keep real friction),
        // `verify` (a real-latency dial set), `sweep` (latency ladder
        // 0..300). Only meaningful with --backtest; the mode re-prices
        // the fill model's LATENCY dials only — slippage/fees stay as
        // configured, so the friction between modes is comparable. A
        // MISSING value keeps the historic single-run shape (empty mode =
        // no mode runner), which is the documented default, not a
        // fallback a typo could hit.
        "--backtest-mode" => {
            if let Some(raw) = it.next() {
                match raw.as_str() {
                    "mine" | "verify" | "sweep" => *backtest_mode = raw,
                    _ => bad_value(
                        "--backtest-mode",
                        &raw,
                        "want mine|verify|sweep (see --help; requires --backtest)",
                    ),
                }
            }
        }
        // #351 verify mode's one dial: the round-trip the strategy
        // actually trades through (the HK VPS number is 286 ms).
        "--verify-latency-ms" => {
            *verify_latency_ms = num_value!(
                it,
                "--verify-latency-ms",
                i64,
                "want a whole number of milliseconds"
            )
        }
        "--latency-ms" => {
            *latency_ms = num_value!(
                it,
                "--latency-ms",
                i64,
                "want a whole number of milliseconds"
            )
        }
        // #351: taker-leg travel dials (see Args docs above).
        "--taker-latency-ms" => {
            *taker_latency_ms = num_value!(
                it,
                "--taker-latency-ms",
                i64,
                "want a whole number of milliseconds"
            )
        }
        "--taker-rtt-ms" => {
            *taker_rtt_ms = num_value!(
                it,
                "--taker-rtt-ms",
                i64,
                "want a whole number of milliseconds"
            )
        }
        "--fill-prob-bps" => {
            *fill_prob_bps = Some(num_value!(
                it,
                "--fill-prob-bps",
                u32,
                "want a probability in bps of 10000"
            ))
        }
        "--maker-depth-share-bps" => {
            *maker_depth_share_bps = Some(num_value!(
                it,
                "--maker-depth-share-bps",
                u32,
                "want a depth share in bps of 10000"
            ))
        }
        // #862: a named fill model — the WHOLE model, applied over whatever
        // the per-dial flags built (`identity` = the historic behaviour,
        // `l2-delay` = 150 ms taker L2 walk + maker trade-through). The name
        // is validated here so a typo refuses at the CLI, not at boot.
        "--fill-model" => {
            if let Some(raw) = it.next() {
                if blitzkrieg_core::sim::fill_model_preset(&raw).is_some() {
                    *fill_model = Some(raw);
                } else {
                    bad_value(
                        "--fill-model",
                        &raw,
                        &format!(
                            "unknown preset; known: {}",
                            blitzkrieg_core::sim::FILL_MODEL_PRESET_NAMES.join(", ")
                        ),
                    );
                }
            }
        }
        // Dry-mode test hooks (#175 gate). Both are inert unless a mode that
        // simulates the redemption is running, so a live deployment can pass
        // them and see no change at all.
        "--dry-redeem-fail" => {
            *dry_redeem_fail = num_value!(
                it,
                "--dry-redeem-fail",
                u32,
                "want a failure count (0 = off)"
            )
        }
        "--dry-redeem-manual" => *dry_redeem_manual = true,
        // Issue #967 retired the TOML file layer, including its flags. They are
        // deliberately NOT named here: `--config` must land on the
        // unknown-argument path so nobody can believe a file governs the run.
        // Read by the parser, for the same reason (`argv` order must not change
        // what it means) and named here for the same reason.
        blitzkrieg_core::cli::ALLOW_UNKNOWN_ARGS => {}
        _ => return false,
    }
    true
}
