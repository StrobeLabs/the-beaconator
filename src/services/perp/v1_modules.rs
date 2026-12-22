//! Which MarginRatios, Fees and PriceImpact modules a new v1 perp gets.
//!
//! Each kind has a default (`V1_MARGIN_RATIOS_MODULE_ADDRESS`, `V1_FEES_MODULE_ADDRESS`,
//! `V1_PRICE_IMPACT_MODULE_ADDRESS`) and an allowlist of other modules
//! (`V1_MARGIN_RATIOS_ALLOWED`, `V1_FEES_ALLOWED`, `V1_PRICE_IMPACT_ALLOWED`). A request
//! names a module by address, or a MarginRatios module by its leverage ("5x"), matched
//! against each allowed module's live taker init ratio. Anything else is refused, so a typo
//! cannot create a market with the wrong leverage, fees or price window.
//!
//! The three together must keep the liquidation rule (`check_liquidation_rule`).

use alloy::eips::BlockId;
use alloy::primitives::{Address, U256};
use alloy::providers::Provider;

use crate::models::V1Contracts;
use crate::routes::{IFeesV1, IMarginRatiosV1, IPriceImpactV1};

const E6: u64 = 1_000_000;
const WAD: u64 = 1_000_000_000_000_000_000;

/// perpcity-contracts `MAX_PROTOCOL_FEE` (1e6 scale): 1%. `Fees.maxSwapFee()` leaves the
/// protocol fee out; the liquidation rule budgets for its cap (TRUST_ASSUMPTIONS §2.4).
pub const MAX_PROTOCOL_FEE_E6: u64 = 10_000;

/// The liquidation rule's safety buffer when `V1_LIQUIDATION_BUFFER_BPS` is unset: 150 basis
/// points (1.5%, TRUST_ASSUMPTIONS §2.1's example).
pub const DEFAULT_LIQUIDATION_BUFFER_BPS: u32 = 150;

/// The default module first, then each allowlisted module once.
pub fn candidates(default: Address, allowed: &[Address]) -> Vec<Address> {
    let mut out = vec![default];
    for m in allowed {
        if !out.contains(m) {
            out.push(*m);
        }
    }
    out
}

fn resolve_module(
    field: &str,
    allowlist_env: &str,
    default: Address,
    allowed: &[Address],
    requested: Option<Address>,
) -> Result<Address, String> {
    match requested {
        None => Ok(default),
        Some(m) if m == default || allowed.contains(&m) => Ok(m),
        Some(m) => Err(format!(
            "{field} {m} is not the default ({default}) and not in {allowlist_env}"
        )),
    }
}

/// The MarginRatios module a new perp gets: the default when none is asked for, else the
/// asked module if it is the default or on the allowlist.
pub fn resolve_margin_ratios_module(
    default: Address,
    allowed: &[Address],
    requested: Option<Address>,
) -> Result<Address, String> {
    resolve_module(
        "margin_ratios_module",
        "V1_MARGIN_RATIOS_ALLOWED",
        default,
        allowed,
        requested,
    )
}

/// The Fees module a new perp gets, by the same rule as the MarginRatios module.
pub fn resolve_fees_module(
    default: Address,
    allowed: &[Address],
    requested: Option<Address>,
) -> Result<Address, String> {
    resolve_module(
        "fees_module",
        "V1_FEES_ALLOWED",
        default,
        allowed,
        requested,
    )
}

/// The PriceImpact module (the price window) a new perp gets, by the same rule.
pub fn resolve_price_impact_module(
    default: Address,
    allowed: &[Address],
    requested: Option<Address>,
) -> Result<Address, String> {
    resolve_module(
        "price_impact_module",
        "V1_PRICE_IMPACT_ALLOWED",
        default,
        allowed,
        requested,
    )
}

