use crate::test_utils::{AnvilManager, create_simple_test_app_state, load_contract_bytecode};
use alloy::{
    network::{EthereumWallet, TransactionBuilder},
    primitives::{Address, aliases::I88},
    providers::{Provider, ProviderBuilder},
    rpc::types::TransactionRequest,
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
        function setRate(int88 value) external;
        function setRegistered(bool value) external;
        function setKnown(bool known) external;
        function setOwner(address value) external;
        function registered() external view returns (bool);
    }
}

fn request(perp: Address, intent: RetirementIntent) -> Json<RetirementRequest> {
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

fn retire(perp: Address, unregister_beacon: bool) -> Json<RetirementRequest> {
    let mut req = request(perp, RetirementIntent::Retire);
    req.unregister_beacon = unregister_beacon;
    req
}

/// The harness plays the v1 perp, its factory and hook, the registry and the Safe.
async fn harness_app(rpc_url: &str, harness: Address) -> AppState {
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
    });
    app.contracts.safe = Some(SafeConfig {
        address: harness,
        tx_service_url: Some("http://127.0.0.1:1".into()),
        api_key: None,
    });
    app
}

async fn call(
    state: &State<AppState>,
    req: Json<RetirementRequest>,
) -> Result<RetirementResponse, Status> {
    retire_perp(req, ApiToken("test_token".into()), state)
        .await
        .map(|response| response.into_inner().data.unwrap())
}

async fn deploy_harness<P: Provider>(provider: &P) -> Address {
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

/// A v1 retirement removes the beacon without waiting on funding, binds the exact
/// proposal, and simulates it as the Safe before submitting.
#[tokio::test]
#[ignore = "requires Anvil and compiled Solidity fixtures"]
async fn v1_retirement_removes_the_beacon_whatever_the_funding_rate() {
    let anvil = AnvilManager::new().await;
    let provider = ProviderBuilder::new()
        .wallet(EthereumWallet::from(anvil.deployer_signer()))
        .connect_http(anvil.rpc_url().parse().unwrap());
    let perp = deploy_harness(&provider).await;
    let harness = Harness::new(perp, &provider);
    let app = harness_app(anvil.rpc_url(), perp).await;
    let state = State::from(&app);

    // Funding is reported, never proposed: an operator stops it.
    let funding = call(state, request(perp, RetirementIntent::Funding))
        .await
        .unwrap();
    assert_eq!(funding.step, "funding_manual");
    assert!(funding.funding_manual && !funding.funding_stopped);
    assert!(funding.proposal_hash.is_none());

    // Beacon removal does not wait for funding.
    let beacon = call(state, request(perp, RetirementIntent::Beacon))
        .await
        .unwrap();
    assert_eq!(beacon.step, "unregister_beacon");
    assert!(beacon.includes_beacon && !beacon.batched);
    assert!(beacon.proposal_hash.is_some());

    // Retire removes the beacon only when asked; a shared beacon stays.
    let kept = call(state, retire(perp, false)).await.unwrap();
    assert_eq!(kept.step, "retired");
    assert!(kept.proposal_hash.is_none());
    let plan = call(state, retire(perp, true)).await.unwrap();
    assert_eq!(plan.step, "unregister_beacon");
    assert_eq!(plan.proposal_hash, beacon.proposal_hash);

    // A status check never asks the Safe service for a nonce...
    let mut observe = retire(perp, true);
    observe.nonce = None;
    observe.status_only = true;
    let observed = call(state, observe).await.unwrap();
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

    // After the Safe executes, the market is retired whatever the funding rate.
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
    assert!(!done.beacon_registered && !done.funding_stopped);
    assert_eq!(
        call(state, request(perp, RetirementIntent::Beacon))
            .await
            .unwrap()
            .step,
        "beacon_stopped"
    );

    // An operator's funding stop shows up in the report.
    harness
        .setRate(I88::ZERO)
        .send()
        .await
        .unwrap()
        .get_receipt()
        .await
        .unwrap();
    let stopped = call(state, request(perp, RetirementIntent::Funding))
        .await
        .unwrap();
    assert_eq!(stopped.step, "funding_stopped");
    assert!(stopped.funding_stopped);
}

/// Only a v1 perp owned by the Safe is retired here.
#[tokio::test]
#[ignore = "requires Anvil and compiled Solidity fixtures"]
async fn v1_retirement_refuses_unknown_or_foreign_perps() {
    let anvil = AnvilManager::new().await;
    let provider = ProviderBuilder::new()
        .wallet(EthereumWallet::from(anvil.deployer_signer()))
        .connect_http(anvil.rpc_url().parse().unwrap());
    let perp = deploy_harness(&provider).await;
    let harness = Harness::new(perp, &provider);
    let app = harness_app(anvil.rpc_url(), perp).await;
    let state = State::from(&app);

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
