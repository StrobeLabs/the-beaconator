use alloy::primitives::{Address, FixedBytes, keccak256};
use alloy::sol_types::SolValue;
use rocket::serde::json::Json;
use rocket::{State, get, http::Status, post};
use rocket_okapi::openapi;
use std::str::FromStr;
use tracing;

use crate::guards::ApiToken;
use crate::models::{
    ApiResponse, AppState, DeployPerpForBeaconRequest, DeployPerpForBeaconResponse,
    DepositLiquidityForPerpRequest, DepositLiquidityForPerpResponse,
};
use crate::models::{
    DeployV1PerpForBeaconRequest, DeployV1PerpForBeaconResponse, V1FeesTier, V1MarginRatiosTier,
    V1ModulesResponse, V1PriceImpactTier,
};
use crate::services::perp::v1::{DeployV1PerpParams, deploy_v1_perp_for_beacon, derive_salt};
use crate::services::perp::v1_modules::{
    candidates, leverage_label, parse_leverage, read_fee_tier, read_margin_tier,
    read_price_impact_tier,
};
use crate::services::perp::{deploy_perp_for_beacon, deposit_liquidity_for_perp, perp_factory_of};

/// Derive a deterministic 32-byte salt from the deploy request. Reusing this salt on retry
/// causes `LibClone.cloneDeterministic` inside PerpFactory.createPerp to revert if the previous
/// call already minted the accounting-token clones — making /deploy_perp_for_beacon idempotent
/// instead of silently creating a duplicate market when the client retries after a timeout.
///
/// Includes every user-controllable createPerp input so that distinct intents produce distinct
/// salts.
fn deterministic_salt(
    beacon: Address,
    owner: Address,
    name: &str,
    symbol: &str,
    token_uri: &str,
    ema_window: u32,
) -> FixedBytes<32> {
    let encoded = (
        beacon,
        owner,
        name.to_string(),
        symbol.to_string(),
        token_uri.to_string(),
        ema_window,
    )
        .abi_encode();
    keccak256(encoded)
}

/// Deploys a perpetual market contract for a specific beacon via PerpFactory.createPerp.
///
/// perpcity-contracts@v0.1.0 architecture: each market is its own `Perp` contract.
/// Module addresses (Fees / Funding / MarginRatios / PriceImpact / Pricing) are resolved
/// from the server's environment, not the request body.
#[openapi(tag = "Perpetual")]
#[post("/deploy_perp_for_beacon", data = "<request>")]
pub async fn deploy_perp_for_beacon_endpoint(
    request: Json<DeployPerpForBeaconRequest>,
    _token: ApiToken,
    state: &State<AppState>,
) -> Result<Json<ApiResponse<DeployPerpForBeaconResponse>>, Status> {
    tracing::info!("Received request: POST /deploy_perp_for_beacon");
    tracing::info!("Requested beacon address: {}", request.beacon_address);

    let beacon_address = match Address::from_str(&request.beacon_address) {
        Ok(addr) => addr,
        Err(e) => {
            let error_msg = format!("Invalid beacon address '{}': {}", request.beacon_address, e);
            tracing::error!("{}", error_msg);
            return Err(Status::BadRequest);
        }
    };

    let owner = match Address::from_str(&request.owner) {
        Ok(addr) => addr,
        Err(e) => {
            let error_msg = format!("Invalid owner address '{}': {}", request.owner, e);
            tracing::error!("{}", error_msg);
            return Err(Status::BadRequest);
        }
    };

    // Validate ema_window fits in uint24 and is non-zero (matches IPerpFactory.EmaWindowTooLow).
    // Defensive: also enforced inside deploy_perp_for_beacon, but rejecting here gives a clearer
    // BadRequest instead of a 500 from the service layer.
    if request.ema_window == 0 || request.ema_window > 0x00FF_FFFF {
        let error_msg = format!(
            "Invalid ema_window {}: must be in 1..=16777215 (uint24 non-zero)",
            request.ema_window
        );
        tracing::error!("{}", error_msg);
        return Err(Status::BadRequest);
    }

    let salt = match request.salt.as_deref() {
        None => deterministic_salt(
            beacon_address,
            owner,
            &request.name,
            &request.symbol,
            &request.token_uri,
            request.ema_window,
        ),
        Some(s) => match FixedBytes::<32>::from_str(s) {
            Ok(b) => b,
            Err(e) => {
                let error_msg = format!("Invalid salt '{s}': {e} (expected 32-byte hex)");
                tracing::error!("{}", error_msg);
                return Err(Status::BadRequest);
            }
        },
    };

    tracing::info!("Starting perp deployment process...");
    match deploy_perp_for_beacon(
        state,
        beacon_address,
        owner,
        request.name.clone(),
        request.symbol.clone(),
        request.token_uri.clone(),
        request.ema_window,
        salt,
    )
    .await
    {
        Ok(response) => {
            let message = "Perp deployed successfully!";
            tracing::info!("{}", message);
            tracing::info!("Perp address: {}", response.perp_address);
            tracing::info!("PerpFactory address: {}", response.perp_factory_address);
            tracing::info!("Pool ID: {}", response.pool_id);
            tracing::info!("Transaction hash: {}", response.transaction_hash);
            Ok(Json(ApiResponse {
                success: true,
                data: Some(response),
                message: message.to_string(),
            }))
        }
        Err(e) => {
            let error_msg = format!("Failed to deploy perp for beacon {beacon_address}: {e}");
            tracing::error!("{}", error_msg);
            tracing::error!("Error context:");
            tracing::error!("  - Beacon address: {}", beacon_address);
            tracing::error!("  - PerpFactory address: {}", state.contracts.perp_factory);
            tracing::error!("  - USDC address: {}", state.contracts.usdc);

            Err(Status::InternalServerError)
        }
    }
}

