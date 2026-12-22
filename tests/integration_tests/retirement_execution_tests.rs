use super::retirement_tests::{
    Harness, ZERO, call, deploy_harness, harness_app, install_zero_module, request, retire,
};
use crate::test_utils::{AnvilManager, load_contract_bytecode};
use alloy::{
    network::{EthereumWallet, TransactionBuilder},
    primitives::U256,
    providers::{Provider, ProviderBuilder},
    rpc::types::TransactionRequest,
    sol_types::SolValue,
};
use rocket::State;
use the_beaconator::{
    models::SafeConfig,
    routes::retirement::{RetirementIntent, RetirementResponse},
};

/// On a 1-of-1 Safe owned by this service's signer (testnet), each step executes
/// directly, without the Safe service: funding first, the beacon after.
#[tokio::test]
#[ignore = "requires Anvil, Redis and compiled Solidity fixtures"]
async fn v1_retirement_executes_each_step_on_a_single_owner_safe() {
    let anvil = AnvilManager::new().await;
    let provider = ProviderBuilder::new()
        .wallet(EthereumWallet::from(anvil.deployer_signer()))
        .connect_http(anvil.rpc_url().parse().unwrap());
    install_zero_module(&provider).await;
    let perp = deploy_harness(&provider).await;
    let mut app = harness_app(anvil.rpc_url(), perp).await;
    app.provider.rpc_url = anvil.rpc_url().to_string();
    let mut code = load_contract_bytecode("SingleOwnerSafe").to_vec();
    code.extend(
        (
            app.wallets.signer.address(),
            U256::from(app.provider.chain_id),
        )
            .abi_encode_params(),
    );
    let safe = provider
        .send_transaction(TransactionRequest::default().with_deploy_code(code))
        .await
        .unwrap()
        .get_receipt()
        .await
        .unwrap()
        .contract_address
        .unwrap();
    app.contracts.safe = Some(SafeConfig {
        address: safe,
        tx_service_url: Some("http://127.0.0.1:1".into()),
        api_key: None,
    });
    let harness = Harness::new(perp, &provider);
    harness
        .setOwner(safe)
        .send()
        .await
        .unwrap()
        .get_receipt()
        .await
        .unwrap();
    let state = State::from(&app);
    let run = |unregister: bool, plan: Option<RetirementResponse>| {
        let mut req = retire(perp, unregister);
        req.nonce = plan.as_ref().and_then(|p| p.nonce);
        req.propose = plan.is_some();
        req.expected_hash = plan.and_then(|p| p.proposal_hash);
        req
    };

    // The plan takes the Safe's own nonce: the Safe service is unreachable here.
    let plan = call(state, run(true, None)).await.unwrap();
    assert_eq!(plan.step, "stop_funding");
    assert_eq!(plan.nonce, Some(0));
    let done = call(state, run(true, Some(plan))).await.unwrap();
    assert!(done.executed && !done.proposed && done.tx_hash.is_some());
    assert_eq!(harness.funding().call().await.unwrap(), ZERO);
    assert!(
        harness.registered().call().await.unwrap(),
        "the beacon stays"
    );

    // Once delisted, the beacon goes as its own executed step.
    let plan = call(state, run(true, None)).await.unwrap();
    assert_eq!(plan.step, "unregister_beacon");
    assert_eq!(plan.nonce, Some(1));
    let done = call(state, run(true, Some(plan))).await.unwrap();
    assert!(done.executed && done.includes_beacon);
    assert!(!harness.registered().call().await.unwrap());

    let after = call(state, run(true, None)).await.unwrap();
    assert_eq!(after.step, "retired");
    assert!(after.proposal_hash.is_none());

    // The cap executes the same way, at the Safe's next nonce.
    let cap = |plan: Option<RetirementResponse>| {
        let mut req = request(perp, RetirementIntent::Cap);
        req.nonce = plan.as_ref().and_then(|p| p.nonce);
        req.propose = plan.is_some();
        req.expected_hash = plan.and_then(|p| p.proposal_hash);
        req
    };
    let plan = call(state, cap(None)).await.unwrap();
    assert_eq!(plan.step, "cap_tvl");
    assert_eq!(plan.nonce, Some(2));
    let done = call(state, cap(Some(plan))).await.unwrap();
    assert!(done.executed && !done.proposed);
    assert_eq!(harness.cap().call().await.unwrap(), U256::ZERO);
    let after = call(state, cap(None)).await.unwrap();
    assert_eq!(after.step, "tvl_capped");
    assert!(after.tvl_capped && after.proposal_hash.is_none());
}
