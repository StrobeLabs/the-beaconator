//! The liquidation rule through the routes, on a mocked chain: `MockChain` answers each
//! `eth_call` by (contract, selector) and records which it was asked, so a test can show
//! which module's values the rule read.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use alloy::primitives::{Address, B256, U256};
use alloy::providers::ProviderBuilder;
use alloy::rpc::client::RpcClient;
use alloy::rpc::json_rpc::{
    ErrorPayload, RequestPacket, Response, ResponsePacket, ResponsePayload, SerializedRequest,
};
use alloy::sol_types::{SolCall, SolValue};
use alloy::transports::{TransportError, TransportFut};
use rocket::State;
use rocket::http::Status;
use rocket::serde::json::Json;
use serde_json::value::RawValue;

use the_beaconator::ReadOnlyProvider;
use the_beaconator::guards::ApiToken;
use the_beaconator::models::{AppState, DeployV1PerpForBeaconRequest, SafeConfig, V1Contracts};
use the_beaconator::routes::module_swap::{SwapModulesRequest, V1SwapPerp, swap_v1_modules};
use the_beaconator::routes::perp::deploy_v1_perp_for_beacon_endpoint;
use the_beaconator::routes::{
    IFeesV1, IMarginRatiosV1, IPerpFactory, IPerpFactoryV1, IPerpGuardHookV1, IPerpV1,
    IPriceImpactV1,
};

type Key = (Address, [u8; 4]);

/// An RPC endpoint that answers `eth_call` from a table and records every call.
#[derive(Clone, Default)]
struct MockChain {
    answers: Arc<Mutex<HashMap<Key, Vec<u8>>>>,
    seen: Arc<Mutex<Vec<Key>>>,
}

impl MockChain {
    fn on<C: SolCall>(&self, to: Address, ret: Vec<u8>) {
        self.answers.lock().unwrap().insert((to, C::SELECTOR), ret);
    }

    fn asked<C: SolCall>(&self, to: Address) -> bool {
        self.seen.lock().unwrap().contains(&(to, C::SELECTOR))
    }

    fn provider(&self) -> Arc<ReadOnlyProvider> {
        Arc::new(ProviderBuilder::new().connect_client(RpcClient::new(self.clone(), true)))
    }

    fn answer(&self, req: &SerializedRequest) -> Response {
        let params: serde_json::Value = req
            .params()
            .map(|p| serde_json::from_str(p.get()).unwrap())
            .unwrap_or_default();
        let result = match req.method() {
            "eth_getBlockByNumber" => Ok(block_json()),
            "eth_call" => {
                let tx = &params[0];
                let to: Address = tx["to"].as_str().unwrap().parse().unwrap();
                let data = tx["input"].as_str().or(tx["data"].as_str()).unwrap();
                let data = alloy::hex::decode(data).unwrap();
                let key = (to, data[..4].try_into().unwrap());
                self.seen.lock().unwrap().push(key);
                match self.answers.lock().unwrap().get(&key) {
                    Some(ret) => Ok(format!("\"0x{}\"", alloy::hex::encode(ret))),
                    None => Err(format!("no mock for {to} 0x{}", alloy::hex::encode(key.1))),
                }
            }
            other => Err(format!("no mock for {other}")),
        };
        Response {
            id: req.id().clone(),
            payload: match result {
                Ok(json) => ResponsePayload::Success(RawValue::from_string(json).unwrap()),
                Err(message) => ResponsePayload::Failure(ErrorPayload {
                    code: -32000,
                    message: message.into(),
                    data: None,
                }),
            },
        }
    }
}

impl tower::Service<RequestPacket> for MockChain {
    type Response = ResponsePacket;
    type Error = TransportError;
    type Future = TransportFut<'static>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: RequestPacket) -> Self::Future {
        let response = match req {
            RequestPacket::Single(r) => ResponsePacket::Single(self.answer(&r)),
            RequestPacket::Batch(rs) => {
                ResponsePacket::Batch(rs.iter().map(|r| self.answer(r)).collect())
            }
        };
        Box::pin(async move { Ok(response) })
    }
}

fn block_json() -> String {
    let mut block = alloy::rpc::types::Block::<alloy::rpc::types::Transaction>::default();
    block.header.inner.number = 100;
    serde_json::to_string(&block).unwrap()
}

