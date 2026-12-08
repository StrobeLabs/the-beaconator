use alloy::primitives::{Address, B256};
use alloy::providers::Provider;
use std::{str::FromStr, time::Duration};
use tokio::time::timeout;
use tracing;

use crate::models::beacon_type::{BeaconTypeConfig, FactoryType};
use crate::models::requests::BeaconCreationParams;
use crate::models::responses::CreateBeaconResponse;
use crate::models::{AppState, UpdateBeaconRequest};
use crate::routes::{IBeacon, IBeaconRegistry};
use crate::services::beacon::ecdsa_deploy::create_ecdsa_verifier;
use crate::services::beacon::verifiable::deploy_identity_beacon;
use crate::services::safe::{SafeCall, SafeTransactionService};
use crate::services::transaction::events::parse_index_updated_event;
use crate::services::transaction::execution::send_with_nonce_retry;
use crate::services::wallet::WalletHandle;

/// Outcome of a beacon registration attempt.
#[derive(Debug)]
pub enum RegistrationOutcome {
    /// Beacon was already registered, no action taken.
    AlreadyRegistered,
    /// A Safe multisig transaction was proposed (not yet executed).
    SafeProposed(B256),
    /// Transaction was submitted and confirmed on-chain.
    OnChainConfirmed(B256),
}

/// Outcome of a beacon unregistration attempt.
#[derive(Debug)]
pub enum UnregistrationOutcome {
    /// Beacon was not registered, no action taken.
    AlreadyUnregistered,
    /// A Safe multisig transaction was proposed (not yet executed).
    SafeProposed(B256),
    /// Transaction was submitted and confirmed on-chain.
    OnChainConfirmed(B256),
}

/// How an owner-only registry change (register / unregister) has to be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryRoute {
    /// The configured Safe owns the registry: propose a multisig transaction.
    Safe,
    /// This pool wallet owns the registry: send from it directly.
    Wallet(Address),
    /// The owner could not be read and no Safe is configured: send from any pool wallet.
    AnyWallet,
}

/// Pick the route for a registry change from the registry's owner.
///
/// `safe` is the configured Safe (only when its transaction service is configured too),
/// `pool` the gas-payer wallets. The `PRIVATE_KEY` signer is never a route: it signs
/// digests only and never sends transactions. When the owner cannot be read, the route
/// falls back to the Safe if one is configured, else to any pool wallet.
pub fn route_registry_change(
    registry: Address,
    owner: Option<Address>,
    safe: Option<Address>,
    pool: &[Address],
) -> Result<RegistryRoute, String> {
    let Some(owner) = owner else {
        return Ok(if safe.is_some() {
            RegistryRoute::Safe
        } else {
            RegistryRoute::AnyWallet
        });
    };
    if safe == Some(owner) {
        return Ok(RegistryRoute::Safe);
    }
    if pool.contains(&owner) {
        return Ok(RegistryRoute::Wallet(owner));
    }
    let safe = safe.map_or_else(|| "none".to_string(), |s| format!("{s:#x}"));
    Err(format!(
        "Registry {registry:#x} is owned by {owner:#x}, which is neither the configured Safe \
         ({safe}) nor a pool wallet: transfer the registry's ownership to one of them"
    ))
}

/// Read the registry owner and pick the route for an owner-only change.
async fn registry_route(state: &AppState, registry: Address) -> Result<RegistryRoute, String> {
    let owner = match IBeaconRegistry::new(registry, &*state.provider.read_provider)
        .owner()
        .call()
        .await
    {
        Ok(owner) => Some(owner),
        Err(e) => {
            tracing::warn!("Could not read owner of registry {registry}: {e}");
            None
        }
    };
    let safe = state
        .contracts
        .safe
        .as_ref()
        .filter(|safe| safe.tx_service_url.is_some())
        .map(|safe| safe.address);
    let route = route_registry_change(
        registry,
        owner,
        safe,
        &state.wallets.manager.signer_addresses(),
    )?;
    tracing::info!("Registry {registry} owner {owner:?}: routing change via {route:?}");
    Ok(route)
}

