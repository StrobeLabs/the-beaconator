use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Standard API response wrapper
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ApiResponse<T> {
    /// Whether the request succeeded
    pub success: bool,
    /// Response data (null if request failed)
    pub data: Option<T>,
    /// Human-readable message about the result
    pub message: String,
}

/// Response for `/update_beacon_with_ecdsa_adapter`.
///
/// Same shape as `ApiResponse<String>` plus two flags. `success` means the
/// request completed; `confirmed` means an update transaction was mined
/// successfully. `confirmed: false` with a transaction hash in `data` means
/// sent-but-unconfirmed (the hash can be polled); `confirmed: false` with
/// `skipped: true` means no transaction exists at all. The Python updater
/// parses the "Transaction hash: 0x..." text, so that format must be preserved.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct EcdsaUpdateResponse {
    /// Whether the request succeeded (the transaction was sent)
    pub success: bool,
    /// "Transaction hash: 0x..." (null if request failed)
    pub data: Option<String>,
    /// Human-readable message about the result
    pub message: String,
    /// true = an update transaction was mined and succeeded. false = no
    /// confirmed transaction: either sent-but-unconfirmed at timeout (`data`
    /// carries the hash to poll) or skipped (no tx at all — see `skipped`)
    pub confirmed: bool,
    /// true = no transaction was sent: the on-chain value already equals the
    /// requested measurement and the last publish is inside the dedupe
    /// heartbeat window. `data` is null and `confirmed` is false in that case.
    #[serde(default)]
    pub skipped: bool,
}

/// Result of updating a single beacon
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BeaconUpdateResult {
    /// Address of the beacon that was updated
    pub beacon_address: String,
    /// Whether the update succeeded
    pub success: bool,
    /// Transaction hash (if successful)
    pub transaction_hash: Option<String>,
    /// Error message (if failed)
    pub error: Option<String>,
}

/// Response from batch beacon update operation
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BatchUpdateBeaconResponse {
    /// Individual results for each beacon
    pub results: Vec<BeaconUpdateResult>,
    /// Total number of updates requested
    pub total_requested: usize,
    /// Number of successful updates
    pub successful_updates: usize,
    /// Number of failed updates
    pub failed_updates: usize,
}

/// Response from deploying a perpetual market contract via PerpFactory.createPerp.
/// perpcity-contracts@v0.1.0: each market is its own `Perp` contract with its own pool.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeployPerpForBeaconResponse {
    /// Address of the per-market Perp contract (use this for subsequent open / adjust calls).
    pub perp_address: String,
    /// 32-byte Uniswap V4 PoolId for this market (hex string with 0x prefix).
    pub pool_id: String,
    /// Address of the PerpFactory contract used to deploy.
    pub perp_factory_address: String,
    /// Beacon's initial index value at the moment of deployment.
    pub initial_index: String,
    /// EMA window in seconds.
    pub ema_window: u32,
    /// sqrt(price) in Q96 fixed-point format at deployment.
    pub sqrt_price_x96: String,
    /// Initial AMM tick.
    pub tick: i32,
    /// 32-byte salt actually used in PerpFactory.createPerp. When the request omits `salt`,
    /// the server derives one deterministically from the request fields (beacon, owner, name,
    /// symbol, token_uri, ema_window) so retries with the same payload are idempotent. Return
    /// it so clients can persist + re-use it on explicit retries.
    pub salt: String,
    /// Transaction hash for the createPerp transaction.
    pub transaction_hash: String,
}

/// Response from batch perpetual deployment
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BatchDeployPerpsForBeaconsResponse {
    /// Number of successfully deployed markets.
    pub deployed_count: u32,
    /// List of per-market Perp contract addresses (hex strings with 0x prefix).
    pub perp_addresses: Vec<String>,
    /// Number of failed deployments.
    pub failed_count: u32,
    /// Error messages for failed deployments.
    pub errors: Vec<String>,
}

/// Response from creating a beacon via the unified endpoint
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct CreateBeaconResponse {
    /// Address of the created beacon
    pub beacon_address: String,
    /// Beacon type slug used
    pub beacon_type: String,
    /// Factory address used for creation
    pub factory_address: String,
    /// Whether the beacon was registered with a registry
    pub registered: bool,
    /// Safe multisig tx hash if registration was proposed (not yet executed)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safe_proposal_hash: Option<String>,
}

/// Response from batch beacon creation
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BatchCreateBeaconResponse {
    /// Beacon type slug used
    pub beacon_type: String,
    /// Number of successfully created beacons
    pub created_count: u32,
    /// List of beacon addresses (hex strings with 0x prefix)
    pub beacon_addresses: Vec<String>,
    /// Number of failed creations
    pub failed_count: u32,
    /// Error messages for failed creations
    pub errors: Vec<String>,
}

/// Response from creating a beacon with ECDSA verifier deployment
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct CreateBeaconWithEcdsaResponse {
    /// Address of the created beacon
    pub beacon_address: String,
    /// Address of the deployed ECDSA verifier adapter
    pub verifier_address: String,
    /// Beacon type slug used
    pub beacon_type: String,
    /// Whether the beacon was registered with a registry
    pub registered: bool,
    /// Safe multisig tx hash if registration was proposed (not yet executed)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safe_proposal_hash: Option<String>,
}

/// Response listing beacon types
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BeaconTypeListResponse {
    /// Registered beacon type configurations
    pub beacon_types: Vec<crate::models::beacon_type::BeaconTypeConfig>,
}

/// Response from depositing liquidity to a perpetual
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DepositLiquidityForPerpResponse {
    /// Maker position ID from MakerPositionOpened event
    pub maker_position_id: String,
    /// USDC approval transaction hash
    pub approval_transaction_hash: String,
    /// Liquidity deposit transaction hash
    pub deposit_transaction_hash: String,
}

