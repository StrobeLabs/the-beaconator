use alloy::primitives::Address;
use alloy::signers::local::PrivateKeySigner;
use std::time::Duration;
use the_beaconator::services::safe::{SafeCall, SafeTransactionService};

/// A Safe Transaction Service that answers the nonce reads slowly and
/// records every proposed nonce, so two unserialized proposals would read
/// the same pending list and collide.
async fn fake_safe_service(on_chain: u64) -> (String, std::sync::Arc<std::sync::Mutex<Vec<u64>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let proposed = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u64>::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = std::sync::Arc::clone(&proposed);
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let seen = std::sync::Arc::clone(&seen);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let mut len = 0;
                loop {
                    let n = socket.read(&mut buf[len..]).await.unwrap();
                    len += n;
                    let text = String::from_utf8_lossy(&buf[..len]).to_string();
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let body_len = text
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if len >= head_end + 4 + body_len || n == 0 {
                            break;
                        }
                    }
                }
                let text = String::from_utf8_lossy(&buf[..len]).to_string();
                let body = if text.starts_with("POST") {
                    let json = &text[text.find("\r\n\r\n").unwrap() + 4..];
                    let v: serde_json::Value = serde_json::from_str(json).unwrap();
                    seen.lock().unwrap().push(v["nonce"].as_u64().unwrap());
                    "{}".to_string()
                } else if text.contains("multisig-transactions") {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    let pending = seen.lock().unwrap().iter().max().copied();
                    match pending {
                        Some(n) => format!(r#"{{"results":[{{"nonce":{n}}}]}}"#),
                        None => r#"{"results":[]}"#.to_string(),
                    }
                } else {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    format!(r#"{{"nonce":{on_chain}}}"#)
                };
                let status = if text.starts_with("POST") {
                    "201 Created"
                } else {
                    "200 OK"
                };
                let reply = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            });
        }
    });
    (url, proposed)
}

/// Proposals made at the same time take consecutive nonces, not the same one.
#[tokio::test]
async fn concurrent_proposals_take_distinct_nonces() {
    let (url, proposed) = fake_safe_service(7).await;
    let safe = Address::repeat_byte(0x5a);
    let signer = PrivateKeySigner::random();
    let data = [0u8; 4];
    let propose = |url: String| {
        let signer = signer.clone();
        async move {
            SafeTransactionService::new(&url, None)
                .propose_next(
                    safe,
                    42161,
                    SafeCall::call(Address::repeat_byte(1), &data),
                    &signer,
                )
                .await
                .unwrap()
                .0
        }
    };
    let (a, b, c) = tokio::join!(propose(url.clone()), propose(url.clone()), propose(url));
    let mut nonces = vec![a, b, c];
    nonces.sort_unstable();
    assert_eq!(nonces, vec![7, 8, 9]);
    let mut seen = proposed.lock().unwrap().clone();
    seen.sort_unstable();
    assert_eq!(seen, vec![7, 8, 9]);
}