/// Lock the pool wallet a registry route names.
async fn acquire_registry_wallet(
    state: &AppState,
    route: RegistryRoute,
) -> Result<WalletHandle, String> {
    let manager = &state.wallets.manager;
    match route {
        RegistryRoute::Wallet(owner) => manager.acquire_specific_wallet(&owner).await,
        _ => manager.acquire_any_wallet().await,
    }
    .map_err(|e| format!("Failed to acquire wallet: {e}"))
}

/// Create an IdentityBeacon with an ECDSA verifier.
///
/// This function handles:
/// - Wallet acquisition from WalletManager
/// - ECDSA verifier creation via factory
/// - IdentityBeacon deployment via bytecode
///
/// Returns (beacon_address, verifier_address).
pub async fn create_identity_beacon(
    state: &AppState,
    initial_index: u128,
) -> Result<(Address, Address), String> {
    // Acquire a wallet from the pool
    let wallet_handle = state
        .wallets
        .manager
        .acquire_any_wallet()
        .await
        .map_err(|e| format!("Failed to acquire wallet: {e}"))?;

    let wallet_address = wallet_handle.address();
    tracing::info!("Acquired wallet {} for beacon creation", wallet_address);

    // Step 1: Create ECDSA verifier via factory
    let verifier_address = create_ecdsa_verifier(state, &wallet_handle).await?;
    tracing::info!("ECDSA verifier created at {}", verifier_address);

    // Step 2: Deploy IdentityBeacon with the verifier
    let beacon_address =
        deploy_identity_beacon(state, &wallet_handle, verifier_address, initial_index).await?;
    tracing::info!("IdentityBeacon deployed at {}", beacon_address);

    Ok((beacon_address, verifier_address))
}

/// Check if a transaction is already confirmed on-chain
pub async fn is_transaction_confirmed(
    state: &AppState,
    tx_hash: B256,
) -> Result<Option<alloy::rpc::types::TransactionReceipt>, String> {
    tracing::info!(
        "Checking if transaction {} is already confirmed on-chain...",
        tx_hash
    );

    match state
        .provider
        .read_provider
        .get_transaction_receipt(tx_hash)
        .await
    {
        Ok(Some(receipt)) => {
            tracing::info!(
                "Transaction {} is confirmed in block {}",
                tx_hash,
                receipt.block_number.unwrap_or(0)
            );
            Ok(Some(receipt))
        }
        Ok(None) => {
            tracing::info!(
                "Transaction {} not found on-chain (may be pending or dropped)",
                tx_hash
            );
            Ok(None)
        }
        Err(e) => {
            let error_msg = format!("Failed to check transaction {tx_hash} on-chain: {e}");
            tracing::error!("{}", error_msg);
            Err(error_msg)
        }
    }
}

/// Strictly check whether a beacon is registered, propagating RPC / contract-call failures.
///
/// Unlike [`is_beacon_registered`], a failed lookup returns `Err` rather than assuming the beacon
/// is unregistered. Callers that must not treat a provider outage as "absent" (e.g. the unregister
/// flow, where a swallowed error would silently skip the removal and report success) use this.
pub async fn check_beacon_registered(
    state: &AppState,
    beacon_address: Address,
    registry_address: Address,
) -> Result<bool, String> {
    // Create contract instance and call isBeaconRegistered(address) using read provider
    let contract = IBeaconRegistry::new(registry_address, &*state.provider.read_provider);

    contract
        .isBeaconRegistered(beacon_address)
        .call()
        .await
        .map_err(|e| format!("Failed to check beacon registration status: {e}"))
}

/// Check if a beacon is already registered with a registry (lenient).
///
/// A failed lookup is treated as "not registered" so the caller can proceed — the subsequent
/// transaction will fail if there is a real problem. Use [`check_beacon_registered`] when a
/// lookup failure must NOT be silently treated as absent.
pub async fn is_beacon_registered(
    state: &AppState,
    beacon_address: Address,
    registry_address: Address,
) -> Result<bool, String> {
    tracing::info!(
        "Checking if beacon {} is already registered...",
        beacon_address
    );

    match check_beacon_registered(state, beacon_address, registry_address).await {
        Ok(is_registered) => {
            if is_registered {
                tracing::info!("Beacon {} is already registered", beacon_address);
            } else {
                tracing::info!("Beacon {} is not registered", beacon_address);
            }
            Ok(is_registered)
        }
        Err(e) => {
            tracing::warn!("{e}. Assuming not registered.");
            // If we can't check, assume it's not registered to allow the operation to proceed
            Ok(false)
        }
    }
}

