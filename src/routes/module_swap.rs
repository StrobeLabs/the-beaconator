//! Swaps a v1 perp's Fees, MarginRatios and/or PriceImpact module through the Safe that
//! governs it. Each new module is the v1 default or on its allowlist (`V1_FEES_ALLOWED`,
//! `V1_MARGIN_RATIOS_ALLOWED`, `V1_PRICE_IMPACT_ALLOWED`), and the set the perp has after the
//! swap must keep the liquidation rule (`check_liquidation_rule`).
//!
//! The Safe runs the swap one of two ways, chosen from its live owner set. A 1-of-1 Safe
//! owned by this service's `PRIVATE_KEY` signer is executed directly: the signer signs the
//! Safe transaction hash and a pool wallet submits `execTransaction`. Any other Safe gets a
//! proposal in the Safe Transaction Service, which its owners execute.
use crate::{
    guards::ApiToken,
    models::{ApiResponse, AppState},
    routes::retirement::{MULTI_SEND_CALL_ONLY, multi_send_data, multi_send_targets},
    services::{
        beacon::core::confirm_tx_on_chain,
        perp::{perp_factory_of, v1_modules::read_liquidation_inputs},
        safe::{QueuedSafeTx, SafeCall, SafeOperation, SafeTransactionService},
        transaction::execution::send_with_nonce_retry,
    },
};
use alloy::{
    primitives::{Address, B256, Bytes, Log, U256},
    providers::Provider,
    rpc::types::state::StateOverridesBuilder,
    signers::{Signature, Signer},
    sol,
    sol_types::{SolCall, SolEvent},
};
use rocket::{State, http::Status, post, serde::json::Json};
use rocket_okapi::openapi;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::time::timeout;

// execTransaction has ten parameters, so its generated call builder trips the lint.
#[allow(clippy::too_many_arguments)]
mod sol_interfaces {
    alloy::sol! {
        #[sol(rpc)]
        interface SafeOwners {
            function getThreshold() external view returns (uint256);
            function getOwners() external view returns (address[] memory);
            function nonce() external view returns (uint256);
            function execTransaction(
                address to,
                uint256 value,
                bytes calldata data,
                uint8 operation,
                uint256 safeTxGas,
                uint256 baseGas,
                uint256 gasPrice,
                address gasToken,
                address refundReceiver,
                bytes memory signatures
            ) external payable returns (bool success);
            event ExecutionFailure(bytes32 txHash, uint256 payment);
        }
    }
}
pub use sol_interfaces::SafeOwners;

