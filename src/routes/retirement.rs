//! Retirement of v1 perps, in the order holders need to exit: the Safe first stops
//! funding by installing the zero funding module, and only once outside positions are
//! out removes the beacon, which stops the index.
//!
//! Independently, as soon as a delist is scheduled, the Safe can lower the perp's TVL
//! cap to zero. The cap is checked only on fresh USDC ingress, so it stops new positions
//! and added margin while closes and withdrawals keep working.
//!
//! A 1-of-1 Safe owned by this service's signer (testnet) executes each step directly,
//! as `module_swap` does. Any other Safe gets a proposal, which never implies execution.
use crate::{
    guards::ApiToken,
    models::{ApiResponse, AppState, SafeConfig},
    routes::{
        IBeaconRegistry,
        module_swap::{SafeOwners, execute, swap_mode},
    },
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
        function governor() external view returns (address);
        function abdicated(bytes4 selector) external view returns (bool);
        function setFundingModule(address newFunding) external;
        function tvlCap() external view returns (uint256);
        function lowerTvlCap(uint256 newTvlCap) external;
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
    /// Stop funding: install the zero funding module.
    Funding,
    /// Remove the beacon from the registry, once funding is stopped.
    Beacon,
    /// The next retirement step: the funding stop, then beacon removal when asked.
    Retire,
    /// Stop new deposits: lower the TVL cap to zero. Independent of the other steps.
    Cap,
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
    /// With `retire`, remove the beacon once funding is stopped. The caller asks only
    /// when outside positions are out: removing the beacon stops the index.
    #[serde(default)]
    pub unregister_beacon: bool,
    /// Report chain state only: never ask the Safe Transaction Service for a nonce,
    /// so a polled status page spends none of its request quota. `nonce` and
    /// `proposal_hash` are null unless the caller supplies the nonce itself, and
    /// always null for the funding stop, whose module is verified only when planned.
    #[serde(default)]
    pub status_only: bool,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct RetirementResponse {
    pub chain_id: u64,
    pub perp_address: String,
    pub beacon_address: String,
    pub owner: String,
    /// The zero funding module is installed and the rate reads zero.
    pub funding_stopped: bool,
    /// The TVL cap reads zero: no new USDC can enter the market.
    #[serde(default)]
    pub tvl_capped: bool,
    /// The perp's TVL cap as a decimal string, or null when the perp predates the cap
    /// and has no `tvlCap()`.
    #[serde(default)]
    pub tvl_cap: Option<String>,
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
    /// The `execTransaction` hash, when a 1-of-1 Safe ran the step directly.
    #[serde(default)]
    pub tx_hash: Option<String>,
    /// True only once a receipt confirmed the execution. With `tx_hash` set and this
    /// false, the transaction was sent but its receipt could not be read: check the hash.
    #[serde(default)]
    pub executed: bool,
}

/// What a retirement step proposes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetirementCall {
    None,
    StopFunding,
    UnregisterBeacon,
    CapTvl,
}

/// The step for an intent and the call that advances it.
///
/// Funding stops first. The beacon goes only after, because removing it stops the
/// index that open positions still settle against. The TVL cap stands apart: `capped`
/// is None when the perp has no cap to lower.
pub fn retirement_step(
    intent: &RetirementIntent,
    stopped: bool,
    registered: bool,
    unregister_beacon: bool,
    capped: Option<bool>,
) -> Result<(&'static str, RetirementCall), Status> {
    Ok(match intent {
        RetirementIntent::Cap => match capped {
            None => ("cap_unavailable", RetirementCall::None),
            Some(false) => ("cap_tvl", RetirementCall::CapTvl),
            Some(true) => ("tvl_capped", RetirementCall::None),
        },
        RetirementIntent::Funding | RetirementIntent::Retire if !stopped => {
            ("stop_funding", RetirementCall::StopFunding)
        }
        RetirementIntent::Funding => ("funding_stopped", RetirementCall::None),
        RetirementIntent::Beacon if !stopped => return Err(Status::Conflict),
        RetirementIntent::Beacon if registered => {
            ("unregister_beacon", RetirementCall::UnregisterBeacon)
        }
        RetirementIntent::Beacon => ("beacon_stopped", RetirementCall::None),
        RetirementIntent::Retire if registered && unregister_beacon => {
            ("unregister_beacon", RetirementCall::UnregisterBeacon)
        }
        RetirementIntent::Retire => ("retired", RetirementCall::None),
    })
}