fn parse_address(field: &str, raw: &str) -> Result<Address, Status> {
    Address::from_str(raw).map_err(|e| {
        tracing::error!("Invalid {field} '{raw}': {e}");
        Status::BadRequest
    })
}

fn parse_u128(field: &str, raw: &str) -> Result<u128, Status> {
    raw.trim().parse::<u128>().map_err(|e| {
        tracing::error!("Invalid {field} '{raw}': {e} (expected a uint128 decimal string)");
        Status::BadRequest
    })
}

/// Deploys a v1 perp (perpcity-contracts v1.0.0) for a v1 beacon.
///
/// Calls `PerpFactory.createPerp(owner, governor, modules, emaWindow, latency, salt,
/// withdrawalConfig)` on the v1 factory with the v1 modules from the `V1_*` env vars. A
/// request may pick the leverage tier (`leverage`, e.g. "5x", or `margin_ratios_module`
/// from `V1_MARGIN_RATIOS_ALLOWED`), the fee tier (`fees_module` from `V1_FEES_ALLOWED`) and
/// the price window (`price_impact_module` from `V1_PRICE_IMPACT_ALLOWED`); `GET /v1_modules`
/// lists them. The resulting set must keep the liquidation rule on both sides: taker and
/// maker liq ratio (the lower of active and pending) >= δ + (maxSwapFee + 1% protocol-fee
/// cap) × (1 + δ) + liqFee + `V1_LIQUIDATION_BUFFER_BPS` (δ = priceImpactBound; the
/// defaults are checked too). The factory reads the beacon with `latency`, so this route
/// first checks that the beacon is younger than `latency` minus 120 s.
/// `/deploy_perp_for_beacon` stays the old-factory path.
#[openapi(tag = "Perpetual")]
#[post("/deploy_v1_perp_for_beacon", data = "<request>")]
pub async fn deploy_v1_perp_for_beacon_endpoint(
    request: Json<DeployV1PerpForBeaconRequest>,
    _token: ApiToken,
    state: &State<AppState>,
) -> Result<Json<ApiResponse<DeployV1PerpForBeaconResponse>>, Status> {
    tracing::info!(
        "Received request: POST /deploy_v1_perp_for_beacon (beacon {})",
        request.beacon_address
    );
    let beacon = parse_address("beacon_address", &request.beacon_address)?;
    let owner = parse_address("owner", &request.owner)?;
    let governor = parse_address("governor", &request.governor)?;
    let withdrawal_capacity = parse_u128("withdrawal_capacity", &request.withdrawal_capacity)?;
    let withdrawal_refill_per_second = parse_u128(
        "withdrawal_refill_per_second",
        &request.withdrawal_refill_per_second,
    )?;
    let margin_ratios_module = request
        .margin_ratios_module
        .as_deref()
        .map(|m| parse_address("margin_ratios_module", m))
        .transpose()?;
    let leverage = request
        .leverage
        .as_deref()
        .map(parse_leverage)
        .transpose()
        .map_err(|e| {
            tracing::error!("Invalid v1 perp request: {e}");
            Status::BadRequest
        })?;
    let fees_module = request
        .fees_module
        .as_deref()
        .map(|m| parse_address("fees_module", m))
        .transpose()?;
    let price_impact_module = request
        .price_impact_module
        .as_deref()
        .map(|m| parse_address("price_impact_module", m))
        .transpose()?;
    let salt = match request.salt.as_deref() {
        Some(s) => FixedBytes::<32>::from_str(s).map_err(|e| {
            tracing::error!("Invalid salt '{s}': {e} (expected 32-byte hex)");
            Status::BadRequest
        })?,
        // Same derivation as the old route. The v1 factory namespaces the salt with
        // msg.sender (keccak256(msg.sender, salt)) and this route sends from any pool wallet,
        // so a retry from another wallet does NOT revert: it creates a second market. Pass an
        // explicit salt and check the first result before a retry.
        None => {
            let base = keccak256(
                (
                    beacon,
                    owner,
                    governor,
                    request.ema_window,
                    request.latency,
                    withdrawal_capacity,
                    withdrawal_refill_per_second,
                    request.withdrawal_challenge_window,
                )
                    .abi_encode(),
            );
            derive_salt(
                base,
                margin_ratios_module,
                leverage,
                fees_module,
                price_impact_module,
            )
        }
    };
    let params = DeployV1PerpParams {
        beacon,
        owner,
        governor,
        ema_window: request.ema_window,
        latency: request.latency,
        salt,
        withdrawal_capacity,
        withdrawal_refill_per_second,
        withdrawal_challenge_window: request.withdrawal_challenge_window,
        margin_ratios_module,
        leverage,
        fees_module,
        price_impact_module,
    };
    if let Err(e) = crate::services::perp::v1::validate_params(&params) {
        tracing::error!("Invalid v1 perp request: {e}");
        return Err(Status::BadRequest);
    }

    match deploy_v1_perp_for_beacon(state.inner(), params).await {
        Ok(perp) => {
            tracing::info!("v1 perp {} deployed (tx {})", perp.perp, perp.tx_hash);
            Ok(Json(ApiResponse {
                success: true,
                data: Some(DeployV1PerpForBeaconResponse {
                    perp_address: format!("{:#x}", perp.perp),
                    pool_id: format!("{:#x}", perp.pool_id),
                    perp_factory_address: format!("{:#x}", perp.perp_factory),
                    initial_index: perp.initial_index.to_string(),
                    ema_window: request.ema_window,
                    latency: request.latency,
                    sqrt_price_x96: perp.sqrt_price_x96.to_string(),
                    tick: perp.tick,
                    salt: format!("{salt:#x}"),
                    transaction_hash: format!("{:#x}", perp.tx_hash),
                    margin_ratios_module: format!("{:#x}", perp.margin_ratios_module),
                    fees_module: format!("{:#x}", perp.fees_module),
                    price_impact_module: format!("{:#x}", perp.price_impact_module),
                }),
                message: "v1 perp deployed".to_string(),
            }))
        }
        Err(e) => {
            tracing::error!("v1 perp deploy for beacon {beacon} failed: {e}");
            Ok(Json(ApiResponse {
                success: false,
                data: None,
                message: format!("v1 perp deploy failed: {e}"),
            }))
        }
    }
}

