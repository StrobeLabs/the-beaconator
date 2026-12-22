//! Level 1 tests for the v1 beacon kind (plan row 2c): nonce sequence, heartbeat gate,
//! unconfirmed-receipt nonce re-read, kind detection and the v1 createPerp checks. The
//! on-chain `bind` and nonce tests are in integration_tests/v1_beacon_integration_tests.rs.

use alloy::primitives::{Address, B256, U256};
use the_beaconator::parse_liquidation_buffer_bps;
use the_beaconator::services::beacon::SkipReason;
use the_beaconator::services::beacon::v1::{
    self, HEARTBEAT_MIN_AGE_SECS, V1Gate, VerifierKind, decode_index_return,
};
use the_beaconator::services::perp::ContractErrorDecoder;
use the_beaconator::services::perp::v1::{
    CREATE_FRESHNESS_MARGIN_SECS, DeployV1PerpParams, MIN_TAKER_INIT_MARGIN, MIN_V1_LATENCY_SECS,
    check_fresh_for_create, check_margin_ratios_module, derive_salt, resolve_fees_module,
    resolve_margin_ratios_module, validate_params,
};
use the_beaconator::services::perp::v1_modules::{
    DEFAULT_LIQUIDATION_BUFFER_BPS, LiquidationInputs, MAX_PROTOCOL_FEE_E6, PriceImpactTier,
    candidates, check_fees_module, check_liquidation_rule, check_price_impact_module,
    effective_liq_ratio, leverage_hundredths, leverage_label, min_taker_liq_ratio, parse_leverage,
    pick_by_leverage, resolve_price_impact_module,
};

/// `pct` percent as a WAD-scaled priceImpactBound.
fn bound_pct(pct: u64) -> U256 {
    U256::from(pct) * U256::from(10_000_000_000_000_000_u64)
}

#[test]
fn unit_tests_v1_price_impact_module_is_default_or_allowlisted() {
    let default = Address::repeat_byte(0xb0);
    let four = Address::repeat_byte(0xb4);
    let typo = Address::repeat_byte(0x66);

    assert_eq!(
        resolve_price_impact_module(default, &[four], None),
        Ok(default)
    );
    assert_eq!(
        resolve_price_impact_module(default, &[four], Some(default)),
        Ok(default)
    );
    assert_eq!(
        resolve_price_impact_module(default, &[four], Some(four)),
        Ok(four)
    );
    let err = resolve_price_impact_module(default, &[four], Some(typo)).unwrap_err();
    assert!(err.contains("V1_PRICE_IMPACT_ALLOWED"), "{err}");
    assert!(resolve_price_impact_module(default, &[], Some(four)).is_err());

    let safe = Address::repeat_byte(0x5a);
    let other = Address::repeat_byte(0x99);
    assert!(check_price_impact_module(four, safe, Some(safe)).is_ok());
    assert!(check_price_impact_module(four, other, None).is_ok());
    let err = check_price_impact_module(four, other, Some(safe)).unwrap_err();
    assert!(err.contains("PriceImpact module"), "{err}");
}

#[test]
fn unit_tests_v1_price_impact_bound_e6() {
    let tier = |bound| PriceImpactTier {
        module: Address::ZERO,
        owner: Address::ZERO,
        bound,
    };
    assert_eq!(tier(bound_pct(2)).bound_e6(), 20_000);
    assert_eq!(
        tier(U256::from(15_000_000_000_000_000_u64)).bound_e6(),
        15_000
    );
    assert_eq!(tier(U256::ZERO).bound_e6(), 0);
}

