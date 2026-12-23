/*!
# Test Utilities for Integration Testing

This module provides comprehensive testing utilities for the Beaconator API, including:

## Features

- **Anvil Integration**: Automatic setup and management of local blockchain using Anvil
- **Deterministic Accounts**: Pre-funded test accounts with known private keys
- **Real ABIs**: Loads actual contract ABIs from test fixtures
- **Contract Deployment**: Mock and real contract deployment utilities
- **Blockchain Utilities**: Helper functions for balance checking, block manipulation, etc.

## Usage

### Basic Test Setup

```rust
use the_beaconator::routes::test_utils::{create_test_app_state, TestUtils};

#[tokio::test]
async fn test_example() {
    let app_state = create_test_app_state().await;

    // App state now has:
    // - Real blockchain connection via Anvil
    // - Funded test account
    // - Actual contract ABIs loaded
    // - Deterministic contract addresses

    // Test blockchain connection
    let block_number = TestUtils::get_block_number(&app_state.provider.read_provider).await;
    assert!(block_number.is_ok());
}
```

### Multi-Account Testing

```rust
use the_beaconator::routes::test_utils::create_test_app_state_with_account;

#[tokio::test]
async fn test_with_different_account() {
    // Use account index 1 instead of 0
    let app_state = create_test_app_state_with_account(1).await;

    // This account has different address but same balance
    assert_ne!(app_state.wallets.signer_address, Address::ZERO);
}
```

### Blockchain Utilities

```rust
use the_beaconator::routes::test_utils::TestUtils;

#[tokio::test]
async fn test_blockchain_operations() {
    let app_state = create_test_app_state().await;

    // Check balance
    let balance = TestUtils::get_balance(&app_state.provider.read_provider, app_state.wallets.signer_address).await?;
    assert!(balance > U256::ZERO);

    // Get block number
    let block_number = TestUtils::get_block_number(&app_state.provider.read_provider).await?;
}
```

### Contract Deployment Mocking

```rust
use the_beaconator::routes::test_utils::mock_contract_deployment;

#[tokio::test]
async fn test_contract_deployment() {
    let deployment = mock_contract_deployment("PerpManager").await;
    assert_ne!(deployment.address, Address::ZERO);
    assert_eq!(deployment.gas_used, 1000000);
}
```

### Test Cleanup

```rust
use the_beaconator::routes::test_utils::TestCleanup;

#[tokio::test]
async fn test_with_cleanup() {
    // Test logic here...

    // Clean up after test
    TestCleanup::reset_anvil().await?;
}
```

## Test Structure

The test utilities provide a realistic testing environment:

1. **Anvil Instance**: Started once and shared across tests
2. **Test Accounts**: 10 pre-funded accounts with 1000 ETH each
3. **Chain ID**: 31337 (standard Hardhat/Anvil chain ID)
4. **Block Time**: 1 second for fast test execution
5. **Contract ABIs**: Loaded from `tests/test_fixtures/` directory

## Important Notes

- Tests using `create_test_app_state()` should be run with `#[tokio::test]`
- The Anvil instance is shared across tests for performance
- All accounts are pre-funded with 1000 ETH
- ABIs are loaded from real contract artifacts
- Contract calls will fail if contracts aren't deployed (expected behavior)
- Use `TestCleanup::shutdown_all()` in test cleanup if needed

## Dependencies

Requires the following dev dependencies:
- `tempfile` - For temporary file management
- `once_cell` - For singleton pattern
- `alloy` with `node-bindings` feature - For Anvil integration
*/

use alloy::{
    json_abi::JsonAbi,
    network::EthereumWallet,
    node_bindings::{Anvil, AnvilInstance},
    primitives::{Address, Bytes, U256},
    providers::{Provider, ProviderBuilder},
    signers::{Signer, local::PrivateKeySigner},
};
use std::str::FromStr;
use std::sync::Arc;
use the_beaconator::ReadOnlyProvider;
use the_beaconator::models::wallet::{WalletInfo, WalletStatus};
use the_beaconator::models::{
    AppState, AuthConfig, ContractAddresses, ProviderConfig, Registries, WalletConfig,
};
use the_beaconator::services::beacon::BeaconTypeRegistry;
use the_beaconator::services::beacon::ComponentFactoryRegistry;
use the_beaconator::services::beacon::RecipeRegistry;
use the_beaconator::services::wallet::WalletManager;
use tokio::sync::OnceCell;

/// Create a WalletManager - uses real Redis if REDIS_URL is set, otherwise test_stub
///
/// This function allows tests marked with `#[ignore = "requires WalletManager with Redis"]`
/// to work when Redis is available (e.g., in CI with the Redis service).
/// When Redis is available, it also populates the wallet pool with test wallets.
///
/// Each invocation generates a unique Redis key prefix using UUID, enabling
/// parallel test execution without conflicts over shared Redis state.
pub async fn create_test_wallet_manager() -> Arc<WalletManager> {
    if let Ok(redis_url) = std::env::var("REDIS_URL") {
        // Generate unique prefix for test isolation
        let test_prefix = format!("test-{}:", uuid::Uuid::new_v4());

        // Create mock signers from Anvil's deterministic test keys
        let test_keys = [
            "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80", // Account 0
            "0x59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d", // Account 1
            "0x5de4111afa1a4b94908f83103eb1f1706367c2e68ca870fc3fb9a804cdab365a", // Account 2
        ];

        let signers: Vec<PrivateKeySigner> = test_keys
            .iter()
            .map(|k| k.parse::<PrivateKeySigner>().expect("Invalid test key"))
            .collect();

        match WalletManager::test_with_mock_signers_and_prefix(&redis_url, signers, &test_prefix)
            .await
        {
            Ok(manager) => {
                // Populate wallet pool with the mock signer addresses
                for (i, addr) in manager.signer_addresses().iter().enumerate() {
                    let wallet_info = WalletInfo {
                        address: *addr,
                        key_id: format!("test-key-{i}"),
                        status: WalletStatus::Available,
                        designated_beacons: vec![],
                    };
                    if let Err(e) = manager.pool().add_wallet(wallet_info).await {
                        tracing::warn!("Failed to add test wallet {}: {}", addr, e);
                    }
                }
                tracing::info!(
                    "Created WalletManager with {} mock signers for testing (prefix: {})",
                    manager.signer_addresses().len(),
                    test_prefix
                );
                Arc::new(manager)
            }
            Err(e) => {
                tracing::warn!(
                    "Failed to create WalletManager with mock signers: {e}, falling back to test stub"
                );
                Arc::new(WalletManager::test_stub())
            }
        }
    } else {
        tracing::debug!("REDIS_URL not set, using WalletManager test stub");
        Arc::new(WalletManager::test_stub())
    }
}

