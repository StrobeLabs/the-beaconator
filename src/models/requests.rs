use alloy::primitives::Bytes;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};

/// Update an existing beacon with new data using a zero-knowledge proof
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct UpdateBeaconRequest {
    /// Ethereum address of the beacon contract (with or without 0x prefix)
    pub beacon_address: String,
    /// Zero-knowledge proof data as hex string (with 0x prefix)
    #[schemars(with = "String")]
    pub proof: Bytes,
    /// Public signals from the proof as hex string (with 0x prefix), contains the new data value
    #[schemars(with = "String")]
    pub public_signals: Bytes,
}

/// Beacon update data for batch operations
#[derive(Debug, Serialize, Deserialize, Clone, JsonSchema)]
pub struct BeaconUpdateData {
    /// Ethereum address of the beacon contract (with or without 0x prefix)
    pub beacon_address: String,
    /// Zero-knowledge proof data as hex string (with 0x prefix)
    #[schemars(with = "String")]
    pub proof: Bytes,
    /// Public signals from the proof as hex string (with 0x prefix)
    #[schemars(with = "String")]
    pub public_signals: Bytes,
}

/// Batch update multiple beacons with zero-knowledge proofs
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BatchUpdateBeaconRequest {
    /// List of beacon updates to process
    pub updates: Vec<BeaconUpdateData>,
}

/// Create a beacon by type slug (unified endpoint)
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct CreateBeaconByTypeRequest {
    /// Beacon type slug (e.g., "identity")
    pub beacon_type: String,
    /// Type-specific creation parameters
    pub params: Option<BeaconCreationParams>,
}

/// Type-specific parameters for beacon creation
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BeaconCreationParams {
    /// Initial beacon index value
    #[schemars(with = "Option<String>")]
    pub initial_index: Option<u128>,
}

/// Batch create beacons by type slug
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BatchCreateBeaconByTypeRequest {
    /// Beacon type slug
    pub beacon_type: String,
    /// Number of beacons to create (1-100)
    pub count: u32,
    /// Type-specific creation parameters (shared across all beacons in batch)
    pub params: Option<BeaconCreationParams>,
}

/// Create an IdentityBeacon with an auto-deployed ECDSA verifier
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct CreateBeaconWithEcdsaRequest {
    /// Initial beacon index value
    #[schemars(with = "String")]
    pub initial_index: u128,
}

/// Create an LBCGBM standalone beacon via the LBCGBMFactory
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct CreateLBCGBMBeaconRequest {
    /// Measurement scale for the Identity preprocessor
    #[schemars(with = "String")]
    pub measurement_scale: u128,
    /// Base sigma for CGBM
    #[schemars(with = "String")]
    pub sigma_base: u128,
    /// Scaling factor for CGBM
    #[schemars(with = "String")]
    pub scaling_factor: u128,
    /// Alpha parameter for CGBM
    #[schemars(with = "String")]
    pub alpha: u128,
    /// Decay parameter for CGBM
    #[schemars(with = "String")]
    pub decay: u128,
    /// Initial sigma ratio for CGBM
    #[schemars(with = "String")]
    pub initial_sigma_ratio: u128,
    /// Whether to use variance scaling in CGBM
    pub variance_scaling: bool,
    /// Minimum index for the Bounded transform
    #[schemars(with = "String")]
    pub min_index: u128,
    /// Maximum index for the Bounded transform
    #[schemars(with = "String")]
    pub max_index: u128,
    /// Steepness for the Bounded transform sigmoid
    #[schemars(with = "String")]
    pub steepness: u128,
    /// Initial beacon index value
    #[schemars(with = "String")]
    pub initial_index: u128,
}

/// Create a WeightedSumComposite beacon via the WeightedSumCompositeFactory
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct CreateWeightedSumCompositeBeaconRequest {
    /// Addresses of reference beacons to compose (hex with 0x prefix)
    pub reference_beacons: Vec<String>,
    /// Weights for the WeightedSum composer (WAD-scaled, as decimal strings)
    #[schemars(with = "Vec<String>")]
    pub weights: Vec<u128>,
}

/// Register an existing beacon with the registry
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct RegisterBeaconRequest {
    /// Ethereum address of the beacon contract
    pub beacon_address: String,
    /// Ethereum address of the beacon registry contract
    pub registry_address: String,
}

/// Unregister (remove) an existing beacon from the registry
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct UnregisterBeaconRequest {
    /// Ethereum address of the beacon contract to remove
    pub beacon_address: String,
    /// Optional beacon registry address; defaults to the server-configured registry
    pub registry_address: Option<String>,
}

