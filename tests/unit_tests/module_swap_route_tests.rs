//! `/v1_swap_modules` refusals reach the caller: the status code plus the repo's JSON error
//! body (`ApiResponse` with `success` false, `data` null and the reason in `message`), the
//! shape the wallet routes return. Every case here is refused before any chain read.

use alloy::primitives::Address;
use rocket::http::{ContentType, Header, Status};
use rocket::local::asynchronous::Client;
use the_beaconator::models::{SafeConfig, V1Contracts};
use the_beaconator::routes::module_swap::swap_v1_modules;

async fn client(state: the_beaconator::models::AppState) -> Client {
    let rocket = rocket::build()
        .manage(state)
        .mount("/", rocket::routes![swap_v1_modules]);
    Client::tracked(rocket).await.expect("rocket client")
}

fn v1() -> V1Contracts {
    V1Contracts {
        perp_factory: Address::repeat_byte(0x01),
        ecdsa_verifier_factory: Address::ZERO,
        identity_beacon_factory: Address::ZERO,
        fees_module: Address::repeat_byte(0x0f),
        funding_module: Address::ZERO,
        margin_ratios_module: Address::repeat_byte(0x0a),
        price_impact_module: Address::repeat_byte(0x0b),
        pricing_module: Address::ZERO,
        margin_ratios_allowed: Vec::new(),
        fees_allowed: Vec::new(),
        price_impact_allowed: Vec::new(),
        liquidation_buffer_bps: 150,
    }
}

/// Posts `body` and returns the status and the parsed JSON body.
async fn post(client: &Client, body: &str) -> (Status, serde_json::Value) {
    let response = client
        .post("/v1_swap_modules")
        .header(ContentType::JSON)
        .header(Header::new("Authorization", "Bearer test_token"))
        .body(body)
        .dispatch()
        .await;
    let status = response.status();
    let text = response.into_string().await.unwrap_or_default();
    let json = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("refusal body is not JSON ({e}): {text}"));
    (status, json)
}

fn assert_refusal(json: &serde_json::Value, reason: &str) {
    assert_eq!(json["success"], serde_json::Value::Bool(false), "{json}");
    assert!(json["data"].is_null(), "{json}");
    let message = json["message"].as_str().unwrap_or_default();
    assert!(
        message.contains(reason),
        "message {message:?} lacks {reason:?}"
    );
}

#[tokio::test]
async fn unit_tests_module_swap_route_bad_address_body_names_the_field() {
    let client = client(crate::test_utils::create_simple_test_app_state().await).await;
    let (status, json) = post(
        &client,
        r#"{"perp_address": "0x1234", "price_impact_module": "0x0b"}"#,
    )
    .await;
    assert_eq!(status, Status::BadRequest);
    assert_refusal(&json, "invalid perp_address");
}

#[tokio::test]
async fn unit_tests_module_swap_route_no_module_body_says_so() {
    let client = client(crate::test_utils::create_simple_test_app_state().await).await;
    let perp = Address::repeat_byte(0x11);
    let (status, json) = post(&client, &format!(r#"{{"perp_address": "{perp}"}}"#)).await;
    assert_eq!(status, Status::BadRequest);
    assert_refusal(&json, "no module to swap");
}

#[tokio::test]
async fn unit_tests_module_swap_route_unconfigured_v1_body_says_so() {
    let client = client(crate::test_utils::create_simple_test_app_state().await).await;
    let perp = Address::repeat_byte(0x11);
    let window = Address::repeat_byte(0x0b);
    let (status, json) = post(
        &client,
        &format!(r#"{{"perp_address": "{perp}", "price_impact_module": "{window}"}}"#),
    )
    .await;
    assert_eq!(status, Status::ServiceUnavailable);
    assert_refusal(&json, "v1 is not configured");
}

#[tokio::test]
async fn unit_tests_module_swap_route_unsupported_chain_body_names_it() {
    let mut state = crate::test_utils::create_simple_test_app_state().await;
    state.contracts.v1 = Some(v1());
    state.contracts.safe = Some(SafeConfig {
        address: Address::repeat_byte(0x5a),
        tx_service_url: None,
        api_key: None,
    });
    let client = client(state).await;
    let perp = Address::repeat_byte(0x11);
    let window = Address::repeat_byte(0x0b);
    let (status, json) = post(
        &client,
        &format!(r#"{{"perp_address": "{perp}", "price_impact_module": "{window}"}}"#),
    )
    .await;
    assert_eq!(status, Status::ServiceUnavailable);
    assert_refusal(&json, "chain 31337");
}

/// A failed RPC read returns a fixed description: the transport error, which names the RPC
/// URL and so its API key, stays in the server log.
#[tokio::test]
async fn unit_tests_module_swap_route_rpc_failure_body_hides_the_url() {
    let mut state = crate::test_utils::create_simple_test_app_state().await;
    state.provider.chain_id = 421614;
    state.provider.read_provider =
        crate::test_utils::build_test_read_only_provider("http://127.0.0.1:1/v2/SECRETRPCKEY");
    state.contracts.v1 = Some(v1());
    state.contracts.safe = Some(SafeConfig {
        address: Address::repeat_byte(0x5a),
        tx_service_url: Some("http://127.0.0.1:1/SECRETSAFEURL".into()),
        api_key: None,
    });
    let client = client(state).await;
    let perp = Address::repeat_byte(0x11);
    let window = Address::repeat_byte(0x0b);
    let (status, json) = post(
        &client,
        &format!(r#"{{"perp_address": "{perp}", "price_impact_module": "{window}"}}"#),
    )
    .await;
    assert_eq!(status, Status::BadGateway);
    assert_eq!(json["message"], "reading the latest block failed", "{json}");
    let body = json.to_string();
    for marker in ["SECRETRPCKEY", "127.0.0.1", "url", "SECRETSAFEURL"] {
        assert!(!body.contains(marker), "{marker} reached the body: {body}");
    }
}
