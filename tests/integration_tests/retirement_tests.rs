use crate::test_utils::{AnvilManager, create_simple_test_app_state, load_contract_bytecode};
use alloy::{
    network::{EthereumWallet, TransactionBuilder},
    primitives::{Address, Bytes, U256, address, hex},
    providers::{Provider, ProviderBuilder, ext::AnvilApi},
    rpc::types::TransactionRequest,
    sol_types::SolCall,
};
use rocket::{State, http::Status, serde::json::Json};
use the_beaconator::{
    guards::ApiToken,
    models::{AppState, SafeConfig, V1Contracts},
    routes::retirement::{RetirementIntent, RetirementRequest, RetirementResponse, retire_perp},
};

alloy::sol! {
    #[sol(rpc)]
    interface Harness {
        function setRegistered(bool value) external;
        function setKnown(bool known) external;
        function setOwner(address value) external;
        function setDisabled(bool value) external;
        function setFundingModule(address module) external;
        function funding() external view returns (address);
        function registered() external view returns (bool);
        function setCapless(bool value) external;
        function cap() external view returns (uint256);
        function lowerTvlCap(uint256 value) external;
    }
}

/// The configured zero module. Every retirement test uses this one address, so the
/// process-wide setting never differs between tests running side by side.
pub(super) const ZERO: Address = address!("0x00000000000000000000000000000000000Fee00");

/// Install a module at ZERO that answers every call with 32 zero bytes, and name it.
pub(super) async fn install_zero_module<P: Provider + AnvilApi<alloy::network::Ethereum>>(
    provider: &P,
) {
    provider
        .anvil_set_code(
            ZERO,
            Bytes::from(hex::decode("600060005260206000f3").unwrap()),
        )
        .await
        .unwrap();
    // SAFETY: every test sets the same value before reading it.
    unsafe { std::env::set_var("RETIREMENT_ZERO_FUNDING_MODULE", ZERO.to_string()) };
}

/// Execute a call as the Safe would: the harness is the Safe. Anvil signs for the
/// impersonated Safe, so the call goes through a provider without a wallet.
async fn as_safe(rpc_url: &str, safe: Address, to: Address, data: Vec<u8>) {
    let provider = ProviderBuilder::new()
        .disable_recommended_fillers()
        .connect_http(rpc_url.parse().unwrap());
    provider.anvil_impersonate_account(safe).await.unwrap();
    provider
        .anvil_set_balance(safe, U256::from(10_u128.pow(18)))
        .await
        .unwrap();
    provider
        .send_transaction(
            TransactionRequest::default()
                .from(safe)
                .to(to)
                .input(Bytes::from(data).into()),
        )
        .await
        .unwrap()
        .get_receipt()
        .await
        .unwrap();
    provider
        .anvil_stop_impersonating_account(safe)
        .await
        .unwrap();
}

pub(super) fn request(perp: Address, intent: RetirementIntent) -> Json<RetirementRequest> {
    Json(RetirementRequest {
        perp_address: perp.to_string(),
        intent,
        propose: false,
        nonce: Some(7),
        expected_hash: None,
        unregister_beacon: false,
        status_only: false,
    })
}

pub(super) fn retire(perp: Address, unregister_beacon: bool) -> Json<RetirementRequest> {
    let mut req = request(perp, RetirementIntent::Retire);
    req.unregister_beacon = unregister_beacon;
    req
}

/// The harness plays the v1 perp, its factory and hook, the registry and the Safe.
pub(super) async fn harness_app(rpc_url: &str, harness: Address) -> AppState {
    let mut app = create_simple_test_app_state().await;
    app.provider.read_provider = std::sync::Arc::new(
        the_beaconator::services::rpc::RpcConfig::build_read_only_provider(rpc_url).unwrap(),
    );
    app.provider.chain_id = 42161;
    app.contracts.perp_factory = harness;
    app.contracts.legacy_perp_factories = Vec::new();
    app.contracts.perpcity_registry = harness;
    app.contracts.v1 = Some(V1Contracts {
        perp_factory: harness,
        ecdsa_verifier_factory: Address::ZERO,
        identity_beacon_factory: Address::ZERO,
        fees_module: Address::ZERO,
        funding_module: Address::ZERO,
        margin_ratios_module: Address::ZERO,
        price_impact_module: Address::ZERO,
        pricing_module: Address::ZERO,
        margin_ratios_allowed: Vec::new(),
        fees_allowed: Vec::new(),
        price_impact_allowed: Vec::new(),
        liquidation_buffer_bps: 150,
    });
    app.contracts.safe = Some(SafeConfig {
        address: harness,
        tx_service_url: Some("http://127.0.0.1:1".into()),
        api_key: None,
    });
    app
}