/// Build a read-only provider (without wallet) for test purposes
pub fn build_test_read_only_provider(rpc_url: &str) -> Arc<ReadOnlyProvider> {
    Arc::new(
        ProviderBuilder::new().connect_http(rpc_url.parse().expect("Invalid RPC URL for test")),
    )
}

/// Anvil configuration and utilities
pub struct AnvilConfig {
    pub _instance: AnvilInstance,
    pub rpc_url: String,
    pub chain_id: u64,
    pub accounts: Vec<Address>,
}

impl Default for AnvilConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl AnvilConfig {
    /// Start a new Anvil instance with deterministic accounts
    pub fn new() -> Self {
        let anvil = Anvil::new()
            .chain_id(31337u64) // Standard Hardhat chain ID
            .block_time(1u64) // 1 second block time for faster tests
            .spawn();

        let rpc_url = anvil.endpoint();
        let chain_id = anvil.chain_id();
        let accounts = anvil.addresses().to_vec();

        tracing::info!("Started Anvil instance:");
        tracing::info!("  - RPC URL: {}", rpc_url);
        tracing::info!("  - Chain ID: {}", chain_id);
        tracing::info!("  - Test accounts: {}", accounts.len());
        tracing::info!("  - First account: {}", accounts[0]);

        Self {
            _instance: anvil,
            rpc_url,
            chain_id,
            accounts,
        }
    }

    /// Get the first test account (deployer)
    pub fn deployer_account(&self) -> Address {
        self.accounts[0]
    }

    /// Get the first key as a PrivateKeySigner
    /// Note: Returns a deterministic test signer for development
    pub fn deployer_signer(&self) -> PrivateKeySigner {
        self.get_signer(0)
    }

    /// Get a signer for the specified account index
    pub fn get_signer(&self, index: usize) -> PrivateKeySigner {
        // Anvil uses deterministic test private keys
        let test_keys = [
            "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80", // Account 0
            "0x59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d", // Account 1
            "0x5de4111afa1a4b94908f83103eb1f1706367c2e68ca870fc3fb9a804cdab365a", // Account 2
            "0x7c852118294e51e653712a81e05800f419141751be58f605c371e15141b007a6", // Account 3
            "0x47e179ec197488593b187f80a00eb0da91f1b9d0b13f8733639f19c30a34926a", // Account 4
        ];

        let key = test_keys.get(index).unwrap_or(&test_keys[0]); // Default to first account if index out of bounds

        PrivateKeySigner::from_str(key)
            .expect("Failed to create signer from test key")
            .with_chain_id(Some(self.chain_id))
    }
}

impl Drop for AnvilConfig {
    fn drop(&mut self) {
        tracing::info!("Terminating Anvil instance (RPC: {})", self.rpc_url);
        // AnvilInstance automatically terminates when dropped
    }
}

/// Isolated Anvil instance manager - creates fresh instances per test
pub struct AnvilManager {
    config: AnvilConfig,
}

impl AnvilManager {
    /// Create a new isolated Anvil instance for this test
    pub async fn new() -> Self {
        let config = AnvilConfig::new();
        Self { config }
    }

    /// Get or create a shared Anvil instance (deprecated - use new() for isolation)
    #[deprecated(note = "Use AnvilManager::new() for better test isolation")]
    pub async fn get_or_create() -> Arc<AnvilConfig> {
        static ANVIL_CONFIG: OnceCell<Arc<AnvilConfig>> = OnceCell::const_new();

        ANVIL_CONFIG
            .get_or_init(|| async {
                let config = AnvilConfig::new();
                Arc::new(config)
            })
            .await
            .clone()
    }

    /// Get the RPC URL for this Anvil instance
    pub fn rpc_url(&self) -> &str {
        &self.config.rpc_url
    }

    /// Get the chain ID for this Anvil instance
    pub fn chain_id(&self) -> u64 {
        self.config.chain_id
    }

    /// Get the deployer account address
    pub fn deployer_account(&self) -> Address {
        self.config.deployer_account()
    }

    /// Get a signer for the specified account index
    pub fn get_signer(&self, index: usize) -> PrivateKeySigner {
        self.config.get_signer(index)
    }

    /// Get the deployer signer (first account)
    pub fn deployer_signer(&self) -> PrivateKeySigner {
        self.config.deployer_signer()
    }
}

impl Drop for AnvilManager {
    fn drop(&mut self) {
        tracing::info!("Dropping AnvilManager - Anvil instance will be terminated");
        // AnvilConfig drop will handle the cleanup
    }
}

/// Load ABI from test fixtures
pub fn load_test_abi(name: &str) -> JsonAbi {
    let fixture_path = format!("tests/test_fixtures/{name}.json");
    let abi_content = std::fs::read_to_string(&fixture_path)
        .unwrap_or_else(|_| panic!("Failed to read test ABI file: {fixture_path}"));
    serde_json::from_str(&abi_content)
        .unwrap_or_else(|_| panic!("Failed to parse test ABI file: {fixture_path}"))
}

/// Load compiled contract bytecode from Foundry output
///
/// Reads the Foundry-generated JSON artifact and extracts the bytecode.
/// Expects artifacts at: tests/contracts/out/{name}.sol/{name}.json
pub fn load_contract_bytecode(contract_name: &str) -> Vec<u8> {
    let path = format!("tests/contracts/out/{contract_name}.sol/{contract_name}.json");
    let json_content = std::fs::read_to_string(&path).unwrap_or_else(|_| {
        panic!("Failed to read contract artifact: {path}. Run 'cd tests/contracts && forge build'")
    });

    let artifact: serde_json::Value = serde_json::from_str(&json_content)
        .unwrap_or_else(|_| panic!("Failed to parse contract artifact: {path}"));

    let bytecode_hex = artifact["bytecode"]["object"]
        .as_str()
        .unwrap_or_else(|| panic!("No bytecode found in artifact: {path}"))
        .trim_start_matches("0x");

    hex::decode(bytecode_hex).unwrap_or_else(|_| panic!("Failed to decode bytecode from: {path}"))
}

/// Deploy a contract to Anvil using bytecode
pub async fn deploy_contract(
    provider: &the_beaconator::AlloyProvider,
    bytecode: Vec<u8>,
) -> Result<Address, Box<dyn std::error::Error>> {
    use alloy::network::TransactionBuilder;
    use alloy::providers::Provider;
    use alloy::rpc::types::TransactionRequest;

    let tx = TransactionRequest::default().with_deploy_code(bytecode);

    let pending = provider.send_transaction(tx).await?;
    let receipt = pending.get_receipt().await?;

    receipt
        .contract_address
        .ok_or_else(|| "No contract address in deployment receipt".into())
}