/// The configured V1_FEES_MODULE_ADDRESS on Arbitrum One (0xf077…97C2): δ 2%, maxSwapFee
/// 0.86% + 1% protocol, liqFee 0.5%, no buffer:
/// 2 + 1.86 × 1.02 + 0.5 = 4.3972%, 43972 on the 1e6 scale. One wei more of δ rounds up.
#[test]
fn unit_tests_v1_liquidation_rule_minimum_matches_the_formula() {
    assert_eq!(
        min_taker_liq_ratio(bound_pct(2), U256::from(8_600), 5_000, 0),
        U256::from(43_972)
    );
    assert_eq!(
        min_taker_liq_ratio(bound_pct(2) + U256::from(1), U256::from(8_600), 5_000, 0),
        U256::from(43_973)
    );
    // The buffer adds its basis points x100 on the 1e6 scale.
    assert_eq!(
        min_taker_liq_ratio(bound_pct(2), U256::from(8_600), 5_000, 150),
        U256::from(58_972)
    );
    // No window and no fees: only the protocol-fee cap (and the buffer).
    assert_eq!(
        min_taker_liq_ratio(U256::ZERO, U256::ZERO, 0, 0),
        U256::from(MAX_PROTOCOL_FEE_E6)
    );
    assert_eq!(
        min_taker_liq_ratio(U256::ZERO, U256::ZERO, 0, DEFAULT_LIQUIDATION_BUFFER_BPS),
        U256::from(MAX_PROTOCOL_FEE_E6 + 15_000)
    );
    // An exact result is not rounded up: δ 1%, fees 0 + 1% protocol, liq 0:
    // 1 + 1 × 1.01 = 2.01%.
    assert_eq!(
        min_taker_liq_ratio(bound_pct(1), U256::ZERO, 0, 0),
        U256::from(20_100)
    );
    // Absurd module values saturate and fail the rule instead of overflowing.
    assert!(
        check_liquidation_rule("taker", u32::MAX, U256::MAX, U256::MAX, u32::MAX, u32::MAX)
            .is_err()
    );
}

#[test]
fn unit_tests_v1_liquidation_rule_edges() {
    // Exactly at the minimum passes; one below fails.
    let min = 20_100_u32;
    assert!(check_liquidation_rule("taker", min, bound_pct(1), U256::ZERO, 0, 0).is_ok());
    assert!(check_liquidation_rule("taker", min - 1, bound_pct(1), U256::ZERO, 0, 0).is_err());
    // A minimum just above an integer needs the next one.
    let over = bound_pct(2) + U256::from(1);
    assert!(check_liquidation_rule("taker", 43_973, over, U256::from(8_600), 5_000, 0).is_ok());
    assert!(check_liquidation_rule("taker", 43_972, over, U256::from(8_600), 5_000, 0).is_err());
    assert!(
        check_liquidation_rule("taker", 43_972, bound_pct(2), U256::from(8_600), 5_000, 0).is_ok()
    );
}

/// The refusal names the required and the actual ratio and the buffer.
#[test]
fn unit_tests_v1_liquidation_rule_refusal_message() {
    let err = check_liquidation_rule(
        "taker",
        70_000,
        bound_pct(4),
        U256::from(5_100),
        10_000,
        150,
    )
    .unwrap_err();
    // 4 + 1.51 × 1.04 + 1 + 1.5 = 8.0704%.
    assert!(
        err.contains("required taker liquidation ratio 80704"),
        "{err}"
    );
    assert!(err.contains("actual 70000"), "{err}");
    assert!(err.contains("buffer 150 bps"), "{err}");
}

/// Live Arbitrum One values (2026-12-22): the Fees module every live perp uses
/// (0x87B7…c15c: maxSwapFee 5100, liqFee 10000) and the 10x, 5x and 3x taker liq ratios
/// (7%, 14%, 23.3334%) at a window of `basis_points`.
fn live_inputs(taker_liq: u32, basis_points: u64) -> LiquidationInputs {
    LiquidationInputs {
        taker_liq,
        // Live maker liq ratio on every tier: 90%.
        maker_liq: 900_000,
        price_impact_bound: U256::from(basis_points) * U256::from(100_000_000_000_000_u64),
        max_swap_fee: U256::from(5_100),
        liq_fee: 10_000,
    }
}