/// Register a beacon with a registry
///
/// This function handles:
/// - Pre-registration validation (check if already registered)
/// - Wallet acquisition from WalletManager
/// - Transaction execution with error handling
/// - Transaction confirmation with progressive timeouts
pub async fn register_beacon_with_registry(
    state: &AppState,
    beacon_address: Address,
    registry_address: Address,
) -> Result<RegistrationOutcome, String> {
    tracing::info!(
        "Registering beacon {} with registry {}",
        beacon_address,
        registry_address
    );

    // Check if beacon is already registered
    tracing::info!("Checking if beacon is already registered...");
    let is_registered = is_beacon_registered(state, beacon_address, registry_address).await?;

    if is_registered {
        tracing::info!(
            "Beacon {} is already registered with registry {}, returning success",
            beacon_address,
            registry_address
        );
        return Ok(RegistrationOutcome::AlreadyRegistered);
    }

    // Validate beacon contract exists and has code
    tracing::info!("Validating beacon contract...");
    match state
        .provider
        .read_provider
        .get_code_at(beacon_address)
        .await
    {
        Ok(code) => {
            if code.is_empty() {
                let error_msg = format!("Beacon address {beacon_address} has no deployed code");
                tracing::error!("{}", error_msg);
                return Err(error_msg);
            } else {
                tracing::info!("Beacon contract has {} bytes of code", code.len());
            }
        }
        Err(e) => {
            let error_msg = format!("Failed to check beacon contract: {e}");
            tracing::error!("{}", error_msg);
            return Err(error_msg);
        }
    }

    // The registry owner decides the route: a Safe-owned registry gets a multisig
    // proposal, a pool-wallet-owned one a direct send from that wallet.
    let route = registry_route(state, registry_address).await?;
    if route == RegistryRoute::Safe
        && let Some(safe) = &state.contracts.safe
        && let Some(safe_url) = &safe.tx_service_url
    {
        tracing::info!(
            "Safe configured at {}, proposing multisig transaction",
            safe.address
        );

        // Build registerBeacon(address) calldata
        let call = IBeaconRegistry::registerBeaconCall {
            beacon: beacon_address,
        };
        let calldata = alloy::sol_types::SolCall::abi_encode(&call);

        // Preflight: simulate the registerBeacon call from the Safe to catch reverts early
        let tx_request = alloy::rpc::types::TransactionRequest::default()
            .from(safe.address)
            .to(registry_address)
            .input(alloy::primitives::Bytes::from(calldata.clone()).into());
        match state.provider.read_provider.estimate_gas(tx_request).await {
            Ok(_) => {
                tracing::info!("Preflight estimate_gas succeeded for registerBeacon");
            }
            Err(e) => {
                let error_msg = format!(
                    "Preflight check failed: registerBeacon would revert on registry {registry_address}: {e}",
                );
                tracing::error!("{}", error_msg);
                return Err(error_msg);
            }
        }

        let safe_service = SafeTransactionService::new(safe_url, safe.api_key.as_deref());
        let nonce = safe_service.get_nonce(safe.address).await?;

        let safe_tx_hash = safe_service
            .propose_transaction(
                safe.address,
                state.provider.chain_id,
                SafeCall::call(registry_address, &calldata),
                nonce,
                &state.wallets.signer,
            )
            .await?;

        tracing::info!(
            "Safe transaction proposed (nonce: {}, hash: {})",
            nonce,
            safe_tx_hash
        );
        return Ok(RegistrationOutcome::SafeProposed(safe_tx_hash));
    }

    let wallet_handle = acquire_registry_wallet(state, route).await?;

    let wallet_address = wallet_handle.address();
    tracing::info!("Acquired wallet {} for beacon registration", wallet_address);

    // Build provider with the acquired wallet
    let provider = wallet_handle
        .build_provider(&state.provider.rpc_url)
        .map_err(|e| format!("Failed to build provider: {e}"))?;

    // Create contract instance using the wallet's provider
    let contract = IBeaconRegistry::new(registry_address, &provider);

    // Send the registration transaction (nonce errors retried)
    tracing::info!("Registering beacon with wallet {}", wallet_address);
    let pending_tx = send_with_nonce_retry("registerBeacon", || {
        let wallet_handle = &wallet_handle;
        let call = contract.registerBeacon(beacon_address);
        Box::pin(async move {
            wallet_handle.ensure_lock_held()?;
            call.send().await.map_err(|e| {
                let error_msg = format!("Failed to send registerBeacon transaction: {e}");
                tracing::error!("{}", error_msg);
                error_msg
            })
        })
    })
    .await?;

    tracing::info!("Registration transaction sent, waiting for receipt...");

    // Get the transaction hash before calling get_receipt() (which takes ownership)
    let tx_hash = *pending_tx.tx_hash();
    tracing::info!("Registration transaction hash: {:?}", tx_hash);

    // Use get_receipt() with timeout and fallback to on-chain check
    let receipt = match timeout(Duration::from_secs(60), pending_tx.get_receipt()).await {
        Ok(Ok(receipt)) => {
            tracing::info!("Registration confirmed via get_receipt()");
            receipt
        }
        Ok(Err(e)) => {
            tracing::warn!("get_receipt() failed for registration: {}", e);
            tracing::info!("Falling back to on-chain registration check...");

            tracing::info!("Checking registration transaction {} on-chain...", tx_hash);

            // Try to get the receipt directly from the read provider with timeout
            match timeout(
                Duration::from_secs(30),
                state
                    .provider
                    .read_provider
                    .get_transaction_receipt(tx_hash),
            )
            .await
            {
                Ok(Ok(Some(receipt))) => {
                    tracing::info!("Registration found on-chain via direct receipt lookup");
                    receipt
                }
                Ok(Ok(None)) => {
                    let error_msg = format!(
                        "Registration transaction {tx_hash} not found on-chain after timeout"
                    );
                    tracing::error!("{}", error_msg);
                    tracing::error!("This could indicate:");
                    tracing::error!("  - Registration transaction was dropped/replaced");
                    tracing::error!("  - Network issues prevented confirmation");
                    tracing::error!("  - Registration is still pending");
                    return Err(error_msg);
                }
                Ok(Err(e)) => {
                    let error_msg =
                        format!("Failed to check registration transaction {tx_hash} on-chain: {e}");
                    tracing::error!("{}", error_msg);
                    tracing::error!("Original get_receipt() error: {}", e);
                    return Err(error_msg);
                }
                Err(_) => {
                    let error_msg =
                        format!("Timeout checking registration transaction {tx_hash} on-chain");
                    tracing::error!("{}", error_msg);
                    tracing::error!("Network may be slow or unresponsive");
                    return Err(error_msg);
                }
            }
        }
        Err(_) => {
            tracing::warn!(
                "Initial get_receipt() timed out for registration transaction, trying extended fallback..."
            );
            tracing::info!(
                "Checking registration transaction {} on-chain with progressive timeouts...",
                tx_hash
            );

            // Extended fallback: retry with progressive timeouts (15s, 30s, 60s) for Base network
            let mut retry_count = 0;
            let max_retries = 3;
            let timeout_seconds = [15u64, 30u64, 60u64]; // Progressive timeout pattern

            loop {
                retry_count += 1;
                let current_timeout = timeout_seconds[retry_count - 1];
                tracing::info!(
                    "Registration transaction receipt attempt {}/{} ({}s timeout)",
                    retry_count,
                    max_retries,
                    current_timeout
                );

                match timeout(
                    Duration::from_secs(current_timeout),
                    is_transaction_confirmed(state, tx_hash),
                )
                .await
                {
                    Ok(Ok(Some(receipt))) => {
                        tracing::info!(
                            "Registration transaction found on-chain via extended fallback (attempt {})",
                            retry_count
                        );
                        break receipt;
                    }
                    Ok(Ok(None)) => {
                        if retry_count >= max_retries {
                            let error_msg = format!(
                                "Registration transaction {tx_hash} not found on-chain after {max_retries} attempts"
                            );
                            tracing::error!("{}", error_msg);
                            tracing::error!("This could indicate:");
                            tracing::error!("  - Registration transaction was dropped/replaced");
                            tracing::error!("  - Network issues prevented confirmation");
                            tracing::error!("  - Transaction is still pending (check gas price)");
                            tracing::error!("  - Base network congestion causing delays");
                            return Err(error_msg);
                        }
                        tracing::warn!(
                            "Registration transaction not found on attempt {}, retrying...",
                            retry_count
                        );
                        tokio::time::sleep(Duration::from_secs(3)).await; // Brief pause between retries
                    }
                    Ok(Err(e)) => {
                        let error_msg = format!(
                            "Failed to check registration transaction {tx_hash} on-chain: {e}"
                        );
                        tracing::error!("{}", error_msg);
                        return Err(error_msg);
                    }
                    Err(_) => {
                        if retry_count >= max_retries {
                            let error_msg = format!(
                                "Final timeout waiting for registration transaction receipt {tx_hash} after {max_retries} attempts"
                            );
                            tracing::error!("{}", error_msg);
                            tracing::error!(
                                "All fallback methods exhausted for registration transaction"
                            );
                            return Err(error_msg);
                        }
                        tracing::warn!("Timeout on attempt {}, retrying...", retry_count);
                        tokio::time::sleep(Duration::from_secs(3)).await; // Brief pause between retries
                    }
                }
            }
        }
    };

    let tx_hash = receipt.transaction_hash;
    tracing::info!(
        "Registration transaction confirmed with hash: {:?}",
        tx_hash
    );
    tracing::info!("Registration confirmed in block {:?}", receipt.block_number);

    // Check transaction status - only success if true
    if receipt.status() {
        tracing::info!("Registration transaction succeeded (status: true)");
        Ok(RegistrationOutcome::OnChainConfirmed(tx_hash))
    } else {
        let error_msg = format!("Registration transaction {tx_hash} reverted (status: false)");
        tracing::error!("{}", error_msg);
        tracing::error!("Beacon: {}, Registry: {}", beacon_address, registry_address);
        Err(error_msg)
    }
}