/// Test deployment utilities
pub struct TestDeployment {
    pub beacon_factory: Address,
    pub beacon_registry: Address,
    pub perp_factory: Address,
    pub usdc: Address,
    pub deployer: Address,
    pub provider: Arc<the_beaconator::AlloyProvider>,
}

impl TestDeployment {
    /// Deploy test contracts to isolated Anvil instance
    ///
    /// Deploys MockBeaconFactory and MockBeaconRegistry contracts.
    /// Requires: Run `cd tests/contracts && forge build` first.
    pub async fn deploy_isolated(anvil: &AnvilManager) -> Result<Self, Box<dyn std::error::Error>> {
        // Create provider with deployer account
        let signer = anvil.deployer_signer();
        let wallet = EthereumWallet::from(signer);
        let provider = Arc::new(
            ProviderBuilder::new()
                .wallet(wallet)
                .connect_http(anvil.rpc_url().parse()?),
        );

        // Check if contract artifacts exist (compiled with Foundry)
        let factory_bytecode_path =
            "tests/contracts/out/MockBeaconFactory.sol/MockBeaconFactory.json";
        if std::path::Path::new(factory_bytecode_path).exists() {
            // Deploy actual mock contracts
            tracing::info!("Deploying mock contracts to Anvil...");

            let factory_bytecode = load_contract_bytecode("MockBeaconFactory");
            let beacon_factory = deploy_contract(&provider, factory_bytecode).await?;
            tracing::info!("  - MockBeaconFactory deployed at: {beacon_factory}");

            let registry_bytecode = load_contract_bytecode("MockBeaconRegistry");
            let beacon_registry = deploy_contract(&provider, registry_bytecode).await?;
            tracing::info!("  - MockBeaconRegistry deployed at: {beacon_registry}");

            // Use mock addresses for contracts we don't need to test
            let perp_factory = Address::from_str("0x9fE46736679d2D9a65F0992F2272dE9f3c7fa6e0")?;
            let usdc = Address::from_str("0xCf7Ed3AccA5a467e9e704C703E8D87F634fB0Fc9")?;

            Ok(Self {
                beacon_factory,
                beacon_registry,
                perp_factory,
                usdc,
                provider,
                deployer: anvil.deployer_account(),
            })
        } else {
            // Fallback to mock addresses if contracts not compiled
            // This allows basic tests to run without Foundry
            tracing::warn!(
                "Mock contracts not compiled. Run 'cd tests/contracts && forge build'. Using mock addresses."
            );

            let beacon_factory = Address::from_str("0x5FbDB2315678afecb367f032d93F642f64180aa3")?;
            let beacon_registry = Address::from_str("0xe7f1725E7734CE288F8367e1Bb143E90bb3F0512")?;
            let perp_factory = Address::from_str("0x9fE46736679d2D9a65F0992F2272dE9f3c7fa6e0")?;
            let usdc = Address::from_str("0xCf7Ed3AccA5a467e9e704C703E8D87F634fB0Fc9")?;

            Ok(Self {
                beacon_factory,
                beacon_registry,
                perp_factory,
                usdc,
                provider,
                deployer: anvil.deployer_account(),
            })
        }
    }

    /// Deploy test contracts to Anvil
    ///
    /// Deploys MockBeaconFactory and MockBeaconRegistry contracts.
    /// Requires: Run `cd tests/contracts && forge build` first.
    pub async fn deploy(anvil: &AnvilConfig) -> Result<Self, Box<dyn std::error::Error>> {
        // Create provider with deployer account
        let signer = anvil.deployer_signer();
        let wallet = EthereumWallet::from(signer);
        let provider = Arc::new(
            ProviderBuilder::new()
                .wallet(wallet)
                .connect_http(anvil.rpc_url.parse()?),
        );

        // Check if contract artifacts exist (compiled with Foundry)
        let factory_bytecode_path =
            "tests/contracts/out/MockBeaconFactory.sol/MockBeaconFactory.json";
        if std::path::Path::new(factory_bytecode_path).exists() {
            // Deploy actual mock contracts
            tracing::info!("Deploying mock contracts to Anvil...");

            let factory_bytecode = load_contract_bytecode("MockBeaconFactory");
            let beacon_factory = deploy_contract(&provider, factory_bytecode).await?;
            tracing::info!("  - MockBeaconFactory deployed at: {beacon_factory}");

            let registry_bytecode = load_contract_bytecode("MockBeaconRegistry");
            let beacon_registry = deploy_contract(&provider, registry_bytecode).await?;
            tracing::info!("  - MockBeaconRegistry deployed at: {beacon_registry}");

            // Use mock addresses for contracts we don't need to test
            let perp_factory = Address::from_str("0x9fE46736679d2D9a65F0992F2272dE9f3c7fa6e0")?;
            let usdc = Address::from_str("0xCf7Ed3AccA5a467e9e704C703E8D87F634fB0Fc9")?;

            Ok(Self {
                beacon_factory,
                beacon_registry,
                perp_factory,
                usdc,
                deployer: anvil.deployer_account(),
                provider,
            })
        } else {
            // Fallback to mock addresses if contracts not compiled
            tracing::warn!(
                "Mock contracts not compiled. Run 'cd tests/contracts && forge build'. Using mock addresses."
            );

            let beacon_factory = Address::from_str("0x5FbDB2315678afecb367f032d93F642f64180aa3")?;
            let beacon_registry = Address::from_str("0xe7f1725E7734CE288F8367e1Bb143E90bb3F0512")?;
            let perp_factory = Address::from_str("0x9fE46736679d2D9a65F0992F2272dE9f3c7fa6e0")?;
            let usdc = Address::from_str("0xCf7Ed3AccA5a467e9e704C703E8D87F634fB0Fc9")?;

            Ok(Self {
                beacon_factory,
                beacon_registry,
                perp_factory,
                usdc,
                deployer: anvil.deployer_account(),
                provider,
            })
        }
    }
}