/// The maker ratio must keep the rule too: a liquidated maker's residual closes through the
/// taker path.
#[test]
fn unit_tests_v1_liquidation_rule_checks_the_maker_side() {
    let mut inputs = live_inputs(140_000, 200);
    assert!(inputs.check(150).is_ok());
    inputs.maker_liq = 50_000;
    let err = inputs.check(150).unwrap_err();
    assert!(err.contains("required maker liquidation ratio"), "{err}");
    assert!(err.contains("actual 50000"), "{err}");
    // The taker side is reported first when both fail.
    inputs.taker_liq = 50_000;
    let err = inputs.check(150).unwrap_err();
    assert!(err.contains("required taker liquidation ratio"), "{err}");
}

/// A scheduled ratio update counts when it is lower: anyone can activate it later.
#[test]
fn unit_tests_v1_liquidation_rule_uses_the_lower_pending_ratio() {
    assert_eq!(effective_liq_ratio(70_000, None), 70_000);
    assert_eq!(effective_liq_ratio(70_000, Some(60_000)), 60_000);
    assert_eq!(effective_liq_ratio(70_000, Some(80_000)), 70_000);
}

/// Without a buffer the largest window is (liq − 1.51% − 1%) / 1.0151: 4.42%, 11.31% and
/// 20.51%.
#[test]
fn unit_tests_v1_liquidation_rule_on_mainnet_tiers_without_buffer() {
    for (taker_liq, max_bp) in [(70_000, 442), (140_000, 1131), (233_334, 2051)] {
        assert!(live_inputs(taker_liq, 200).check(0).is_ok());
        assert!(
            live_inputs(taker_liq, max_bp).check(0).is_ok(),
            "{taker_liq}"
        );
        assert!(
            live_inputs(taker_liq, max_bp + 1).check(0).is_err(),
            "{taker_liq}"
        );
    }
    // 10x at the live 2% window: 2 + 1.51 × 1.02 + 1 = 4.5402%.
    assert_eq!(
        min_taker_liq_ratio(bound_pct(2), U256::from(5_100), 10_000, 0),
        U256::from(45_402)
    );
}

/// With the default 1.5% buffer the largest window is (liq − 1.51% − 1% − 1.5%) / 1.0151:
/// 10x 2.9455%, 5x 9.8414%, 3x 19.0359%. 10x therefore fails at 3% (needs 7.0553%).
#[test]
fn unit_tests_v1_liquidation_rule_on_mainnet_tiers_with_default_buffer() {
    let buffer = DEFAULT_LIQUIDATION_BUFFER_BPS;
    assert_eq!(buffer, 150);
    for (taker_liq, max_bp) in [(70_000, 294), (140_000, 984), (233_334, 1903)] {
        assert!(live_inputs(taker_liq, 200).check(buffer).is_ok());
        assert!(
            live_inputs(taker_liq, max_bp).check(buffer).is_ok(),
            "{taker_liq}"
        );
        assert!(
            live_inputs(taker_liq, max_bp + 1).check(buffer).is_err(),
            "{taker_liq}"
        );
    }
    assert!(live_inputs(70_000, 300).check(buffer).is_err());
    assert!(live_inputs(70_000, 400).check(buffer).is_err());
    assert_eq!(
        min_taker_liq_ratio(bound_pct(3), U256::from(5_100), 10_000, buffer),
        U256::from(70_553)
    );
}

#[test]
fn unit_tests_v1_liquidation_buffer_env_parses() {
    assert_eq!(parse_liquidation_buffer_bps(None), Ok(150));
    assert_eq!(parse_liquidation_buffer_bps(Some("  ")), Ok(150));
    assert_eq!(parse_liquidation_buffer_bps(Some("0")), Ok(0));
    assert_eq!(parse_liquidation_buffer_bps(Some(" 200 ")), Ok(200));
    assert_eq!(parse_liquidation_buffer_bps(Some("10000")), Ok(10_000));
    assert!(parse_liquidation_buffer_bps(Some("10001")).is_err());
    assert!(parse_liquidation_buffer_bps(Some("-1")).is_err());
    assert!(parse_liquidation_buffer_bps(Some("1.5")).is_err());
}

