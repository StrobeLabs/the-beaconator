use crate::test_utils::{AnvilManager, create_simple_test_app_state, load_contract_bytecode};
use alloy::{
    network::{EthereumWallet, TransactionBuilder},
    primitives::{Address, Bytes, U256, aliases::I88},
    providers::{Provider, ProviderBuilder, ext::AnvilApi},
    rpc::types::TransactionRequest,
    sol_types::SolValue,
};
use rocket::{State, http::Status, serde::json::Json};
use the_beaconator::{
    guards::ApiToken,
    models::SafeConfig,
    routes::retirement::{MULTI_SEND_CALL_ONLY, RetirementIntent, RetirementRequest, retire_perp},
};

alloy::sol! {
    #[sol(rpc)]
    interface ExecutionHarness {
        function configure(address module, int88 newRate, uint256 deadline) external;
        function setOwner(address value) external;
        function funding() external view returns (address);
        function rate() external view returns (int88);
        function registered() external view returns (bool);
        function nonce() external view returns (uint256);
    }
}

async fn deploy<P: Provider>(provider: &P, name: &str, args: Vec<u8>) -> Address {
    let mut code = load_contract_bytecode(name).to_vec();
    code.extend(args);
    provider
        .send_transaction(TransactionRequest::default().with_deploy_code(code))
        .await
        .unwrap()
        .get_receipt()
        .await
        .unwrap()
        .contract_address
        .unwrap()
}

/// On a 1-of-1 Safe owned by this service's signer, retiring stops funding and removes the
/// beacon in one executed transaction, without the Safe service.
#[tokio::test]
#[ignore = "requires Anvil, Redis and compiled Solidity fixtures"]
async fn retire_executes_the_whole_batch_on_a_single_owner_safe() {
    let anvil = AnvilManager::new().await;
    let provider = ProviderBuilder::new()
        .wallet(EthereumWallet::from(anvil.deployer_signer()))
        .connect_http(anvil.rpc_url().parse().unwrap());
    let mut app = create_simple_test_app_state().await;
    let chain_id = 421614_u64;
    let perp = deploy(&provider, "RetirementHarness", vec![]).await;
    let safe = deploy(
        &provider,
        "SingleOwnerSafe",
        (app.wallets.signer.address(), U256::from(chain_id)).abi_encode_params(),
    )
    .await;
    let multi_send = deploy(&provider, "MultiSendCallOnly", vec![]).await;
    provider
        .anvil_set_code(
            MULTI_SEND_CALL_ONLY,
            provider.get_code_at(multi_send).await.unwrap(),
        )
        .await
        .unwrap();
    let zero = Address::repeat_byte(0x77);
    provider
        .anvil_set_code(
            zero,
            Bytes::from(hex::decode("600060005260206000f3").unwrap()),
        )
        .await
        .unwrap();
    // SAFETY: this is the only test its filter selects, so no other thread reads the environment.
    unsafe { std::env::set_var("RETIREMENT_ZERO_FUNDING_MODULE", zero.to_string()) };
    app.provider.read_provider = std::sync::Arc::new(
        the_beaconator::services::rpc::RpcConfig::build_read_only_provider(anvil.rpc_url())
            .unwrap(),
    );
    app.provider.rpc_url = anvil.rpc_url().to_string();
    app.provider.chain_id = chain_id;
    app.contracts.perp_factory = perp;
    app.contracts.perpcity_registry = perp;
    app.contracts.safe = Some(SafeConfig {
        address: safe,
        tx_service_url: Some("http://127.0.0.1:1".into()),
        api_key: None,
    });
    let harness = ExecutionHarness::new(perp, &provider);
    for call in [
        harness.setOwner(safe).into_transaction_request(),
        harness
            .configure(app.contracts.funding_module, I88::ONE, U256::ZERO)
            .into_transaction_request(),
    ] {
        provider
            .send_transaction(call)
            .await
            .unwrap()
            .get_receipt()
            .await
            .unwrap();
    }
    let state = State::from(&app);
    let retire = |hash: Option<String>, nonce: Option<u64>| {
        Json(RetirementRequest {
            perp_address: perp.to_string(),
            intent: RetirementIntent::Retire,
            propose: hash.is_some(),
            nonce,
            expected_hash: hash,
            unregister_beacon: true,
            status_only: false,
        })
    };
    let token = || ApiToken("test_token".into());

    let plan = retire_perp(retire(None, None), token(), state)
        .await
        .unwrap()
        .into_inner()
        .data
        .unwrap();
    assert!(plan.batched && plan.includes_beacon && !plan.executed);
    assert_eq!(plan.nonce, Some(0));

    let done = retire_perp(
        retire(plan.proposal_hash.clone(), plan.nonce),
        token(),
        state,
    )
    .await
    .unwrap()
    .into_inner()
    .data
    .unwrap();
    assert!(done.executed && !done.proposed && done.tx_hash.is_some());
    assert_eq!(harness.funding().call().await.unwrap(), zero);
    assert_eq!(harness.rate().call().await.unwrap(), I88::ZERO);
    assert!(!harness.registered().call().await.unwrap());
    let safe_harness = ExecutionHarness::new(safe, &provider);
    assert_eq!(safe_harness.nonce().call().await.unwrap(), U256::ONE);

    // The same request again sends nothing: every step is done.
    let after = retire_perp(retire(None, None), token(), state)
        .await
        .unwrap()
        .into_inner()
        .data
        .unwrap();
    assert!(after.funding_stopped && !after.beacon_registered);
    assert!(after.proposal_hash.is_none());
    let replay = retire_perp(retire(plan.proposal_hash, plan.nonce), token(), state).await;
    assert!(!matches!(&replay, Ok(r) if r.data.as_ref().is_some_and(|d| d.tx_hash.is_some())));
    assert!(replay.is_ok() || replay.unwrap_err() == Status::Conflict);
}