/// Lists the MarginRatios (leverage), Fees and PriceImpact (price window) tiers
/// `/deploy_v1_perp_for_beacon` accepts: the default module and each allowlisted one, with
/// its live on-chain values. A module that cannot be read is listed with `error` set.
#[openapi(tag = "Perpetual")]
#[get("/v1_modules")]
pub async fn list_v1_modules_endpoint(
    _token: ApiToken,
    state: &State<AppState>,
) -> Result<Json<ApiResponse<V1ModulesResponse>>, Status> {
    let Some(v1) = state.contracts.v1.as_ref() else {
        return Ok(Json(ApiResponse {
            success: false,
            data: None,
            message: "v1 is not configured: set the V1_* address env vars".to_string(),
        }));
    };
    let read = &*state.provider.read_provider;

    let mut margin_ratios = Vec::new();
    for module in candidates(v1.margin_ratios_module, &v1.margin_ratios_allowed) {
        let default = module == v1.margin_ratios_module;
        let tier = read_margin_tier(read, module).await;
        margin_ratios.push(match tier {
            Ok(t) => V1MarginRatiosTier {
                module: format!("{module:#x}"),
                default,
                leverage: t.leverage_hundredths().map(leverage_label),
                owner: Some(format!("{:#x}", t.owner)),
                taker_init: Some(t.taker.0),
                taker_liq: Some(t.taker.1),
                taker_backstop: Some(t.taker.2),
                maker_init: Some(t.maker.0),
                maker_liq: Some(t.maker.1),
                maker_backstop: Some(t.maker.2),
                error: None,
            },
            Err(e) => {
                tracing::warn!("{e}");
                V1MarginRatiosTier {
                    module: format!("{module:#x}"),
                    default,
                    leverage: None,
                    owner: None,
                    taker_init: None,
                    taker_liq: None,
                    taker_backstop: None,
                    maker_init: None,
                    maker_liq: None,
                    maker_backstop: None,
                    error: Some(e),
                }
            }
        });
    }

    let mut fees = Vec::new();
    for module in candidates(v1.fees_module, &v1.fees_allowed) {
        let default = module == v1.fees_module;
        fees.push(match read_fee_tier(read, module).await {
            Ok(t) => V1FeesTier {
                module: format!("{module:#x}"),
                default,
                owner: Some(format!("{:#x}", t.owner)),
                creator_fee: Some(t.creator_fee),
                insurance_fee: Some(t.insurance_fee),
                liquidation_fee: Some(t.liquidation_fee),
                lp_start_fee: Some(t.lp_start_fee),
                lp_target_fee: Some(t.lp_target_fee),
                lp_volatility_scaler: Some(t.lp_volatility_scaler),
                lp_max_fee_multiplier: Some(t.lp_max_fee_multiplier),
                flat_lp_fee: Some(t.lp_start_fee == t.lp_target_fee),
                max_swap_fee: Some(t.max_swap_fee),
                error: None,
            },
            Err(e) => {
                tracing::warn!("{e}");
                V1FeesTier {
                    module: format!("{module:#x}"),
                    default,
                    owner: None,
                    creator_fee: None,
                    insurance_fee: None,
                    liquidation_fee: None,
                    lp_start_fee: None,
                    lp_target_fee: None,
                    lp_volatility_scaler: None,
                    lp_max_fee_multiplier: None,
                    flat_lp_fee: None,
                    max_swap_fee: None,
                    error: Some(e),
                }
            }
        });
    }

    let mut price_impact = Vec::new();
    for module in candidates(v1.price_impact_module, &v1.price_impact_allowed) {
        let default = module == v1.price_impact_module;
        price_impact.push(match read_price_impact_tier(read, module).await {
            Ok(t) => V1PriceImpactTier {
                module: format!("{module:#x}"),
                default,
                owner: Some(format!("{:#x}", t.owner)),
                price_impact_bound: Some(t.bound.to_string()),
                price_impact_bound_e6: Some(t.bound_e6()),
                error: None,
            },
            Err(e) => {
                tracing::warn!("{e}");
                V1PriceImpactTier {
                    module: format!("{module:#x}"),
                    default,
                    owner: None,
                    price_impact_bound: None,
                    price_impact_bound_e6: None,
                    error: Some(e),
                }
            }
        });
    }

    Ok(Json(ApiResponse {
        success: true,
        data: Some(V1ModulesResponse {
            margin_ratios,
            fees,
            price_impact,
        }),
        message: "v1 module tiers".to_string(),
    }))
}