pub(super) async fn call(
    state: &State<AppState>,
    req: Json<RetirementRequest>,
) -> Result<RetirementResponse, Status> {
    retire_perp(req, ApiToken("test_token".into()), state)
        .await
        .map(|response| response.into_inner().data.unwrap())
}

pub(super) async fn deploy_harness<P: Provider>(provider: &P) -> Address {
    provider
        .send_transaction(
            TransactionRequest::default()
                .with_deploy_code(load_contract_bytecode("RetirementHarness")),
        )
        .await
        .unwrap()
        .get_receipt()
        .await
        .unwrap()
        .contract_address
        .unwrap()
}

/// Funding stops first, through the zero module; the beacon goes only after, when asked.
#[tokio::test]
#[ignore = "requires Anvil and compiled Solidity fixtures"]
async fn v1_retirement_stops_funding_before_removing_the_beacon() {
    let anvil = AnvilManager::new().await;
    let provider = ProviderBuilder::new()
        .wallet(EthereumWallet::from(anvil.deployer_signer()))
        .connect_http(anvil.rpc_url().parse().unwrap());
    install_zero_module(&provider).await;
    let perp = deploy_harness(&provider).await;
    let harness = Harness::new(perp, &provider);
    let app = harness_app(anvil.rpc_url(), perp).await;
    let state = State::from(&app);

    // The first step stops funding, as one exact proposal.
    let plan = call(state, retire(perp, true)).await.unwrap();
    assert_eq!(plan.step, "stop_funding");
    assert!(!plan.funding_stopped && !plan.includes_beacon);
    assert!(plan.proposal_hash.is_some());
    assert_eq!(
        call(state, request(perp, RetirementIntent::Funding))
            .await
            .unwrap()
            .proposal_hash,
        plan.proposal_hash
    );
    // The beacon cannot go while funding runs.
    assert_eq!(
        call(state, request(perp, RetirementIntent::Beacon))
            .await
            .unwrap_err(),
        Status::Conflict
    );

    // A status check never asks the Safe service for a nonce...
    let mut observe = retire(perp, true);
    observe.nonce = None;
    observe.status_only = true;
    let observed = call(state, observe).await.unwrap();
    assert_eq!(observed.step, "stop_funding");
    assert!(observed.nonce.is_none() && observed.proposal_hash.is_none());
    // ...while allocating one needs it, and it is unreachable here.
    let mut fresh = retire(perp, true);
    fresh.nonce = None;
    assert_eq!(call(state, fresh).await.unwrap_err(), Status::BadGateway);
    let mut contradictory = retire(perp, true);
    contradictory.status_only = true;
    contradictory.propose = true;
    assert_eq!(
        call(state, contradictory).await.unwrap_err(),
        Status::BadRequest
    );
    let mut wrong = retire(perp, true);
    wrong.propose = true;
    wrong.expected_hash = Some(format!("0x{}", "00".repeat(32)));
    assert_eq!(call(state, wrong).await.unwrap_err(), Status::Conflict);
    // The exact hash simulates as the Safe and reaches the (unreachable) service.
    let mut propose = retire(perp, true);
    propose.propose = true;
    propose.expected_hash = plan.proposal_hash.clone();
    assert_eq!(call(state, propose).await.unwrap_err(), Status::BadGateway);

    // The Safe executes the funding stop.
    as_safe(
        anvil.rpc_url(),
        perp,
        perp,
        Harness::setFundingModuleCall { module: ZERO }.abi_encode(),
    )
    .await;
    assert_eq!(harness.funding().call().await.unwrap(), ZERO);
    let stopped = call(state, request(perp, RetirementIntent::Funding))
        .await
        .unwrap();
    assert_eq!(stopped.step, "funding_stopped");
    assert!(stopped.funding_stopped && stopped.proposal_hash.is_none());

    // Retire keeps the beacon until asked: outside positions settle against its index.
    let kept = call(state, retire(perp, false)).await.unwrap();
    assert_eq!(kept.step, "retired");
    assert!(kept.proposal_hash.is_none() && kept.beacon_registered);
    let beacon = call(state, retire(perp, true)).await.unwrap();
    assert_eq!(beacon.step, "unregister_beacon");
    assert!(beacon.includes_beacon && beacon.proposal_hash.is_some());
    let mut propose = retire(perp, true);
    propose.propose = true;
    propose.expected_hash = beacon.proposal_hash.clone();
    assert_eq!(call(state, propose).await.unwrap_err(), Status::BadGateway);

    harness
        .setRegistered(false)
        .send()
        .await
        .unwrap()
        .get_receipt()
        .await
        .unwrap();
    let done = call(state, retire(perp, true)).await.unwrap();
    assert_eq!(done.step, "retired");
    assert!(done.funding_stopped && !done.beacon_registered);
    assert_eq!(
        call(state, request(perp, RetirementIntent::Beacon))
            .await
            .unwrap()
            .step,
        "beacon_stopped"
    );
}

