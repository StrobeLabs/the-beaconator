use alloy::primitives::{Address, B256, U256, keccak256};
use alloy::signers::Signer;
use alloy::signers::local::PrivateKeySigner;
use serde::{Deserialize, Serialize};
use std::time::Duration;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// One lock per Safe, held while a proposal is posted, and from the nonce read
/// to the post for [`SafeTransactionService::propose_next`]. The service picks
/// a nonce from the pending list with no lock of its own, so two proposals in
/// flight at once would take the same one. The beaconator runs as one process,
/// so a process-wide lock orders every proposal it makes.
static PROPOSAL_LOCKS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<Address, std::sync::Arc<tokio::sync::Mutex<()>>>>,
> = std::sync::LazyLock::new(Default::default);

async fn proposal_lock(safe_address: Address) -> tokio::sync::OwnedMutexGuard<()> {
    let lock = {
        let mut locks = PROPOSAL_LOCKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::sync::Arc::clone(locks.entry(safe_address).or_default())
    };
    lock.lock_owned().await
}

/// Deserialize a u64 that may arrive as either a JSON number or a string.
fn deserialize_u64_or_string<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum U64OrString {
        Num(u64),
        Str(String),
    }
    match U64OrString::deserialize(deserializer)? {
        U64OrString::Num(n) => Ok(n),
        U64OrString::Str(s) => s.parse().map_err(serde::de::Error::custom),
    }
}

/// How the Safe runs its transaction. Batches delegatecall the MultiSend library.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum SafeOperation {
    Call = 0,
    DelegateCall = 1,
}

/// The call a Safe transaction makes.
#[derive(Clone, Copy, Debug)]
pub struct SafeCall<'a> {
    pub to: Address,
    pub data: &'a [u8],
    pub operation: SafeOperation,
}

impl<'a> SafeCall<'a> {
    /// A plain call from the Safe to `to`.
    pub fn call(to: Address, data: &'a [u8]) -> Self {
        Self {
            to,
            data,
            operation: SafeOperation::Call,
        }
    }
}

/// Client for the Safe Transaction Service API.
///
/// Proposes multisig transactions to a Gnosis Safe via the off-chain
/// Transaction Service, so they appear in the Safe UI for signing.
pub struct SafeTransactionService {
    client: reqwest::Client,
    base_url: String,
    /// Safe API key (a JWT from developer.safe.global). Unauthenticated access is
    /// capped at 2 RPS and 5,000 requests per month per source IP, which one NAT
    /// gateway exhausts in hours; every request then fails with 429.
    api_key: Option<String>,
}

#[derive(Deserialize)]
struct SafeInfoResponse {
    #[serde(deserialize_with = "deserialize_u64_or_string")]
    nonce: u64,
}

#[derive(Deserialize)]
struct MultisigTxListResponse {
    results: Vec<MultisigTxSummary>,
}

#[derive(Deserialize)]
struct MultisigTxSummary {
    #[serde(deserialize_with = "deserialize_u64_or_string")]
    nonce: u64,
}

/// A queued (not executed) multisig transaction, as the Transaction Service lists it.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedSafeTx {
    #[serde(deserialize_with = "deserialize_u64_or_string")]
    pub nonce: u64,
    pub to: Address,
    #[serde(default)]
    pub data: Option<alloy::primitives::Bytes>,
    pub safe_tx_hash: B256,
}

#[derive(Deserialize)]
struct QueuedTxListResponse {
    results: Vec<QueuedSafeTx>,
    #[serde(default)]
    next: Option<String>,
}

/// Most queued transactions one listing reads; more fails closed.
const QUEUED_PAGE: usize = 100;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProposeTransactionRequest {
    to: String,
    value: String,
    data: String,
    operation: u8,
    safe_tx_gas: String,
    base_gas: String,
    gas_price: String,
    gas_token: String,
    refund_receiver: String,
    nonce: u64,
    contract_transaction_hash: String,
    sender: String,
    signature: String,
    origin: String,
}