sol! {
    // Perp at perpcity-contracts v1.0.0. Each setter is onlyGovernor notAbdicated and takes
    // effect at once (each accrues and refreshes rates first).
    #[sol(rpc)]
    interface V1SwapPerp {
        struct Modules {
            address beacon;
            address fees;
            address funding;
            address marginRatios;
            address priceImpact;
            address pricing;
        }
        function modules() external view returns (Modules memory);
        function governor() external view returns (address);
        function abdicated(bytes4 selector) external view returns (bool);
        function setFeesModule(address newFees) external;
        function setMarginRatiosModule(address newMarginRatios) external;
        function setPriceImpactModule(address newPriceImpact) external;
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SwapModulesRequest {
    pub perp_address: String,
    /// New Fees module: the v1 default or one in `V1_FEES_ALLOWED`.
    pub fees_module: Option<String>,
    /// New MarginRatios module: the v1 default or one in `V1_MARGIN_RATIOS_ALLOWED`.
    pub margin_ratios_module: Option<String>,
    /// New PriceImpact module (the price window): the v1 default or one in
    /// `V1_PRICE_IMPACT_ALLOWED`.
    pub price_impact_module: Option<String>,
    /// Carry the swap out (execute or propose, by `mode`). Requires `nonce` and
    /// `expected_hash` from a preview of the same swap.
    #[serde(default)]
    pub execute: bool,
    pub nonce: Option<u64>,
    pub expected_hash: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct SwapModulesResponse {
    pub chain_id: u64,
    pub perp_address: String,
    pub governor: String,
    /// `execute` (1-of-1 Safe owned by this service's signer) or `propose`.
    pub mode: String,
    pub current_fees_module: String,
    pub current_margin_ratios_module: String,
    pub current_price_impact_module: String,
    /// Set only for a module that changes.
    pub new_fees_module: Option<String>,
    pub new_margin_ratios_module: Option<String>,
    pub new_price_impact_module: Option<String>,
    /// More than one setter: they run in one Safe transaction through MultiSendCallOnly.
    pub batched: bool,
    /// The Safe's on-chain nonce.
    pub safe_nonce: u64,
    /// The nonce of this swap's Safe transaction.
    pub nonce: Option<u64>,
    /// The Safe transaction hash; pass it back as `expected_hash`.
    pub proposal_hash: Option<String>,
    /// Safe queue link (propose mode).
    pub safe_url: Option<String>,
    pub proposed: bool,
    /// The `execTransaction` hash (execute mode).
    pub tx_hash: Option<String>,
    /// True only once a receipt confirmed the execution. With `tx_hash` set and this false,
    /// the transaction was sent but its receipt could not be read: check the hash.
    pub executed: bool,
}

/// A module a perp may swap to: the v1 default or one on the allowlist.
pub fn allowed(default: Address, allowlist: &[Address], module: Address) -> bool {
    module == default || allowlist.contains(&module)
}

/// The setter calls for a swap: Fees, then MarginRatios, then PriceImpact.
pub fn swap_calls(
    perp: Address,
    fees: Option<Address>,
    ratios: Option<Address>,
    price_impact: Option<Address>,
) -> Vec<(Address, Vec<u8>)> {
    let fees = fees.map(|m| {
        (
            perp,
            V1SwapPerp::setFeesModuleCall { newFees: m }.abi_encode(),
        )
    });
    let ratios = ratios.map(|m| {
        (
            perp,
            V1SwapPerp::setMarginRatiosModuleCall { newMarginRatios: m }.abi_encode(),
        )
    });
    let price_impact = price_impact.map(|m| {
        (
            perp,
            V1SwapPerp::setPriceImpactModuleCall { newPriceImpact: m }.abi_encode(),
        )
    });
    fees.into_iter().chain(ratios).chain(price_impact).collect()
}

/// The lowest nonce of a queued Safe transaction, other than `own` (this swap's own
/// proposal, on a retry), that calls `perp` directly or inside a MultiSend. A MultiSend call
/// whose packed transactions do not parse counts as calling it.
pub fn queued_swap_nonce(queued: &[QueuedSafeTx], perp: Address, own: B256) -> Option<u64> {
    let calls_perp = |tx: &QueuedSafeTx| {
        let data: &[u8] = tx.data.as_ref().map_or(&[], |d| d.as_ref());
        tx.to == perp
            || match multi_send_targets(data) {
                Some(targets) => targets.contains(&perp),
                None => data.starts_with(&MULTI_SEND_SELECTOR),
            }
    };
    queued
        .iter()
        .filter(|tx| tx.safe_tx_hash != own && calls_perp(tx))
        .map(|tx| tx.nonce)
        .min()
}

/// `multiSend(bytes)`, the same on MultiSend and MultiSendCallOnly.
const MULTI_SEND_SELECTOR: [u8; 4] = [0x8d, 0x80, 0xff, 0x0a];

/// `execute` when the signer alone can authorise a Safe transaction, else `propose`.
pub fn swap_mode(threshold: U256, owners: &[Address], signer: Address) -> &'static str {
    if threshold == U256::from(1) && owners.contains(&signer) {
        "execute"
    } else {
        "propose"
    }
}

/// An owner's ECDSA signature as `execTransaction` expects it: r || s || v, v in {27, 28}.
pub fn exec_signature(sig: &Signature) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(65);
    bytes.extend_from_slice(&sig.r().to_be_bytes::<32>());
    bytes.extend_from_slice(&sig.s().to_be_bytes::<32>());
    bytes.push(if sig.v() { 28 } else { 27 });
    bytes
}

/// A Safe execution failed if the transaction reverted or the Safe reported its inner
/// call failed (`ExecutionFailure`, which leaves the receipt status at 1).
pub fn execution_failed(status: bool, logs: &[Log], safe: Address) -> bool {
    !status
        || logs.iter().any(|log| {
            log.address == safe
                && log.topics().first() == Some(&SafeOwners::ExecutionFailure::SIGNATURE_HASH)
        })
}

/// What a broadcast `execTransaction` did: `Ok(true)` executed, `Ok(false)` sent but its
/// receipt could not be read (the caller still gets the hash to check), `Err` it failed.
pub fn execution_outcome(receipt: Option<(bool, &[Log])>, safe: Address) -> Result<bool, String> {
    match receipt {
        None => Ok(false),
        Some((status, logs)) if execution_failed(status, logs, safe) => {
            Err(format!("execTransaction failed (status {status})"))
        }
        Some(_) => Ok(true),
    }
}

/// A refused swap: the status code and the repo's JSON error body, as the wallet routes
/// return it: `{"success": false, "data": null, "message": "<reason>"}`. `data` is always
/// null, so the body carries no `SwapModulesResponse` (and the error stays small).
pub type SwapRefusal = (Status, Json<ApiResponse<()>>);

fn parse_address(field: &str, value: &str) -> Result<Address, SwapRefusal> {
    value
        .parse()
        .map_err(|_| refuse(Status::BadRequest, format!("invalid {field} '{value}'")))
}

fn body(status: Status, message: String) -> SwapRefusal {
    (
        status,
        Json(ApiResponse {
            success: false,
            data: None,
            message,
        }),
    )
}

/// A refusal whose reason the beaconator wrote itself (validation, allowlist, liquidation
/// rule, governor, abdication, ...): the reason goes in the body.
fn refuse(status: Status, reason: String) -> SwapRefusal {
    tracing::warn!("v1_swap_modules: {reason}");
    body(status, reason)
}

/// A failure of something outside the beaconator (RPC, Safe Transaction Service, signer,
/// simulation): the body says only what failed. The underlying error can name a URL (the
/// Safe service's, or an RPC URL with its key), so it goes to the server log only.
fn failed(status: Status, what: String, detail: impl std::fmt::Display) -> SwapRefusal {
    tracing::warn!("v1_swap_modules: {what}: {detail}");
    body(status, what)
}

/// A failed chain or Safe Transaction Service read.
fn read_failed(what: &str, e: impl std::fmt::Display) -> SwapRefusal {
    failed(Status::BadGateway, format!("reading {what} failed"), e)
}

/// Plan a v1 module swap, or carry out the previewed one.
///
/// Without `execute`, verifies the swap and returns the Safe transaction it needs (`nonce`,
/// `proposal_hash`). With `execute`, `nonce` and `expected_hash` must match that plan; the
/// swap is simulated as the Safe, then executed (`mode` `execute`) or proposed (`propose`).
///
/// A refusal returns its status code with `{"success": false, "data": null, "message":
/// "<reason>"}`.
#[openapi(tag = "Perpetual")]
#[post("/v1_swap_modules", data = "<request>")]
pub async fn swap_v1_modules(
    request: Json<SwapModulesRequest>,
    _token: ApiToken,
    state: &State<AppState>,
) -> Result<Json<ApiResponse<SwapModulesResponse>>, SwapRefusal> {
    let perp = parse_address("perp_address", &request.perp_address)?;
    let fees = request
        .fees_module
        .as_deref()
        .map(|m| parse_address("fees_module", m))
        .transpose()?;
    let ratios = request
        .margin_ratios_module
        .as_deref()
        .map(|m| parse_address("margin_ratios_module", m))
        .transpose()?;
    let price_impact = request
        .price_impact_module
        .as_deref()
        .map(|m| parse_address("price_impact_module", m))
        .transpose()?;
    if perp.is_zero() || (fees.is_none() && ratios.is_none() && price_impact.is_none()) {
        return Err(refuse(
            Status::BadRequest,
            format!("{perp}: no module to swap"),
        ));
    }
    let v1 = state
        .contracts
        .v1
        .as_ref()
        .ok_or_else(|| refuse(Status::ServiceUnavailable, "v1 is not configured".into()))?;
    let safe = state
        .contracts
        .safe
        .as_ref()
        .ok_or_else(|| refuse(Status::ServiceUnavailable, "no Safe configured".into()))?;
    let prefix = match state.provider.chain_id {
        42161 => "arb1",
        421614 => "arb-sep",
        other => {
            return Err(refuse(
                Status::ServiceUnavailable,
                format!("chain {other} has no Safe app; module swaps run on 42161 or 421614"),
            ));
        }
    };
    let provider = &state.provider.read_provider;
    let block = provider
        .get_block_by_number(alloy::eips::BlockNumberOrTag::Latest)
        .await
        .map_err(|e| read_failed("the latest block", e))?
        .ok_or_else(|| read_failed("the latest block", "no block returned"))?;
    let block_id = alloy::eips::BlockId::from(block.header.number);

    match perp_factory_of(&state.contracts, provider, perp, Some(block_id))
        .await
        .map_err(|e| read_failed("the perp's factory", e))?
    {
        Some(factory) if state.contracts.is_v1_factory(factory) => {}
        _ => {
            return Err(refuse(
                Status::UnprocessableEntity,
                format!("{perp} is not a v1 perp"),
            ));
        }
    }
    if let Some(m) = fees
        && !allowed(v1.fees_module, &v1.fees_allowed, m)
    {
        return Err(refuse(
            Status::UnprocessableEntity,
            format!("fees_module {m} is not the default and not in V1_FEES_ALLOWED"),
        ));
    }
    if let Some(m) = ratios
        && !allowed(v1.margin_ratios_module, &v1.margin_ratios_allowed, m)
    {
        return Err(refuse(
            Status::UnprocessableEntity,
            format!(
                "margin_ratios_module {m} is not the default and not in V1_MARGIN_RATIOS_ALLOWED"
            ),
        ));
    }
    if let Some(m) = price_impact
        && !allowed(v1.price_impact_module, &v1.price_impact_allowed, m)
    {
        return Err(refuse(
            Status::UnprocessableEntity,
            format!(
                "price_impact_module {m} is not the default and not in V1_PRICE_IMPACT_ALLOWED"
            ),
        ));
    }

    let contract = V1SwapPerp::new(perp, provider);
    let installed = contract
        .modules()
        .call()
        .block(block_id)
        .await
        .map_err(|e| read_failed("the perp's modules", e))?;
    let new_fees = fees.filter(|m| *m != installed.fees);
    let new_ratios = ratios.filter(|m| *m != installed.marginRatios);
    let new_impact = price_impact.filter(|m| *m != installed.priceImpact);
    if new_fees.is_none() && new_ratios.is_none() && new_impact.is_none() {
        return Err(refuse(
            Status::BadRequest,
            format!("{perp}: the requested modules are already installed"),
        ));
    }
    // The set the perp has after the swap, so a Fees or MarginRatios swap is checked against
    // the installed price window too.
    let inputs = read_liquidation_inputs(
        provider,
        new_fees.unwrap_or(installed.fees),
        new_ratios.unwrap_or(installed.marginRatios),
        new_impact.unwrap_or(installed.priceImpact),
        Some(block_id),
    )
    .await
    .map_err(|e| read_failed("the liquidation rule inputs", format!("{perp}: {e}")))?;
    inputs
        .check(v1.liquidation_buffer_bps)
        .map_err(|e| refuse(Status::UnprocessableEntity, format!("{perp}: {e}")))?;
    let governor = contract
        .governor()
        .call()
        .block(block_id)
        .await
        .map_err(|e| read_failed("the perp's governor", e))?;
    if governor != safe.address {
        return Err(refuse(
            Status::Conflict,
            format!(
                "{perp} governor {governor} is not the Safe {}",
                safe.address
            ),
        ));
    }
    let setters = [
        (new_fees, V1SwapPerp::setFeesModuleCall::SELECTOR),
        (new_ratios, V1SwapPerp::setMarginRatiosModuleCall::SELECTOR),
        (new_impact, V1SwapPerp::setPriceImpactModuleCall::SELECTOR),
    ];
    for (_, selector) in setters.iter().filter(|(m, _)| m.is_some()) {
        if contract
            .abdicated((*selector).into())
            .call()
            .block(block_id)
            .await
            .map_err(|e| read_failed("abdicated", e))?
        {
            return Err(refuse(
                Status::Conflict,
                format!("{perp} abdicated setter 0x{}", hex::encode(selector)),
            ));
        }
    }

    let calls = swap_calls(perp, new_fees, new_ratios, new_impact);
    let batched = calls.len() > 1;
    let multi_send = if batched {
        let code = provider
            .get_code_at(MULTI_SEND_CALL_ONLY)
            .block_id(block_id)
            .await
            .map_err(|e| read_failed("MultiSendCallOnly code", e))?;
        if code.is_empty() {
            return Err(refuse(
                Status::Conflict,
                format!("no MultiSendCallOnly code at {MULTI_SEND_CALL_ONLY}"),
            ));
        }
        code
    } else {
        Bytes::new()
    };
    let (target, data, operation) = match calls.as_slice() {
        [(to, data)] => (*to, data.clone(), SafeOperation::Call),
        _ => (
            MULTI_SEND_CALL_ONLY,
            multi_send_data(&calls),
            SafeOperation::DelegateCall,
        ),
    };
    let safe_call = SafeCall {
        to: target,
        data: &data,
        operation,
    };

    let owner = SafeOwners::new(safe.address, provider);
    let threshold = owner
        .getThreshold()
        .call()
        .block(block_id)
        .await
        .map_err(|e| read_failed("the Safe threshold", e))?;
    let owners = owner
        .getOwners()
        .call()
        .block(block_id)
        .await
        .map_err(|e| read_failed("the Safe owners", e))?;
    let safe_nonce: u64 = owner
        .nonce()
        .call()
        .block(block_id)
        .await
        .map_err(|e| read_failed("the Safe nonce", e))?
        .try_into()
        .map_err(|_| refuse(Status::Conflict, "the Safe nonce does not fit u64".into()))?;
    let mode = swap_mode(threshold, &owners, state.wallets.signer.address());
    let service = || {
        safe.tx_service_url
            .as_deref()
            .map(|url| SafeTransactionService::new(url, safe.api_key.as_deref()))
            .ok_or_else(|| {
                refuse(
                    Status::ServiceUnavailable,
                    "SAFE_TX_SERVICE_URL is not configured".into(),
                )
            })
    };
    // An executed swap takes the Safe's next nonce; a proposal queues behind pending ones.
    let nonce = match (mode, request.nonce) {
        ("execute", _) => safe_nonce,
        (_, Some(n)) => n,
        _ => service()?
            .get_nonce(safe.address)
            .await
            .map_err(|e| read_failed("the Safe service nonce", e))?,
    };
    if nonce < safe_nonce {
        return Err(refuse(
            Status::Conflict,
            format!("nonce {nonce} is below the Safe nonce {safe_nonce}"),
        ));
    }
    let hash = SafeTransactionService::encode_safe_tx_hash(
        safe.address,
        state.provider.chain_id,
        safe_call,
        nonce,
    );
    // Each proposal is checked against the modules installed now, so two queued proposals
    // for one perp could together break the liquidation rule. One at a time. Any queued call
    // to the perp counts (a swap, a retirement's funding stop or TVL cap), so the message
    // names a Safe transaction, not a swap.
    if mode == "propose" {
        let queued = service()?
            .queued_transactions(safe.address, safe_nonce)
            .await
            .map_err(|e| read_failed("the Safe's queued transactions", e))?;
        if let Some(n) = queued_swap_nonce(&queued, perp, hash) {
            return Err(refuse(
                Status::Conflict,
                format!(
                    "a Safe transaction for this perp is already queued (nonce {n}); execute \
                     or reject it first"
                ),
            ));
        }
    }
    let mut response = SwapModulesResponse {
        chain_id: state.provider.chain_id,
        perp_address: perp.to_string(),
        governor: governor.to_string(),
        mode: mode.into(),
        current_fees_module: installed.fees.to_string(),
        current_margin_ratios_module: installed.marginRatios.to_string(),
        current_price_impact_module: installed.priceImpact.to_string(),
        new_fees_module: new_fees.map(|m| m.to_string()),
        new_margin_ratios_module: new_ratios.map(|m| m.to_string()),
        new_price_impact_module: new_impact.map(|m| m.to_string()),
        batched,
        safe_nonce,
        nonce: Some(nonce),
        proposal_hash: Some(format!("{hash:#x}")),
        safe_url: (mode == "propose").then(|| {
            format!(
                "https://app.safe.global/transactions/queue?safe={prefix}:{}",
                safe.address
            )
        }),
        proposed: false,
        tx_hash: None,
        executed: false,
    };
    if !request.execute {
        return Ok(swap_response(response));
    }
    // Never carry out a transaction other than the one previewed.
    if request.nonce != Some(nonce)
        || request
            .expected_hash
            .as_ref()
            .and_then(|s| s.parse::<B256>().ok())
            != Some(hash)
    {
        return Err(refuse(
            Status::Conflict,
            format!("{perp}: the previewed swap no longer matches (nonce {nonce}, hash {hash:#x})"),
        ));
    }
    // Strict simulation as the Safe. A batch runs MultiSend's code in the Safe's context, so
    // every setter sees the Safe as sender.
    let simulation =
        alloy::rpc::types::TransactionRequest::default().input(Bytes::from(data.clone()).into());
    match operation {
        SafeOperation::Call => provider
            .estimate_gas(simulation.from(safe.address).to(target))
            .await
            .map(|_| ()),
        SafeOperation::DelegateCall => provider
            .call(simulation.to(safe.address))
            .overrides(
                StateOverridesBuilder::default()
                    .with_code(safe.address, multi_send)
                    .build(),
            )
            .await
            .map(|_| ()),
    }
    .map_err(|e| failed(Status::Conflict, format!("{perp}: simulation failed"), e))?;

    if mode == "execute" {
        let (tx_hash, executed) = execute_with_reason(state, safe.address, safe_call, hash)
            .await
            .map_err(|(status, what, detail)| failed(status, what, detail))?;
        response.tx_hash = Some(format!("{tx_hash:#x}"));
        response.executed = executed;
    } else {
        let service = service()?;
        if !service
            .proposal_exists(hash)
            .await
            .map_err(|e| read_failed("the Safe service proposals", e))?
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
                .map_err(|e| {
                    failed(
                        Status::BadGateway,
                        format!("{perp}: Safe proposal failed"),
                        e,
                    )
                })?;
        }
        response.proposed = true;
    }
    tracing::info!(
        "v1_swap_modules: perp {perp} mode {mode} fees {:?} margin_ratios {:?} price_impact {:?} safe_tx {hash:#x} nonce {nonce} tx {:?}",
        response.new_fees_module,
        response.new_margin_ratios_module,
        response.new_price_impact_module,
        response.tx_hash
    );
    Ok(swap_response(response))
}