fn word(v: u64) -> [u8; 32] {
    U256::from(v).to_be_bytes::<32>()
}

#[test]
fn unit_tests_index_reply_length_selects_the_kind() {
    let legacy = decode_index_return(&word(7)).unwrap();
    assert_eq!(legacy.kind, VerifierKind::Legacy);
    assert_eq!(legacy.index, U256::from(7));
    assert_eq!(legacy.updated_at, None);

    let mut both = word(7).to_vec();
    both.extend_from_slice(&word(1_700_000_000));
    let modern = decode_index_return(&both).unwrap();
    assert_eq!(modern.kind, VerifierKind::V1);
    assert_eq!(modern.index, U256::from(7));
    assert_eq!(modern.updated_at, Some(U256::from(1_700_000_000u64)));

    assert!(decode_index_return(&[]).is_err());
    assert!(decode_index_return(&[0u8; 96]).is_err());
}

#[test]
fn unit_tests_nonce_sequence_is_last_nonce_plus_one() {
    assert_eq!(v1::next_nonce(U256::ZERO).unwrap(), U256::from(1));
    assert_eq!(v1::next_nonce(U256::from(1)).unwrap(), U256::from(2));
    assert_eq!(v1::next_nonce(U256::from(41)).unwrap(), U256::from(42));
    assert!(v1::next_nonce(U256::MAX).is_err());
}

#[test]
fn unit_tests_nonce_uses_the_confirmed_floor_against_a_lagging_replica() {
    let verifier = Address::repeat_byte(0xa1);
    // Nothing confirmed yet: the chain read decides.
    assert_eq!(
        v1::nonce_for_update(verifier, U256::from(3)).unwrap(),
        U256::from(4)
    );
    // Nonce 5 confirmed; a lagging replica still says 3. Sign 6, not 4.
    v1::record_confirmed_nonce(verifier, U256::from(5));
    assert_eq!(
        v1::nonce_for_update(verifier, U256::from(3)).unwrap(),
        U256::from(6)
    );
    // The chain moved past the floor (another instance): the chain read wins.
    assert_eq!(
        v1::nonce_for_update(verifier, U256::from(9)).unwrap(),
        U256::from(10)
    );
    // The floor never moves down.
    v1::record_confirmed_nonce(verifier, U256::from(2));
    assert_eq!(
        v1::nonce_for_update(verifier, U256::ZERO).unwrap(),
        U256::from(6)
    );
}

#[test]
fn unit_tests_heartbeat_skips_when_age_is_below_900s() {
    assert_eq!(HEARTBEAT_MIN_AGE_SECS, 900);
    assert_eq!(v1::gate(true, 0), V1Gate::SkipHeartbeat { age_secs: 0 });
    assert_eq!(v1::gate(true, 899), V1Gate::SkipHeartbeat { age_secs: 899 });
    assert_eq!(v1::gate(true, 900), V1Gate::PublishNow { age_secs: 900 });
    assert_eq!(v1::gate(true, 5000), V1Gate::PublishNow { age_secs: 5000 });
}

#[test]
fn unit_tests_stale_v1_beacon_publishes_past_the_rate_limit() {
    // A normal update on a fresh beacon keeps the normal gates.
    assert_eq!(v1::gate(false, 10), V1Gate::Normal { age_secs: 10 });
    assert_eq!(v1::gate(false, 899), V1Gate::Normal { age_secs: 899 });
    // At 900 s a normal update publishes now, even if the value is unchanged.
    assert_eq!(v1::gate(false, 900), V1Gate::PublishNow { age_secs: 900 });
}

#[test]
fn unit_tests_age_is_clock_minus_updated_at() {
    assert_eq!(v1::age_secs(U256::from(1_000u64), 1_900), 900);
    // A future-dated observation counts as fresh, never as a huge age.
    assert_eq!(v1::age_secs(U256::from(2_000u64), 1_900), 0);
    // An updatedAt that does not fit in u64 counts as age 0.
    assert_eq!(v1::age_secs(U256::MAX, 1_900), 0);
}