/// Register a new beacon type in the registry
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct RegisterBeaconTypeRequest {
    /// Unique slug identifier
    pub slug: String,
    /// Human-readable name
    pub name: String,
    /// Optional description
    pub description: Option<String>,
    /// Factory contract address (hex with 0x prefix)
    pub factory_address: String,
    /// Factory interface type
    pub factory_type: crate::models::beacon_type::FactoryType,
    /// Optional registry address for auto-registration (hex with 0x prefix)
    pub registry_address: Option<String>,
    /// Whether this type is enabled (defaults to true)
    pub enabled: Option<bool>,
}

/// Update an existing beacon type configuration
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct UpdateBeaconTypeRequest {
    /// Updated human-readable name
    pub name: Option<String>,
    /// Updated description
    pub description: Option<String>,
    /// Updated factory contract address
    pub factory_address: Option<String>,
    /// Updated factory interface type
    pub factory_type: Option<crate::models::beacon_type::FactoryType>,
    /// Updated registry address
    pub registry_address: Option<String>,
    /// Updated enabled status
    pub enabled: Option<bool>,
}

/// Deploy a perpetual market contract via PerpFactory.createPerp (perpcity-contracts@v0.1.0).
/// Module addresses are read from server env vars.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeployPerpForBeaconRequest {
    /// Ethereum address of the beacon contract (must be registered with BeaconRegistry)
    pub beacon_address: String,
    /// Owner of the new Perp contract (governance address). Receives `Ownable` role.
    pub owner: String,
    /// Display name for the market (used by ERC721.name()). Example: "Citibike Utilization Perp"
    pub name: String,
    /// Display symbol for the market (used by ERC721.symbol()). Example: "CITI-PERP"
    pub symbol: String,
    /// Token URI string returned by ERC721.tokenURI() for any position NFT in this market
    pub token_uri: String,
    /// EMA window in seconds, encoded as uint24. Required (non-zero). Example: 3600 (1 hour).
    pub ema_window: u32,
    /// Optional 32-byte salt (hex with or without 0x). Server generates a random salt if omitted.
    pub salt: Option<String>,
}

/// Batch deploy perpetual market contracts. One owner/name/symbol/tokenUri/emaWindow per beacon.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BatchDeployPerpsForBeaconsRequest {
    /// List of per-beacon perp deployment requests.
    pub deployments: Vec<DeployPerpForBeaconRequest>,
}

/// Deposit liquidity (open a maker position) on a per-market Perp contract.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DepositLiquidityForPerpRequest {
    /// Address of the per-market `Perp` contract (returned by /deploy_perp_for_beacon).
    pub perp_address: String,
    /// USDC margin amount in 6 decimals (e.g., "50000000" for 50 USDC).
    ///
    /// Margin constraints are enforced by on-chain modules. The MarginRatios module
    /// defines minimum and maximum allowed margins based on market configuration.
    ///
    /// Current liquidity scaling: margin × 500,000 = final liquidity amount
    pub margin_amount_usdc: String,
    /// Optional holder address (defaults to wallet address if not provided)
    pub holder: Option<String>,
    /// Maximum amount of token0 (perp accounting) to deposit, decimal string. Optional.
    pub max_amt0_in: Option<String>,
    /// Maximum amount of token1 (USD accounting) to deposit, decimal string. Optional.
    pub max_amt1_in: Option<String>,
    /// Tick spacing for the liquidity position (defaults to 30)
    pub tick_spacing: Option<i32>,
    /// Lower tick bound for the liquidity position (defaults to 24390)
    pub tick_lower: Option<i32>,
    /// Upper tick bound for the liquidity position (defaults to 53850)
    pub tick_upper: Option<i32>,
}

/// Batch deposit liquidity for multiple perpetual contracts
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct BatchDepositLiquidityForPerpsRequest {
    /// List of liquidity deposits to process
    pub liquidity_deposits: Vec<DepositLiquidityForPerpRequest>,
}

/// Fund a guest wallet with USDC and ETH
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct FundGuestWalletRequest {
    /// Ethereum address of the wallet to fund
    pub wallet_address: String,
    /// USDC amount in 6 decimals (e.g., "100000000" for 100 USDC)
    pub usdc_amount: String,
    /// ETH amount in wei (e.g., "1000000000000000" for 0.001 ETH)
    pub eth_amount: String,
}

/// Fund a wallet with the new-user bonus USDC.
///
/// Unlike `FundGuestWalletRequest`, this carries NO ETH leg: the recipient is a
/// smart account whose trades are paymaster-sponsored, so it never needs gas.
/// This request backs the mainnet-capable `/fund_bonus_wallet` route.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct FundBonusWalletRequest {
    /// Smart-account address to fund (counterfactual is fine)
    pub wallet_address: String,
    /// USDC amount in 6 decimals (e.g., "50000000" for 50 USDC)
    pub usdc_amount: String,
}