/// Look up a transaction receipt on-chain after `get_receipt()` fails or times out.
///
/// A submitted-but-still-pending transaction returns `Ok(None)` from a single lookup, so this
/// polls with progressive timeouts (mirroring the registration flow) before declaring the
/// transaction missing — otherwise a slow-to-confirm tx would produce a spurious error and a
/// client retry could duplicate it. `op` is a human-readable label used in error messages.
pub(crate) async fn confirm_tx_on_chain(
    state: &AppState,
    tx_hash: B256,
    op: &str,
) -> Result<alloy::rpc::types::TransactionReceipt, String> {
    const TIMEOUTS_SECS: [u64; 3] = [15, 30, 60];
    for (attempt, secs) in TIMEOUTS_SECS.iter().enumerate() {
        let last_attempt = attempt + 1 == TIMEOUTS_SECS.len();
        match timeout(
            Duration::from_secs(*secs),
            is_transaction_confirmed(state, tx_hash),
        )
        .await
        {
            Ok(Ok(Some(receipt))) => return Ok(receipt),
            // A propagated RPC error is terminal — do not keep polling.
            Ok(Err(e)) => {
                return Err(format!(
                    "Failed to check {op} transaction {tx_hash} on-chain: {e}"
                ));
            }
            // Not found yet, or this lookup timed out: retry unless the budget is exhausted.
            Ok(Ok(None)) | Err(_) => {
                if last_attempt {
                    return Err(format!(
                        "{op} transaction {tx_hash} not found on-chain after {} attempts",
                        TIMEOUTS_SECS.len()
                    ));
                }
                tracing::warn!(
                    "{op} transaction {tx_hash} not yet confirmed (attempt {}/{}), retrying...",
                    attempt + 1,
                    TIMEOUTS_SECS.len()
                );
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        }
    }
    // Unreachable: the final iteration always returns, but keep the type-checker happy.
    Err(format!("{op} transaction {tx_hash} confirmation exhausted"))
}

/// Unregister (remove) a beacon from a registry.
///
/// Mirrors [`register_beacon_with_registry`] with an inverted pre-check: a beacon that is
/// not registered is a no-op. The registry owner picks the route (see
/// [`route_registry_change`]): a Safe-owned registry gets a multisig proposal, which only
/// takes effect once signers execute it; a pool-wallet-owned one a direct send from that
/// wallet.
pub async fn unregister_beacon_with_registry(
    state: &AppState,
    beacon_address: Address,
    registry_address: Address,
) -> Result<UnregistrationOutcome, String> {
    tracing::info!(
        "Unregistering beacon {} from registry {}",
        beacon_address,
        registry_address
    );

    // Nothing to do if the beacon is not registered. Use the strict check so a lookup failure
    // (provider outage / bad registry response) surfaces as an error instead of being silently
    // reported as "already unregistered".
    let is_registered = check_beacon_registered(state, beacon_address, registry_address).await?;
    if !is_registered {
        tracing::info!(
            "Beacon {} is not registered with registry {}, nothing to unregister",
            beacon_address,
            registry_address
        );
        return Ok(UnregistrationOutcome::AlreadyUnregistered);
    }

    let route = registry_route(state, registry_address).await?;
    if route == RegistryRoute::Safe
        && let Some(safe) = &state.contracts.safe
        && let Some(safe_url) = &safe.tx_service_url
    {
        tracing::info!(
            "Safe configured at {}, proposing multisig unregister transaction",
            safe.address
        );

        // Build unregisterBeacon(address) calldata
        let call = IBeaconRegistry::unregisterBeaconCall {
            beacon: beacon_address,
        };
        let calldata = alloy::sol_types::SolCall::abi_encode(&call);

        // Preflight: simulate the unregisterBeacon call from the Safe to catch reverts early
        let tx_request = alloy::rpc::types::TransactionRequest::default()
            .from(safe.address)
            .to(registry_address)
            .input(alloy::primitives::Bytes::from(calldata.clone()).into());
        match state.provider.read_provider.estimate_gas(tx_request).await {
            Ok(_) => {
                tracing::info!("Preflight estimate_gas succeeded for unregisterBeacon");
            }
            Err(e) => {
                let error_msg = format!(
                    "Preflight check failed: unregisterBeacon would revert on registry {registry_address}: {e}",
                );
                tracing::error!("{}", error_msg);
                return Err(error_msg);
            }
        }

        let safe_service = SafeTransactionService::new(safe_url, safe.api_key.as_deref());
        let nonce = safe_service.get_nonce(safe.address).await?;

        let safe_tx_hash = safe_service
            .propose_transaction(
                safe.address,
                state.provider.chain_id,
                SafeCall::call(registry_address, &calldata),
                nonce,
                &state.wallets.signer,
            )
            .await?;

        tracing::info!(
            "Safe unregister transaction proposed (nonce: {}, hash: {})",
            nonce,
            safe_tx_hash
        );
        return Ok(UnregistrationOutcome::SafeProposed(safe_tx_hash));
    }

    let wallet_handle = acquire_registry_wallet(state, route).await?;

    let wallet_address = wallet_handle.address();
    tracing::info!(
        "Acquired wallet {} for beacon unregistration",
        wallet_address
    );

    // Build provider with the acquired wallet
    let provider = wallet_handle
        .build_provider(&state.provider.rpc_url)
        .map_err(|e| format!("Failed to build provider: {e}"))?;

    // Create contract instance using the wallet's provider
    let contract = IBeaconRegistry::new(registry_address, &provider);

    // Send the unregistration transaction (nonce errors retried)
    tracing::info!("Unregistering beacon with wallet {}", wallet_address);
    let pending_tx = send_with_nonce_retry("unregisterBeacon", || {
        let wallet_handle = &wallet_handle;
        let call = contract.unregisterBeacon(beacon_address);
        Box::pin(async move {
            wallet_handle.ensure_lock_held()?;
            call.send().await.map_err(|e| {
                let error_msg = format!("Failed to send unregisterBeacon transaction: {e}");
                tracing::error!("{}", error_msg);
                error_msg
            })
        })
    })
    .await?;

    let tx_hash = *pending_tx.tx_hash();
    tracing::info!("Unregistration transaction sent, hash: {:?}", tx_hash);

    // Wait for the receipt, falling back to a direct on-chain lookup.
    let receipt = match timeout(Duration::from_secs(60), pending_tx.get_receipt()).await {
        Ok(Ok(receipt)) => receipt,
        Ok(Err(e)) => {
            tracing::warn!("get_receipt() failed for unregistration: {e}; checking on-chain");
            confirm_tx_on_chain(state, tx_hash, "Unregistration").await?
        }
        Err(_) => {
            tracing::warn!("get_receipt() timed out for unregistration; checking on-chain");
            confirm_tx_on_chain(state, tx_hash, "Unregistration").await?
        }
    };

    let tx_hash = receipt.transaction_hash;
    if receipt.status() {
        tracing::info!(
            "Unregistration transaction {:?} confirmed in block {:?}",
            tx_hash,
            receipt.block_number
        );
        Ok(UnregistrationOutcome::OnChainConfirmed(tx_hash))
    } else {
        let error_msg = format!("Unregistration transaction {tx_hash} reverted (status: false)");
        tracing::error!("{}", error_msg);
        tracing::error!("Beacon: {}, Registry: {}", beacon_address, registry_address);
        Err(error_msg)
    }
}

/// Updates a beacon with new data using a proof.
///
/// This function handles:
/// - Address validation
/// - Wallet acquisition from WalletManager
/// - Transaction execution with error handling
/// - Transaction confirmation with timeouts
pub async fn update_beacon(state: &AppState, request: UpdateBeaconRequest) -> Result<B256, String> {
    // Parse the beacon address
    let beacon_address = match Address::from_str(&request.beacon_address) {
        Ok(addr) => addr,
        Err(e) => {
            tracing::error!("Invalid beacon address: {}", e);
            return Err("Invalid beacon address".to_string());
        }
    };

    tracing::info!("Updating beacon {} with proof data", beacon_address);

    // proof and inputs are already Bytes (from 0x-hex JSON)
    let proof_bytes = request.proof;
    let inputs_bytes = request.public_signals;

    // Acquire a wallet from the pool (prefer wallet designated for this beacon)
    let wallet_handle = state
        .wallets
        .manager
        .acquire_for_beacon(&beacon_address)
        .await
        .map_err(|e| format!("Failed to acquire wallet: {e}"))?;

    let wallet_address = wallet_handle.address();
    tracing::info!("Acquired wallet {} for beacon update", wallet_address);

    // Build provider with the acquired wallet
    let provider = wallet_handle
        .build_provider(&state.provider.rpc_url)
        .map_err(|e| format!("Failed to build provider: {e}"))?;

    // Create contract instance using the wallet's provider
    let contract = IBeacon::new(beacon_address, &provider);

    // Send the update transaction (nonce errors retried)
    tracing::info!("Updating beacon with wallet {}", wallet_address);
    let pending_tx = send_with_nonce_retry("beacon update", || {
        let wallet_handle = &wallet_handle;
        let call = contract.update(proof_bytes.clone(), inputs_bytes.clone());
        Box::pin(async move {
            wallet_handle.ensure_lock_held()?;
            call.send().await.map_err(|e| {
                let error_msg = format!("Failed to send update transaction: {e}");
                tracing::error!("{}", error_msg);
                error_msg
            })
        })
    })
    .await?;

    tracing::info!("Transaction sent, waiting for receipt...");

    // Get the transaction hash before calling get_receipt() (which takes ownership)
    let tx_hash = *pending_tx.tx_hash();
    tracing::info!("Transaction hash: {:?}", tx_hash);

    // Use get_receipt() with timeout and fallback to on-chain check
    let receipt = match timeout(Duration::from_secs(60), pending_tx.get_receipt()).await {
        Ok(Ok(receipt)) => {
            tracing::info!("Transaction confirmed via get_receipt()");
            receipt
        }
        Ok(Err(e)) => {
            tracing::warn!("get_receipt() failed: {}", e);
            tracing::info!("Falling back to on-chain transaction check...");

            tracing::info!("Checking transaction {} on-chain...", tx_hash);

            // Try to get the receipt directly from the read provider with timeout
            match timeout(
                Duration::from_secs(30),
                state
                    .provider
                    .read_provider
                    .get_transaction_receipt(tx_hash),
            )
            .await
            {
                Ok(Ok(Some(receipt))) => {
                    tracing::info!("Transaction found on-chain via direct receipt lookup");
                    receipt
                }
                Ok(Ok(None)) => {
                    let error_msg =
                        format!("Transaction {tx_hash} not found on-chain after timeout");
                    tracing::error!("{}", error_msg);
                    return Err(error_msg);
                }
                Ok(Err(e)) => {
                    let error_msg = format!("Failed to check transaction {tx_hash} on-chain: {e}");
                    tracing::error!("{}", error_msg);
                    return Err(error_msg);
                }
                Err(_) => {
                    let error_msg = format!("Timeout checking transaction {tx_hash} on-chain");
                    tracing::error!("{}", error_msg);
                    return Err(error_msg);
                }
            }
        }
        Err(_) => {
            let error_msg = format!("Timeout waiting for transaction {tx_hash} receipt");
            tracing::error!("{}", error_msg);
            return Err(error_msg);
        }
    };

    tracing::info!(
        "Update transaction confirmed with hash: {:?}",
        receipt.transaction_hash
    );

    // First check transaction status
    if !receipt.status() {
        let error_msg = format!("Update transaction {tx_hash} reverted (status: false)");
        tracing::error!("{}", error_msg);
        tracing::error!("Receipt: {:?}", receipt);
        return Err(error_msg);
    }

    // Parse and validate IndexUpdated event was emitted
    match parse_index_updated_event(&receipt, beacon_address) {
        Ok(new_index) => {
            tracing::info!(
                "Update transaction succeeded - beacon {} updated to index: {}",
                beacon_address,
                new_index
            );
            Ok(tx_hash)
        }
        Err(e) => {
            let error_msg = format!(
                "Transaction succeeded but IndexUpdated event not found: {e}. This indicates the update may not have been applied."
            );
            tracing::error!("{}", error_msg);
            Err(error_msg)
        }
    }
}

/// Dispatch beacon creation based on FactoryType.
///
/// For Identity type, creates an ECDSA verifier + deploys IdentityBeacon.
pub async fn create_beacon_by_type(
    state: &AppState,
    config: &BeaconTypeConfig,
    params: Option<&BeaconCreationParams>,
) -> Result<(Address, Address), String> {
    match config.factory_type {
        FactoryType::Identity => {
            let initial_index = params
                .and_then(|p| p.initial_index)
                .unwrap_or(1_000_000_000_000_000_000); // Default 1e18 (WAD)

            create_identity_beacon(state, initial_index).await
        }
        FactoryType::LBCGBM => Err("Use POST /create_lbcgbm_beacon for LBCGBM beacons".to_string()),
        FactoryType::WeightedSumComposite => {
            Err("Use POST /create_weighted_sum_composite_beacon for composite beacons".to_string())
        }
    }
}

/// Create a beacon by type and optionally register it with the configured registry.
pub async fn create_and_register_beacon_by_type(
    state: &AppState,
    config: &BeaconTypeConfig,
    params: Option<&BeaconCreationParams>,
) -> Result<CreateBeaconResponse, String> {
    let (beacon_address, _verifier_address) = create_beacon_by_type(state, config, params).await?;

    let (registered, safe_proposal_hash) = if let Some(registry_address) = config.registry_address {
        match register_beacon_with_registry(state, beacon_address, registry_address).await {
            Ok(RegistrationOutcome::OnChainConfirmed(_))
            | Ok(RegistrationOutcome::AlreadyRegistered) => {
                tracing::info!(
                    "Beacon {} registered with registry {}",
                    beacon_address,
                    registry_address
                );
                (true, None)
            }
            Ok(RegistrationOutcome::SafeProposed(hash)) => {
                tracing::info!(
                    "Beacon {} Safe registration proposed (hash: {}), not yet confirmed",
                    beacon_address,
                    hash
                );
                (false, Some(format!("{hash:#x}")))
            }
            Err(e) => {
                tracing::warn!(
                    "Beacon {} created but registration failed: {}",
                    beacon_address,
                    e
                );
                (false, None)
            }
        }
    } else {
        (false, None)
    };

    Ok(CreateBeaconResponse {
        beacon_address: format!("{beacon_address:#x}"),
        beacon_type: config.slug.clone(),
        factory_address: format!("{:#x}", config.factory_address),
        registered,
        safe_proposal_hash,
    })
}