/// Response from batch liquidity deposit operation
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct BatchDepositLiquidityForPerpsResponse {
    /// Number of successful deposits
    pub deposited_count: u32,
    /// List of maker position IDs
    pub maker_position_ids: Vec<String>,
    /// Number of failed deposits
    pub failed_count: u32,
    /// Error messages for failed deposits
    pub errors: Vec<String>,
}

/// Addresses of components created during modular beacon creation
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct BeaconComponentAddresses {
    /// Preprocessor contract address (for standalone beacons)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preprocessor: Option<String>,
    /// Base function contract address (for standalone beacons)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_fn: Option<String>,
    /// Transform contract address (for standalone beacons)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transform: Option<String>,
    /// Composer contract address (for composite beacons)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub composer: Option<String>,
    /// Group function contract address (for group beacons)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_fn: Option<String>,
    /// Group transform contract address (for group beacons)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_transform: Option<String>,
}

/// Response from modular beacon creation
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct CreateModularBeaconResponse {
    /// Address of the created beacon
    pub beacon_address: String,
    /// Address of the deployed verifier (if applicable)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verifier_address: Option<String>,
    /// Recipe slug used for creation
    pub recipe: String,
    /// Addresses of all intermediate components created
    pub components: BeaconComponentAddresses,
    /// Whether the beacon was registered with a registry
    pub registered: bool,
    /// Safe multisig tx hash if registration was proposed
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safe_proposal_hash: Option<String>,
}

/// Response from `/create_v1_identity_beacon`.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct CreateV1IdentityBeaconResponse {
    pub beacon_address: String,
    pub verifier_address: String,
    /// `verifier.bind(beacon)` transaction.
    pub bind_transaction_hash: String,
    /// First update (nonce 1). `None` when it failed; the beacon then needs a manual update.
    pub warm_up_transaction_hash: Option<String>,
    /// True when the first update is confirmed on chain.
    pub warmed_up: bool,
    /// Whether the beacon is registered with the beacon registry.
    pub registered: bool,
    /// Safe multisig tx hash if registration was proposed (not yet executed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safe_proposal_hash: Option<String>,
}

/// Response from `/deploy_v1_perp_for_beacon`.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeployV1PerpForBeaconResponse {
    pub perp_address: String,
    pub pool_id: String,
    pub perp_factory_address: String,
    pub initial_index: String,
    pub ema_window: u32,
    pub latency: u32,
    pub sqrt_price_x96: String,
    pub tick: i32,
    pub salt: String,
    pub transaction_hash: String,
    /// The MarginRatios module the perp was created with.
    pub margin_ratios_module: String,
    /// The Fees module the perp was created with.
    pub fees_module: String,
    /// The PriceImpact module the perp was created with.
    pub price_impact_module: String,
}

/// A MarginRatios module a v1 perp may be created with. Ratios are scaled by 1e6.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct V1MarginRatiosTier {
    pub module: String,
    /// True for `V1_MARGIN_RATIOS_MODULE_ADDRESS`, used when a request names no tier.
    pub default: bool,
    /// Taker leverage from the live taker init ratio, e.g. "5x". Pass it as `leverage`.
    pub leverage: Option<String>,
    pub owner: Option<String>,
    pub taker_init: Option<u32>,
    pub taker_liq: Option<u32>,
    pub taker_backstop: Option<u32>,
    pub maker_init: Option<u32>,
    pub maker_liq: Option<u32>,
    pub maker_backstop: Option<u32>,
    /// Set when the module could not be read; the other fields are then empty.
    pub error: Option<String>,
}

/// A Fees module a v1 perp may be created with. Fees are scaled by 1e6 (2500 = 0.25%).
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct V1FeesTier {
    pub module: String,
    /// True for `V1_FEES_MODULE_ADDRESS`, used when a request names no fees module.
    pub default: bool,
    pub owner: Option<String>,
    pub creator_fee: Option<u32>,
    pub insurance_fee: Option<u32>,
    pub liquidation_fee: Option<u32>,
    pub lp_start_fee: Option<u32>,
    pub lp_target_fee: Option<u32>,
    /// Volatility add-on scaler; 0 = no add-on.
    pub lp_volatility_scaler: Option<u32>,
    /// Cap on the LP fee with the volatility add-on, as a multiple of the base fee
    /// (1e6 = 1x = no add-on; 2000000 = up to 2x).
    pub lp_max_fee_multiplier: Option<u32>,
    /// True when the LP fee does not decay with liquidity (startFee == targetFee). The
    /// volatility add-on can still raise it up to `lp_max_fee_multiplier`.
    pub flat_lp_fee: Option<bool>,
    /// `maxSwapFee()`: creator + insurance + the largest LP fee, without the protocol fee.
    pub max_swap_fee: Option<u64>,
    pub error: Option<String>,
}

/// A PriceImpact module (price window) a v1 perp may be created with or swapped to.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct V1PriceImpactTier {
    pub module: String,
    /// True for `V1_PRICE_IMPACT_MODULE_ADDRESS`, used when a request names none.
    pub default: bool,
    pub owner: Option<String>,
    /// `priceImpactBound()`, WAD-scaled decimal string (20000000000000000 = 2%).
    pub price_impact_bound: Option<String>,
    /// The same bound on the 1e6 scale of the other tiers (20000 = 2%), rounded.
    pub price_impact_bound_e6: Option<u64>,
    pub error: Option<String>,
}

/// Response from `GET /v1_modules`: the module tiers `/deploy_v1_perp_for_beacon` accepts.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct V1ModulesResponse {
    pub margin_ratios: Vec<V1MarginRatiosTier>,
    pub fees: Vec<V1FeesTier>,
    pub price_impact: Vec<V1PriceImpactTier>,
}