/// Pay an off-chain refund in USDC.
///
/// Same shape as `FundBonusWalletRequest`; backs `/fund_refund_wallet`, whose
/// per-request cap (`USDC_REFUND_LIMIT`) is separate from the bonus cap.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct FundRefundWalletRequest {
    /// Smart-account address the refund is owed to
    pub wallet_address: String,
    /// USDC amount in 6 decimals (e.g., "929480000" for 929.48 USDC)
    pub usdc_amount: String,
}

/// Top up pool wallets with testnet USDC (admin, testnet-only).
///
/// The deployed testnet USDC has a permissionless `mint`, so the pool can
/// replenish itself; this backs the `/top_up_pool` route.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct TopUpPoolRequest {
    /// Per-wallet USDC balance target in 6 decimals (e.g., "10000000000" for
    /// 10,000 USDC). Wallets already at or above the target are skipped.
    /// Defaults to 10,000 USDC when omitted.
    pub usdc_target: Option<String>,
}

/// Update a beacon using ECDSA signature from the beaconator wallet
///
/// This endpoint signs the measurement with the beaconator wallet and submits
/// it to a beacon that uses an ECDSAVerifierAdapter for verification.
///
/// The `measurement` field accepts either:
/// - A single uint256 string: `"measurement": "1000000000000000000"` (standalone beacons)
/// - An array of uint256 strings: `"measurement": ["47941000000000000", ...]` (group beacons)
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct UpdateBeaconWithEcdsaRequest {
    /// Ethereum address of the beacon contract (with or without 0x prefix)
    pub beacon_address: String,
    /// Measurement value(s) as uint256 decimal string(s).
    /// A single string is treated as a one-element array for backwards compatibility.
    #[serde(deserialize_with = "deserialize_measurement")]
    #[schemars(with = "MeasurementInput")]
    pub measurement: Vec<String>,
    /// Heartbeat request (default false). On a v1 beacon it publishes only when the beacon is
    /// 900 s old or more, and is skipped otherwise. Send the latest measurement, so an
    /// identity beacon keeps its index. On an old beacon it is a normal update.
    #[serde(default)]
    pub heartbeat: bool,
}

/// Schema type for the measurement field: accepts a single string or an array of strings.
#[derive(Deserialize, JsonSchema)]
#[serde(untagged)]
enum MeasurementInput {
    Single(String),
    Multiple(Vec<String>),
}

/// Deserialize measurement as either a single string or a vec of strings.
fn deserialize_measurement<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    match MeasurementInput::deserialize(deserializer)? {
        MeasurementInput::Single(s) => Ok(vec![s]),
        MeasurementInput::Multiple(v) => Ok(v),
    }
}

/// Create a modular beacon using a named recipe
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct CreateModularBeaconRequest {
    /// Recipe slug (e.g., "lbcgbm", "dgbm", "dominance")
    pub recipe: String,
    /// Component-specific parameters (recipe determines which fields are required)
    pub params: ModularBeaconParams,
}