/// The verified zero funding module for v1 perps, from operator configuration only.
fn zero_module() -> Option<Address> {
    std::env::var("RETIREMENT_ZERO_FUNDING_MODULE")
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .filter(|module: &Address| !module.is_zero())
}

/// The targets of a MultiSend(CallOnly) `multiSend(bytes)` call, or `None` when `data` is not
/// one or its packed transactions do not parse.
pub fn multi_send_targets(data: &[u8]) -> Option<Vec<Address>> {
    let call = MultiSendCallOnly::multiSendCall::abi_decode(data).ok()?;
    let packed = call.transactions.as_ref();
    let mut targets = Vec::new();
    let mut at = 0;
    while at < packed.len() {
        // operation (1) | to (20) | value (32) | data length (32) | data
        let header = packed.get(at..at + 85)?;
        targets.push(Address::from_slice(&header[1..21]));
        let len = U256::from_be_slice(&header[53..85]);
        let len: usize = len.try_into().ok()?;
        at = at.checked_add(85)?.checked_add(len)?;
        if at > packed.len() {
            return None;
        }
    }
    Some(targets)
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
    let tvl_cap = tvl_cap_of(&contract, block_id).await?;
    let zero = zero_module();
    let stopped = zero == Some(modules.funding) && rates.fundingPerDay.is_zero();
    let (step, call) = retirement_step(
        &request.intent,
        stopped,
        registered,
        request.unregister_beacon,
        tvl_cap.map(|cap| cap.is_zero()),
    )?;
    let proposal = match call {
        RetirementCall::None => None,
        // A status read reports the step only: the module is verified, and the
        // call built, when a proposal is planned.
        RetirementCall::StopFunding if request.status_only => None,
        RetirementCall::StopFunding => match zero {
            Some(zero) => Some((
                perp,
                stop_funding(&contract, &provider, block_id, safe.address, zero).await?,
            )),
            None => return Err(Status::ServiceUnavailable),
        },
        RetirementCall::CapTvl if request.status_only => None,
        RetirementCall::CapTvl => Some((perp, cap_tvl(&contract, block_id).await?)),
        RetirementCall::UnregisterBeacon => {
            // Only the Safe can remove a beacon, so a registry it does not own is a conflict.
            if owner_of(registry, provider, block_id).await? != safe.address {
                return Err(Status::Conflict);
            }
            Some((
                registry,
                IBeaconRegistry::unregisterBeaconCall {
                    beacon: modules.beacon,
                }
                .abi_encode(),
            ))
        }
    };
    let mut response = RetirementResponse {
        chain_id: state.provider.chain_id,
        perp_address: perp.to_string(),
        beacon_address: modules.beacon.to_string(),
        owner: owner.to_string(),
        funding_stopped: stopped,
        tvl_capped: tvl_cap.is_some_and(|cap| cap.is_zero()),
        tvl_cap: tvl_cap.map(|cap| cap.to_string()),
        beacon_registered: registered,
        utilization_fees_active: rates.longUtilFeePerDay != 0 || rates.shortUtilFeePerDay != 0,
        step: step.into(),
        executable_at: "0".into(),
        safe_nonce,
        nonce: None,
        proposal_hash: None,
        batched: false,
        includes_beacon: call == RetirementCall::UnregisterBeacon,
        safe_url: format!(
            "https://app.safe.global/transactions/queue?safe={prefix}:{}",
            safe.address
        ),
        proposed: false,
        tx_hash: None,
        executed: false,
    };
    let Some((target, data)) = proposal else {
        return Ok(retirement_response(response));
    };
    propose(
        state,
        &service,
        safe,
        &request,
        target,
        data,
        safe_nonce,
        &mut response,
    )
    .await?;
    Ok(retirement_response(response))
}