/// Create a comprehensive test AppState with real blockchain connection
/// DEPRECATED: Use create_isolated_test_app_state() for better test isolation
#[deprecated(note = "Use create_isolated_test_app_state() for better test isolation")]
pub async fn create_test_app_state() -> AppState {
    // Get or create Anvil instance (deprecated - use isolated instances)
    #[allow(deprecated)]
    let anvil = AnvilManager::get_or_create().await;

    // Deploy test contracts
    let deployment = TestDeployment::deploy(&anvil)
        .await
        .expect("Failed to deploy test contracts");

    // Create signer for ECDSA operations (using Anvil's first deterministic test key)
    let test_signer = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80"
        .parse::<PrivateKeySigner>()
        .expect("Failed to parse test private key")
        .with_chain_id(Some(31337));

    // Build read-only provider separately
    let read_provider = build_test_read_only_provider(&anvil.rpc_url);

    AppState {
        provider: ProviderConfig {
            read_provider,
            rpc_url: anvil.rpc_url.clone(),
            chain_id: 31337,
        },
        wallets: WalletConfig {
            manager: Arc::new(WalletManager::test_stub()),
            signer_address: deployment.deployer,
            signer: test_signer,
            v1_signer: None,
            usdc_transfer_limit: 1_000_000_000, // 1000 USDC
            eth_transfer_limit: 10_000_000_000_000_000, // 0.01 ETH
            usdc_bonus_limit: 50_000_000,       // 50 USDC
            usdc_refund_limit: 1_000_000_000,   // 1,000 USDC
            faucet_reserve_eth_wei: 20_000_000_000_000_000, // 0.02 ETH
        },
        contracts: ContractAddresses {
            perpcity_registry: deployment.beacon_registry,
            perp_factory: deployment.perp_factory,
            legacy_perp_factories: Vec::new(),
            usdc: Address::from_str("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48").unwrap(), // Mock USDC address
            ecdsa_verifier_factory: Address::from_str("0x8901234567890123456789012345678901234567")
                .unwrap(), // Mock factory address
            multicall3: Some(
                Address::from_str("0xcA11bde05977b3631167028862bE2a173976CA11").unwrap(),
            ), // Standard multicall3 address for tests
            identity_beacon_bytecode: Bytes::new(),
            safe: None,
            fees_module: Address::from_str("0x1111111111111111111111111111111111111111").unwrap(),
            funding_module: Address::from_str("0x2222222222222222222222222222222222222222")
                .unwrap(),
            margin_ratios_module: Address::from_str("0x3333333333333333333333333333333333333333")
                .unwrap(),
            price_impact_module: Address::from_str("0x4444444444444444444444444444444444444444")
                .unwrap(),
            pricing_module: Address::from_str("0x5555555555555555555555555555555555555555")
                .unwrap(),
            protocol_fee_manager: None,
            module_registry: None,
            v1: None,
        },
        auth: AuthConfig {
            access_token: "test_token".to_string(),
            admin_token: "test_admin_token".to_string(),
        },
        registries: Registries {
            beacon_types: Arc::new(BeaconTypeRegistry::test_stub()),
            component_factories: Arc::new(ComponentFactoryRegistry::test_stub()),
            recipes: Arc::new(RecipeRegistry::test_stub()),
        },
        touch: the_beaconator::services::touch::TouchDispatcher::disabled(),
    }
}

/// Create a test AppState with a specific account
/// Create isolated test app state with proper cleanup (recommended for new tests)
pub async fn create_isolated_test_app_state() -> (AppState, AnvilManager) {
    // Create isolated Anvil instance
    let anvil = AnvilManager::new().await;

    // Deploy test contracts
    let deployment = TestDeployment::deploy_isolated(&anvil)
        .await
        .expect("Failed to deploy test contracts");

    // Create signer for ECDSA operations (using Anvil's first deterministic test key)
    let test_signer = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80"
        .parse::<PrivateKeySigner>()
        .expect("Failed to parse test private key")
        .with_chain_id(Some(31337));

    // Build read-only provider separately
    let read_provider = build_test_read_only_provider(anvil.rpc_url());

    let app_state = AppState {
        provider: ProviderConfig {
            read_provider,
            rpc_url: anvil.rpc_url().to_string(),
            chain_id: 31337,
        },
        wallets: WalletConfig {
            manager: create_test_wallet_manager().await,
            signer_address: deployment.deployer,
            signer: test_signer,
            v1_signer: None,
            usdc_transfer_limit: 1_000_000_000, // 1000 USDC
            eth_transfer_limit: 10_000_000_000_000_000, // 0.01 ETH
            usdc_bonus_limit: 50_000_000,       // 50 USDC
            usdc_refund_limit: 1_000_000_000,   // 1,000 USDC
            faucet_reserve_eth_wei: 20_000_000_000_000_000, // 0.02 ETH
        },
        contracts: ContractAddresses {
            perpcity_registry: deployment.beacon_registry,
            perp_factory: deployment.perp_factory,
            legacy_perp_factories: Vec::new(),
            usdc: deployment.usdc,
            ecdsa_verifier_factory: Address::from_str("0x8901234567890123456789012345678901234567")
                .unwrap(),
            multicall3: Some(
                Address::from_str("0xcA11bde05977b3631167028862bE2a173976CA11").unwrap(),
            ), // Standard multicall3 address for tests
            identity_beacon_bytecode: Bytes::new(),
            safe: None,
            fees_module: Address::from_str("0x1111111111111111111111111111111111111111").unwrap(),
            funding_module: Address::from_str("0x2222222222222222222222222222222222222222")
                .unwrap(),
            margin_ratios_module: Address::from_str("0x3333333333333333333333333333333333333333")
                .unwrap(),
            price_impact_module: Address::from_str("0x4444444444444444444444444444444444444444")
                .unwrap(),
            pricing_module: Address::from_str("0x5555555555555555555555555555555555555555")
                .unwrap(),
            protocol_fee_manager: None,
            module_registry: None,
            v1: None,
        },
        auth: AuthConfig {
            access_token: "test_token".to_string(),
            admin_token: "test_admin_token".to_string(),
        },
        registries: Registries {
            beacon_types: Arc::new(BeaconTypeRegistry::test_stub()),
            component_factories: Arc::new(ComponentFactoryRegistry::test_stub()),
            recipes: Arc::new(RecipeRegistry::test_stub()),
        },
        touch: the_beaconator::services::touch::TouchDispatcher::disabled(),
    };

    (app_state, anvil)
}