/// Smallest taker liquidation margin ratio (1e6 scale, rounded up) the liquidation rule
/// allows (perpcity-contracts TRUST_ASSUMPTIONS §2.1):
///
/// `takerLiq >= δ + maxSwapFee × (1 + δ) + liqFee + buffer`
///
/// `δ` is `PriceImpact.priceImpactBound()` (WAD, 1e18 = 100%), `maxSwapFee` is
/// `Fees.maxSwapFee()` plus the 1% protocol-fee cap (§2.4) and `liqFee` is `Fees.liqFee()`,
/// both 1e6; `buffer` is `V1_LIQUIDATION_BUFFER_BPS` in basis points. Exact integer
/// arithmetic in WAD²; saturates rather than overflow on absurd module values, which then
/// fail the rule.
pub fn min_taker_liq_ratio(
    price_impact_bound_wad: U256,
    max_swap_fee_e6: U256,
    liq_fee_e6: u32,
    buffer_bps: u32,
) -> U256 {
    let wad = U256::from(WAD);
    let e12 = U256::from(WAD / E6);
    let delta = price_impact_bound_wad;
    let swap_wad = max_swap_fee_e6
        .saturating_add(U256::from(MAX_PROTOCOL_FEE_E6))
        .saturating_mul(e12);
    // Basis points to 1e6: x100.
    let fixed_e6 = U256::from(liq_fee_e6).saturating_add(U256::from(buffer_bps) * U256::from(100));
    let total = delta
        .saturating_mul(wad)
        .saturating_add(swap_wad.saturating_mul(wad.saturating_add(delta)))
        .saturating_add(fixed_e6.saturating_mul(e12).saturating_mul(wad));
    let unit = wad * e12;
    let quotient = total / unit;
    if total % unit == U256::ZERO {
        quotient
    } else {
        quotient.saturating_add(U256::from(1))
    }
}

/// Refuses a liquidation ratio (`side` "taker" or "maker") below `min_taker_liq_ratio`: a
/// liquidation could then close at the adverse edge of the price window, pay the largest
/// swap fee and the liquidation fee, and leave less than `buffer_bps` of equity. The rule
/// covers the maker ratio too: a liquidated maker's residual closes through the taker path
/// (TRUST_ASSUMPTIONS §2.1).
pub fn check_liquidation_rule(
    side: &str,
    liq_e6: u32,
    price_impact_bound_wad: U256,
    max_swap_fee_e6: U256,
    liq_fee_e6: u32,
    buffer_bps: u32,
) -> Result<(), String> {
    let min = min_taker_liq_ratio(
        price_impact_bound_wad,
        max_swap_fee_e6,
        liq_fee_e6,
        buffer_bps,
    );
    if U256::from(liq_e6) >= min {
        return Ok(());
    }
    Err(format!(
        "liquidation rule: required {side} liquidation ratio {min}, actual {liq_e6} \
         (1e6 scale), with buffer {buffer_bps} bps (V1_LIQUIDATION_BUFFER_BPS). Required = \
         priceImpactBound {price_impact_bound_wad} (1e18) + (maxSwapFee {max_swap_fee_e6} + \
         {MAX_PROTOCOL_FEE_E6} protocol cap) x (1 + bound) + liqFee {liq_fee_e6} + buffer"
    ))
}

/// The liquidation ratio a side can have: the lower of the active one and a scheduled
/// update (`executableAt` non-zero), which anyone can activate once its delay has passed.
pub fn effective_liq_ratio(active: u32, pending: Option<u32>) -> u32 {
    pending.map_or(active, |p| p.min(active))
}

/// The on-chain inputs of the liquidation rule for one Fees, MarginRatios and PriceImpact
/// module set. `taker_liq` and `maker_liq` are `effective_liq_ratio`s.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiquidationInputs {
    pub taker_liq: u32,
    pub maker_liq: u32,
    pub price_impact_bound: U256,
    pub max_swap_fee: U256,
    pub liq_fee: u32,
}

impl LiquidationInputs {
    /// Both sides' liquidation ratios must keep the rule.
    pub fn check(&self, buffer_bps: u32) -> Result<(), String> {
        for (side, liq) in [("taker", self.taker_liq), ("maker", self.maker_liq)] {
            check_liquidation_rule(
                side,
                liq,
                self.price_impact_bound,
                self.max_swap_fee,
                self.liq_fee,
                buffer_bps,
            )?;
        }
        Ok(())
    }
}

/// Reads the liquidation rule's inputs from the modules a perp will have, at `block` (latest
/// when `None`).
pub async fn read_liquidation_inputs<P: Provider>(
    provider: &P,
    fees: Address,
    margin_ratios: Address,
    price_impact: Address,
    block: Option<BlockId>,
) -> Result<LiquidationInputs, String> {
    let block = block.unwrap_or_else(BlockId::latest);
    let fees_c = IFeesV1::new(fees, provider);
    let ratios_c = IMarginRatiosV1::new(margin_ratios, provider);
    let impact_c = IPriceImpactV1::new(price_impact, provider);
    let (max_swap_fee, liq_fee, taker, maker, pending_taker, pending_maker, bound) =
        tokio::try_join!(
            async { fees_c.maxSwapFee().call().block(block).await },
            async { fees_c.liqFee().call().block(block).await },
            async { ratios_c.takerMarginRatios().call().block(block).await },
            async { ratios_c.makerMarginRatios().call().block(block).await },
            async { ratios_c.pendingTakerRatios().call().block(block).await },
            async { ratios_c.pendingMakerRatios().call().block(block).await },
            async { impact_c.priceImpactBound().call().block(block).await },
        )
        .map_err(|e| {
            format!(
                "Failed to read the liquidation rule inputs (Fees {fees}, MarginRatios \
             {margin_ratios}, PriceImpact {price_impact}): {e}"
            )
        })?;
    let pending = |executable_at: u64, liq: u32| (executable_at != 0).then_some(liq);
    Ok(LiquidationInputs {
        taker_liq: effective_liq_ratio(
            taker.liq.to::<u32>(),
            pending(
                pending_taker.executableAt.to::<u64>(),
                pending_taker.ratios.liq.to::<u32>(),
            ),
        ),
        maker_liq: effective_liq_ratio(
            maker.liq.to::<u32>(),
            pending(
                pending_maker.executableAt.to::<u64>(),
                pending_maker.ratios.liq.to::<u32>(),
            ),
        ),
        price_impact_bound: bound,
        max_swap_fee,
        liq_fee: liq_fee.to::<u32>(),
    })
}