#[test]
fn unit_tests_unconfirmed_receipt_rereads_last_nonce() {
    let sent = U256::from(5);
    // lastNonce still 4: not on chain; the beaconator keeps the lock and records nothing.
    assert!(!v1::landed(U256::from(4), sent));
    // lastNonce reached our nonce: the update is on chain; report it as confirmed.
    assert!(v1::landed(U256::from(5), sent));
    assert!(v1::landed(U256::from(6), sent));
}

#[test]
fn unit_tests_heartbeat_skip_reason_names_the_age() {
    let reason = SkipReason::HeartbeatNotDue { age_secs: 120 };
    let text = reason.to_string();
    assert!(text.contains("120s"), "{text}");
    assert!(text.contains("900s"), "{text}");
}

#[test]
fn unit_tests_kind_cache_remembers_each_beacon() {
    let beacon = Address::repeat_byte(0xb2);
    assert_eq!(v1::known_kind(beacon), None);
    v1::remember_kind(beacon, VerifierKind::Legacy);
    assert_eq!(v1::known_kind(beacon), Some(VerifierKind::Legacy));
}

fn params() -> DeployV1PerpParams {
    DeployV1PerpParams {
        beacon: Address::repeat_byte(1),
        owner: Address::repeat_byte(2),
        governor: Address::repeat_byte(3),
        ema_window: 3600,
        latency: 3600,
        salt: B256::ZERO,
        withdrawal_capacity: 0,
        withdrawal_refill_per_second: 0,
        withdrawal_challenge_window: 86_400,
        margin_ratios_module: None,
        leverage: None,
        fees_module: None,
        price_impact_module: None,
    }
}

#[test]
fn unit_tests_v1_create_perp_params_are_checked() {
    assert!(validate_params(&params()).is_ok());

    let mut p = params();
    p.ema_window = 0;
    assert!(validate_params(&p).is_err());

    let mut p = params();
    p.latency = MIN_V1_LATENCY_SECS - 1;
    assert!(validate_params(&p).is_err());

    let mut p = params();
    p.withdrawal_challenge_window = 0;
    assert!(validate_params(&p).is_err());

    let mut p = params();
    p.governor = Address::ZERO;
    assert!(validate_params(&p).is_err());

    // A leverage and an explicit MarginRatios module may disagree: refuse both together.
    let mut p = params();
    p.leverage = Some(500);
    p.margin_ratios_module = Some(Address::repeat_byte(5));
    let err = validate_params(&p).unwrap_err();
    assert!(err.contains("not both"), "{err}");
}

#[test]
fn unit_tests_v1_leverage_is_read_from_the_taker_init_ratio() {
    assert_eq!(leverage_hundredths(100_000), Some(1000));
    assert_eq!(leverage_hundredths(200_000), Some(500));
    assert_eq!(leverage_hundredths(333_333), Some(300));
    assert_eq!(leverage_hundredths(333_334), Some(300));
    assert_eq!(leverage_hundredths(500_000), Some(200));
    assert_eq!(leverage_hundredths(150_000), Some(667));
    assert_eq!(leverage_hundredths(0), None);

    assert_eq!(leverage_label(1000), "10x");
    assert_eq!(leverage_label(250), "2.5x");
    assert_eq!(leverage_label(667), "6.67x");

    assert_eq!(parse_leverage("5x"), Ok(500));
    assert_eq!(parse_leverage(" 5X "), Ok(500));
    assert_eq!(parse_leverage("5"), Ok(500));
    assert_eq!(parse_leverage("2.5x"), Ok(250));
    assert!(parse_leverage("five").is_err());
    assert!(parse_leverage("0.5x").is_err());
    assert!(parse_leverage("NaNx").is_err());
}