/// Create an isolated test AppState with both Anvil (blockchain) and Redis (wallet management)
///
/// This is the recommended helper for integration tests that need both:
/// - Real blockchain interaction via Anvil
/// - Wallet locking/management via Redis
///
/// Returns the AppState and AnvilManager. The AnvilManager must be kept alive for the
/// duration of the test (it terminates the Anvil instance when dropped).
///
/// # Example
///
/// ```rust
/// #[tokio::test]
/// #[ignore = "requires Anvil and Redis"]
/// async fn test_full_integration() {
///     let (app_state, _anvil) = create_isolated_test_app_state_with_redis().await;
///     // app_state has:
///     // - Real Anvil blockchain connection
///     // - Real WalletManager with Redis (if REDIS_URL is set)
///     // - Pre-populated wallet pool with test wallets
/// }
/// ```
pub async fn create_isolated_test_app_state_with_redis() -> (AppState, AnvilManager) {
    // Create isolated Anvil instance
    let anvil = AnvilManager::new().await;

    // Deploy test contracts
    let deployment = TestDeployment::deploy_isolated(&anvil)
        .await
        .expect("Failed to deploy test contracts");

    // Create signer for ECDSA operations (using Anvil's first deterministic test key)
    let test_signer = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80"
        .parse::<PrivateKeySigner>()
        .expect("Failed to parse test private key")
        .with_chain_id(Some(31337));

    // Build read-only provider separately
    let read_provider = build_test_read_only_provider(anvil.rpc_url());

    // Create WalletManager - uses real Redis if REDIS_URL is set, otherwise test stub
    let wallet_manager = create_test_wallet_manager().await;

    let app_state = AppState {
        provider: ProviderConfig {
            read_provider,
            rpc_url: anvil.rpc_url().to_string(),
            chain_id: 31337,
        },
        wallets: WalletConfig {
            manager: wallet_manager,
            signer_address: deployment.deployer,
            signer: test_signer,
            v1_signer: None,
            usdc_transfer_limit: 1_000_000_000,
            eth_transfer_limit: 10_000_000_000_000_000,
            usdc_bonus_limit: 50_000_000,
            usdc_refund_limit: 1_000_000_000, // 1,000 USDC
            faucet_reserve_eth_wei: 20_000_000_000_000_000, // 0.02 ETH
        },
        contracts: ContractAddresses {
            perpcity_registry: deployment.beacon_registry,
            perp_factory: deployment.perp_factory,
            legacy_perp_factories: Vec::new(),
            usdc: deployment.usdc,
            ecdsa_verifier_factory: Address::from_str("0x8901234567890123456789012345678901234567")
                .unwrap(),
            multicall3: Some(
                Address::from_str("0xcA11bde05977b3631167028862bE2a173976CA11").unwrap(),
            ),
            identity_beacon_bytecode: Bytes::new(),
            safe: None,
            fees_module: Address::from_str("0x1111111111111111111111111111111111111111").unwrap(),
            funding_module: Address::from_str("0x2222222222222222222222222222222222222222")
                .unwrap(),
            margin_ratios_module: Address::from_str("0x3333333333333333333333333333333333333333")
                .unwrap(),
            price_impact_module: Address::from_str("0x4444444444444444444444444444444444444444")
                .unwrap(),
            pricing_module: Address::from_str("0x5555555555555555555555555555555555555555")
                .unwrap(),
            protocol_fee_manager: None,
            module_registry: None,
            v1: None,
        },
        auth: AuthConfig {
            access_token: "test_token".to_string(),
            admin_token: "test_admin_token".to_string(),
        },
        registries: Registries {
            beacon_types: Arc::new(BeaconTypeRegistry::test_stub()),
            component_factories: Arc::new(ComponentFactoryRegistry::test_stub()),
            recipes: Arc::new(RecipeRegistry::test_stub()),
        },
        touch: the_beaconator::services::touch::TouchDispatcher::disabled(),
    };

    (app_state, anvil)
}

/// DEPRECATED: Use create_isolated_test_app_state() for better test isolation
#[deprecated(note = "Use create_isolated_test_app_state() for better test isolation")]
pub async fn create_test_app_state_with_account(account_index: usize) -> AppState {
    #[allow(deprecated)]
    let anvil = AnvilManager::get_or_create().await;

    let signer = anvil.get_signer(account_index);

    let deployment = TestDeployment::deploy(&anvil)
        .await
        .expect("Failed to deploy test contracts");

    // Build read-only provider separately
    let read_provider = build_test_read_only_provider(&anvil.rpc_url);

    AppState {
        provider: ProviderConfig {
            read_provider,
            rpc_url: anvil.rpc_url.clone(),
            chain_id: 31337,
        },
        wallets: WalletConfig {
            manager: Arc::new(WalletManager::test_stub()),
            signer_address: anvil.accounts[account_index],
            signer,
            v1_signer: None,
            usdc_transfer_limit: 1_000_000_000, // 1000 USDC
            eth_transfer_limit: 10_000_000_000_000_000, // 0.01 ETH
            usdc_bonus_limit: 50_000_000,       // 50 USDC
            usdc_refund_limit: 1_000_000_000,   // 1,000 USDC
            faucet_reserve_eth_wei: 20_000_000_000_000_000, // 0.02 ETH
        },
        contracts: ContractAddresses {
            perpcity_registry: deployment.beacon_registry,
            perp_factory: deployment.perp_factory,
            legacy_perp_factories: Vec::new(),
            usdc: Address::from_str("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48").unwrap(), // Mock USDC address
            ecdsa_verifier_factory: Address::from_str("0x8901234567890123456789012345678901234567")
                .unwrap(),
            multicall3: Some(
                Address::from_str("0xcA11bde05977b3631167028862bE2a173976CA11").unwrap(),
            ), // Standard multicall3 address for tests
            identity_beacon_bytecode: Bytes::new(),
            safe: None,
            fees_module: Address::from_str("0x1111111111111111111111111111111111111111").unwrap(),
            funding_module: Address::from_str("0x2222222222222222222222222222222222222222")
                .unwrap(),
            margin_ratios_module: Address::from_str("0x3333333333333333333333333333333333333333")
                .unwrap(),
            price_impact_module: Address::from_str("0x4444444444444444444444444444444444444444")
                .unwrap(),
            pricing_module: Address::from_str("0x5555555555555555555555555555555555555555")
                .unwrap(),
            protocol_fee_manager: None,
            module_registry: None,
            v1: None,
        },
        auth: AuthConfig {
            access_token: "test_token".to_string(),
            admin_token: "test_admin_token".to_string(),
        },
        registries: Registries {
            beacon_types: Arc::new(BeaconTypeRegistry::test_stub()),
            component_factories: Arc::new(ComponentFactoryRegistry::test_stub()),
            recipes: Arc::new(RecipeRegistry::test_stub()),
        },
        touch: the_beaconator::services::touch::TouchDispatcher::disabled(),
    }
}

/// Test utilities for blockchain interactions
pub struct TestUtils;

impl TestUtils {
    /// Get the current block number
    pub async fn get_block_number(
        provider: &ReadOnlyProvider,
    ) -> Result<u64, Box<dyn std::error::Error>> {
        let block_number = provider.get_block_number().await?;
        Ok(block_number)
    }

    /// Get account balance
    pub async fn get_balance(
        provider: &ReadOnlyProvider,
        address: Address,
    ) -> Result<U256, Box<dyn std::error::Error>> {
        let balance = provider.get_balance(address).await?;
        Ok(balance)
    }
}

/// Test fixture for contract deployment results
#[derive(Debug, Clone)]
pub struct ContractDeploymentResult {
    pub address: Address,
    pub transaction_hash: String,
    pub gas_used: u64,
}