/// The calldata that stops funding, once the module and the perp are verified.
///
/// A module that does not answer v1's three-argument `funding` with zero would revert
/// every accrual on the market, so it is called before anything is proposed. Only the
/// perp's governor may swap it, and an abdicated setter can never be used.
async fn stop_funding<P: Provider>(
    contract: &RetirementPerp::RetirementPerpInstance<P>,
    provider: &P,
    block_id: BlockId,
    safe: Address,
    zero: Address,
) -> Result<Vec<u8>, Status> {
    let governor = contract
        .governor()
        .call()
        .block(block_id)
        .await
        .map_err(|_| Status::BadGateway)?;
    if governor != safe {
        return Err(Status::Conflict);
    }
    if contract
        .abdicated(RetirementPerp::setFundingModuleCall::SELECTOR.into())
        .call()
        .block(block_id)
        .await
        .map_err(|_| Status::BadGateway)?
    {
        return Err(Status::Conflict);
    }
    if zero_module_answer(provider, block_id, zero).await? != [0_u8; 32] {
        return Err(Status::Conflict);
    }
    Ok(RetirementPerp::setFundingModuleCall { newFunding: zero }.abi_encode())
}

/// The perp's TVL cap, or None when the perp predates it: the call reverts or answers
/// nothing. Any other failure is the RPC's, not the perp's.
async fn tvl_cap_of<P: Provider>(
    contract: &RetirementPerp::RetirementPerpInstance<P>,
    block_id: BlockId,
) -> Result<Option<U256>, Status> {
    match contract.tvlCap().call().block(block_id).await {
        Ok(cap) => Ok(Some(cap)),
        Err(alloy::contract::Error::ZeroData(..) | alloy::contract::Error::AbiError(_)) => Ok(None),
        Err(alloy::contract::Error::TransportError(error))
            if error
                .as_error_resp()
                .is_some_and(|resp| resp.message.contains("revert")) =>
        {
            Ok(None)
        }
        Err(_) => Err(Status::BadGateway),
    }
}

/// The calldata that lowers the TVL cap to zero. The route has already verified that
/// the Safe owns the perp, which `lowerTvlCap` requires; an abdicated setter is refused.
async fn cap_tvl<P: Provider>(
    contract: &RetirementPerp::RetirementPerpInstance<P>,
    block_id: BlockId,
) -> Result<Vec<u8>, Status> {
    if contract
        .abdicated(RetirementPerp::lowerTvlCapCall::SELECTOR.into())
        .call()
        .block(block_id)
        .await
        .map_err(|_| Status::BadGateway)?
    {
        return Err(Status::Conflict);
    }
    Ok(RetirementPerp::lowerTvlCapCall {
        newTvlCap: U256::ZERO,
    }
    .abi_encode())
}

/// The raw answer of `funding((uint128,uint128),(uint128,uint128),uint256)`, selector
/// `0x0a0185c6`, the v1 call. An empty answer means the selector is missing.
async fn zero_module_answer<P: Provider>(
    provider: &P,
    block_id: BlockId,
    module: Address,
) -> Result<Vec<u8>, Status> {
    let input = hex::decode(format!(
        "0a0185c6{:064x}{:064x}{:064x}{:064x}{:064x}",
        1_u128 << 96,
        1_u128 << 96,
        2_u128 << 96,
        2_u128 << 96,
        2_u128 << 96
    ))
    .map_err(|_| Status::InternalServerError)?;
    provider
        .call(
            alloy::rpc::types::TransactionRequest::default()
                .to(module)
                .input(Bytes::from(input).into()),
        )
        .block(block_id)
        .await
        .map(|answer| answer.to_vec())
        .map_err(|_| Status::Conflict)
}