/// A module that does not answer v1's funding call with zero would revert every
/// accrual on the market, so it is never proposed.
#[tokio::test]
#[ignore = "requires Anvil and compiled Solidity fixtures"]
async fn v1_retirement_refuses_a_module_that_does_not_answer_zero() {
    let anvil = AnvilManager::new().await;
    let provider = ProviderBuilder::new()
        .wallet(EthereumWallet::from(anvil.deployer_signer()))
        .connect_http(anvil.rpc_url().parse().unwrap());
    install_zero_module(&provider).await;
    // A reverting module: PUSH0 PUSH0 REVERT.
    provider
        .anvil_set_code(ZERO, Bytes::from(hex::decode("5f5ffd").unwrap()))
        .await
        .unwrap();
    let perp = deploy_harness(&provider).await;
    let app = harness_app(anvil.rpc_url(), perp).await;
    let state = State::from(&app);
    assert_eq!(
        call(state, retire(perp, true)).await.unwrap_err(),
        Status::Conflict
    );
    // A status read still reports the step: the Delist tab polls it.
    let mut observe = retire(perp, true);
    observe.nonce = None;
    observe.status_only = true;
    let observed = call(state, observe).await.unwrap();
    assert_eq!(observed.step, "stop_funding");
    assert!(observed.proposal_hash.is_none());
}

/// Only a v1 perp governed and owned by the Safe, with its setter intact, is retired here.
#[tokio::test]
#[ignore = "requires Anvil and compiled Solidity fixtures"]
async fn v1_retirement_refuses_unknown_foreign_or_abdicated_perps() {
    let anvil = AnvilManager::new().await;
    let provider = ProviderBuilder::new()
        .wallet(EthereumWallet::from(anvil.deployer_signer()))
        .connect_http(anvil.rpc_url().parse().unwrap());
    install_zero_module(&provider).await;
    let perp = deploy_harness(&provider).await;
    let harness = Harness::new(perp, &provider);
    let app = harness_app(anvil.rpc_url(), perp).await;
    let state = State::from(&app);

    harness
        .setDisabled(true)
        .send()
        .await
        .unwrap()
        .get_receipt()
        .await
        .unwrap();
    assert_eq!(
        call(state, retire(perp, true)).await.unwrap_err(),
        Status::Conflict
    );
    harness
        .setDisabled(false)
        .send()
        .await
        .unwrap()
        .get_receipt()
        .await
        .unwrap();
    harness
        .setOwner(Address::repeat_byte(0x42))
        .send()
        .await
        .unwrap()
        .get_receipt()
        .await
        .unwrap();
    assert_eq!(
        call(state, retire(perp, true)).await.unwrap_err(),
        Status::Conflict
    );
    harness
        .setKnown(false)
        .send()
        .await
        .unwrap()
        .get_receipt()
        .await
        .unwrap();
    assert_eq!(
        call(state, retire(perp, true)).await.unwrap_err(),
        Status::BadRequest
    );
    assert!(harness.registered().call().await.unwrap());
}