/// Mock contract deployment (for testing without actual deployment)
pub async fn mock_contract_deployment(name: &str) -> ContractDeploymentResult {
    // Generate deterministic addresses for testing
    let address = match name {
        "Beacon" => Address::from_str("0x5FbDB2315678afecb367f032d93F642f64180aa3").unwrap(),
        "BeaconFactory" => Address::from_str("0xe7f1725E7734CE288F8367e1Bb143E90bb3F0512").unwrap(),
        "BeaconRegistry" => {
            Address::from_str("0x9fE46736679d2D9a65F0992F2272dE9f3c7fa6e0").unwrap()
        }
        "PerpManager" => Address::from_str("0xCf7Ed3AccA5a467e9e704C703E8D87F634fB0Fc9").unwrap(),
        _ => Address::from_str("0x0000000000000000000000000000000000000000").unwrap(),
    };

    ContractDeploymentResult {
        address,
        transaction_hash: "0x1234567890123456789012345678901234567890123456789012345678901234"
            .to_string(),
        gas_used: 1000000,
    }
}

/// Create a test AppState for simple tests
///
/// This is async because it may create a real WalletManager when REDIS_URL is set.
/// When REDIS_URL is not set, it uses a test stub that will panic if wallet operations
/// are attempted.
pub async fn create_simple_test_app_state() -> AppState {
    // Create mock signer for testing - this won't work for real network calls
    let signer = alloy::signers::local::PrivateKeySigner::random();

    // Build read-only provider separately
    let read_provider = build_test_read_only_provider("http://localhost:8545");

    // Create WalletManager - uses real Redis if REDIS_URL is set
    let wallet_manager = create_test_wallet_manager().await;

    AppState {
        provider: ProviderConfig {
            read_provider,
            rpc_url: "http://localhost:8545".to_string(),
            chain_id: 31337,
        },
        wallets: WalletConfig {
            manager: wallet_manager,
            signer_address: Address::from_str("0x1111111111111111111111111111111111111111")
                .unwrap(),
            signer,
            v1_signer: None,
            usdc_transfer_limit: 1_000_000_000, // 1000 USDC
            eth_transfer_limit: 10_000_000_000_000_000, // 0.01 ETH
            usdc_bonus_limit: 50_000_000,       // 50 USDC
            usdc_refund_limit: 1_000_000_000,   // 1,000 USDC
            faucet_reserve_eth_wei: 20_000_000_000_000_000, // 0.02 ETH
        },
        contracts: ContractAddresses {
            perpcity_registry: Address::from_str("0x2345678901234567890123456789012345678901")
                .unwrap(),
            perp_factory: Address::from_str("0x3456789012345678901234567890123456789012").unwrap(),
            legacy_perp_factories: Vec::new(),
            usdc: Address::from_str("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48").unwrap(),
            ecdsa_verifier_factory: Address::from_str("0x8901234567890123456789012345678901234567")
                .unwrap(),
            multicall3: Some(
                Address::from_str("0xcA11bde05977b3631167028862bE2a173976CA11").unwrap(),
            ), // Standard multicall3 address for tests
            identity_beacon_bytecode: Bytes::new(),
            safe: None,
            fees_module: Address::from_str("0x1111111111111111111111111111111111111111").unwrap(),
            funding_module: Address::from_str("0x2222222222222222222222222222222222222222")
                .unwrap(),
            margin_ratios_module: Address::from_str("0x3333333333333333333333333333333333333333")
                .unwrap(),
            price_impact_module: Address::from_str("0x4444444444444444444444444444444444444444")
                .unwrap(),
            pricing_module: Address::from_str("0x5555555555555555555555555555555555555555")
                .unwrap(),
            protocol_fee_manager: None,
            module_registry: None,
            v1: None,
        },
        auth: AuthConfig {
            access_token: "test_token".to_string(),
            admin_token: "test_admin_token".to_string(),
        },
        registries: Registries {
            beacon_types: Arc::new(BeaconTypeRegistry::test_stub()),
            component_factories: Arc::new(ComponentFactoryRegistry::test_stub()),
            recipes: Arc::new(RecipeRegistry::test_stub()),
        },
        touch: the_beaconator::services::touch::TouchDispatcher::disabled(),
    }
}

/// Create a test AppState with a custom provider (for mocking network behavior)
///
/// This is async because it may create a real WalletManager when REDIS_URL is set.
pub async fn create_test_app_state_with_provider(
    _provider: Arc<the_beaconator::AlloyProvider>,
) -> AppState {
    // Create a random signer for ECDSA operations in tests
    let signer = PrivateKeySigner::random();

    // Build read-only provider separately (uses hardcoded localhost since custom provider URL unknown)
    let read_provider = build_test_read_only_provider("http://localhost:8545");

    // Create WalletManager - uses real Redis if REDIS_URL is set
    let wallet_manager = create_test_wallet_manager().await;

    AppState {
        provider: ProviderConfig {
            read_provider,
            rpc_url: "http://localhost:8545".to_string(),
            chain_id: 31337,
        },
        wallets: WalletConfig {
            manager: wallet_manager,
            signer_address: Address::from_str("0x1111111111111111111111111111111111111111")
                .unwrap(),
            signer,
            v1_signer: None,
            usdc_transfer_limit: 1_000_000_000, // 1000 USDC
            eth_transfer_limit: 10_000_000_000_000_000, // 0.01 ETH
            usdc_bonus_limit: 50_000_000,       // 50 USDC
            usdc_refund_limit: 1_000_000_000,   // 1,000 USDC
            faucet_reserve_eth_wei: 20_000_000_000_000_000, // 0.02 ETH
        },
        contracts: ContractAddresses {
            perpcity_registry: Address::from_str("0x2345678901234567890123456789012345678901")
                .unwrap(),
            perp_factory: Address::from_str("0x3456789012345678901234567890123456789012").unwrap(),
            legacy_perp_factories: Vec::new(),
            usdc: Address::from_str("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48").unwrap(),
            ecdsa_verifier_factory: Address::from_str("0x8901234567890123456789012345678901234567")
                .unwrap(),
            multicall3: Some(
                Address::from_str("0xcA11bde05977b3631167028862bE2a173976CA11").unwrap(),
            ), // Standard multicall3 address for tests
            identity_beacon_bytecode: Bytes::new(),
            safe: None,
            fees_module: Address::from_str("0x1111111111111111111111111111111111111111").unwrap(),
            funding_module: Address::from_str("0x2222222222222222222222222222222222222222")
                .unwrap(),
            margin_ratios_module: Address::from_str("0x3333333333333333333333333333333333333333")
                .unwrap(),
            price_impact_module: Address::from_str("0x4444444444444444444444444444444444444444")
                .unwrap(),
            pricing_module: Address::from_str("0x5555555555555555555555555555555555555555")
                .unwrap(),
            protocol_fee_manager: None,
            module_registry: None,
            v1: None,
        },
        auth: AuthConfig {
            access_token: "test_token".to_string(),
            admin_token: "test_admin_token".to_string(),
        },
        registries: Registries {
            beacon_types: Arc::new(BeaconTypeRegistry::test_stub()),
            component_factories: Arc::new(ComponentFactoryRegistry::test_stub()),
            recipes: Arc::new(RecipeRegistry::test_stub()),
        },
        touch: the_beaconator::services::touch::TouchDispatcher::disabled(),
    }
}