#[test]
fn unit_tests_v1_leverage_picks_exactly_one_module() {
    let ten = Address::repeat_byte(0x10);
    let five = Address::repeat_byte(0x05);
    let three = Address::repeat_byte(0x03);
    let tiers = [(ten, 100_000), (five, 200_000), (three, 333_334)];

    assert_eq!(pick_by_leverage(&tiers, 1000), Ok(ten));
    assert_eq!(pick_by_leverage(&tiers, 500), Ok(five));
    assert_eq!(pick_by_leverage(&tiers, 300), Ok(three));

    let err = pick_by_leverage(&tiers, 200).unwrap_err();
    assert!(
        err.contains("no allowed MarginRatios module has 2x"),
        "{err}"
    );
    assert!(err.contains("5x"), "{err}");

    // Two modules with the same leverage: the caller must name one by address.
    let dup = [(five, 200_000), (three, 200_000)];
    let err = pick_by_leverage(&dup, 500).unwrap_err();
    assert!(err.contains("margin_ratios_module"), "{err}");
}

#[test]
fn unit_tests_v1_candidates_put_the_default_first_once() {
    let default = Address::repeat_byte(0x10);
    let five = Address::repeat_byte(0x05);
    assert_eq!(candidates(default, &[]), vec![default]);
    assert_eq!(
        candidates(default, &[five, default, five]),
        vec![default, five]
    );
}

#[test]
fn unit_tests_v1_fees_module_is_default_or_allowlisted() {
    let default = Address::repeat_byte(0xf0);
    let flat = Address::repeat_byte(0xf1);
    let typo = Address::repeat_byte(0x66);

    assert_eq!(resolve_fees_module(default, &[flat], None), Ok(default));
    assert_eq!(resolve_fees_module(default, &[flat], Some(flat)), Ok(flat));
    let err = resolve_fees_module(default, &[flat], Some(typo)).unwrap_err();
    assert!(err.contains("V1_FEES_ALLOWED"), "{err}");
    assert!(resolve_fees_module(default, &[], Some(flat)).is_err());

    let safe = Address::repeat_byte(0x5a);
    let other = Address::repeat_byte(0x99);
    assert!(check_fees_module(flat, safe, Some(safe)).is_ok());
    assert!(check_fees_module(flat, other, None).is_ok());
    let err = check_fees_module(flat, other, Some(safe)).unwrap_err();
    assert!(err.contains("not the Safe"), "{err}");
}

#[test]
fn unit_tests_v1_salt_keeps_old_requests_and_separates_tiers() {
    let base = B256::repeat_byte(0xaa);
    let module = Address::repeat_byte(0x05);
    let fees = Address::repeat_byte(0xf1);
    let window = Address::repeat_byte(0xb4);

    // No tier named: the salt is the base, as before.
    assert_eq!(derive_salt(base, None, None, None, None), base);
    // A named MarginRatios module: the same salt as before this change.
    assert_eq!(
        derive_salt(base, Some(module), None, None, None),
        alloy::primitives::keccak256(alloy::sol_types::SolValue::abi_encode(&(base, module)))
    );
    // A named Fees module: the same salt as before the price-window tier.
    assert_eq!(
        derive_salt(base, None, None, Some(fees), None),
        alloy::primitives::keccak256(alloy::sol_types::SolValue::abi_encode(&(
            base,
            alloy::primitives::keccak256("fees"),
            fees
        )))
    );

    let salts = [
        derive_salt(base, None, None, None, None),
        derive_salt(base, Some(module), None, None, None),
        derive_salt(base, None, Some(500), None, None),
        derive_salt(base, None, Some(300), None, None),
        derive_salt(base, None, None, Some(fees), None),
        derive_salt(base, None, Some(500), Some(fees), None),
        derive_salt(base, None, None, None, Some(window)),
        derive_salt(base, None, None, Some(fees), Some(window)),
        derive_salt(base, None, None, None, Some(fees)),
    ];
    for (i, a) in salts.iter().enumerate() {
        for b in &salts[i + 1..] {
            assert_ne!(a, b);
        }
    }
}