/// The cap is its own step: one exact `lowerTvlCap(0)` proposal, whatever the funding
/// state, and nothing to do once the cap reads zero.
#[tokio::test]
#[ignore = "requires Anvil and compiled Solidity fixtures"]
async fn v1_retirement_caps_tvl_as_its_own_step() {
    let anvil = AnvilManager::new().await;
    let provider = ProviderBuilder::new()
        .wallet(EthereumWallet::from(anvil.deployer_signer()))
        .connect_http(anvil.rpc_url().parse().unwrap());
    install_zero_module(&provider).await;
    let perp = deploy_harness(&provider).await;
    let harness = Harness::new(perp, &provider);
    let app = harness_app(anvil.rpc_url(), perp).await;
    let state = State::from(&app);

    let plan = call(state, request(perp, RetirementIntent::Cap))
        .await
        .unwrap();
    assert_eq!(plan.step, "cap_tvl");
    assert!(!plan.tvl_capped && !plan.funding_stopped && !plan.includes_beacon);
    assert_eq!(plan.tvl_cap, Some(U256::MAX.to_string()));
    assert!(plan.proposal_hash.is_some());
    // The cap and the funding stop are different calls, so different hashes.
    let funding = call(state, request(perp, RetirementIntent::Funding))
        .await
        .unwrap();
    assert_ne!(funding.proposal_hash, plan.proposal_hash);
    assert!(!funding.tvl_capped);

    // A status read reports the step and builds nothing.
    let mut observe = request(perp, RetirementIntent::Cap);
    observe.nonce = None;
    observe.status_only = true;
    let observed = call(state, observe).await.unwrap();
    assert_eq!(observed.step, "cap_tvl");
    assert!(observed.nonce.is_none() && observed.proposal_hash.is_none());

    let mut wrong = request(perp, RetirementIntent::Cap);
    wrong.propose = true;
    wrong.expected_hash = Some(format!("0x{}", "00".repeat(32)));
    assert_eq!(call(state, wrong).await.unwrap_err(), Status::Conflict);
    // The exact hash simulates as the Safe and reaches the (unreachable) service.
    let mut propose = request(perp, RetirementIntent::Cap);
    propose.propose = true;
    propose.expected_hash = plan.proposal_hash.clone();
    assert_eq!(call(state, propose).await.unwrap_err(), Status::BadGateway);

    // The Safe executes the cap.
    as_safe(
        anvil.rpc_url(),
        perp,
        perp,
        Harness::lowerTvlCapCall { value: U256::ZERO }.abi_encode(),
    )
    .await;
    assert_eq!(harness.cap().call().await.unwrap(), U256::ZERO);
    let capped = call(state, request(perp, RetirementIntent::Cap))
        .await
        .unwrap();
    assert_eq!(capped.step, "tvl_capped");
    assert!(capped.tvl_capped && capped.proposal_hash.is_none());
    assert_eq!(capped.tvl_cap, Some("0".into()));
    // Every intent reports the cap; the funding stop is still ahead.
    let retire = call(state, retire(perp, true)).await.unwrap();
    assert_eq!(retire.step, "stop_funding");
    assert!(retire.tvl_capped);
}

/// A perp that predates the cap reports it as unavailable and proposes nothing; an
/// abdicated cap setter is refused.
#[tokio::test]
#[ignore = "requires Anvil and compiled Solidity fixtures"]
async fn v1_retirement_cap_refuses_capless_or_abdicated_perps() {
    let anvil = AnvilManager::new().await;
    let provider = ProviderBuilder::new()
        .wallet(EthereumWallet::from(anvil.deployer_signer()))
        .connect_http(anvil.rpc_url().parse().unwrap());
    install_zero_module(&provider).await;
    let perp = deploy_harness(&provider).await;
    let harness = Harness::new(perp, &provider);
    let app = harness_app(anvil.rpc_url(), perp).await;
    let state = State::from(&app);

    harness
        .setCapless(true)
        .send()
        .await
        .unwrap()
        .get_receipt()
        .await
        .unwrap();
    let unavailable = call(state, request(perp, RetirementIntent::Cap))
        .await
        .unwrap();
    assert_eq!(unavailable.step, "cap_unavailable");
    assert!(!unavailable.tvl_capped && unavailable.tvl_cap.is_none());
    assert!(unavailable.proposal_hash.is_none());
    // The other steps still work on such a perp.
    let funding = call(state, retire(perp, true)).await.unwrap();
    assert_eq!(funding.step, "stop_funding");
    assert!(funding.proposal_hash.is_some() && funding.tvl_cap.is_none());

    harness
        .setCapless(false)
        .send()
        .await
        .unwrap()
        .get_receipt()
        .await
        .unwrap();
    harness
        .setDisabled(true)
        .send()
        .await
        .unwrap()
        .get_receipt()
        .await
        .unwrap();
    assert_eq!(
        call(state, request(perp, RetirementIntent::Cap))
            .await
            .unwrap_err(),
        Status::Conflict
    );
    // A status read still reports the step: the Delist tab polls it.
    let mut observe = request(perp, RetirementIntent::Cap);
    observe.nonce = None;
    observe.status_only = true;
    assert_eq!(call(state, observe).await.unwrap().step, "cap_tvl");
}