/// Sign the Safe transaction with the owner key and submit it from a pool wallet. Returns the
/// transaction hash and whether its receipt confirmed the execution.
pub(crate) async fn execute(
    state: &AppState,
    safe: Address,
    call: SafeCall<'_>,
    hash: B256,
) -> Result<(B256, bool), Status> {
    execute_with_reason(state, safe, call, hash)
        .await
        .map_err(|(status, what, detail)| {
            tracing::warn!("execTransaction: {what}: {detail}");
            status
        })
}

/// A failed execution: its status, a fixed description for the caller and the underlying
/// error for the server log only.
type ExecFailure = (Status, String, String);

/// `execute`, with what failed and why.
async fn execute_with_reason(
    state: &AppState,
    safe: Address,
    call: SafeCall<'_>,
    hash: B256,
) -> Result<(B256, bool), ExecFailure> {
    let signature = state.wallets.signer.sign_hash(&hash).await.map_err(|e| {
        (
            Status::InternalServerError,
            "signing the Safe transaction failed".into(),
            e.to_string(),
        )
    })?;
    let signatures = Bytes::from(exec_signature(&signature));
    let wallet = state
        .wallets
        .manager
        .acquire_any_wallet()
        .await
        .map_err(|e| {
            (
                Status::ServiceUnavailable,
                "no pool wallet available".into(),
                e.to_string(),
            )
        })?;
    let provider = wallet
        .build_provider(&state.provider.rpc_url)
        .map_err(|e| {
            (
                Status::InternalServerError,
                "building the wallet provider failed".into(),
                e,
            )
        })?;
    let contract = SafeOwners::new(safe, &provider);
    let data = Bytes::copy_from_slice(call.data);
    let pending = send_with_nonce_retry("execTransaction", || {
        let wallet = &wallet;
        let tx = contract.execTransaction(
            call.to,
            U256::ZERO,
            data.clone(),
            call.operation as u8,
            U256::ZERO,
            U256::ZERO,
            U256::ZERO,
            Address::ZERO,
            Address::ZERO,
            signatures.clone(),
        );
        Box::pin(async move {
            wallet.ensure_lock_held()?;
            tx.send()
                .await
                .map_err(|e| format!("Failed to send execTransaction: {e}"))
        })
    })
    .await
    .map_err(|e| {
        (
            Status::BadGateway,
            "sending execTransaction failed".into(),
            e,
        )
    })?;
    let tx_hash = *pending.tx_hash();
    let receipt = match timeout(Duration::from_secs(60), pending.get_receipt()).await {
        Ok(Ok(receipt)) => Some(receipt),
        _ => match confirm_tx_on_chain(state, tx_hash, "execTransaction").await {
            Ok(receipt) => Some(receipt),
            Err(e) => {
                // Sent: return the hash so the caller can check it, never a bare failure.
                tracing::warn!("execTransaction {tx_hash:#x} sent, receipt unknown: {e}");
                None
            }
        },
    };
    let logs: Option<Vec<Log>> = receipt.as_ref().map(|receipt| {
        receipt
            .inner
            .logs()
            .iter()
            .map(|log| log.inner.clone())
            .collect()
    });
    let status = receipt.as_ref().map(|receipt| receipt.status());
    let executed = execution_outcome(status.zip(logs.as_deref()), safe)
        // `execution_outcome` writes its own text: safe for the caller.
        .map_err(|e| {
            (
                Status::BadGateway,
                format!("{tx_hash:#x}: {e}"),
                String::new(),
            )
        })?;
    Ok((tx_hash, executed))
}