/// Parameters for modular beacon creation. All fields are optional - the recipe determines which are required.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ModularBeaconParams {
    // -- Preprocessor params --
    /// Measurement scale for preprocessor (WAD-scaled)
    #[schemars(with = "Option<String>")]
    pub measurement_scale: Option<u128>,
    /// Threshold value for Threshold/TernaryToBinary preprocessors (WAD-scaled)
    #[schemars(with = "Option<String>")]
    pub threshold: Option<u128>,

    // -- CGBM base function params --
    /// Base sigma for CGBM/DGBM
    #[schemars(with = "Option<String>")]
    pub sigma_base: Option<u128>,
    /// Scaling factor for CGBM/DGBM
    #[schemars(with = "Option<String>")]
    pub scaling_factor: Option<u128>,
    /// Alpha parameter for CGBM power law exponent
    #[schemars(with = "Option<String>")]
    pub alpha: Option<u128>,
    /// Decay parameter (EMA decay factor, WAD-scaled)
    #[schemars(with = "Option<String>")]
    pub decay: Option<u128>,
    /// Initial sigma ratio for CGBM
    #[schemars(with = "Option<String>")]
    pub initial_sigma_ratio: Option<u128>,
    /// Whether to use variance scaling in CGBM
    pub variance_scaling: Option<bool>,

    // -- DGBM-specific params --
    /// Initial positive rate for DGBM (WAD-scaled)
    #[schemars(with = "Option<String>")]
    pub initial_positive_rate: Option<u128>,

    // -- Bounded transform params --
    /// Minimum index for Bounded transform
    #[schemars(with = "Option<String>")]
    pub min_index: Option<u128>,
    /// Maximum index for Bounded transform
    #[schemars(with = "Option<String>")]
    pub max_index: Option<u128>,
    /// Steepness for Bounded/Softmax transform sigmoid
    #[schemars(with = "Option<String>")]
    pub steepness: Option<u128>,

    // -- Beacon params --
    /// Initial beacon index value
    #[schemars(with = "Option<String>")]
    pub initial_index: Option<u128>,

    // -- Composite params --
    /// Addresses of reference beacons for composite (hex with 0x prefix)
    pub reference_beacons: Option<Vec<String>>,
    /// Weights for WeightedSum composer (WAD-scaled)
    #[schemars(with = "Option<Vec<String>>")]
    pub weights: Option<Vec<u128>>,

    // -- Group params --
    /// Number of classes for group functions
    #[schemars(with = "Option<String>")]
    pub num_classes: Option<u128>,
    /// Class probabilities for allocation group functions (WAD-scaled)
    #[schemars(with = "Option<Vec<String>>")]
    pub class_probs: Option<Vec<u128>>,
    /// Initial indices for group manager members
    #[schemars(with = "Option<Vec<String>>")]
    pub initial_indices: Option<Vec<u128>>,
    /// Initial z-space indices for group manager members
    #[schemars(with = "Option<Vec<String>>")]
    pub initial_z_space_indices: Option<Vec<i128>>,
    /// Initial EMA values for Dominance group function
    #[schemars(with = "Option<Vec<String>>")]
    pub initial_ema: Option<Vec<u128>>,
    /// Fast decay for RelativeDominance (WAD-scaled)
    #[schemars(with = "Option<String>")]
    pub decay_fast: Option<u128>,
    /// Slow decay for RelativeDominance (WAD-scaled)
    #[schemars(with = "Option<String>")]
    pub decay_slow: Option<u128>,
    /// Initial fast EMA for RelativeDominance
    #[schemars(with = "Option<Vec<String>>")]
    pub initial_m_fast: Option<Vec<u128>>,
    /// Initial slow EMA for RelativeDominance
    #[schemars(with = "Option<Vec<String>>")]
    pub initial_m_slow: Option<Vec<u128>>,
}

/// Create a v1 identity beacon (beacons@f762da1): verifier, beacon, `bind`, first update
/// (nonce 1) and registration.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct CreateV1IdentityBeaconRequest {
    /// Initial index, Q96 (2^96 = 1.0), as a uint256 decimal string. The first update
    /// publishes this value, so the verifier's `lastNonce` is 1 when the call returns.
    pub initial_index: String,
}

/// Deploy a v1 perp (perpcity-contracts v1.0.0) for a v1 beacon.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeployV1PerpForBeaconRequest {
    /// v1 beacon address. It must be fresh: younger than `latency` minus 120 s.
    pub beacon_address: String,
    /// Initial owner of the perp.
    pub owner: String,
    /// Delayed market authority (withdrawal limits, controller rotation). Plan D5: the Safe.
    pub governor: String,
    /// EMA window in seconds (uint24, non-zero).
    pub ema_window: u32,
    /// Maximum beacon age in seconds (uint32). At least 2820 (plan D1).
    pub latency: u32,
    /// Optional 32-byte salt (hex). Derived from the request fields when omitted.
    pub salt: Option<String>,
    /// Instant-withdrawal bucket size, USDC 6 decimals, uint128 decimal string. "0" queues
    /// every payout.
    pub withdrawal_capacity: String,
    /// Bucket refill per second, USDC 6 decimals, uint128 decimal string.
    pub withdrawal_refill_per_second: String,
    /// Challenge window in seconds (uint48, non-zero).
    pub withdrawal_challenge_window: u64,
    /// Optional MarginRatios module (the leverage tier). Omit for the default
    /// `V1_MARGIN_RATIOS_MODULE_ADDRESS`. Any other value must be in
    /// `V1_MARGIN_RATIOS_ALLOWED`. Not together with `leverage`.
    #[serde(default)]
    pub margin_ratios_module: Option<String>,
    /// Optional leverage tier by taker leverage ("10x", "5x", "3x", "2x"): picks the one
    /// default-or-allowed MarginRatios module whose live taker init ratio gives it. See
    /// `GET /v1_modules`. Not together with `margin_ratios_module`.
    #[serde(default)]
    pub leverage: Option<String>,
    /// Optional Fees module (the fee tier). Omit for the default `V1_FEES_MODULE_ADDRESS`.
    /// Any other value must be in `V1_FEES_ALLOWED`.
    #[serde(default)]
    pub fees_module: Option<String>,
    /// Optional PriceImpact module (the price window, `priceImpactBound`). Omit for the
    /// default `V1_PRICE_IMPACT_MODULE_ADDRESS`. Any other value must be in
    /// `V1_PRICE_IMPACT_ALLOWED`. The resulting set must keep the liquidation rule.
    #[serde(default)]
    pub price_impact_module: Option<String>,
}