const FACTORY: Address = Address::repeat_byte(0xfa);
const HOOK: Address = Address::repeat_byte(0x40);
const PERP: Address = Address::repeat_byte(0x11);
const SAFE: Address = Address::repeat_byte(0x5a);
/// The live Fees module of every perp (maxSwapFee 5100, liqFee 10000).
const FEES_LIVE: Address = Address::repeat_byte(0xf1);
/// A cheaper fee tier (maxSwapFee 3600, liqFee 5000).
const FEES_CHEAP: Address = Address::repeat_byte(0xf2);
/// 10x: taker liq 7%, maker liq 90%.
const RATIOS_10X: Address = Address::repeat_byte(0xa0);
const WINDOW_2: Address = Address::repeat_byte(0xb2);
const WINDOW_3: Address = Address::repeat_byte(0xb3);
const WINDOW_6: Address = Address::repeat_byte(0xb6);

fn pct_wad(pct: u64) -> U256 {
    U256::from(pct) * U256::from(10_000_000_000_000_000_u64)
}

/// Module values, plus a v1 perp `PERP` with `installed` modules.
fn chain(installed: (Address, Address, Address)) -> MockChain {
    let chain = MockChain::default();
    for (fees, max_swap, liq_fee) in [(FEES_LIVE, 5_100, 10_000), (FEES_CHEAP, 3_600, 5_000)] {
        chain.on::<IFeesV1::maxSwapFeeCall>(fees, U256::from(max_swap).abi_encode());
        chain.on::<IFeesV1::liqFeeCall>(fees, U256::from(liq_fee).abi_encode());
    }
    let ratios = |init: u64, liq: u64, backstop: u64| {
        (U256::from(init), U256::from(liq), U256::from(backstop)).abi_encode_params()
    };
    chain.on::<IMarginRatiosV1::takerMarginRatiosCall>(RATIOS_10X, ratios(100_000, 70_000, 40_000));
    chain.on::<IMarginRatiosV1::makerMarginRatiosCall>(
        RATIOS_10X,
        ratios(1_000_000, 900_000, 800_000),
    );
    let none_pending = [U256::ZERO; 4].abi_encode_params();
    chain.on::<IMarginRatiosV1::pendingTakerRatiosCall>(RATIOS_10X, none_pending.clone());
    chain.on::<IMarginRatiosV1::pendingMakerRatiosCall>(RATIOS_10X, none_pending);
    chain.on::<IMarginRatiosV1::ownerCall>(RATIOS_10X, SAFE.abi_encode());
    for (window, pct) in [(WINDOW_2, 2), (WINDOW_3, 3), (WINDOW_6, 6)] {
        chain.on::<IPriceImpactV1::priceImpactBoundCall>(window, pct_wad(pct).abi_encode());
    }

    // `PERP` is a v1 perp: not on the old factory, a member of the v1 factory's hook.
    let old_factory = Address::repeat_byte(0x01);
    chain.on::<IPerpFactory::perpsCall>(old_factory, false.abi_encode());
    chain.on::<IPerpFactoryV1::PERP_GUARD_HOOKCall>(FACTORY, HOOK.abi_encode());
    chain.on::<IPerpV1::poolIdCall>(PERP, B256::repeat_byte(0x77).abi_encode());
    chain.on::<IPerpGuardHookV1::perpsCall>(HOOK, PERP.abi_encode());
    let (fees, ratios, window) = installed;
    let modules = V1SwapPerp::Modules {
        beacon: Address::repeat_byte(0xbe),
        fees,
        funding: Address::repeat_byte(0xfd),
        marginRatios: ratios,
        priceImpact: window,
        pricing: Address::repeat_byte(0x9c),
    };
    chain.on::<V1SwapPerp::modulesCall>(PERP, modules.abi_encode());
    // Not the Safe: a swap that passes the rule stops here, before any Safe read.
    chain.on::<V1SwapPerp::governorCall>(PERP, Address::repeat_byte(0x66).abi_encode());
    chain
}