fn swap_response(response: SwapModulesResponse) -> Json<ApiResponse<SwapModulesResponse>> {
    Json(ApiResponse {
        success: true,
        message: if response.executed {
            "Modules swapped"
        } else if response.proposed {
            "Safe proposal submitted; execution remains pending"
        } else {
            "Module swap verified"
        }
        .into(),
        data: Some(response),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::sol_types::SolCall;

    /// A Transaction Service listing (`multisig-transactions/?executed=false`), trimmed to
    /// the fields read.
    fn queued_listing(perp: Address, other: Address) -> Vec<QueuedSafeTx> {
        let fees = swap_calls(perp, Some(Address::repeat_byte(0x22)), None, None);
        let batch = swap_calls(
            perp,
            None,
            Some(Address::repeat_byte(0x33)),
            Some(Address::repeat_byte(0x44)),
        );
        let json = serde_json::json!({
            "count": 4,
            "next": null,
            "results": [
                {"nonce": 5, "to": other, "data": null, "safeTxHash": B256::repeat_byte(1)},
                {"nonce": "6", "to": MULTI_SEND_CALL_ONLY,
                 "data": Bytes::from(multi_send_data(&batch)), "safeTxHash": B256::repeat_byte(2)},
                {"nonce": 7, "to": perp, "data": Bytes::from(fees[0].1.clone()),
                 "safeTxHash": B256::repeat_byte(3)},
                {"nonce": 8, "to": other, "data": "0x", "safeTxHash": B256::repeat_byte(4)},
            ],
        });
        serde_json::from_value::<serde_json::Value>(json.clone()).unwrap()["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tx| serde_json::from_value(tx.clone()).unwrap())
            .collect()
    }

    #[test]
    fn unit_tests_module_swap_queued_swap_finds_direct_and_multisend_calls() {
        let perp = Address::repeat_byte(0x11);
        let other = Address::repeat_byte(0x99);
        let queued = queued_listing(perp, other);
        // The MultiSend at nonce 6 calls the perp.
        assert_eq!(queued_swap_nonce(&queued, perp, B256::ZERO), Some(6));
        // This swap's own proposal (a retry) does not count; the direct call at 7 does.
        assert_eq!(
            queued_swap_nonce(&queued, perp, B256::repeat_byte(2)),
            Some(7)
        );
        // Nothing queued for another perp.
        assert_eq!(
            queued_swap_nonce(&queued, Address::repeat_byte(0x12), B256::ZERO),
            None
        );
        assert_eq!(queued_swap_nonce(&[], perp, B256::ZERO), None);
    }

    /// A MultiSend whose packed transactions do not parse counts as calling the perp.
    #[test]
    fn unit_tests_module_swap_queued_swap_fails_closed_on_a_bad_multisend() {
        let perp = Address::repeat_byte(0x11);
        let mut data = multi_send_data(&swap_calls(perp, None, None, Some(Address::ZERO)));
        let len = data.len();
        data.truncate(len - 40);
        let tx = QueuedSafeTx {
            nonce: 3,
            to: MULTI_SEND_CALL_ONLY,
            data: Some(Bytes::from(data)),
            safe_tx_hash: B256::ZERO,
        };
        assert_eq!(
            queued_swap_nonce(&[tx], Address::repeat_byte(0x55), B256::repeat_byte(9)),
            Some(3)
        );
        assert_eq!(
            MULTI_SEND_SELECTOR,
            alloy::primitives::keccak256("multiSend(bytes)")[..4]
        );
    }

    /// An underlying error reaches the log, never the body; the beaconator's own reason does.
    #[test]
    fn unit_tests_module_swap_failure_body_carries_no_underlying_error() {
        let detail = "Safe TX Service request failed: error sending request for url \
                      (https://safe.example/api/KEY)";
        let (status, Json(body)) =
            failed(Status::BadGateway, "Safe proposal failed".into(), detail);
        assert_eq!(status, Status::BadGateway);
        assert!(!body.success);
        assert_eq!(body.message, "Safe proposal failed");
        let (_, Json(body)) = read_failed("the Safe nonce", detail);
        assert_eq!(body.message, "reading the Safe nonce failed");
        let (_, Json(body)) = refuse(Status::UnprocessableEntity, "not in V1_FEES_ALLOWED".into());
        assert_eq!(body.message, "not in V1_FEES_ALLOWED");
    }

    #[test]
    fn unit_tests_module_swap_allowed_accepts_default_and_allowlist_only() {
        let default = Address::repeat_byte(0x01);
        let listed = Address::repeat_byte(0x02);
        let other = Address::repeat_byte(0x03);
        assert!(allowed(default, &[listed], default));
        assert!(allowed(default, &[listed], listed));
        assert!(!allowed(default, &[listed], other));
        assert!(!allowed(default, &[], other));
    }

    #[test]
    fn unit_tests_module_swap_swap_calls_orders_fees_then_ratios() {
        let perp = Address::repeat_byte(0x11);
        let fees = Address::repeat_byte(0x22);
        let ratios = Address::repeat_byte(0x33);
        let calls = swap_calls(perp, Some(fees), Some(ratios), None);
        assert_eq!(calls.len(), 2);
        assert!(calls.iter().all(|(to, _)| *to == perp));
        assert_eq!(
            calls[0].1,
            V1SwapPerp::setFeesModuleCall { newFees: fees }.abi_encode()
        );
        assert_eq!(
            calls[1].1,
            V1SwapPerp::setMarginRatiosModuleCall {
                newMarginRatios: ratios
            }
            .abi_encode()
        );
    }

    #[test]
    fn unit_tests_module_swap_swap_calls_single_module() {
        let perp = Address::repeat_byte(0x11);
        let ratios = Address::repeat_byte(0x33);
        let calls = swap_calls(perp, None, Some(ratios), None);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, perp);
        assert!(
            calls[0]
                .1
                .starts_with(&V1SwapPerp::setMarginRatiosModuleCall::SELECTOR)
        );
        assert!(swap_calls(perp, None, None, None).is_empty());
    }

    #[test]
    fn unit_tests_module_swap_swap_calls_orders_fees_ratios_then_price_impact() {
        let perp = Address::repeat_byte(0x11);
        let fees = Address::repeat_byte(0x22);
        let ratios = Address::repeat_byte(0x33);
        let window = Address::repeat_byte(0x44);
        let calls = swap_calls(perp, Some(fees), Some(ratios), Some(window));
        assert_eq!(calls.len(), 3);
        assert!(calls.iter().all(|(to, _)| *to == perp));
        assert_eq!(
            calls[0].1,
            V1SwapPerp::setFeesModuleCall { newFees: fees }.abi_encode()
        );
        assert_eq!(
            calls[1].1,
            V1SwapPerp::setMarginRatiosModuleCall {
                newMarginRatios: ratios
            }
            .abi_encode()
        );
        assert_eq!(
            calls[2].1,
            V1SwapPerp::setPriceImpactModuleCall {
                newPriceImpact: window
            }
            .abi_encode()
        );
        // Perp.sol v1.0.0: setPriceImpactModule(address).
        assert_eq!(
            V1SwapPerp::setPriceImpactModuleCall::SELECTOR,
            alloy::primitives::keccak256("setPriceImpactModule(address)")[..4]
        );

        let only = swap_calls(perp, None, None, Some(window));
        assert_eq!(only.len(), 1);
        assert!(
            only[0]
                .1
                .starts_with(&V1SwapPerp::setPriceImpactModuleCall::SELECTOR)
        );
        let pair = swap_calls(perp, Some(fees), None, Some(window));
        assert_eq!(pair.len(), 2);
        assert!(
            pair[0]
                .1
                .starts_with(&V1SwapPerp::setFeesModuleCall::SELECTOR)
        );
        assert!(
            pair[1]
                .1
                .starts_with(&V1SwapPerp::setPriceImpactModuleCall::SELECTOR)
        );
    }

    #[test]
    fn unit_tests_module_swap_swap_mode_executes_only_for_one_of_one_owner() {
        let signer = Address::repeat_byte(0xaa);
        let other = Address::repeat_byte(0xbb);
        assert_eq!(swap_mode(U256::from(1), &[signer], signer), "execute");
        assert_eq!(
            swap_mode(U256::from(2), &[signer, other], signer),
            "propose"
        );
        assert_eq!(swap_mode(U256::from(1), &[other], signer), "propose");
        assert_eq!(
            swap_mode(U256::from(1), &[signer, other], signer),
            "execute"
        );
    }

    #[test]
    fn unit_tests_module_swap_exec_signature_is_r_s_v() {
        let r = U256::from(7);
        let s = U256::from(9);
        for (parity, v) in [(false, 27_u8), (true, 28_u8)] {
            let bytes = exec_signature(&Signature::new(r, s, parity));
            assert_eq!(bytes.len(), 65);
            assert_eq!(&bytes[..32], &r.to_be_bytes::<32>());
            assert_eq!(&bytes[32..64], &s.to_be_bytes::<32>());
            assert_eq!(bytes[64], v);
        }
    }

    /// A reverted transaction or the Safe's ExecutionFailure event is a failure; the same
    /// event from another contract is not.
    #[test]
    fn unit_tests_module_swap_execution_failed_detects_inner_failure() {
        let safe = Address::repeat_byte(0x5a);
        let other = Address::repeat_byte(0x0b);
        let failure = |address| {
            Log::new_unchecked(
                address,
                vec![SafeOwners::ExecutionFailure::SIGNATURE_HASH],
                Bytes::from(vec![0_u8; 64]),
            )
        };
        assert!(!execution_failed(true, &[], safe));
        assert!(execution_failed(false, &[], safe));
        assert!(execution_failed(true, &[failure(safe)], safe));
        assert!(!execution_failed(true, &[failure(other)], safe));
    }

    #[test]
    fn unit_tests_module_swap_execution_outcome_keeps_unconfirmed_hash() {
        let safe = Address::repeat_byte(0x5a);
        let failure = Log::new_unchecked(
            safe,
            vec![SafeOwners::ExecutionFailure::SIGNATURE_HASH],
            Bytes::from(vec![0_u8; 64]),
        );
        // Sent but not confirmed: report it, never as a failure.
        assert_eq!(execution_outcome(None, safe), Ok(false));
        assert_eq!(execution_outcome(Some((true, &[][..])), safe), Ok(true));
        assert!(execution_outcome(Some((false, &[][..])), safe).is_err());
        assert!(execution_outcome(Some((true, &[failure][..])), safe).is_err());
    }
}