/// A 1-of-1 Safe whose only owner is this service's signer runs steps directly: nobody
/// else could sign a proposal. With a second owner, that owner may want to review it.
async fn executes_directly(state: &AppState, safe: Address) -> Result<bool, Status> {
    let owners = SafeOwners::new(safe, &state.provider.read_provider);
    let threshold = owners
        .getThreshold()
        .call()
        .await
        .map_err(|_| Status::BadGateway)?;
    let owners = owners
        .getOwners()
        .call()
        .await
        .map_err(|_| Status::BadGateway)?;
    Ok(owners.len() == 1
        && swap_mode(threshold, &owners, state.wallets.signer.address()) == "execute")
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
    if request.status_only && request.nonce.is_none() {
        return Ok(());
    }
    // A status check never depends on who owns the Safe.
    let executes = !request.status_only && executes_directly(state, safe.address).await?;
    // An executed step takes the Safe's next nonce, whatever nonce a plan asks for. The
    // Safe service is consulted only to allocate a nonce for a new proposal.
    let nonce = match request.nonce {
        _ if executes => safe_nonce,
        Some(n) => n,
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
        || request.nonce != Some(nonce)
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
    if executes {
        let (tx_hash, executed) = execute(state, safe.address, safe_call, hash).await?;
        tracing::info!(
            "retire_perp: {} step {} nonce {nonce} tx {tx_hash:#x}",
            request.perp_address,
            response.step
        );
        response.tx_hash = Some(format!("{tx_hash:#x}"));
        response.executed = executed;
        return Ok(());
    }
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
        message: if response.executed {
            "Safe transaction executed"
        } else if response.tx_hash.is_some() {
            "Safe transaction sent; its receipt could not be read"
        } else if response.proposed {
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

    #[test]
    fn unit_tests_multi_send_targets_reads_back_each_call() {
        let a = Address::repeat_byte(0x0a);
        let b = Address::repeat_byte(0x0b);
        let data = multi_send_data(&[(a, vec![1, 2, 3]), (b, Vec::new())]);
        assert_eq!(multi_send_targets(&data), Some(vec![a, b]));
        // Packed transactions cut short: the second call's header is incomplete.
        let mut packed = vec![0_u8];
        packed.extend_from_slice(a.as_slice());
        packed.extend_from_slice(&[0_u8; 64]);
        packed.extend_from_slice(&[0_u8; 10]);
        let cut = MultiSendCallOnly::multiSendCall {
            transactions: packed.into(),
        }
        .abi_encode();
        assert_eq!(multi_send_targets(&cut), None);
        assert_eq!(multi_send_targets(&[0x12, 0x34, 0x56, 0x78]), None);
    }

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

    /// Funding stops first; the beacon goes only after, and only when asked.
    #[test]
    fn unit_tests_retirement_stops_funding_before_the_beacon() {
        use RetirementCall::*;
        use RetirementIntent::*;
        let step = |intent, stopped, registered, unregister| {
            retirement_step(&intent, stopped, registered, unregister, Some(false))
        };
        assert_eq!(
            step(Funding, false, true, true),
            Ok(("stop_funding", StopFunding))
        );
        assert_eq!(
            step(Funding, true, true, true),
            Ok(("funding_stopped", None))
        );
        assert_eq!(
            step(Retire, false, true, true),
            Ok(("stop_funding", StopFunding))
        );
        assert_eq!(
            step(Retire, true, true, true),
            Ok(("unregister_beacon", UnregisterBeacon))
        );
        assert_eq!(step(Retire, true, true, false), Ok(("retired", None)));
        assert_eq!(step(Retire, true, false, true), Ok(("retired", None)));
        assert_eq!(step(Beacon, false, true, false), Err(Status::Conflict));
        assert_eq!(
            step(Beacon, true, true, false),
            Ok(("unregister_beacon", UnregisterBeacon))
        );
        assert_eq!(
            step(Beacon, true, false, false),
            Ok(("beacon_stopped", None))
        );
    }

    /// The cap is its own step, whatever the funding and beacon state.
    #[test]
    fn unit_tests_retirement_caps_tvl_independently() {
        use RetirementCall::*;
        use RetirementIntent::*;
        for (stopped, registered) in [(false, true), (true, true), (true, false)] {
            assert_eq!(
                retirement_step(&Cap, stopped, registered, true, Some(false)),
                Ok(("cap_tvl", CapTvl))
            );
            assert_eq!(
                retirement_step(&Cap, stopped, registered, true, Some(true)),
                Ok(("tvl_capped", None))
            );
            assert_eq!(
                retirement_step(&Cap, stopped, registered, true, Option::None),
                Ok(("cap_unavailable", None))
            );
        }
        // The other intents never propose the cap.
        assert_eq!(
            retirement_step(&Retire, false, true, true, Some(false)),
            Ok(("stop_funding", StopFunding))
        );
        assert_eq!(
            retirement_step(&Funding, true, true, true, Option::None),
            Ok(("funding_stopped", None))
        );
    }
}