impl SafeTransactionService {
    pub fn new(base_url: &str, api_key: Option<&str>) -> Self {
        let base_url = base_url.trim_end_matches('/').to_string();
        let mut api_key = api_key
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(str::to_string);
        // The key is a credential: never send it in cleartext, and never let a
        // redirect carry an authenticated request somewhere else. reqwest drops
        // `Authorization` on a cross-host redirect, so a legacy
        // `safe-transaction-<chain>.safe.global` base URL would silently turn into
        // unauthenticated traffic; with a key, a redirect fails loudly instead.
        if api_key.is_some() && !base_url.starts_with("https://") {
            tracing::warn!("SAFE_API_KEY ignored: SAFE_TX_SERVICE_URL is not https");
            api_key = None;
        }
        let redirects = if api_key.is_some() {
            reqwest::redirect::Policy::none()
        } else {
            reqwest::redirect::Policy::default()
        };
        let client = reqwest::Client::builder()
            .timeout(DEFAULT_TIMEOUT)
            .redirect(redirects)
            .build()
            .expect("Failed to build reqwest client");
        Self {
            client,
            base_url,
            api_key,
        }
    }

    /// Attach the API key to a request bound for `base_url` (https, no redirects).
    fn authorize(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.api_key {
            Some(key) => request.bearer_auth(key),
            None => request,
        }
    }

    /// Retrying a persisted proposal uses its exact hash, never a fresh nonce.
    pub async fn proposal_exists(&self, hash: B256) -> Result<bool, String> {
        let response = self
            .authorize(self.client.get(format!(
                "{}/api/v1/multisig-transactions/{hash:#x}/",
                self.base_url
            )))
            .send()
            .await
            .map_err(|_| "Safe lookup failed".to_string())?;
        match response.status().as_u16() {
            200 => Ok(true),
            404 => Ok(false),
            _ => Err("Safe lookup unavailable".to_string()),
        }
    }

    /// Get the next available nonce for a Safe transaction proposal.
    ///
    /// Returns `max(on_chain_nonce, highest_pending_nonce + 1)` to avoid
    /// conflicting with queued-but-unexecuted transactions.
    pub async fn get_nonce(&self, safe_address: Address) -> Result<u64, String> {
        // Get on-chain nonce from Safe info
        let info_url = format!(
            "{}/api/v1/safes/{}/",
            self.base_url,
            safe_address.to_checksum(None)
        );
        let on_chain_nonce = self.fetch_json::<SafeInfoResponse>(&info_url).await?.nonce;

        // Check for pending (non-executed) transactions with higher nonces
        let pending_url = format!(
            "{}/api/v1/safes/{}/multisig-transactions/?executed=false&limit=1&ordering=-nonce",
            self.base_url,
            safe_address.to_checksum(None)
        );
        let pending_list = self
            .fetch_json::<MultisigTxListResponse>(&pending_url)
            .await?;
        let next_nonce = if !pending_list.results.is_empty() {
            let highest_pending = pending_list.results[0].nonce;
            std::cmp::max(on_chain_nonce, highest_pending + 1)
        } else {
            on_chain_nonce
        };

        tracing::info!(
            "Safe nonce: on_chain={}, next={}",
            on_chain_nonce,
            next_nonce
        );
        Ok(next_nonce)
    }

    /// Every queued transaction of `safe_address` with a nonce of at least `min_nonce` (the
    /// Safe's on-chain nonce: lower ones can no longer execute). Fails when the service has
    /// more than one page of them, so a long queue cannot hide one.
    pub async fn queued_transactions(
        &self,
        safe_address: Address,
        min_nonce: u64,
    ) -> Result<Vec<QueuedSafeTx>, String> {
        let url = format!(
            "{}/api/v1/safes/{}/multisig-transactions/?executed=false&nonce__gte={min_nonce}\
             &ordering=nonce&limit={QUEUED_PAGE}",
            self.base_url,
            safe_address.to_checksum(None)
        );
        let list = self.fetch_json::<QueuedTxListResponse>(&url).await?;
        if list.next.is_some() || list.results.len() > QUEUED_PAGE {
            return Err(format!(
                "more than {QUEUED_PAGE} queued Safe transactions; clear the queue first"
            ));
        }
        Ok(list
            .results
            .into_iter()
            .filter(|tx| tx.nonce >= min_nonce)
            .collect())
    }

    /// Fetch JSON from a URL with error handling.
    async fn fetch_json<T: serde::de::DeserializeOwned>(&self, url: &str) -> Result<T, String> {
        let resp = self
            .authorize(self.client.get(url))
            .send()
            .await
            .map_err(|e| format!("Safe TX Service request failed: {e}"))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(format!(
                "Safe Transaction Service returned {status}: {body}"
            ));
        }

