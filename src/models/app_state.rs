use alloy::{
    primitives::{Address, Bytes},
    signers::local::PrivateKeySigner,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::ReadOnlyProvider;
use crate::services::beacon::BeaconTypeRegistry;
use crate::services::beacon::ComponentFactoryRegistry;
use crate::services::beacon::RecipeRegistry;
use crate::services::touch::TouchDispatcher;
use crate::services::wallet::{PoolSigner, WalletManager};

/// API endpoint information for documentation
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct EndpointInfo {
    pub method: String,
    pub path: String,
    pub description: String,
    pub requires_auth: bool,
    pub status: EndpointStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub enum EndpointStatus {
    Working,
    NotImplemented,
    Deprecated,
}

/// Central registry of all API endpoints
pub struct ApiEndpoints;

impl ApiEndpoints {
    pub fn get_all() -> Vec<EndpointInfo> {
        vec![
            EndpointInfo {
                method: "GET".to_string(),
                path: "/".to_string(),
                description: "Welcome page with API documentation".to_string(),
                requires_auth: false,
                status: EndpointStatus::Working,
            },
            EndpointInfo {
                method: "POST".to_string(),
                path: "/create_beacon".to_string(),
                description: "Create a beacon by type slug (unified endpoint)".to_string(),
                requires_auth: true,
                status: EndpointStatus::Working,
            },
            EndpointInfo {
                method: "POST".to_string(),
                path: "/create_beacon_with_ecdsa".to_string(),
                description: "Create an IdentityBeacon with auto-deployed ECDSA verifier".to_string(),
                requires_auth: true,
                status: EndpointStatus::Working,
            },
            EndpointInfo {
                method: "POST".to_string(),
                path: "/register_beacon".to_string(),
                description: "Register an existing beacon with a registry".to_string(),
                requires_auth: true,
                status: EndpointStatus::Working,
            },
            EndpointInfo {
                method: "POST".to_string(),
                path: "/deploy_perp_for_beacon".to_string(),
                description: "Deploy a perpetual for a specific beacon".to_string(),
                requires_auth: true,
                status: EndpointStatus::Working,
            },
            EndpointInfo {
                method: "POST".to_string(),
                path: "/create_v1_identity_beacon".to_string(),
                description: "Create, bind and warm up a v1 identity beacon".to_string(),
                requires_auth: true,
                status: EndpointStatus::Working,
            },
            EndpointInfo {
                method: "POST".to_string(),
                path: "/deploy_v1_perp_for_beacon".to_string(),
                description: "Deploy a v1 perp for a fresh v1 beacon".to_string(),
                requires_auth: true,
                status: EndpointStatus::Working,
            },
            EndpointInfo {
                method: "POST".to_string(),
                path: "/v1_swap_modules".to_string(),
                description: "Swap a v1 perp's Fees and/or MarginRatios module through its Safe"
                    .to_string(),
                requires_auth: true,
                status: EndpointStatus::Working,
            },
            EndpointInfo {
                method: "POST".to_string(),
                path: "/deposit_liquidity_for_perp".to_string(),
                description: "Deposit liquidity for a specific perpetual (min: 10 USDC due to wide tick range)".to_string(),
                requires_auth: true,
                status: EndpointStatus::Working,
            },
            EndpointInfo {
                method: "POST".to_string(),
                path: "/update_beacon".to_string(),
                description: "Update beacon data (supports both ownable and verifiable beacons)".to_string(),
                requires_auth: true,
                status: EndpointStatus::Working,
            },
            EndpointInfo {
                method: "POST".to_string(),
                path: "/batch_update_beacon".to_string(),
                description: "Batch update multiple beacons with zero-knowledge proofs".to_string(),
                requires_auth: true,
                status: EndpointStatus::Working,
            },
            EndpointInfo {
                method: "POST".to_string(),
                path: "/fund_guest_wallet".to_string(),
                description: "Fund a guest wallet with specified USDC + ETH amounts (with limits)"
                    .to_string(),
                requires_auth: true,
                status: EndpointStatus::Working,
            },
            EndpointInfo {
                method: "GET".to_string(),
                path: "/beacon_types".to_string(),
                description: "List all registered beacon types (admin)".to_string(),
                requires_auth: true,
                status: EndpointStatus::Working,
            },
            EndpointInfo {
                method: "GET".to_string(),
                path: "/beacon_type/<slug>".to_string(),
                description: "Get a beacon type by slug (admin)".to_string(),
                requires_auth: true,
                status: EndpointStatus::Working,
            },
            EndpointInfo {
                method: "POST".to_string(),
                path: "/beacon_types".to_string(),
                description: "Register a new beacon type (admin)".to_string(),
                requires_auth: true,
                status: EndpointStatus::Working,
            },
            EndpointInfo {
                method: "PUT".to_string(),
                path: "/beacon_type/<slug>".to_string(),
                description: "Update a beacon type (admin)".to_string(),
                requires_auth: true,
                status: EndpointStatus::Working,
            },
            EndpointInfo {
                method: "DELETE".to_string(),
                path: "/beacon_type/<slug>".to_string(),
                description: "Delete a beacon type (admin)".to_string(),
                requires_auth: true,
                status: EndpointStatus::Working,
            },
            EndpointInfo {
                method: "POST".to_string(),
                path: "/update_beacon_with_ecdsa_adapter".to_string(),
                description: "Update a beacon using ECDSA signature from the beaconator wallet"
                    .to_string(),
                requires_auth: true,
                status: EndpointStatus::Working,
            },
        ]
    }

    pub fn get_summary() -> ApiSummary {
        let endpoints = Self::get_all();
        let total = endpoints.len();
        let working = endpoints
            .iter()
            .filter(|e| matches!(e.status, EndpointStatus::Working))
            .count();
        let not_implemented = endpoints
            .iter()
            .filter(|e| matches!(e.status, EndpointStatus::NotImplemented))
            .count();
        let deprecated = endpoints
            .iter()
            .filter(|e| matches!(e.status, EndpointStatus::Deprecated))
            .count();

        ApiSummary {
            total_endpoints: total,
            working_endpoints: working,
            not_implemented,
            deprecated,
            endpoints,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ApiSummary {
    pub total_endpoints: usize,
    pub working_endpoints: usize,
    pub not_implemented: usize,
    pub deprecated: usize,
    pub endpoints: Vec<EndpointInfo>,
}

#[derive(Clone)]
pub struct AppState {
    pub provider: ProviderConfig,
    pub wallets: WalletConfig,
    pub contracts: ContractAddresses,
    pub auth: AuthConfig,
    pub registries: Registries,
    /// Dispatches beacon addresses to the background touch worker after a
    /// confirmed ECDSA update (no-op when the feature is disabled).
    pub touch: TouchDispatcher,
}

#[derive(Clone)]
pub struct ProviderConfig {
    pub read_provider: Arc<ReadOnlyProvider>,
    pub rpc_url: String,
    pub chain_id: u64,
}

/// The key that signs one beacon's update digests, chosen by the `SIGNER`
/// address its verifier names (see [`WalletConfig::measurement_signer_for`]).
pub enum MeasurementSigner<'a> {
    /// The local `PRIVATE_KEY` signer.
    PrivateKey(&'a PrivateKeySigner),
    /// The `V1_SIGNER_KMS_KEY_ID` signer.
    V1Kms(&'a PoolSigner),
}

impl MeasurementSigner<'_> {
    pub fn address(&self) -> Address {
        match self {
            MeasurementSigner::PrivateKey(s) => s.address(),
            MeasurementSigner::V1Kms(s) => s.address(),
        }
    }

    /// The config name of this signer, for logs and errors.
    pub fn label(&self) -> &'static str {
        match self {
            MeasurementSigner::PrivateKey(_) => "PRIVATE_KEY",
            MeasurementSigner::V1Kms(_) => "V1_SIGNER_KMS_KEY_ID",
        }
    }

    pub async fn sign_hash(
        &self,
        hash: &alloy::primitives::B256,
    ) -> Result<alloy::primitives::Signature, alloy::signers::Error> {
        use alloy::signers::Signer;
        match self {
            MeasurementSigner::PrivateKey(s) => s.sign_hash(hash).await,
            MeasurementSigner::V1Kms(s) => s.sign_hash(hash).await,
        }
    }
}

#[derive(Clone)]
pub struct WalletConfig {
    pub manager: Arc<WalletManager>,
    /// Address of the PRIVATE_KEY measurement signer. This wallet only signs EIP-712
    /// digests — it never holds or sends funds. All on-chain sends (gas + guest
    /// funding transfers) go through the KMS-capable pool wallets instead.
    pub signer_address: Address,
    /// Signer from PRIVATE_KEY - used for ECDSA beacon signatures.
    /// This wallet's address must match the designated signer configured
    /// in each ECDSA beacon's verifier adapter.
    pub signer: PrivateKeySigner,
    /// The measurement signer for v1 beacons, from `V1_SIGNER_KMS_KEY_ID`: an
    /// AWS KMS key whose private half never leaves KMS. When set, every v1
    /// verifier this service creates names it as `SIGNER`. When `None`, v1
    /// verifiers name the `PRIVATE_KEY` signer, as legacy verifiers do.
    pub v1_signer: Option<PoolSigner>,
    pub usdc_transfer_limit: u128,
    pub eth_transfer_limit: u128,
    /// Per-request USDC cap for the mainnet bonus route (`/fund_bonus_wallet`).
    /// Tighter than `usdc_transfer_limit` because it bounds real-money payouts.
    pub usdc_bonus_limit: u128,
    /// Per-request USDC cap for the refund route (`/fund_refund_wallet`).
    /// Separate from `usdc_bonus_limit` so refunds above the bonus cap do not
    /// widen what an invite code can pay out.
    pub usdc_refund_limit: u128,
    /// ETH (wei) a pool wallet must retain AFTER a guest-funding transfer.
    /// Protects beacon-update gas from faucet drain: `fund_guest_wallet`
    /// skips wallets the transfer would drop below this. Keep it ABOVE the
    /// BeaconatorWalletGasLow alarm threshold (0.01 ETH) so the faucet
    /// throttles before the on-call gets paged.
    pub faucet_reserve_eth_wei: u128,
}

impl WalletConfig {
    /// The address a newly created v1 verifier names as its `SIGNER`: the KMS
    /// v1 signer when one is configured, else the `PRIVATE_KEY` signer. A
    /// verifier's `SIGNER` cannot be changed after creation.
    pub fn v1_signer_address(&self) -> Address {
        match &self.v1_signer {
            Some(s) => s.address(),
            None => self.signer.address(),
        }
    }

    /// The configured signer whose address is `designated`, the `SIGNER` a
    /// beacon's verifier names. `None` when this service holds no such key.
    ///
    /// Selection is by address, not by beacon kind, so a beacon is always
    /// signed by the key its own verifier trusts: legacy beacons and v1
    /// beacons created before the KMS signer was configured keep the
    /// `PRIVATE_KEY` signer, and v1 beacons created after it use the KMS key.
    pub fn measurement_signer_for(&self, designated: Address) -> Option<MeasurementSigner<'_>> {
        if self.signer.address() == designated {
            return Some(MeasurementSigner::PrivateKey(&self.signer));
        }
        match &self.v1_signer {
            Some(s) if s.address() == designated => Some(MeasurementSigner::V1Kms(s)),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub struct ContractAddresses {
    pub perpcity_registry: Address,
    pub perp_factory: Address,
    /// Earlier PerpFactory deployments whose perps are still live (env
    /// `LEGACY_PERP_FACTORY_ADDRESSES`, comma-separated). New perps land on
    /// `perp_factory`; the `perps()` membership gates accept either.
    pub legacy_perp_factories: Vec<Address>,
    pub usdc: Address,
    pub ecdsa_verifier_factory: Address,
    pub multicall3: Option<Address>,
    pub identity_beacon_bytecode: Bytes,
    pub safe: Option<SafeConfig>,
    pub fees_module: Address,
    pub funding_module: Address,
    pub margin_ratios_module: Address,
    pub price_impact_module: Address,
    pub pricing_module: Address,
    pub protocol_fee_manager: Option<Address>,
    pub module_registry: Option<Address>,
    /// perpcity-contracts v1.0.0 + beacons f762da1 deployment. `None` when the `V1_*`
    /// env vars are not set; the v1 routes then refuse with a clear error.
    pub v1: Option<V1Contracts>,
}

impl ContractAddresses {
    /// True when `factory` is the configured v1 PerpFactory.
    pub fn is_v1_factory(&self, factory: Address) -> bool {
        self.v1
            .as_ref()
            .is_some_and(|v1| v1.perp_factory == factory)
    }
}

/// Addresses of the v1 deployment (perpcity-deployments README, "v1.0.0" tables). The old
/// kind keeps its own addresses above: old perps run until their outside OI is 0.
#[derive(Clone, Debug)]
pub struct V1Contracts {
    pub perp_factory: Address,
    pub ecdsa_verifier_factory: Address,
    pub identity_beacon_factory: Address,
    pub fees_module: Address,
    pub funding_module: Address,
    pub margin_ratios_module: Address,
    pub price_impact_module: Address,
    pub pricing_module: Address,
    /// Other MarginRatios modules a v1 perp may name at creation (env
    /// `V1_MARGIN_RATIOS_ALLOWED`, comma-separated), for markets with a different leverage
    /// tier. `margin_ratios_module` is always allowed. Anything else is refused, so a typo
    /// cannot create a market with the wrong leverage.
    pub margin_ratios_allowed: Vec<Address>,
    /// Other Fees modules a v1 perp may name at creation (env `V1_FEES_ALLOWED`,
    /// comma-separated), for markets with a different fee tier. `fees_module` is always
    /// allowed.
    pub fees_allowed: Vec<Address>,
    /// Other PriceImpact modules a v1 perp may name at creation or be swapped to (env
    /// `V1_PRICE_IMPACT_ALLOWED`, comma-separated), for markets with a different price
    /// window (`priceImpactBound`). `price_impact_module` is always allowed.
    pub price_impact_allowed: Vec<Address>,
    /// Safety buffer of the liquidation rule, in basis points (env
    /// `V1_LIQUIDATION_BUFFER_BPS`, default 150 = 1.5%, 0 allowed): a create or a module swap
    /// needs taker liq ratio >= δ + (maxSwapFee + 1%) × (1 + δ) + liqFee + buffer.
    pub liquidation_buffer_bps: u32,
}

#[derive(Clone)]
pub struct SafeConfig {
    pub address: Address,
    pub tx_service_url: Option<String>,
    /// Bearer token for the Safe Transaction Service (SAFE_API_KEY).
    pub api_key: Option<String>,
}

#[derive(Clone)]
pub struct AuthConfig {
    pub access_token: String,
    pub admin_token: String,
}

#[derive(Clone)]
pub struct Registries {
    pub beacon_types: Arc<BeaconTypeRegistry>,
    pub component_factories: Arc<ComponentFactoryRegistry>,
    pub recipes: Arc<RecipeRegistry>,
}
