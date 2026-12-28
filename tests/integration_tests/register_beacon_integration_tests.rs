use alloy::primitives::Address;
use serial_test::serial;

use the_beaconator::services::beacon::core::register_beacon_with_registry;

/// Test registration with zero beacon address
#[tokio::test]
#[ignore] // Temporarily disabled - hangs due to real network calls
#[serial]
async fn test_register_zero_beacon_address() {
    let (app_state, _manager) = crate::test_utils::create_isolated_test_app_state().await;

    let zero_address = Address::ZERO;
    let registry_address = app_state.contracts.perpcity_registry;

    let result = register_beacon_with_registry(&app_state, zero_address, registry_address).await;

    assert!(
        result.is_err(),
        "Registering zero address should fail: {result:?}"
    );
}