/// Taker leverage in hundredths (500 = 5x) for a taker init margin ratio (1e6 scale),
/// rounded to the nearest hundredth. `None` for a zero ratio.
pub fn leverage_hundredths(taker_init: u32) -> Option<u64> {
    if taker_init == 0 {
        return None;
    }
    let init = u64::from(taker_init);
    Some((100 * E6 + init / 2) / init)
}

/// "5x", "2.5x", "6.67x".
pub fn leverage_label(hundredths: u64) -> String {
    let (whole, frac) = (hundredths / 100, hundredths % 100);
    if frac == 0 {
        format!("{whole}x")
    } else {
        let decimals = format!("{frac:02}");
        format!("{whole}.{}x", decimals.trim_end_matches('0'))
    }
}

/// Parses a requested leverage: "5x", "5X", "5" or "2.5x". Returns hundredths.
pub fn parse_leverage(raw: &str) -> Result<u64, String> {
    let lower = raw.trim().to_ascii_lowercase();
    let number = lower.strip_suffix('x').unwrap_or(&lower).trim();
    let value: f64 = number
        .parse()
        .map_err(|_| format!("leverage '{raw}' is not a number like \"5x\""))?;
    if !value.is_finite() || value < 1.0 || value > 1000.0 {
        return Err(format!("leverage '{raw}' must be between 1x and 1000x"));
    }
    Ok((value * 100.0).round() as u64)
}

/// Picks the one candidate whose taker leverage is `want` (hundredths). `candidates` are
/// (module, taker init) pairs. No match, or more than one, is an error.
pub fn pick_by_leverage(candidates: &[(Address, u32)], want: u64) -> Result<Address, String> {
    let matches: Vec<Address> = candidates
        .iter()
        .filter(|(_, init)| leverage_hundredths(*init) == Some(want))
        .map(|(m, _)| *m)
        .collect();
    match matches.as_slice() {
        [one] => Ok(*one),
        [] => {
            let offered: Vec<String> = candidates
                .iter()
                .filter_map(|(m, init)| {
                    leverage_hundredths(*init).map(|h| format!("{} ({m})", leverage_label(h)))
                })
                .collect();
            Err(format!(
                "no allowed MarginRatios module has {} taker leverage; offered: {}",
                leverage_label(want),
                offered.join(", ")
            ))
        }
        many => Err(format!(
            "{} allowed MarginRatios modules have {} taker leverage ({many:?}); name one with \
             margin_ratios_module",
            many.len(),
            leverage_label(want)
        )),
    }
}

/// On production a requested Fees module must be owned by the Safe: its owner can change
/// the fees of every market on the module.
pub fn check_fees_module(
    module: Address,
    module_owner: Address,
    required_owner: Option<Address>,
) -> Result<(), String> {
    check_module_owner("Fees", module, module_owner, required_owner)
}

/// The same rule for a requested PriceImpact module: its owner can widen the price window
/// of every market on it.
pub fn check_price_impact_module(
    module: Address,
    module_owner: Address,
    required_owner: Option<Address>,
) -> Result<(), String> {
    check_module_owner("PriceImpact", module, module_owner, required_owner)
}

fn check_module_owner(
    kind: &str,
    module: Address,
    module_owner: Address,
    required_owner: Option<Address>,
) -> Result<(), String> {
    match required_owner {
        Some(required) if module_owner != required => Err(format!(
            "{kind} module {module} is owned by {module_owner}, not the Safe {required}"
        )),
        _ => Ok(()),
    }
}

