//! `StrategyMode` — what a strategy declares it can work in (DEV_V0_3 §2.5).
//!
//! RFC-1300 Phase 2: the canonical `StrategyMode` type, wire codec, and
//! `parse_strategy_modes` validator now live in `blitzkrieg_bk_contract::modes`
//! (re-exported through `blitzkrieg_market_api::modes`) so plugin-side
//! `parse_modes` and strategy-side `parse_strategy_modes` share one parser
//! implementation with zero duplication. The C ABI (`BK_ABI_VERSION = 2`) is
//! completely unchanged.

pub use blitzkrieg_market_api::modes::{
    StrategyMode, mode_wire_json, modes_payload_json, parse_strategy_modes,
};

#[cfg(test)]
mod tests {
    use super::*;
    use blitzkrieg_market_api::{MarketStructure, MarketType, ModeError};

    // ── legal declarations (the gate's "3 pass" half) ───────────────────────

    #[test]
    fn parses_full_mode_with_structure() {
        let out = parse_strategy_modes(
            r#"{"modes":[{"market_type":"prediction",
                          "structure":"binary_outcome_wheel"}]}"#,
        )
        .expect("full mode must parse");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].market_type, MarketType::Prediction);
        assert_eq!(out[0].structure, Some(MarketStructure::BinaryOutcomeWheel));
    }

    #[test]
    fn parses_minimal_mode_market_type_only() {
        let out = parse_strategy_modes(r#"{"modes":[{"market_type":"futures"}]}"#)
            .expect("minimal mode must parse");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].market_type, MarketType::Futures);
        assert_eq!(out[0].structure, None);
    }

    // ── illegal declarations (the gate's "5 refused" half; each error must
    //    carry its position — `index`, plus `got` where a token exists) ──────

    /// The capability-requirement surface is GONE: `capabilities` in a
    /// strategy payload is a positioned error, not a parsed field. This is
    /// the regression guard for the plugin-switch incompatibility (2026-10):
    /// a copied template requiring polymarket's bits must never again refuse
    /// the strategy on every other venue.
    #[test]
    fn rejects_capabilities_with_index_and_got() {
        let err = parse_strategy_modes(
            r#"{"modes":[{"market_type":"prediction","structure":"binary_outcome_wheel","capabilities":["websocket_feed","level2_snapshot"]}]}"#,
        )
        .unwrap_err();
        assert!(
            matches!(err, ModeError::CapabilityForbidden { index: 0, .. }),
            "got {err:?}"
        );
        let text = err.to_string();
        assert!(text.contains("index=0"), "{text}");
        assert!(text.contains("forbidden"), "{text}");
    }

    #[test]
    fn rejects_non_json() {
        let err = parse_strategy_modes("not json at all").unwrap_err();
        assert!(matches!(err, ModeError::NotJson(_)), "got {err:?}");
    }

    #[test]
    fn rejects_empty_array() {
        let err = parse_strategy_modes(r#"{"modes":[]}"#).unwrap_err();
        assert!(matches!(err, ModeError::Empty), "got {err:?}");
        // The FAILURE MESSAGE is the gate's assertion object: `Empty` must be
        // in the text, because that is what "declared-but-empty" reads as.
        assert!(err.to_string().contains("Empty"), "{err}");
    }

    #[test]
    fn rejects_missing_market_type_with_index() {
        let err = parse_strategy_modes(r#"{"modes":[{"structure":"central_limit_order_book"}]}"#)
            .unwrap_err();
        assert!(
            matches!(err, ModeError::MissingMarketType { index: 0 }),
            "got {err:?}"
        );
        assert!(err.to_string().contains("index=0"), "{err}");
    }

    #[test]
    fn rejects_unknown_structure_with_index_and_got() {
        let err = parse_strategy_modes(
            r#"{"modes":[{"market_type":"spot"},{"market_type":"spot","structure":"not_a_structure"}]}"#,
        )
        .unwrap_err();
        assert!(
            matches!(err, ModeError::UnknownStructure { index: 1, .. }),
            "got {err:?}"
        );
        let text = err.to_string();
        assert!(text.contains("index=1"), "{text}");
        assert!(text.contains("got=\"not_a_structure\""), "{text}");
    }

    #[test]
    fn rejects_unknown_market_type_with_index_and_got() {
        let err = parse_strategy_modes(r#"{"modes":[{"market_type":"nft_market"}]}"#).unwrap_err();
        let text = err.to_string();
        assert!(
            matches!(err, ModeError::UnknownMarketType { index: 0, .. }),
            "got {err:?}"
        );
        assert!(text.contains("index=0"), "{text}");
        assert!(text.contains("got=\"nft_market\""), "{text}");
    }

    // ── the codec round-trips through the validator ─────────────────────────

    #[test]
    fn encoded_payload_round_trips_through_the_validator() {
        let modes = vec![StrategyMode {
            market_type: MarketType::Prediction,
            structure: Some(MarketStructure::BinaryOutcomeWheel),
        }];
        let payload = modes_payload_json(&modes);
        let parsed = parse_strategy_modes(&payload).expect("our own encoding must validate");
        assert_eq!(parsed, modes);
    }
}