        let body = resp
            .text()
            .await
            .map_err(|e| format!("Failed to read Safe TX Service response body: {e}"))?;

        serde_json::from_str(&body).map_err(|e| {
            let preview = if body.chars().count() > 200 {
                let truncated: String = body.chars().take(200).collect();
                format!("{truncated}...")
            } else {
                body.clone()
            };
            format!("Failed to parse Safe TX Service response: {e}. Body: {preview}")
        })
    }

    /// Compute the EIP-712 Safe transaction hash.
    ///
    /// This follows the Gnosis Safe EIP-712 signing scheme:
    /// - Domain: {chainId, verifyingContract: safeAddress}
    /// - SafeTx type with all gas/payment fields set to 0
    pub fn encode_safe_tx_hash(
        safe_address: Address,
        chain_id: u64,
        call: SafeCall,
        nonce: u64,
    ) -> B256 {
        // EIP-712 domain separator
        let domain_type_hash = keccak256("EIP712Domain(uint256 chainId,address verifyingContract)");
        let domain_separator = keccak256(
            [
                domain_type_hash.as_slice(),
                &U256::from(chain_id).to_be_bytes::<32>(),
                &B256::left_padding_from(safe_address.as_slice()).0,
            ]
            .concat(),
        );

        // SafeTx type hash
        let safe_tx_type_hash = keccak256(
            "SafeTx(address to,uint256 value,bytes data,uint8 operation,uint256 safeTxGas,uint256 baseGas,uint256 gasPrice,address gasToken,address refundReceiver,uint256 nonce)",
        );

        // Encode the struct hash
        let data_hash = keccak256(call.data);
        let zero_u256 = U256::ZERO.to_be_bytes::<32>();
        let zero_address = B256::ZERO;

        let struct_hash = keccak256(
            [
                safe_tx_type_hash.as_slice(),                          // typeHash
                &B256::left_padding_from(call.to.as_slice()).0,        // to
                &zero_u256,                                            // value = 0
                data_hash.as_slice(),                                  // keccak256(data)
                &U256::from(call.operation as u8).to_be_bytes::<32>(), // operation
                &zero_u256,                                            // safeTxGas = 0
                &zero_u256,                                            // baseGas = 0
                &zero_u256,                                            // gasPrice = 0
                &zero_address.0,                                       // gasToken = address(0)
                &zero_address.0,                        // refundReceiver = address(0)
                &U256::from(nonce).to_be_bytes::<32>(), // nonce
            ]
            .concat(),
        );

        // EIP-712 final hash: keccak256("\x19\x01" || domainSeparator || structHash)
        keccak256(
            [
                &[0x19u8, 0x01u8] as &[u8],
                domain_separator.as_slice(),
                struct_hash.as_slice(),
            ]
            .concat(),
        )
    }

    /// Propose a transaction to the Safe Transaction Service.
    ///
    /// Signs the transaction with the provided signer and submits it.
    /// The signer must be one of the Safe owners.
    pub async fn propose_transaction(
        &self,
        safe_address: Address,
        chain_id: u64,
        call: SafeCall<'_>,
        nonce: u64,
        signer: &PrivateKeySigner,
    ) -> Result<B256, String> {
        let _turn = proposal_lock(safe_address).await;
        self.post_proposal(safe_address, chain_id, call, nonce, signer)
            .await
    }

    async fn post_proposal(
        &self,
        safe_address: Address,
        chain_id: u64,
        call: SafeCall<'_>,
        nonce: u64,
        signer: &PrivateKeySigner,
    ) -> Result<B256, String> {
        let safe_tx_hash = Self::encode_safe_tx_hash(safe_address, chain_id, call, nonce);

        // Sign the hash
        let signature = signer
            .sign_hash(&safe_tx_hash)
            .await
            .map_err(|e| format!("Failed to sign Safe transaction: {e}"))?;

        // Encode signature as r + s + v (65 bytes)
        let mut sig_bytes = Vec::with_capacity(65);
        sig_bytes.extend_from_slice(&signature.r().to_be_bytes::<32>());
        sig_bytes.extend_from_slice(&signature.s().to_be_bytes::<32>());
        sig_bytes.push(if signature.v() { 28 } else { 27 });

        let sender = signer.address();

        let request_body = ProposeTransactionRequest {
            to: call.to.to_checksum(None),
            value: "0".to_string(),
            data: format!("0x{}", hex::encode(call.data)),
            operation: call.operation as u8,
            safe_tx_gas: "0".to_string(),
            base_gas: "0".to_string(),
            gas_price: "0".to_string(),
            gas_token: Address::ZERO.to_checksum(None),
            refund_receiver: Address::ZERO.to_checksum(None),
            nonce,
            contract_transaction_hash: format!("{safe_tx_hash:#x}"),
            sender: sender.to_checksum(None),
            signature: format!("0x{}", hex::encode(&sig_bytes)),
            origin: "the-beaconator".to_string(),
        };

        let url = format!(
            "{}/api/v1/safes/{}/multisig-transactions/",
            self.base_url,
            safe_address.to_checksum(None)
        );

        let resp = self
            .authorize(self.client.post(&url))
            .json(&request_body)
            .send()
            .await
            .map_err(|e| format!("Failed to propose Safe transaction: {e}"))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(format!(
                "Safe Transaction Service returned {status}: {body}"
            ));
        }

        Ok(safe_tx_hash)
    }

    /// Propose `call` at the Safe's next nonce; the nonce and the proposal hash.
    pub async fn propose_next(
        &self,
        safe_address: Address,
        chain_id: u64,
        call: SafeCall<'_>,
        signer: &PrivateKeySigner,
    ) -> Result<(u64, B256), String> {
        let _turn = proposal_lock(safe_address).await;
        let nonce = self.get_nonce(safe_address).await?;
        let hash = self
            .post_proposal(safe_address, chain_id, call, nonce, signer)
            .await?;
        Ok((nonce, hash))
    }

    /// Returns the default Safe Transaction Service URL for a given chain ID.
    ///
    /// Arbitrum One is the canonical `api.safe.global` host; the legacy
    /// `safe-transaction-arbitrum.safe.global` host now 308-redirects there, and a
    /// redirect would drop the API key. Safe's config service no longer lists
    /// Arbitrum Sepolia at all (checked 2026-10-22), so the testnet entry is kept
    /// only until SAFE_TX_SERVICE_URL points somewhere that answers.
    pub fn default_url_for_chain(chain_id: u64) -> Option<String> {
        match chain_id {
            42161 => Some("https://api.safe.global/tx-service/arb1".to_string()),
            421614 => Some("https://safe-transaction-arbitrum-sepolia.safe.global".to_string()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serves one HTTP request with `body` and returns the request line it got.
    async fn serve_once(body: &'static str) -> (String, tokio::task::JoinHandle<String>) {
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

    #[tokio::test]
    async fn unit_tests_queued_transactions_reads_the_pending_queue() {
        let (url, request) = serve_once(
            r#"{"count":2,"next":null,"previous":null,"results":[
                {"nonce":4,"to":"0x1111111111111111111111111111111111111111","data":null,
                 "safeTxHash":"0x0101010101010101010101010101010101010101010101010101010101010101"},
                {"nonce":"7","to":"0x2222222222222222222222222222222222222222","data":"0xabcd",
                 "safeTxHash":"0x0202020202020202020202020202020202020202020202020202020202020202"}
            ]}"#,
        )
        .await;
        let service = SafeTransactionService::new(&url, None);
        let safe = Address::repeat_byte(0x5a);
        let queued = service.queued_transactions(safe, 5).await.unwrap();
        // Below the on-chain nonce: dropped even if the service lists it.
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].nonce, 7);
        assert_eq!(queued[0].to, Address::repeat_byte(0x22));
        assert_eq!(
            queued[0].data.as_ref().map(|d| d.to_vec()),
            Some(vec![0xab, 0xcd])
        );
        let line = request.await.unwrap();
        assert!(line.contains("executed=false"), "{line}");
        assert!(line.contains("nonce__gte=5"), "{line}");
        assert!(line.contains(&safe.to_checksum(None)), "{line}");
    }

    #[tokio::test]
    async fn unit_tests_queued_transactions_fails_closed_past_one_page() {
        let (url, _request) =
            serve_once(r#"{"count":101,"next":"https://x/?offset=100","results":[]}"#).await;
        let service = SafeTransactionService::new(&url, None);
        let err = service
            .queued_transactions(Address::repeat_byte(0x5a), 0)
            .await
            .unwrap_err();
        assert!(err.contains("more than 100"), "{err}");
    }

    fn built_request(service: &SafeTransactionService) -> reqwest::Request {
        service
            .authorize(
                service
                    .client
                    .get("https://api.safe.global/tx-service/arb1/api/v1/about/"),
            )
            .build()
            .unwrap()
    }

    /// Every Safe API request carries the key as a bearer token when one is configured.
    #[test]
    fn api_key_is_sent_as_bearer_token() {
        let service = SafeTransactionService::new(
            "https://api.safe.global/tx-service/arb1/",
            Some(" key-1 "),
        );
        let request = built_request(&service);
        assert_eq!(
            request.headers().get("authorization").unwrap(),
            "Bearer key-1"
        );
        assert_eq!(service.base_url, "https://api.safe.global/tx-service/arb1");
    }

    /// A cleartext base URL never carries the key.
    #[test]
    fn api_key_is_never_sent_over_http() {
        let service = SafeTransactionService::new("http://127.0.0.1:1", Some("key-1"));
        assert!(service.api_key.is_none());
        assert!(
            built_request(&service)
                .headers()
                .get("authorization")
                .is_none()
        );
    }

    /// A blank SAFE_API_KEY is the same as none: no empty bearer header.
    #[test]
    fn missing_or_blank_api_key_sends_no_authorization() {
        for key in [None, Some(""), Some("   ")] {
            let service =
                SafeTransactionService::new("https://api.safe.global/tx-service/arb1", key);
            assert!(
                built_request(&service)
                    .headers()
                    .get("authorization")
                    .is_none()
            );
        }
    }

    /// Production must talk to the canonical host; the legacy host redirects and drops auth.
    #[test]
    fn arbitrum_one_default_is_the_canonical_host() {
        assert_eq!(
            SafeTransactionService::default_url_for_chain(42161).as_deref(),
            Some("https://api.safe.global/tx-service/arb1")
        );
    }

    /// Our EIP-712 hash for a DelegateCall must equal the hash the prod Safe signed.
    #[test]
    fn delegatecall_hash_matches_an_executed_production_batch() {
        // Prod Safe nonce 63 on Arbitrum One: a MultiSendCallOnly batch the owners signed.
        let data = hex::decode(
            [
                "8d80ff0a000000000000000000000000000000000000000000000000000000000000002000000000",
                "000000000000000000000000000000000000000000000000000001e400bef280befee2cb28c20d1e",
                "4cc1da999b4da0f1fd00000000000000000000000000000000000000000000000000000000000000",
                "00000000000000000000000000000000000000000000000000000000000000002478ab09d8000000",
                "0000000000000000000a33ea45fe9011029641ef63ce8e1c94a8a2999000bef280befee2cb28c20d",
                "1e4cc1da999b4da0f1fd000000000000000000000000000000000000000000000000000000000000",
                "0000000000000000000000000000000000000000000000000000000000000000002478ab09d80000",
                "00000000000000000000c86afc57e78395311a0dfcb11b2d4aaf7a98404d00bef280befee2cb28c2",
                "0d1e4cc1da999b4da0f1fd0000000000000000000000000000000000000000000000000000000000",
                "000000000000000000000000000000000000000000000000000000000000000000002478ab09d800",
                "0000000000000000000000c621c64c6cefe5a6efb1ec42a2264b39726bf83400bef280befee2cb28",
                "c20d1e4cc1da999b4da0f1fd00000000000000000000000000000000000000000000000000000000",
                "00000000000000000000000000000000000000000000000000000000000000000000002478ab09d8",
                "0000000000000000000000003f887db6fa1e5c87646a05f91c304c78a6109dde0000000000000000",
                "0000000000000000000000000000000000000000",
            ]
            .concat(),
        )
        .unwrap();
        let hash = SafeTransactionService::encode_safe_tx_hash(
            "0x2D0be18386297d833E63d0B1F6bc93F391aF6F93"
                .parse()
                .unwrap(),
            42161,
            SafeCall {
                to: "0x9641d764fc13c8B624c04430C7356C1C7C8102e2"
                    .parse()
                    .unwrap(),
                data: &data,
                operation: SafeOperation::DelegateCall,
            },
            63,
        );
        assert_eq!(
            format!("{hash:#x}"),
            "0x4c2ddfb2cce7a7b45e59ad7276c86d27497657d0ac6516eb3246c320139ee338"
        );
    }
}
