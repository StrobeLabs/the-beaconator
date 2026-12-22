// Integration tests module

pub mod balance_sweep_tests;
pub mod beacon_core_integration_tests;
pub mod beacon_verifiable_integration_tests;
pub mod factory_integration_tests;
pub mod fork_tests;
pub mod models_test;
pub mod nonce_conflict_tests;
// pub mod nonce_sync_tests; // Removed - nonce management obsolete with WalletManager
// pub mod perp_deployment_integration_tests; // Temporarily disabled during PerpManager refactor
pub mod perp_integration_tests;
pub mod register_beacon_integration_tests;
pub mod touch_integration_tests;
pub mod unregister_beacon_integration_tests;
pub mod v1_beacon_integration_tests;
// pub mod transaction_execution_integration_tests; // Removed - nonce management obsolete with WalletManager
pub mod modular_registry_tests;
pub mod wallet_test;

pub mod retirement_execution_tests;
pub mod retirement_tests;
