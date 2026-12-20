//! Retirement of v1 perps: the Safe removes the market's beacon from the registry.
//! Funding is stopped by an operator, outside this flow. Proposals never imply execution.
use crate::{
    guards::ApiToken,
    models::{ApiResponse, AppState, SafeConfig},
    routes::IBeaconRegistry,
    services::{
        perp::perp_factory_of,
        safe::{SafeCall, SafeOperation, SafeTransactionService},
    },
};
use alloy::{
    eips::BlockId,
    primitives::{Address, B256, Bytes, U256, address},
    providers::Provider,
    sol,
    sol_types::SolCall,
};
use rocket::{State, http::Status, post, serde::json::Json};
use rocket_okapi::openapi;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

sol! {
    #[sol(rpc)]
    interface RetirementPerp {
        function owner() external view returns (address);
        function modules() external view returns (address beacon, address fees, address funding, address marginRatios, address priceImpact, address pricing);
        function rates() external view returns (int88 fundingPerDay, uint64 longUtilFeePerDay, uint64 shortUtilFeePerDay, uint40 lastTouch, uint256 lastMark);
    }
    #[sol(rpc)]
    interface RetirementOwner {
        function owner() external view returns (address);
        function nonce() external view returns (uint256);
    }
    interface MultiSendCallOnly {
        function multiSend(bytes transactions) external payable;
    }
}