/// Create a mock provider that always returns network errors (for deterministic testing)
pub fn create_mock_provider_with_network_error() -> Arc<the_beaconator::AlloyProvider> {
    // Use a non-existent endpoint that will fail deterministically
    let signer = alloy::signers::local::PrivateKeySigner::random();
    let wallet = alloy::network::EthereumWallet::from(signer);
    let provider = alloy::providers::ProviderBuilder::new()
        .wallet(wallet)
        .connect_http("http://127.0.0.1:1".parse().unwrap()); // Port 1 - guaranteed to fail

    Arc::new(provider)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_anvil_manager() {
        #[allow(deprecated)]
        let anvil = AnvilManager::get_or_create().await;
        assert_eq!(anvil.chain_id, 31337);
        assert!(!anvil.accounts.is_empty());

        // Test that we can create signers
        let signer = anvil.deployer_signer();
        assert_ne!(signer.address(), Address::ZERO);
    }

    #[tokio::test]
    async fn test_abi_loading() {
        let beacon_abi = load_test_abi("Beacon");
        assert!(!beacon_abi.functions.is_empty());

        // perpcity-contracts@v0.1.0: PerpManager replaced by Perp + PerpFactory.
        let perp_factory_abi = load_test_abi("PerpFactory");
        assert!(!perp_factory_abi.functions.is_empty());
        let perp_abi = load_test_abi("Perp");
        assert!(!perp_abi.functions.is_empty());
    }

    #[tokio::test]
    async fn test_app_state_creation() {
        #[allow(deprecated)]
        let app_state = create_test_app_state().await;
        assert_ne!(app_state.wallets.signer_address, Address::ZERO);
        assert_ne!(app_state.contracts.ecdsa_verifier_factory, Address::ZERO);
        assert_ne!(app_state.contracts.perp_factory, Address::ZERO);
    }

    #[tokio::test]
    async fn test_test_deployment() {
        #[allow(deprecated)]
        let anvil = AnvilManager::get_or_create().await;
        let deployment = TestDeployment::deploy(&anvil).await;
        assert!(deployment.is_ok());

        let deployment = deployment.unwrap();
        assert_ne!(deployment.beacon_factory, Address::ZERO);
        assert_ne!(deployment.beacon_registry, Address::ZERO);
        assert_ne!(deployment.perp_factory, Address::ZERO);
    }

    #[tokio::test]
    async fn test_blockchain_utilities() {
        #[allow(deprecated)]
        let app_state = create_test_app_state().await;

        // Test block number
        let block_number = TestUtils::get_block_number(&app_state.provider.read_provider).await;
        assert!(block_number.is_ok());

        // Test balance
        let balance = TestUtils::get_balance(
            &app_state.provider.read_provider,
            app_state.wallets.signer_address,
        )
        .await;
        assert!(balance.is_ok());
        let balance = balance.unwrap();
        assert!(balance > U256::ZERO);
    }

    #[tokio::test]
    async fn test_contract_deployment_mock() {
        let result = mock_contract_deployment("Beacon").await;
        assert_ne!(result.address, Address::ZERO);
        assert!(!result.transaction_hash.is_empty());
        assert!(result.gas_used > 0);
    }
}

// ---------------------------------------------------------------------------
// Anvil fork tier (real deployed contracts)
// ---------------------------------------------------------------------------

/// Deployed per-stage addresses for the fork tier, read from
/// `tests/fork_config/addresses.<stage>.json`. The file must track the
/// release pinned in `.contracts-versions`.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct ForkAddresses {
    pub chain_id: u64,
    /// Default block to pin the fork to (env FORK_BLOCK overrides). Bump it
    /// together with `.contracts-versions` so CI forks a block where the
    /// pinned release is deployed.
    pub fork_block: Option<u64>,
    pub perpcity_registry: Address,
    pub ecdsa_verifier_factory: Address,
    pub perp_factory: Address,
    pub fees_module: Address,
    pub funding_module: Address,
    pub margin_ratios_module: Address,
    pub price_impact_module: Address,
    pub pricing_module: Address,
    pub usdc: Address,
    pub multicall3: Address,
    pub component_factories:
        std::collections::HashMap<the_beaconator::models::ComponentFactoryType, Address>,
}

/// Load the checked-in fork address file for a stage ("testnet").
pub fn load_fork_addresses(stage: &str) -> ForkAddresses {
    let path = format!("tests/fork_config/addresses.{stage}.json");
    let content = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("Failed to read fork address file {path}: {e}"));
    serde_json::from_str(&content)
        .unwrap_or_else(|e| panic!("Failed to parse fork address file {path}: {e}"))
}

impl AnvilManager {
    /// Spawn an Anvil instance forking the chain at `FORK_RPC_URL`,
    /// optionally pinned to block `FORK_BLOCK` (pin it in CI: deterministic
    /// and provider-cache-friendly; needs an archive-capable endpoint such
    /// as Alchemy -- public full nodes prune old state and fail with
    /// "missing trie node". Set `FORK_BLOCK=latest` to un-pin for local runs
    /// against a public RPC). The forked chain id is preserved (Arbitrum
    /// Sepolia = 421614) so the fail-closed production guards see the real
    /// testnet chain.
    pub async fn new_fork(default_block: Option<u64>) -> Self {
        let fork_url =
            std::env::var("FORK_RPC_URL").expect("FORK_RPC_URL must be set for fork tests");
        let mut anvil = Anvil::new().fork(&fork_url);
        let pinned_block = match std::env::var("FORK_BLOCK").ok().as_deref() {
            Some("latest") => None,
            Some(block) => Some(
                block
                    .parse::<u64>()
                    .expect("FORK_BLOCK must be a block number or \"latest\""),
            ),
            None => default_block,
        };
        if let Some(block) = pinned_block {
            anvil = anvil.fork_block_number(block);
        }
        let instance = anvil.spawn();

        let rpc_url = instance.endpoint();
        let chain_id = instance.chain_id();
        let accounts = instance.addresses().to_vec();
        tracing::info!("Started fork Anvil: chain_id={chain_id}, rpc={rpc_url}");

        Self {
            config: AnvilConfig {
                _instance: instance,
                rpc_url,
                chain_id,
                accounts,
            },
        }
    }
}