#[test]
fn unit_tests_v1_margin_ratios_module_is_default_or_allowlisted() {
    let default = Address::repeat_byte(0x10);
    let five_x = Address::repeat_byte(0x05);
    let typo = Address::repeat_byte(0x66);
    let allowed = [five_x];

    assert_eq!(
        resolve_margin_ratios_module(default, &allowed, None),
        Ok(default)
    );
    assert_eq!(
        resolve_margin_ratios_module(default, &allowed, Some(default)),
        Ok(default)
    );
    assert_eq!(
        resolve_margin_ratios_module(default, &allowed, Some(five_x)),
        Ok(five_x)
    );
    let err = resolve_margin_ratios_module(default, &allowed, Some(typo)).unwrap_err();
    assert!(err.contains("V1_MARGIN_RATIOS_ALLOWED"), "{err}");
    // An empty allowlist allows only the default.
    assert!(resolve_margin_ratios_module(default, &[], Some(five_x)).is_err());
}

#[test]
fn unit_tests_v1_margin_ratios_module_stops_above_10x_and_foreign_owner() {
    let module = Address::repeat_byte(0x05);
    let safe = Address::repeat_byte(0x5a);
    let other = Address::repeat_byte(0x99);

    // 5x (200000) and exactly 10x (100000) pass; 20x (50000) stops.
    assert!(check_margin_ratios_module(module, 200_000, safe, Some(safe)).is_ok());
    assert!(check_margin_ratios_module(module, MIN_TAKER_INIT_MARGIN, safe, Some(safe)).is_ok());
    let err = check_margin_ratios_module(module, 50_000, safe, Some(safe)).unwrap_err();
    assert!(err.contains("above 10x"), "{err}");

    // Production: the module owner must be the Safe. Testnet: no owner check.
    let err = check_margin_ratios_module(module, 200_000, other, Some(safe)).unwrap_err();
    assert!(err.contains("not the Safe"), "{err}");
    assert!(check_margin_ratios_module(module, 200_000, other, None).is_ok());
}

#[test]
fn unit_tests_v1_create_perp_needs_a_fresh_beacon() {
    let latency = 3600u32;
    let limit = u64::from(latency) - CREATE_FRESHNESS_MARGIN_SECS;
    assert!(check_fresh_for_create(0, latency).is_ok());
    assert!(check_fresh_for_create(limit, latency).is_ok());
    assert!(check_fresh_for_create(limit + 1, latency).is_err());
}

#[test]
fn unit_tests_v1_error_selectors_decode() {
    for (selector, name) in [
        ("0x61200552", "StaleBeaconIndex"),
        ("0x6c776dda", "BeaconIndexUnreadable"),
        ("0x756688fe", "InvalidNonce"),
        ("0x682a9065", "AlreadyBound"),
        ("0xfef019bb", "UnauthorizedBinder"),
    ] {
        let decoded = ContractErrorDecoder::decode_error_data(selector).unwrap();
        assert!(decoded.starts_with(name), "{selector}: {decoded}");
    }
}

// ---------------------------------------------------------------------------
// v1 measurement signer (V1_SIGNER_KMS_KEY_ID). A local key stands in for the
// KMS key: `PoolSigner` gives both the same address and `sign_hash` surface.
// ---------------------------------------------------------------------------

mod v1_signer {
    use alloy::primitives::{Address, B256};
    use alloy::signers::local::PrivateKeySigner;
    use the_beaconator::check_expected_v1_signer;
    use the_beaconator::models::app_state::{MeasurementSigner, WalletConfig};
    use the_beaconator::services::wallet::PoolSigner;

    use crate::test_utils::create_simple_test_app_state;

    async fn wallets_with_v1_signer() -> (WalletConfig, Address, Address) {
        let mut wallets = create_simple_test_app_state().await.wallets;
        let kms_stand_in = PrivateKeySigner::random();
        let v1_address = kms_stand_in.address();
        assert_ne!(v1_address, wallets.signer.address());
        wallets.v1_signer = Some(PoolSigner::Local(kms_stand_in));
        let legacy_address = wallets.signer.address();
        (wallets, legacy_address, v1_address)
    }