/// Canonical Safe v1.4.1 MultiSendCallOnly, the same address on Arbitrum One and Sepolia.
pub const MULTI_SEND_CALL_ONLY: Address = address!("0x9641d764fc13c8B624c04430C7356C1C7C8102e2");

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RetirementIntent {
    /// Report funding only: an operator stops it, so this never proposes.
    Funding,
    /// Remove the beacon from the registry.
    Beacon,
    /// Everything this service does for a retirement: beacon removal when asked.
    Retire,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RetirementRequest {
    pub perp_address: String,
    pub intent: RetirementIntent,
    #[serde(default)]
    pub propose: bool,
    pub nonce: Option<u64>,
    pub expected_hash: Option<String>,
    /// With `retire`, also remove the beacon from the registry.
    #[serde(default)]
    pub unregister_beacon: bool,
    /// Report chain state only: never ask the Safe Transaction Service for a nonce,
    /// so a polled status page spends none of its request quota. `nonce` and
    /// `proposal_hash` are null unless the caller supplies the nonce itself.
    #[serde(default)]
    pub status_only: bool,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct RetirementResponse {
    pub chain_id: u64,
    pub perp_address: String,
    pub beacon_address: String,
    pub owner: String,
    /// The funding rate reads zero. Informational: an operator stops funding.
    pub funding_stopped: bool,
    pub beacon_registered: bool,
    pub utilization_fees_active: bool,
    pub step: String,
    /// Always "0": v1 setters have no timelock. Kept for existing clients.
    pub executable_at: String,
    pub safe_nonce: u64,
    pub nonce: Option<u64>,
    pub proposal_hash: Option<String>,
    pub safe_url: String,
    pub proposed: bool,
    /// Always false: a proposal is at most one call. Kept for existing clients.
    #[serde(default)]
    pub batched: bool,
    /// The proposal removes the beacon from the registry.
    #[serde(default)]
    pub includes_beacon: bool,
    /// Funding is stopped by an operator, never by these proposals.
    #[serde(default)]
    pub funding_manual: bool,
}

/// The step for an intent, and whether it removes the beacon.
///
/// Funding never gates the beacon: an operator stops it on their own schedule.
pub fn retirement_step(
    intent: &RetirementIntent,
    rate_zero: bool,
    registered: bool,
    unregister_beacon: bool,
) -> (&'static str, bool) {
    match intent {
        RetirementIntent::Funding if rate_zero => ("funding_stopped", false),
        RetirementIntent::Funding => ("funding_manual", false),
        RetirementIntent::Beacon if registered => ("unregister_beacon", true),
        RetirementIntent::Beacon => ("beacon_stopped", false),
        RetirementIntent::Retire if registered && unregister_beacon => ("unregister_beacon", true),
        RetirementIntent::Retire => ("retired", false),
    }
}

/// Pack calls for MultiSendCallOnly: operation, to, value, data length, data.
pub fn multi_send_data(calls: &[(Address, Vec<u8>)]) -> Vec<u8> {
    let mut packed = Vec::new();
    for (to, data) in calls {
        packed.push(SafeOperation::Call as u8);
        packed.extend_from_slice(to.as_slice());
        packed.extend_from_slice(&U256::ZERO.to_be_bytes::<32>());
        packed.extend_from_slice(&U256::from(data.len()).to_be_bytes::<32>());
        packed.extend_from_slice(data);
    }
    MultiSendCallOnly::multiSendCall {
        transactions: packed.into(),
    }
    .abi_encode()
}

async fn owner_of(
    address: Address,
    provider: &impl Provider,
    block_id: BlockId,
) -> Result<Address, Status> {
    RetirementOwner::new(address, provider)
        .owner()
        .call()
        .block(block_id)
        .await
        .map_err(|_| Status::BadGateway)
}

/// Prepare an exact Safe proposal, or submit that same hash after the backend has persisted it.
#[openapi(tag = "Perpetual")]
#[post("/retire_perp", data = "<request>")]
pub async fn retire_perp(
    request: Json<RetirementRequest>,
    _token: ApiToken,
    state: &State<AppState>,
) -> Result<Json<ApiResponse<RetirementResponse>>, Status> {
    let perp: Address = request
        .perp_address
        .parse()
        .map_err(|_| Status::BadRequest)?;
    if perp.is_zero() {
        return Err(Status::BadRequest);
    }
    if request.status_only && request.propose {
        return Err(Status::BadRequest);
    }
    let provider = &state.provider.read_provider;
    let safe = state
        .contracts
        .safe
        .as_ref()
        .ok_or(Status::ServiceUnavailable)?;
    let service = SafeTransactionService::new(
        safe.tx_service_url
            .as_deref()
            .ok_or(Status::ServiceUnavailable)?,
        safe.api_key.as_deref(),
    );
    let prefix = match state.provider.chain_id {
        42161 => "arb1",
        421614 => "arb-sep",
        _ => return Err(Status::ServiceUnavailable),
    };
    let block = provider
        .get_block_by_number(alloy::eips::BlockNumberOrTag::Latest)
        .await
        .map_err(|_| Status::BadGateway)?
        .ok_or(Status::BadGateway)?;
    let block_id = BlockId::from(block.header.number);
    let safe_nonce: u64 = RetirementOwner::new(safe.address, provider)
        .nonce()
        .call()
        .block(block_id)
        .await
        .map_err(|_| Status::BadGateway)?
        .try_into()
        .map_err(|_| Status::Conflict)?;
    // Only perps from the v1 factory are retired here.
    match perp_factory_of(&state.contracts, provider, perp, Some(block_id))
        .await
        .map_err(|_| Status::BadGateway)?
    {
        Some(factory) if state.contracts.is_v1_factory(factory) => {}
        _ => return Err(Status::BadRequest),
    }
    let contract = RetirementPerp::new(perp, provider);
    let owner = contract
        .owner()
        .call()
        .block(block_id)
        .await
        .map_err(|_| Status::BadGateway)?;
    if owner != safe.address {
        return Err(Status::Conflict);
    }
    let modules = contract
        .modules()
        .call()
        .block(block_id)
        .await
        .map_err(|_| Status::BadGateway)?;
    let rates = contract
        .rates()
        .call()
        .block(block_id)
        .await
        .map_err(|_| Status::BadGateway)?;
    let registry = state.contracts.perpcity_registry;
    let registered = IBeaconRegistry::new(registry, provider)
        .isBeaconRegistered(modules.beacon)
        .call()
        .block(block_id)
        .await
        .map_err(|_| Status::BadGateway)?;
    let rate_zero = rates.fundingPerDay.is_zero();
    let (step, unregister) = retirement_step(
        &request.intent,
        rate_zero,
        registered,
        request.unregister_beacon,
    );
    // Only the Safe can remove a beacon, so a registry it does not own is a conflict.
    if unregister && owner_of(registry, provider, block_id).await? != safe.address {
        return Err(Status::Conflict);
    }
    let mut response = RetirementResponse {
        chain_id: state.provider.chain_id,
        perp_address: perp.to_string(),
        beacon_address: modules.beacon.to_string(),
        owner: owner.to_string(),
        funding_stopped: rate_zero,
        beacon_registered: registered,
        utilization_fees_active: rates.longUtilFeePerDay != 0 || rates.shortUtilFeePerDay != 0,
        step: step.into(),
        executable_at: "0".into(),
        safe_nonce,
        nonce: None,
        proposal_hash: None,
        batched: false,
        includes_beacon: unregister,
        safe_url: format!(
            "https://app.safe.global/transactions/queue?safe={prefix}:{}",
            safe.address
        ),
        proposed: false,
        funding_manual: true,
    };
    if !unregister {
        return Ok(retirement_response(response));
    }
    let data = IBeaconRegistry::unregisterBeaconCall {
        beacon: modules.beacon,
    }
    .abi_encode();
    propose(
        state,
        &service,
        safe,
        &request,
        registry,
        data,
        safe_nonce,
        &mut response,
    )
    .await?;
    Ok(retirement_response(response))
}

/// Hash the Safe call; with `propose`, simulate it and submit that exact hash.
#[allow(clippy::too_many_arguments)]
async fn propose(
    state: &AppState,
    service: &SafeTransactionService,
    safe: &SafeConfig,
    request: &RetirementRequest,
    target: Address,
    data: Vec<u8>,
    safe_nonce: u64,
    response: &mut RetirementResponse,
) -> Result<(), Status> {
    let safe_call = SafeCall {
        to: target,
        data: &data,
        operation: SafeOperation::Call,
    };
    // The Safe service is consulted only to allocate a nonce for a new proposal.
    let nonce = match request.nonce {
        Some(n) => n,
        None if request.status_only => return Ok(()),
        None => service
            .get_nonce(safe.address)
            .await
            .map_err(|_| Status::BadGateway)?,
    };
    if nonce < safe_nonce {
        return Err(Status::Conflict);
    }
    let hash = SafeTransactionService::encode_safe_tx_hash(
        safe.address,
        state.provider.chain_id,
        safe_call,
        nonce,
    );
    response.nonce = Some(nonce);
    response.proposal_hash = Some(format!("{hash:#x}"));
    if !request.propose {
        return Ok(());
    }
    if request
        .expected_hash
        .as_ref()
        .and_then(|s| s.parse::<B256>().ok())
        != Some(hash)
        || request.nonce.is_none()
    {
        return Err(Status::Conflict);
    }
    // Strict simulation before any proposal.
    state
        .provider
        .read_provider
        .estimate_gas(
            alloy::rpc::types::TransactionRequest::default()
                .from(safe.address)
                .to(target)
                .input(Bytes::from(data.clone()).into()),
        )
        .await
        .map_err(|_| Status::Conflict)?;
    if !service
        .proposal_exists(hash)
        .await
        .map_err(|_| Status::BadGateway)?
    {
        service
            .propose_transaction(
                safe.address,
                state.provider.chain_id,
                safe_call,
                nonce,
                &state.wallets.signer,
            )
            .await
            .map_err(|_| Status::BadGateway)?;
    }
    response.proposed = true;
    Ok(())
}

fn retirement_response(response: RetirementResponse) -> Json<ApiResponse<RetirementResponse>> {
    Json(ApiResponse {
        success: true,
        message: if response.proposed {
            "Safe proposal submitted; execution remains pending"
        } else {
            "Retirement state verified"
        }
        .into(),
        data: Some(response),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Each packed call is operation, to, value, length and data, in that order.
    #[test]
    fn unit_tests_multi_send_packs_each_call() {
        let to = Address::repeat_byte(0x11);
        let encoded = multi_send_data(&[(to, vec![0xaa, 0xbb]), (to, Vec::new())]);
        let decoded = MultiSendCallOnly::multiSendCall::abi_decode(&encoded).unwrap();
        let packed = decoded.transactions.to_vec();
        assert_eq!(packed.len(), 2 * 85 + 2);
        assert_eq!(packed[0], 0);
        assert_eq!(&packed[1..21], to.as_slice());
        assert_eq!(U256::from_be_slice(&packed[53..85]), U256::from(2));
        assert_eq!(&packed[85..87], &[0xaa, 0xbb]);
        assert_eq!(packed[87], 0);
    }

    /// Funding is only reported; the beacon goes whatever the rate, and only when asked.
    #[test]
    fn unit_tests_retirement_step_never_waits_on_funding() {
        use RetirementIntent::*;
        assert_eq!(
            retirement_step(&Funding, false, true, true),
            ("funding_manual", false)
        );
        assert_eq!(
            retirement_step(&Funding, true, true, true),
            ("funding_stopped", false)
        );
        assert_eq!(
            retirement_step(&Beacon, false, true, false),
            ("unregister_beacon", true)
        );
        assert_eq!(
            retirement_step(&Beacon, false, false, false),
            ("beacon_stopped", false)
        );
        assert_eq!(
            retirement_step(&Retire, false, true, true),
            ("unregister_beacon", true)
        );
        assert_eq!(
            retirement_step(&Retire, false, true, false),
            ("retired", false)
        );
        assert_eq!(
            retirement_step(&Retire, true, false, true),
            ("retired", false)
        );
    }
}