#[derive(Clone, Debug)]
pub struct MarginTier {
    pub module: Address,
    pub owner: Address,
    pub taker: (u32, u32, u32),
    pub maker: (u32, u32, u32),
}

impl MarginTier {
    pub fn leverage_hundredths(&self) -> Option<u64> {
        leverage_hundredths(self.taker.0)
    }
}

#[derive(Clone, Debug)]
pub struct FeeTier {
    pub module: Address,
    pub owner: Address,
    pub creator_fee: u32,
    pub insurance_fee: u32,
    pub liquidation_fee: u32,
    pub lp_start_fee: u32,
    pub lp_target_fee: u32,
    pub lp_volatility_scaler: u32,
    pub lp_max_fee_multiplier: u32,
    /// `maxSwapFee()`: cFee + insFee + the largest LP fee, without the protocol fee.
    pub max_swap_fee: u64,
}

#[derive(Clone, Debug)]
pub struct PriceImpactTier {
    pub module: Address,
    pub owner: Address,
    /// `priceImpactBound()`, WAD-scaled (0.02e18 = 2%).
    pub bound: U256,
}

impl PriceImpactTier {
    /// The bound on the 1e6 scale the other tiers use (20000 = 2%), rounded to nearest.
    pub fn bound_e6(&self) -> u64 {
        let e12 = U256::from(WAD / E6);
        (self.bound.saturating_add(e12 / U256::from(2)) / e12).saturating_to::<u64>()
    }
}

pub async fn read_margin_tier<P: Provider>(
    provider: &P,
    module: Address,
) -> Result<MarginTier, String> {
    let c = IMarginRatiosV1::new(module, provider);
    let (taker, maker, owner) = tokio::try_join!(
        async { c.takerMarginRatios().call().await },
        async { c.makerMarginRatios().call().await },
        async { c.owner().call().await },
    )
    .map_err(|e| format!("Failed to read MarginRatios module {module}: {e}"))?;
    Ok(MarginTier {
        module,
        owner,
        taker: (
            taker.init.to::<u32>(),
            taker.liq.to::<u32>(),
            taker.backstop.to::<u32>(),
        ),
        maker: (
            maker.init.to::<u32>(),
            maker.liq.to::<u32>(),
            maker.backstop.to::<u32>(),
        ),
    })
}

pub async fn read_fee_tier<P: Provider>(provider: &P, module: Address) -> Result<FeeTier, String> {
    let c = IFeesV1::new(module, provider);
    let (creator_fee, insurance_fee, liquidation_fee, lp, max_swap_fee, owner) = tokio::try_join!(
        async { c.cFee().call().await },
        async { c.insFee().call().await },
        async { c.liqFee().call().await },
        async { c.lpFeeConfig().call().await },
        async { c.maxSwapFee().call().await },
        async { c.owner().call().await },
    )
    .map_err(|e| format!("Failed to read Fees module {module}: {e}"))?;
    Ok(FeeTier {
        module,
        owner,
        creator_fee: creator_fee.to::<u32>(),
        insurance_fee: insurance_fee.to::<u32>(),
        liquidation_fee: liquidation_fee.to::<u32>(),
        lp_start_fee: lp.startFee.to::<u32>(),
        lp_target_fee: lp.targetFee.to::<u32>(),
        lp_volatility_scaler: lp.volatilityScaler.to::<u32>(),
        lp_max_fee_multiplier: lp.maxFeeMultiplier.to::<u32>(),
        max_swap_fee: max_swap_fee.saturating_to::<u64>(),
    })
}

pub async fn read_price_impact_tier<P: Provider>(
    provider: &P,
    module: Address,
) -> Result<PriceImpactTier, String> {
    let c = IPriceImpactV1::new(module, provider);
    let (bound, owner) = tokio::try_join!(async { c.priceImpactBound().call().await }, async {
        c.owner().call().await
    },)
    .map_err(|e| format!("Failed to read PriceImpact module {module}: {e}"))?;
    Ok(PriceImpactTier {
        module,
        owner,
        bound,
    })
}

/// Resolves the MarginRatios module for a request by leverage: reads every candidate's
/// taker init ratio and picks the one match. A failed read fails the request, so an RPC
/// error cannot turn an ambiguous choice into a wrong one.
pub async fn resolve_margin_ratios_by_leverage<P: Provider>(
    provider: &P,
    v1: &V1Contracts,
    want: u64,
) -> Result<Address, String> {
    let mut pairs = Vec::new();
    for module in candidates(v1.margin_ratios_module, &v1.margin_ratios_allowed) {
        let tier = read_margin_tier(provider, module).await?;
        pairs.push((module, tier.taker.0));
    }
    pick_by_leverage(&pairs, want)
}