    #[tokio::test]
    async fn unit_tests_new_v1_verifiers_name_the_kms_signer_when_configured() {
        let (wallets, legacy_address, v1_address) = wallets_with_v1_signer().await;
        assert_eq!(wallets.v1_signer_address(), v1_address);
        // The legacy create path keeps naming PRIVATE_KEY.
        assert_eq!(wallets.signer.address(), legacy_address);
    }

    #[tokio::test]
    async fn unit_tests_new_v1_verifiers_name_private_key_without_a_kms_signer() {
        let wallets = create_simple_test_app_state().await.wallets;
        assert!(wallets.v1_signer.is_none());
        assert_eq!(wallets.v1_signer_address(), wallets.signer.address());
    }

    #[tokio::test]
    async fn unit_tests_each_beacon_is_signed_by_the_key_its_verifier_names() {
        let (wallets, legacy_address, v1_address) = wallets_with_v1_signer().await;

        let legacy = wallets.measurement_signer_for(legacy_address).unwrap();
        assert!(matches!(legacy, MeasurementSigner::PrivateKey(_)));
        assert_eq!(legacy.address(), legacy_address);
        assert_eq!(legacy.label(), "PRIVATE_KEY");

        let v1 = wallets.measurement_signer_for(v1_address).unwrap();
        assert!(matches!(v1, MeasurementSigner::V1Kms(_)));
        assert_eq!(v1.address(), v1_address);
        assert_eq!(v1.label(), "V1_SIGNER_KMS_KEY_ID");

        // A verifier that names a key this service does not hold gets no signer,
        // rather than a signature the verifier would reject on chain.
        assert!(
            wallets
                .measurement_signer_for(Address::repeat_byte(0x42))
                .is_none()
        );
    }

    #[tokio::test]
    async fn unit_tests_a_v1_beacon_bound_to_private_key_stays_on_private_key() {
        // A v1 beacon created before the KMS signer was configured names
        // PRIVATE_KEY. Adding the KMS signer must not move it.
        let (wallets, legacy_address, _) = wallets_with_v1_signer().await;
        let signer = wallets.measurement_signer_for(legacy_address).unwrap();
        assert!(matches!(signer, MeasurementSigner::PrivateKey(_)));
    }

    #[tokio::test]
    async fn unit_tests_without_a_kms_signer_only_private_key_matches() {
        let wallets = create_simple_test_app_state().await.wallets;
        assert!(
            wallets
                .measurement_signer_for(wallets.signer.address())
                .is_some()
        );
        assert!(
            wallets
                .measurement_signer_for(Address::repeat_byte(0x42))
                .is_none()
        );
    }

    #[tokio::test]
    async fn unit_tests_the_selected_signer_produces_a_signature_from_its_own_address() {
        let (wallets, legacy_address, v1_address) = wallets_with_v1_signer().await;
        let digest = B256::repeat_byte(0x5a);
        for designated in [legacy_address, v1_address] {
            let signer = wallets.measurement_signer_for(designated).unwrap();
            let signature = signer.sign_hash(&digest).await.unwrap();
            // What ECDSAVerifier checks: the recovered address is SIGNER.
            assert_eq!(
                signature.recover_address_from_prehash(&digest).unwrap(),
                designated
            );
        }
    }

    #[test]
    fn unit_tests_expected_v1_signer_guard() {
        let a = Address::repeat_byte(0xbe);
        let b = Address::repeat_byte(0x93);
        // No expectation: any signer is accepted.
        assert!(check_expected_v1_signer(None, a, "PRIVATE_KEY").is_ok());
        // Matching expectation.
        assert!(check_expected_v1_signer(Some(a), a, "V1_SIGNER_KMS_KEY_ID").is_ok());
        // A different key must stop startup, and the message names both.
        let err = check_expected_v1_signer(Some(a), b, "PRIVATE_KEY").unwrap_err();
        assert!(err.contains(&a.to_string()));
        assert!(err.contains(&b.to_string()));
        assert!(err.contains("PRIVATE_KEY"));
    }
}