/// v1 with the given defaults; `FEES_CHEAP` and the 3% window are allowlisted.
async fn state(
    chain: &MockChain,
    chain_id: u64,
    defaults: (Address, Address, Address),
) -> AppState {
    let mut state = crate::test_utils::create_simple_test_app_state().await;
    state.provider.chain_id = chain_id;
    state.provider.read_provider = chain.provider();
    state.contracts.perp_factory = Address::repeat_byte(0x01);
    state.contracts.legacy_perp_factories = Vec::new();
    let (fees, ratios, window) = defaults;
    state.contracts.v1 = Some(V1Contracts {
        perp_factory: FACTORY,
        ecdsa_verifier_factory: Address::ZERO,
        identity_beacon_factory: Address::ZERO,
        fees_module: fees,
        funding_module: Address::repeat_byte(0xfd),
        margin_ratios_module: ratios,
        price_impact_module: window,
        pricing_module: Address::repeat_byte(0x9c),
        margin_ratios_allowed: Vec::new(),
        fees_allowed: vec![FEES_CHEAP],
        price_impact_allowed: vec![WINDOW_3],
        liquidation_buffer_bps: 150,
    });
    state.contracts.safe = Some(SafeConfig {
        address: SAFE,
        tx_service_url: None,
        api_key: None,
    });
    state
}

fn swap(fees: Option<Address>, window: Option<Address>) -> Json<SwapModulesRequest> {
    Json(SwapModulesRequest {
        perp_address: PERP.to_string(),
        fees_module: fees.map(|m| m.to_string()),
        margin_ratios_module: None,
        price_impact_module: window.map(|m| m.to_string()),
        execute: false,
        nonce: None,
        expected_hash: None,
    })
}

const INSTALLED: (Address, Address, Address) = (FEES_LIVE, RATIOS_10X, WINDOW_2);

/// A PriceImpact swap is checked with the installed Fees and MarginRatios modules and the
/// new window: 3 + 1.51 × 1.03 + 1 + 1.5 = 7.0553% > 7%.
#[tokio::test]
async fn unit_tests_v1_rule_swap_reads_the_new_window_and_the_installed_rest() {
    let chain = chain(INSTALLED);
    let app = state(&chain, 421614, INSTALLED).await;
    let err = swap_v1_modules(
        swap(None, Some(WINDOW_3)),
        ApiToken("t".into()),
        State::from(&app),
    )
    .await
    .unwrap_err();
    assert_eq!(err.0, Status::UnprocessableEntity);
    let message = &err.1.message;
    assert!(
        message.contains("required taker liquidation ratio 70553, actual 70000"),
        "{message}"
    );
    assert!(chain.asked::<IFeesV1::maxSwapFeeCall>(FEES_LIVE));
    assert!(chain.asked::<IMarginRatiosV1::takerMarginRatiosCall>(RATIOS_10X));
    assert!(chain.asked::<IMarginRatiosV1::makerMarginRatiosCall>(RATIOS_10X));
    assert!(chain.asked::<IMarginRatiosV1::pendingTakerRatiosCall>(RATIOS_10X));
    assert!(chain.asked::<IPriceImpactV1::priceImpactBoundCall>(WINDOW_3));
    assert!(!chain.asked::<IPriceImpactV1::priceImpactBoundCall>(WINDOW_2));
}

/// A Fees swap is checked with the new Fees module and the installed window: it passes the
/// rule and stops at the governor check that follows.
#[tokio::test]
async fn unit_tests_v1_rule_swap_reads_the_new_fees_and_the_installed_window() {
    let chain = chain(INSTALLED);
    let app = state(&chain, 421614, INSTALLED).await;
    let err = swap_v1_modules(
        swap(Some(FEES_CHEAP), None),
        ApiToken("t".into()),
        State::from(&app),
    )
    .await
    .unwrap_err();
    assert_eq!(err.0, Status::Conflict, "{}", err.1.message);
    assert!(
        err.1.message.contains("is not the Safe"),
        "{}",
        err.1.message
    );
    assert!(chain.asked::<IFeesV1::maxSwapFeeCall>(FEES_CHEAP));
    assert!(!chain.asked::<IFeesV1::maxSwapFeeCall>(FEES_LIVE));
    assert!(chain.asked::<IPriceImpactV1::priceImpactBoundCall>(WINDOW_2));
}

