use alloy::primitives::{Address, B256};
use serial_test::serial;
use std::str::FromStr;

use the_beaconator::services::beacon::core::{
    create_identity_beacon, is_beacon_registered, is_transaction_confirmed,
};

/// Test identity beacon creation with Anvil
///
/// Note: create_identity_beacon calls ECDSAVerifierFactory.createVerifier() which
/// requires the factory contract to be deployed on Anvil. If the factory is not
/// deployed, the test verifies it fails gracefully with a contract-level error.
#[tokio::test]
#[ignore] // Temporarily disabled - hangs due to real network calls
#[serial]
async fn test_create_identity_beacon_with_anvil() {
    let (app_state, _manager) = crate::test_utils::create_isolated_test_app_state().await;

    let result = create_identity_beacon(&app_state, 12345).await;

    match result {
        Ok((beacon_address, verifier_address)) => {
            assert_ne!(beacon_address, Address::ZERO);
            assert_ne!(verifier_address, Address::ZERO);
            println!("Created beacon at address: {beacon_address}, verifier: {verifier_address}");

            let is_registered = is_beacon_registered(
                &app_state,
                beacon_address,
                app_state.contracts.perpcity_registry,
            )
            .await;
            assert!(is_registered.is_ok());
        }
        Err(e) => {
            // Expected when ECDSAVerifierFactory not deployed on test Anvil
            println!("Identity beacon creation failed (expected without factory contract): {e}");
            assert!(
                e.contains("createVerifier") || e.contains("Failed to"),
                "Should be a contract-level error, got: {e}"
            );
        }
    }
}

/// Test transaction confirmation checking
#[tokio::test]
#[ignore] // Temporarily disabled - hangs due to real network calls
#[serial]
async fn test_transaction_confirmation_integration() {
    let (app_state, _manager) = crate::test_utils::create_isolated_test_app_state().await;

    let invalid_tx_hash =
        B256::from_str("0x0000000000000000000000000000000000000000000000000000000000000001")
            .unwrap();

    let confirmation_result = is_transaction_confirmed(&app_state, invalid_tx_hash).await;

    assert!(
        confirmation_result.is_ok(),
        "Should get response from Anvil: {confirmation_result:?}"
    );
    assert!(
        confirmation_result.unwrap().is_none(),
        "Invalid transaction should not be confirmed"
    );
}

/// Test beacon registration check with various addresses
#[tokio::test]
#[ignore] // Temporarily disabled - hangs due to real network calls
#[serial]
async fn test_beacon_registration_check_integration() {
    let (app_state, _manager) = crate::test_utils::create_isolated_test_app_state().await;

    let unregistered_beacon =
        Address::from_str("0x1234567890123456789012345678901234567890").unwrap();
    let registry_address = app_state.contracts.perpcity_registry;

    let is_registered =
        is_beacon_registered(&app_state, unregistered_beacon, registry_address).await;
    assert!(
        is_registered.is_ok(),
        "Should get response from Anvil: {is_registered:?}"
    );
    assert!(
        !is_registered.unwrap(),
        "Random address should not be registered"
    );

    let zero_beacon = Address::ZERO;
    let is_zero_registered = is_beacon_registered(&app_state, zero_beacon, registry_address).await;
    assert!(
        is_zero_registered.is_ok(),
        "Should get response for zero address"
    );
    assert!(
        !is_zero_registered.unwrap(),
        "Zero address should not be registered"
    );
}