/// Everything a fork test needs: an AppState wired to the REAL deployed
/// contracts on the fork, the fork addresses, and the single pool wallet all
/// sends come from (one wallet so ownership handovers are deterministic).
pub struct ForkFixture {
    pub app_state: AppState,
    pub addresses: ForkAddresses,
    pub pool_wallet: Address,
    pub anvil: AnvilManager,
}

/// Build an isolated fork fixture: fork Anvil via FORK_RPC_URL, a Redis-backed
/// WalletManager with ONE Anvil dev signer (chain-id-corrected), and a
/// Redis-backed ComponentFactoryRegistry seeded from the checked-in address
/// file. Requires REDIS_URL (the wallet pool and factory registry are
/// Redis-backed in production; stubs cannot acquire wallets).
pub async fn create_fork_fixture() -> ForkFixture {
    let redis_url = std::env::var("REDIS_URL").expect("REDIS_URL must be set for fork tests");
    let addresses = load_fork_addresses("testnet");
    let anvil = AnvilManager::new_fork(addresses.fork_block).await;
    assert_eq!(
        anvil.chain_id(),
        addresses.chain_id,
        "fork chain id must match the address file (is FORK_RPC_URL an Arbitrum Sepolia endpoint?)"
    );

    let test_prefix = format!("fork-test-{}:", uuid::Uuid::new_v4());

    // One signer so every send (creation, registration, perp deploy) comes
    // from the same wallet that receives the registry ownership handover.
    let signer = anvil.get_signer(0).with_chain_id(Some(anvil.chain_id()));
    let pool_wallet = signer.address();
    let manager = WalletManager::test_with_mock_signers_and_prefix(
        &redis_url,
        vec![signer.clone()],
        &test_prefix,
    )
    .await
    .expect("WalletManager for fork tests");
    manager
        .pool()
        .add_wallet(WalletInfo {
            address: pool_wallet,
            key_id: "fork-test-key-0".to_string(),
            status: WalletStatus::Available,
            designated_beacons: vec![],
        })
        .await
        .expect("add fork pool wallet");

    // Component factory registry seeded from the checked-in real addresses.
    let component_factories =
        the_beaconator::services::beacon::ComponentFactoryRegistry::with_prefix(
            &redis_url,
            &test_prefix,
        )
        .await
        .expect("ComponentFactoryRegistry for fork tests");
    let configs: Vec<the_beaconator::models::ComponentFactoryConfig> = addresses
        .component_factories
        .iter()
        .map(
            |(factory_type, address)| the_beaconator::models::ComponentFactoryConfig {
                factory_type: factory_type.clone(),
                address: *address,
                enabled: true,
            },
        )
        .collect();
    component_factories
        .seed_defaults(&configs)
        .await
        .expect("seed fork component factories");

    let read_provider = build_test_read_only_provider(anvil.rpc_url());

    let app_state = AppState {
        provider: ProviderConfig {
            read_provider,
            rpc_url: anvil.rpc_url().to_string(),
            chain_id: anvil.chain_id(),
        },
        wallets: WalletConfig {
            manager: Arc::new(manager),
            signer_address: pool_wallet,
            signer,
            v1_signer: None,
            usdc_transfer_limit: 1_000_000_000,
            eth_transfer_limit: 10_000_000_000_000_000,
            usdc_bonus_limit: 50_000_000,
            usdc_refund_limit: 1_000_000_000, // 1,000 USDC
            faucet_reserve_eth_wei: 20_000_000_000_000_000,
        },
        contracts: ContractAddresses {
            perpcity_registry: addresses.perpcity_registry,
            perp_factory: addresses.perp_factory,
            legacy_perp_factories: Vec::new(),
            usdc: addresses.usdc,
            ecdsa_verifier_factory: addresses.ecdsa_verifier_factory,
            multicall3: Some(addresses.multicall3),
            identity_beacon_bytecode: Bytes::new(),
            safe: None,
            fees_module: addresses.fees_module,
            funding_module: addresses.funding_module,
            margin_ratios_module: addresses.margin_ratios_module,
            price_impact_module: addresses.price_impact_module,
            pricing_module: addresses.pricing_module,
            protocol_fee_manager: None,
            module_registry: None,
            v1: None,
        },
        auth: AuthConfig {
            access_token: "test_token".to_string(),
            admin_token: "test_admin_token".to_string(),
        },
        registries: Registries {
            beacon_types: Arc::new(BeaconTypeRegistry::test_stub()),
            component_factories: Arc::new(component_factories),
            recipes: Arc::new(RecipeRegistry::test_stub()),
        },
        touch: the_beaconator::services::touch::TouchDispatcher::disabled(),
    };

    ForkFixture {
        app_state,
        addresses,
        pool_wallet,
        anvil,
    }
}

/// Transfer Solady `Ownable` ownership of `contract_addr` to `new_owner` by
/// impersonating the current owner (Anvil cheatcodes). Used to adopt the
/// deployed BeaconRegistry on a fork so the test pool wallet can register
/// beacons the way the production beaconator wallet does on testnet.
pub async fn adopt_ownership(
    provider: &ReadOnlyProvider,
    contract_addr: Address,
    new_owner: Address,
) {
    use alloy::providers::Provider;

    // owner() selector 0x8da5cb5b
    let owner_ret: alloy::primitives::Bytes = provider
        .raw_request(
            "eth_call".into(),
            (serde_json::json!({"to": contract_addr, "data": "0x8da5cb5b"}),),
        )
        .await
        .expect("read owner()");
    let owner = Address::from_slice(&owner_ret[12..32]);
    tracing::info!("Adopting ownership of {contract_addr}: {owner} -> {new_owner}");

    let _: () = provider
        .raw_request(
            "anvil_setBalance".into(),
            (owner, U256::from(1_000_000_000_000_000_000u128)),
        )
        .await
        .expect("fund current owner");
    let _: () = provider
        .raw_request("anvil_impersonateAccount".into(), (owner,))
        .await
        .expect("impersonate owner");

    // transferOwnership(address) selector 0xf2fde38b
    let calldata = format!(
        "0xf2fde38b000000000000000000000000{}",
        hex::encode(new_owner)
    );
    let tx_hash: alloy::primitives::B256 = provider
        .raw_request(
            "eth_sendTransaction".into(),
            (serde_json::json!({"from": owner, "to": contract_addr, "data": calldata}),),
        )
        .await
        .expect("send transferOwnership");
    // Wait for the tx to be mined (1s block time).
    for _ in 0..30 {
        let receipt: Option<serde_json::Value> = provider
            .raw_request("eth_getTransactionReceipt".into(), (tx_hash,))
            .await
            .unwrap_or(None);
        if receipt.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }

    let _: () = provider
        .raw_request("anvil_stopImpersonatingAccount".into(), (owner,))
        .await
        .expect("stop impersonating owner");
}