/// Deposits liquidity (opens a maker position) on a per-market `Perp` contract.
///
/// Approves USDC spending against the per-Perp contract address and calls
/// `Perp.openMaker(OpenMakerParams)`. Returns the maker position ID and transaction hashes.
#[openapi(tag = "Perpetual")]
#[post("/deposit_liquidity_for_perp", data = "<request>")]
pub async fn deposit_liquidity_for_perp_endpoint(
    request: Json<DepositLiquidityForPerpRequest>,
    _token: ApiToken,
    state: &State<AppState>,
) -> Result<Json<ApiResponse<DepositLiquidityForPerpResponse>>, Status> {
    tracing::info!("Received request: POST /deposit_liquidity_for_perp");

    let perp_address = match Address::from_str(&request.perp_address) {
        Ok(addr) => addr,
        Err(e) => {
            let error_msg = format!("Invalid perp address '{}': {e}", request.perp_address);
            tracing::error!("{}", error_msg);
            return Err(Status::BadRequest);
        }
    };

    let margin_amount = match request.margin_amount_usdc.parse::<u128>() {
        Ok(amount) => amount,
        Err(e) => {
            let error_msg = format!(
                "Invalid margin amount '{}': {e}",
                request.margin_amount_usdc
            );
            tracing::error!("{}", error_msg);
            tracing::error!("Margin amount must be a valid number in USDC with 6 decimals");
            tracing::error!("  Examples: '1000000' = 1 USDC, '500000000' = 500 USDC");
            return Err(Status::BadRequest);
        }
    };

    tracing::info!(
        "Margin amount: {} USDC (validation delegated to on-chain modules)",
        margin_amount as f64 / 1_000_000.0
    );

    let tick_spacing = request.tick_spacing.unwrap_or(30);
    let tick_lower = request.tick_lower.unwrap_or(24390);
    let tick_upper = request.tick_upper.unwrap_or(53850);

    // Defense in depth: refuse to approve USDC against any address that wasn't deployed by a
    // trusted PerpFactory (the primary one or a listed legacy one). The endpoint is gated by
    // the API token, but a caller typo or a compromised token must never produce a USDC
    // allowance on an EOA or a non-Perp contract.
    //
    // The on-chain check is `PerpFactory.perps(address)` (boolean mapping populated in
    // createPerp). Run AFTER cheap input validation so 400-class errors are surfaced first.
    match perp_factory_of(
        &state.contracts,
        &state.provider.read_provider,
        perp_address,
        None,
    )
    .await
    {
        Ok(Some(factory)) if state.contracts.is_v1_factory(factory) => {
            // openMaker here uses the old OpenMakerParams ABI. v1 markets are seeded by
            // Legion with the v1 ABI.
            tracing::error!(
                "perp_address {perp_address} is a v1 perp; this route only opens makers on old perps"
            );
            return Err(Status::BadRequest);
        }
        Ok(Some(factory)) => {
            tracing::info!("perp_address {perp_address} is registered with PerpFactory {factory}");
        }
        Ok(None) => {
            let error_msg = format!(
                "perp_address {perp_address} is not registered with PerpFactory {} or any \
                 legacy factory ({}) — refusing to approve USDC to an untrusted address",
                state.contracts.perp_factory,
                state.contracts.legacy_perp_factories.len()
            );
            tracing::error!("{}", error_msg);
            return Err(Status::BadRequest);
        }
        Err(e) => {
            let error_msg =
                format!("Failed to verify perp_address {perp_address} with factory: {e}");
            tracing::error!("{}", error_msg);
            return Err(Status::InternalServerError);
        }
    }

    match deposit_liquidity_for_perp(
        state,
        perp_address,
        margin_amount,
        tick_spacing,
        tick_lower,
        tick_upper,
    )
    .await
    {
        Ok(response) => {
            let message = "Liquidity deposited successfully";
            tracing::info!("{}", message);
            tracing::info!("Maker position ID: {}", response.maker_position_id);
            tracing::info!(
                "Approval transaction: {}",
                response.approval_transaction_hash
            );
            tracing::info!("Deposit transaction: {}", response.deposit_transaction_hash);
            Ok(Json(ApiResponse {
                success: true,
                data: Some(response),
                message: message.to_string(),
            }))
        }
        Err(e) => {
            let error_msg = format!(
                "Failed to deposit liquidity for perp {}: {e}",
                request.perp_address
            );
            tracing::error!("{}", error_msg);
            tracing::error!("Error context:");
            tracing::error!("  - Perp address: {}", request.perp_address);
            tracing::error!("  - Margin amount: {} USDC", request.margin_amount_usdc);
            tracing::error!("  - PerpFactory address: {}", state.contracts.perp_factory);

            Err(Status::InternalServerError)
        }
    }
}

// Tests moved to tests/unit_tests/perp_route_tests.rs
