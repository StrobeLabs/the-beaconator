//! Which MarginRatios and Fees modules a new v1 perp gets.
//!
//! Each kind has a default (`V1_MARGIN_RATIOS_MODULE_ADDRESS`, `V1_FEES_MODULE_ADDRESS`)
//! and an allowlist of other modules (`V1_MARGIN_RATIOS_ALLOWED`, `V1_FEES_ALLOWED`). A
//! request names a module by address, or a MarginRatios module by its leverage ("5x"),
//! matched against each allowed module's live taker init ratio. Anything else is refused,
//! so a typo cannot create a market with the wrong leverage or fees.

use alloy::primitives::Address;
use alloy::providers::Provider;

use crate::models::V1Contracts;
use crate::routes::{IFeesV1, IMarginRatiosV1};

const E6: u64 = 1_000_000;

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
    match required_owner {
        Some(required) if module_owner != required => Err(format!(
            "Fees module {module} is owned by {module_owner}, not the Safe {required}"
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
    let (creator_fee, insurance_fee, liquidation_fee, lp, owner) = tokio::try_join!(
        async { c.cFee().call().await },
        async { c.insFee().call().await },
        async { c.liqFee().call().await },
        async { c.lpFeeConfig().call().await },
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