fn create_request() -> Json<DeployV1PerpForBeaconRequest> {
    Json(DeployV1PerpForBeaconRequest {
        beacon_address: Address::repeat_byte(0xbe).to_string(),
        owner: Address::repeat_byte(0x0e).to_string(),
        governor: SAFE.to_string(),
        ema_window: 3600,
        latency: 3600,
        salt: None,
        withdrawal_capacity: "0".into(),
        withdrawal_refill_per_second: "0".into(),
        withdrawal_challenge_window: 86_400,
        margin_ratios_module: None,
        leverage: None,
        fees_module: None,
        price_impact_module: None,
    })
}

/// Creation with no tier named still checks the default set: a 6% default window on 10x
/// needs 6 + 1.51 × 1.06 + 1 + 1.5 = 10.1006%.
#[tokio::test]
async fn unit_tests_v1_rule_create_checks_the_default_modules() {
    let chain = chain(INSTALLED);
    let app = state(&chain, 31337, (FEES_LIVE, RATIOS_10X, WINDOW_6)).await;
    let response = deploy_v1_perp_for_beacon_endpoint(
        create_request(),
        ApiToken("t".into()),
        State::from(&app),
    )
    .await
    .unwrap();
    assert!(!response.success);
    assert!(
        response
            .message
            .contains("required taker liquidation ratio 101006, actual 70000"),
        "{}",
        response.message
    );
    assert!(chain.asked::<IFeesV1::maxSwapFeeCall>(FEES_LIVE));
    assert!(chain.asked::<IPriceImpactV1::priceImpactBoundCall>(WINDOW_6));
}

/// Serves one HTTP request with `body` (a mocked Safe Transaction Service) and returns its
/// base URL and the request line it got.
async fn serve_once(body: String) -> (String, tokio::task::JoinHandle<String>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buf = [0_u8; 1024];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = socket.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            request.extend_from_slice(&buf[..n]);
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        let text = String::from_utf8_lossy(&request).to_string();
        text.lines().next().unwrap_or_default().to_string()
    });
    (url, handle)
}

/// On a 2-of-2 Safe the swap is only proposed; a queued transaction for the same perp
/// (here a Fees swap at nonce 6) refuses the new proposal with 409.
#[tokio::test]
async fn unit_tests_v1_rule_proposal_refused_while_another_is_queued() {
    use the_beaconator::routes::module_swap::SafeOwners;
    let chain = chain(INSTALLED);
    chain.on::<V1SwapPerp::governorCall>(PERP, SAFE.abi_encode());
    chain.on::<V1SwapPerp::abdicatedCall>(PERP, false.abi_encode());
    chain.on::<SafeOwners::getThresholdCall>(SAFE, U256::from(2).abi_encode());
    chain.on::<SafeOwners::getOwnersCall>(
        SAFE,
        vec![Address::repeat_byte(0x0a), Address::repeat_byte(0x0b)].abi_encode(),
    );
    chain.on::<SafeOwners::nonceCall>(SAFE, U256::from(5).abi_encode());
    let queued_fees = V1SwapPerp::setFeesModuleCall {
        newFees: FEES_CHEAP,
    }
    .abi_encode();
    let listing = serde_json::json!({
        "count": 1,
        "next": null,
        "results": [{
            "nonce": 6,
            "to": PERP,
            "data": alloy::primitives::Bytes::from(queued_fees),
            "safeTxHash": B256::repeat_byte(0x99),
        }],
    });
    let (url, request) = serve_once(listing.to_string()).await;
    let mut app = state(&chain, 421614, INSTALLED).await;
    app.contracts.safe.as_mut().unwrap().tx_service_url = Some(url);

    // A swap that passes the rule (the cheap fee tier), at a nonce past the queued one.
    let mut body = swap(Some(FEES_CHEAP), None).into_inner();
    body.nonce = Some(7);
    let err = swap_v1_modules(Json(body), ApiToken("t".into()), State::from(&app))
        .await
        .unwrap_err();
    assert_eq!(err.0, Status::Conflict, "{}", err.1.message);
    assert_eq!(
        err.1.message,
        "a Safe transaction for this perp is already queued (nonce 6); execute or reject it first"
    );
    let line = request.await.unwrap();
    assert!(line.contains("executed=false"), "{line}");
    assert!(line.contains("nonce__gte=5"), "{line}");
}
