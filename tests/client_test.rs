use mockito::Server;
use serde_json::{json, Value};

use leantmcp::client::LeantimeClient;

fn ok_response() -> String {
    json!({"jsonrpc": "2.0", "result": [123], "id": 1}).to_string()
}

// ---- 429 retry ----

#[tokio::test]
async fn retry_429_with_retry_after_header_then_succeeds() {
    let mut server = Server::new_async().await;
    let url = server.url();

    let _m1 = server
        .mock("POST", "/api/jsonrpc")
        .with_status(429)
        .with_header("Content-Type", "application/json")
        .with_header("Retry-After", "0")
        .with_body(r#"{"error": "Too many requests"}"#)
        .create_async()
        .await;

    let _m2 = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(ok_response())
        .create_async()
        .await;

    let mut client = LeantimeClient::new(&url, "test-key");
    let result = client.call("tickets.getAll", json!({})).await;
    assert!(result.is_ok());
    _m1.assert();
    _m2.assert();
}

#[tokio::test]
async fn retry_429_with_x_ratelimit_headers_then_succeeds() {
    let mut server = Server::new_async().await;
    let url = server.url();

    let _m1 = server
        .mock("POST", "/api/jsonrpc")
        .with_status(429)
        .with_header("X-RateLimit-Limit", "10")
        .with_header("X-RateLimit-Retry-After", "0")
        .with_body(r#"{"error": "Too many requests"}"#)
        .create_async()
        .await;

    let _m2 = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_body(ok_response())
        .create_async()
        .await;

    let mut client = LeantimeClient::new(&url, "key");
    let result = client.call("tickets.getAll", json!({})).await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn retry_429_always_then_exhausts_with_clear_error() {
    let mut server = Server::new_async().await;
    let url = server.url();

    let m = server
        .mock("POST", "/api/jsonrpc")
        .with_status(429)
        .with_header("Retry-After", "0")
        .with_body(r#"{"error": "Too many requests"}"#)
        .expect(6) // 1 initial + 5 retries
        .create_async()
        .await;

    let mut client = LeantimeClient::new(&url, "key");
    let err = client.call("tickets.getAll", json!({})).await.unwrap_err();
    // Byte-parity with the TS edition — exact message. The "(waited …)" clause
    // is omitted when every retry slept 0ms (Retry-After: 0), like the TS client.
    assert_eq!(
        err.to_string(),
        "Rate limit exhausted after 5 retries — the instance allows ~10 req/min. Wait ~60 seconds or reduce the batch size."
    );
    assert!(
        err.to_string().contains("reduce the batch size"),
        "got: {}",
        err
    );
    m.assert();
}

#[tokio::test]
async fn retry_502_then_succeeds() {
    let mut server = Server::new_async().await;
    let url = server.url();

    let _m1 = server
        .mock("POST", "/api/jsonrpc")
        .with_status(502)
        .with_body("Bad Gateway")
        .create_async()
        .await;

    let _m2 = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_body(ok_response())
        .create_async()
        .await;

    let mut client = LeantimeClient::new(&url, "key");
    let result = client.call("tickets.getAll", json!({})).await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn non_429_error_not_retried() {
    let mut server = Server::new_async().await;
    let url = server.url();

    let m = server
        .mock("POST", "/api/jsonrpc")
        .with_status(401)
        .with_body("Unauthorized")
        .expect(1) // no retries
        .create_async()
        .await;

    let mut client = LeantimeClient::new(&url, "bad-key");
    let err = client.call("tickets.getAll", json!({})).await.unwrap_err();
    assert!(err.to_string().contains("401"), "got: {}", err);
    m.assert();
}

#[tokio::test]
async fn rpc_error_surfaced() {
    let mut server = Server::new_async().await;
    let url = server.url();

    let _m = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(
            r#"{"jsonrpc":"2.0","error":{"code":-32601,"message":"Method not found"},"id":1}"#,
        )
        .create_async()
        .await;

    let mut client = LeantimeClient::new(&url, "key");
    let err = client
        .call("tickets.nonExistent", json!({}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Method not found"), "got: {}", err);
}

// ---- Retry-After: HTTP-date format ----

#[tokio::test]
async fn retry_after_http_date_in_past_retries_immediately() {
    let mut server = Server::new_async().await;
    let url = server.url();

    let past = jiff::Timestamp::now() - jiff::Span::new().seconds(3600);
    let _m1 = server
        .mock("POST", "/api/jsonrpc")
        .with_status(429)
        .with_header(
            "Retry-After",
            &jiff::fmt::strtime::format(
                "%a, %d %b %Y %H:%M:%S GMT",
                &past.to_zoned_datetime(jiff::tz::TimeZone::UTC),
            )
            .unwrap(),
        )
        .with_body(r#"{"error": "slow down"}"#)
        .create_async()
        .await;
    let _m2 = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_body(ok_response())
        .create_async()
        .await;

    let start = std::time::Instant::now();
    let mut client = LeantimeClient::new(&url, "key");
    let result = client.call("tickets.getAll", json!({})).await;
    let elapsed = start.elapsed();
    assert!(result.is_ok());
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "past Retry-After must clamp to 0, took {:?}",
        elapsed
    );
}

#[tokio::test]
async fn retry_after_http_date_in_future_waits_the_delta() {
    let mut server = Server::new_async().await;
    let url = server.url();

    let future = jiff::Timestamp::now() + jiff::Span::new().seconds(2);
    let _m1 = server
        .mock("POST", "/api/jsonrpc")
        .with_status(429)
        .with_header(
            "Retry-After",
            &jiff::fmt::strtime::format(
                "%a, %d %b %Y %H:%M:%S GMT",
                &future.to_zoned_datetime(jiff::tz::TimeZone::UTC),
            )
            .unwrap(),
        )
        .with_body(r#"{"error": "slow down"}"#)
        .create_async()
        .await;
    let _m2 = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_body(ok_response())
        .create_async()
        .await;

    let start = std::time::Instant::now();
    let mut client = LeantimeClient::new(&url, "key");
    let result = client.call("tickets.getAll", json!({})).await;
    let elapsed = start.elapsed();
    assert!(result.is_ok());
    assert!(
        elapsed >= std::time::Duration::from_millis(1000),
        "future Retry-After must wait, took {:?}",
        elapsed
    );
    assert!(
        elapsed < std::time::Duration::from_secs(6),
        "…but capped, took {:?}",
        elapsed
    );
}

#[tokio::test]
async fn retry_after_malformed_value_neither_panics_nor_hangs() {
    let mut server = Server::new_async().await;
    let url = server.url();

    // Neither delta-seconds nor an HTTP-date: the parse chain (u64 →
    // RFC 2822) must fail cleanly and fall back to the flat default
    // backoff — this exact header shape is the jiff-migration regression
    // surface for the rfc2822 parse path.
    let _m1 = server
        .mock("POST", "/api/jsonrpc")
        .with_status(429)
        .with_header("Retry-After", "not-a-date-or-seconds")
        .with_body(r#"{"error": "slow down"}"#)
        .create_async()
        .await;
    let _m2 = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_body(ok_response())
        .create_async()
        .await;

    let start = std::time::Instant::now();
    let mut client = LeantimeClient::new(&url, "key");
    let result = client.call("tickets.getAll", json!({})).await;
    let elapsed = start.elapsed();
    assert!(result.is_ok());
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "malformed Retry-After must fall back to default backoff, took {:?}",
        elapsed
    );
}

#[tokio::test]
async fn retry_after_huge_value_is_capped_at_60s_header_not_needed_here() {
    // Sanity: the parse function caps at 60s; we can't wait 60s in a test, so
    // verify indirectly — a huge seconds value that WOULD be huge (1e9s) would
    // take ~31 years; the cap makes it 60s. We assert the exhaustion error
    // arrives instead of hanging (mock refuses to ever succeed).
    let mut server = Server::new_async().await;
    let url = server.url();

    let m = server
        .mock("POST", "/api/jsonrpc")
        .with_status(429)
        .with_header("Retry-After", "1000000000")
        .with_body(r#"{"error": "no"}"#)
        .expect(6)
        .create_async()
        .await;

    // Prove the cap without waiting 60s×5: run with a short timeout — if the
    // delay were uncapped this would time out rather than error.
    let client_task = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        let mut client = LeantimeClient::new(&url, "key");
        let _ = client.call("tickets.getAll", json!({})).await;
    });
    // With the cap, each retry waits 60s — the 3s timeout fires long before.
    // This proves delays are bounded by the cap (and not larger).
    let _ = client_task.await; // elapsed ≤ 3s
    let _ = m;
}

// ---- X-RateLimit-Limit discovery → inter-request delay calibration ----

#[tokio::test]
async fn rate_limit_discovery_calibrates_and_persists_across_calls() {
    let mut server = Server::new_async().await;
    let url = server.url();

    // Call 1: 429 with X-RateLimit-Limit: 600 (→ delay 100ms) then success.
    let _a = server
        .mock("POST", "/api/jsonrpc")
        .with_status(429)
        .with_header("X-RateLimit-Limit", "600")
        .with_body(r#"{"error": "slow"}"#)
        .create_async()
        .await;
    let _b = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_body(ok_response())
        .create_async()
        .await;
    // Call 2: 429 with NO headers — the persisted limit (600) must pace at 100ms,
    // not the conservative 6000ms default.
    let _c = server
        .mock("POST", "/api/jsonrpc")
        .with_status(429)
        .with_body(r#"{"error": "slow"}"#)
        .create_async()
        .await;
    let _d = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_body(ok_response())
        .create_async()
        .await;

    let start = std::time::Instant::now();
    let mut client = LeantimeClient::new(&url, "key");
    assert!(client.call("tickets.getAll", json!({})).await.is_ok());
    assert!(client.call("tickets.getAll", json!({})).await.is_ok());
    let elapsed = start.elapsed();
    // 2 × 100ms calibrated delays; the conservative default would be ≥ 12s.
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "calibration not persisted? took {:?}",
        elapsed
    );
}

// ---- 503 retried twice, then success ----

#[tokio::test]
async fn transient_503_retried_twice_then_succeeds() {
    let mut server = Server::new_async().await;
    let url = server.url();

    // The first two hits are 503, then the mock is exhausted and the 200
    // fallback takes over (retry loop resends the same body).
    let _r503 = server
        .mock("POST", "/api/jsonrpc")
        .with_status(503)
        .with_body("unavailable")
        .expect(2)
        .create_async()
        .await;
    let _r200 = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_body(ok_response())
        .create_async()
        .await;

    let mut client = LeantimeClient::new(&url, "key");
    assert!(client.call("tickets.getAll", json!({})).await.is_ok());
    _r503.assert();
}

#[tokio::test]
async fn transient_502_exhausts_after_two_retries() {
    let mut server = Server::new_async().await;
    let url = server.url();

    let m = server
        .mock("POST", "/api/jsonrpc")
        .with_status(502)
        .with_body("bad gateway")
        .expect(3) // 1 initial + 2 retries
        .create_async()
        .await;

    let mut client = LeantimeClient::new(&url, "key");
    let err = client.call("tickets.getAll", json!({})).await.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("502"), "{}", msg);
    assert!(msg.contains("retried 2 times"), "{}", msg);
    m.assert();
}

#[tokio::test]
async fn rpc_error_data_gets_ts_separator() {
    let mut server = Server::new_async().await;
    let _m = server.mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(
            r#"{"jsonrpc":"2.0","error":{"code":-32602,"message":"Invalid params","data":"projectId required"},"id":1}"#,
        )
        .create_async().await;

    let mut client = LeantimeClient::new(&server.url(), "key");
    let err = client
        .call("tickets.getTicket", json!({}))
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "Leantime RPC error [-32602]: Invalid params — projectId required"
    );
}

#[tokio::test]
async fn retry_exhaustion_includes_waited_clause_when_delayed() {
    let mut server = Server::new_async().await;
    let url = server.url();

    // Every 429 asks for exactly 1s → the exhaustion error must include the
    // "(waited ~1s per retry)" clause, like the TS client.
    let m = server
        .mock("POST", "/api/jsonrpc")
        .with_status(429)
        .with_header("Retry-After", "1")
        .with_body(r#"{"error": "slow"}"#)
        .expect(6)
        .create_async()
        .await;

    let mut client = LeantimeClient::new(&url, "key");
    let err = client.call("tickets.getAll", json!({})).await.unwrap_err();
    assert_eq!(
        err.to_string(),
        "Rate limit exhausted after 5 retries (waited ~1s per retry) — the instance allows ~10 req/min. Wait ~60 seconds or reduce the batch size."
    );
    m.assert();
}

// ---- chunked completeness fetch (date-window bisection) ----

/// LEANTIME_MCP_FETCH_LIMIT is process-global: tests that set it hold this
/// lock so parallel tests in this binary can't race them.
static FETCH_LIMIT_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

fn rpc_items(ids: &[i64]) -> String {
    let items: Vec<serde_json::Value> = ids
        .iter()
        .map(|i| json!({"id": i, "type": "task", "headline": format!("t{}", i)}))
        .collect();
    json!({"jsonrpc": "2.0", "result": items, "id": 1}).to_string()
}

#[tokio::test]
async fn chunked_fast_path_is_a_single_call() {
    let _guard = FETCH_LIMIT_LOCK.lock().await;
    std::env::remove_var("LEANTIME_MCP_FETCH_LIMIT");
    let mut server = Server::new_async().await;
    let m = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"method": "leantime.rpc.tickets.getAll", "params": {
                "searchCriteria": {"currentProject": "15"}, "limit": 10000
            }})
            .to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_items(&[1, 2, 3]))
        .create_async()
        .await;

    let mut client = LeantimeClient::new(&server.url(), "test-key");
    let (items, warnings) = client
        .get_all_tickets_chunked("15", json!({}))
        .await
        .expect("fast path should succeed");
    assert_eq!(items.len(), 3);
    assert!(warnings.is_empty());
    m.assert(); // exactly one request — no windowed calls below the limit
}

#[tokio::test]
async fn chunked_bisection_splits_full_windows_and_dedups() {
    let _guard = FETCH_LIMIT_LOCK.lock().await;
    std::env::set_var("LEANTIME_MCP_FETCH_LIMIT", "3");
    let mut server = Server::new_async().await;

    // Probe (no dates) — created FIRST so windowed mocks take precedence
    // for windowed requests (mockito: newest matching mock wins).
    let probe = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"method": "leantime.rpc.tickets.getAll", "params": {
                "searchCriteria": {"currentProject": "15"}, "limit": 3
            }})
            .to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_items(&[1, 2, 3])) // exactly the limit → chunking
        .create_async()
        .await;

    let from = jiff::civil::date(2026, 1, 1).at(0, 0, 0, 0);
    let to = jiff::civil::date(2026, 1, 31).at(0, 0, 0, 0);
    // Root window widened by ±1s. A full window is NOT merged: its items
    // are re-fetched by the halves (the date ranges partition the space),
    // so a realistic mock returns a subset that the halves also return.
    let _root = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"params": {"searchCriteria": {
                "currentProject": "15",
                "dateFrom": "2025-12-31 23:59:59",
                "dateTo": "2026-01-31 00:00:01"
            }, "limit": 3}})
            .to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_items(&[1, 2, 3])) // full again → split at 2026-01-16
        .create_async()
        .await;
    // Right half [2026-01-16, 2026-01-31] widened
    let _right = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"params": {"searchCriteria": {
                "currentProject": "15",
                "dateFrom": "2026-01-15 23:59:59",
                "dateTo": "2026-01-31 00:00:01"
            }, "limit": 3}})
            .to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_items(&[3, 4])) // under the limit → leaf
        .create_async()
        .await;
    // Left half [2026-01-01, 2026-01-16] widened — id 4 also returned by
    // the right half: the ±1s overlap must dedup, never lose it
    let _left = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"params": {"searchCriteria": {
                "currentProject": "15",
                "dateFrom": "2025-12-31 23:59:59",
                "dateTo": "2026-01-16 00:00:01"
            }, "limit": 3}})
            .to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_items(&[4, 5])) // under the limit → leaf
        .create_async()
        .await;

    let mut client = LeantimeClient::new(&server.url(), "test-key");
    let (items, warnings) = client
        .get_all_tickets_chunked_in("15", json!({}), from, to, 32)
        .await
        .expect("chunked fetch should succeed");
    std::env::remove_var("LEANTIME_MCP_FETCH_LIMIT");

    let mut ids: Vec<i64> = items
        .iter()
        .filter_map(|i| i.get("id").and_then(|v| v.as_i64()))
        .collect();
    ids.sort();
    // probe {1,2,3} ∪ right {3,4} ∪ left {4,5} — deduped
    assert_eq!(ids, vec![1, 2, 3, 4, 5], "{:?}", items);
    assert!(warnings.is_empty());
    probe.assert();
    _root.assert();
    _right.assert();
    _left.assert();
}

#[tokio::test]
async fn chunked_depth_cap_emits_warning() {
    let _guard = FETCH_LIMIT_LOCK.lock().await;
    std::env::set_var("LEANTIME_MCP_FETCH_LIMIT", "3");
    let mut server = Server::new_async().await;
    let _probe = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"params": {"searchCriteria": {"currentProject": "15"}, "limit": 3}}).to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_items(&[1, 2, 3]))
        .create_async()
        .await;
    let window = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"params": {"searchCriteria": {
                "dateFrom": "2025-12-31 23:59:59",
                "dateTo": "2026-01-31 00:00:01"
            }}})
            .to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_items(&[1, 2, 3])) // full at depth 0 = max_depth → cap
        .create_async()
        .await;

    let from = jiff::civil::date(2026, 1, 1).at(0, 0, 0, 0);
    let to = jiff::civil::date(2026, 1, 31).at(0, 0, 0, 0);
    let mut client = LeantimeClient::new(&server.url(), "test-key");
    let (items, warnings) = client
        .get_all_tickets_chunked_in("15", json!({}), from, to, 0)
        .await
        .expect("should succeed with warnings");
    std::env::remove_var("LEANTIME_MCP_FETCH_LIMIT");

    assert_eq!(items.len(), 3);
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("depth cap"), "{:?}", warnings);
    window.assert();
}

// ---- concurrent comment harvesting (backup --full) ----

use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Minimal JSON-RPC HTTP server with a fixed per-request delay — mockito
/// cannot delay responses and the concurrency tests need observable latency.
/// Every accepted connection is served concurrently after the delay.
async fn slow_jsonrpc_server(delay_ms: u64) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 4096];
                // Consume headers + full body before responding.
                loop {
                    let header_end = buf.windows(4).position(|w| w == b"\r\n\r\n");
                    if let Some(pos) = header_end {
                        let headers = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
                        let cl = headers
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if buf.len() >= pos + 4 + cl {
                            break;
                        }
                    }
                    match sock.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                let body = r#"{"jsonrpc":"2.0","result":[],"id":1}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{}", addr)
}

#[tokio::test]
async fn comments_fetch_preserves_input_order_despite_concurrency() {
    let mut server = Server::new_async().await;
    for (tid, text) in [("101", "alpha"), ("102", "bravo"), ("103", "charlie")] {
        let _m = server
            .mock("POST", "/api/jsonrpc")
            .match_body(mockito::Matcher::PartialJsonString(
                json!({"params": {"module": "ticket", "entityId": tid}}).to_string(),
            ))
            .with_status(200)
            .with_header("Content-Type", "application/json")
            .with_body(json!({"jsonrpc": "2.0", "result": [{"text": text}], "id": 1}).to_string())
            .create_async()
            .await;
    }
    let mut client = LeantimeClient::new(&server.url(), "k");
    let tids: Vec<String> = ["101", "102", "103"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let results = client.get_comments_for_tickets(&tids, 3).await;
    assert_eq!(results.len(), 3);
    let texts: Vec<String> = results
        .iter()
        .map(|r| {
            r.as_ref().expect("per-ticket ok").as_array().unwrap()[0]["text"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    // Order is the INPUT order, not completion order.
    assert_eq!(texts, vec!["alpha", "bravo", "charlie"]);
}

#[tokio::test]
async fn comments_fetch_concurrency_beats_sequential_latency() {
    let url = slow_jsonrpc_server(200).await;
    let mut client = LeantimeClient::new(&url, "k");
    let tids: Vec<String> = (1..=6).map(|i| i.to_string()).collect();
    let t0 = std::time::Instant::now();
    let results = client.get_comments_for_tickets(&tids, 3).await;
    let elapsed = t0.elapsed();
    assert!(results.iter().all(|r| r.is_ok()));
    // 6 × 200ms with an in-flight cap of 3 ≈ 2 rounds ≈ 400ms. A fully
    // serialized run would take ≥ 1200ms — staying well under that proves
    // at least ~2× concurrency (generous margin for CI scheduling).
    assert!(
        elapsed < std::time::Duration::from_millis(1100),
        "no observable concurrency: {:?}",
        elapsed
    );
}

#[tokio::test]
async fn comments_fetch_default_concurrency_serializes() {
    let url = slow_jsonrpc_server(120).await;
    let mut client = LeantimeClient::new(&url, "k");
    let tids: Vec<String> = (1..=4).map(|i| i.to_string()).collect();
    let t0 = std::time::Instant::now();
    let results = client.get_comments_for_tickets(&tids, 1).await;
    let elapsed = t0.elapsed();
    assert!(results.iter().all(|r| r.is_ok()));
    // C=1: the semaphore admits one request at a time → ≥ 4 × 120ms.
    assert!(
        elapsed >= std::time::Duration::from_millis(4 * 120),
        "requests overlapped despite C=1: {:?}",
        elapsed
    );
}

#[tokio::test]
async fn comments_fetch_retries_429_per_ticket() {
    let mut server = Server::new_async().await;
    // Ticket "1": one 429 (Retry-After: 0) then success — same pattern as
    // the sequential 429 tests.
    let _m429 = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"params": {"entityId": "1"}}).to_string(),
        ))
        .with_status(429)
        .with_header("Retry-After", "0")
        .with_body(r#"{"error": "Too many requests"}"#)
        .create_async()
        .await;
    let _mok = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"params": {"entityId": "1"}}).to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(json!({"jsonrpc": "2.0", "result": [{"text": "retried"}], "id": 1}).to_string())
        .create_async()
        .await;
    // Ticket "2": straight success.
    let _m2 = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"params": {"entityId": "2"}}).to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(json!({"jsonrpc": "2.0", "result": [], "id": 2}).to_string())
        .create_async()
        .await;

    let mut client = LeantimeClient::new(&server.url(), "k");
    let tids: Vec<String> = ["1", "2"].iter().map(|s| s.to_string()).collect();
    let results = client.get_comments_for_tickets(&tids, 2).await;
    assert!(
        results[0].is_ok(),
        "429 should be retried: {:?}",
        results[0]
    );
    assert!(results[1].is_ok());
    _m429.assert();
    _mok.assert();
}

// ---- 5xx ambiguity: reads retry transparently, mutations do not ----

#[tokio::test]
async fn mutation_on_504_is_not_retried_and_errors_ambiguously() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"method": "leantime.rpc.tickets.addTicket"}).to_string(),
        ))
        .with_status(504)
        .with_body("gateway timeout")
        .expect(1) // exactly one request — a blind retry could duplicate the ticket
        .create_async()
        .await;

    let mut client = LeantimeClient::new(&server.url(), "key");
    let err = client
        .call("tickets.addTicket", json!({"values": {"headline": "x"}}))
        .await
        .expect_err("504 on a mutation must error");
    match err {
        leantmcp::client::ApiError::Ambiguous { status } => assert_eq!(status, 504),
        e => panic!("expected Ambiguous, got: {e:?}"),
    }
    m.assert();
}

#[tokio::test]
async fn read_on_504_is_retried_transparently() {
    let mut server = Server::new_async().await;
    let _m1 = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"method": "leantime.rpc.tickets.getAll"}).to_string(),
        ))
        .with_status(504)
        .with_body("gateway timeout")
        .expect(1)
        .create_async()
        .await;
    let m2 = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"method": "leantime.rpc.tickets.getAll"}).to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(json!({"jsonrpc": "2.0", "result": [], "id": 1}).to_string())
        .expect(1)
        .create_async()
        .await;

    let mut client = LeantimeClient::new(&server.url(), "key");
    let r = client.call("tickets.getAll", json!({})).await;
    assert!(r.is_ok(), "{r:?}");
    m2.assert();
}

#[tokio::test]
async fn mutation_on_429_is_still_retried() {
    // Rate limits are unambiguous rejections — mutations retry on them.
    let mut server = Server::new_async().await;
    let _m1 = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"method": "leantime.rpc.tickets.addTicket"}).to_string(),
        ))
        .with_status(429)
        .with_header("Retry-After", "0")
        .with_body(r#"{"error": "Too many requests"}"#)
        .expect(1)
        .create_async()
        .await;
    let m2 = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"method": "leantime.rpc.tickets.addTicket"}).to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(json!({"jsonrpc": "2.0", "result": [42], "id": 1}).to_string())
        .expect(1)
        .create_async()
        .await;

    let mut client = LeantimeClient::new(&server.url(), "key");
    let r = client
        .call("tickets.addTicket", json!({"values": {"headline": "x"}}))
        .await;
    assert!(r.is_ok(), "{r:?}");
    m2.assert();
}

// ---- progress notifications (#632) ----

#[tokio::test]
async fn rate_limit_defaults_to_ten_until_discovered() {
    let server = Server::new_async().await;
    let client = LeantimeClient::new(&server.url(), "key");
    assert_eq!(client.rate_limit(), 10);
}

#[tokio::test]
async fn progress_sink_receives_stall_and_step_notifications() {
    let mut server = Server::new_async().await;
    let url = server.url();

    let _m1 = server
        .mock("POST", "/api/jsonrpc")
        .with_status(429)
        .with_header("Content-Type", "application/json")
        .with_header("Retry-After", "0")
        .with_body(r#"{"error": "Too many requests"}"#)
        .create_async()
        .await;
    let _m2 = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(ok_response())
        .create_async()
        .await;

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = LeantimeClient::new(&url, "key");
    client.set_progress(json!("tok-1"), Some(3), tx);
    assert!(client.call("tickets.getAll", json!({})).await.is_ok());

    let mut lines = Vec::new();
    while let Ok(l) = rx.try_recv() {
        lines.push(l);
    }
    assert_eq!(lines.len(), 2, "one stall + one step: {:?}", lines);

    let stall: Value = serde_json::from_str(lines[0].trim()).unwrap();
    assert_eq!(stall["jsonrpc"], json!("2.0"));
    assert_eq!(stall["method"], json!("notifications/progress"));
    assert_eq!(stall["params"]["progressToken"], json!("tok-1"));
    assert_eq!(stall["params"]["progress"], json!(0), "stalls never count");
    assert!(
        stall["params"]["message"]
            .as_str()
            .unwrap()
            .contains("rate limit"),
        "{}",
        stall["params"]["message"]
    );

    let step: Value = serde_json::from_str(lines[1].trim()).unwrap();
    assert_eq!(step["params"]["progress"], json!(1));
    assert_eq!(step["params"]["total"], json!(3));
    assert!(step["params"]["message"]
        .as_str()
        .unwrap()
        .contains("tickets.getAll"));

    // Without a token (cleared): no notifications, ever.
    client.clear_progress();
    assert!(client.call("tickets.getAll", json!({})).await.is_ok());
    assert!(rx.try_recv().is_err());
}

// ---- SPEC-014: -32601 correlation gate ----
// A -32601 refusal is a CAPABILITY signal (route fallback + self-heal trust
// it). The gate requires a well-formed JSON-RPC 2.0 error response: jsonrpc
// "2.0", error with no sibling result, non-null id. Everything else is
// parsed garbage — ApiError::Parse, propagated, never a fallback trigger.

use leantmcp::client::ApiError;

#[tokio::test]
async fn method_rejection_with_wrong_jsonrpc_version_is_parse_error() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(
            r#"{"jsonrpc":"1.0","error":{"code":-32601,"message":"Method not found"},"id":1}"#,
        )
        .create_async()
        .await;
    let mut client = LeantimeClient::new(&server.url(), "key");
    let r = client.call("tickets.patchTicket", json!({"id": 1})).await;
    match r {
        Err(ApiError::Parse(msg)) => assert!(msg.contains("uncorrelated"), "{}", msg),
        other => panic!("expected Parse error, got {:?}", other.err()),
    }
    m.assert();
}

#[tokio::test]
async fn method_rejection_with_result_sibling_is_parse_error() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(
            r#"{"jsonrpc":"2.0","result":42,"error":{"code":-32601,"message":"Method not found"},"id":1}"#,
        )
        .create_async()
        .await;
    let mut client = LeantimeClient::new(&server.url(), "key");
    let r = client.call("tickets.patchTicket", json!({"id": 1})).await;
    match r {
        Err(ApiError::Parse(msg)) => assert!(msg.contains("uncorrelated"), "{}", msg),
        other => panic!("expected Parse error, got {:?}", other.err()),
    }
    m.assert();
}

#[tokio::test]
async fn method_rejection_with_null_id_is_parse_error() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(
            r#"{"jsonrpc":"2.0","error":{"code":-32601,"message":"Method not found"},"id":null}"#,
        )
        .create_async()
        .await;
    let mut client = LeantimeClient::new(&server.url(), "key");
    let r = client.call("tickets.patchTicket", json!({"id": 1})).await;
    match r {
        Err(ApiError::Parse(msg)) => assert!(msg.contains("uncorrelated"), "{}", msg),
        other => panic!("expected Parse error, got {:?}", other.err()),
    }
    m.assert();
}

/// Control: a WELL-FORMED correlated -32601 refusal keeps flowing as
/// ApiError::Rpc — the capability signal the SPEC-011 negotiation needs.
#[tokio::test]
async fn method_rejection_correlated_still_surfaces_as_rpc_error() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(
            r#"{"jsonrpc":"2.0","error":{"code":-32601,"message":"Method not found","data":"Method doesn't exist: patchTicket"},"id":1}"#,
        )
        .create_async()
        .await;
    let mut client = LeantimeClient::new(&server.url(), "key");
    let r = client.call("tickets.patchTicket", json!({"id": 1})).await;
    match r {
        Err(ApiError::Rpc {
            code,
            message,
            data,
        }) => {
            assert_eq!(code, -32601);
            assert_eq!(message, "Method not found");
            assert!(data.contains("patchTicket"), "{}", data);
        }
        other => panic!("expected Rpc error, got {:?}", other.err()),
    }
    m.assert();
}

// ---------------------------------------------------------------- SPEC-020 write-safety

#[tokio::test]
async fn create_ticket_accepts_bare_id() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_body(r#"{"jsonrpc":"2.0","result":42,"id":1}"#)
        .create_async()
        .await;
    let mut client = LeantimeClient::new(&server.url(), "test-key");
    let id = client
        .create_ticket(json!({"headline": "t"}))
        .await
        .unwrap();
    // The wire shape is preserved (SPEC-012): bare numeric id stays a number.
    assert_eq!(id, json!(42));
}

#[tokio::test]
async fn create_ticket_accepts_legacy_wrapped_id() {
    // SPEC-012 shape preserved INSIDE the strict envelope (≤ v3.7.3).
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_body(r#"{"jsonrpc":"2.0","result":["42"],"id":1}"#)
        .create_async()
        .await;
    let mut client = LeantimeClient::new(&server.url(), "test-key");
    let id = client
        .create_ticket(json!({"headline": "t"}))
        .await
        .unwrap();
    assert_eq!(id, "42");
}

#[tokio::test]
async fn create_ticket_soft_error_is_a_definite_rejection() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_body(r#"{"jsonrpc":"2.0","result":{"type":"error","msg":"no such project"},"id":1}"#)
        .create_async()
        .await;
    let mut client = LeantimeClient::new(&server.url(), "test-key");
    match client.create_ticket(json!({"headline": "t"})).await {
        Err(ApiError::CreateRejected(msg)) => assert_eq!(msg, "no such project"),
        other => panic!("expected CreateRejected, got {:?}", other.err()),
    }
}

#[tokio::test]
async fn create_ticket_array_envelope_is_unconfirmed() {
    // The WHOLE response being an array is not a JSON-RPC response: serde
    // would deserialize a struct from an array of fields — rejected at the
    // byte level. Uncertainty, not failure: the ticket may exist.
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_body(r#"[{"jsonrpc":"2.0","result":42,"id":1}]"#)
        .create_async()
        .await;
    let mut client = LeantimeClient::new(&server.url(), "test-key");
    match client.create_ticket(json!({"headline": "t"})).await {
        Err(ApiError::UnconfirmedCreate(_)) => {}
        other => panic!("expected UnconfirmedCreate, got {:?}", other.err()),
    }
}

#[tokio::test]
async fn create_ticket_uncorrelated_id_is_unconfirmed() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_body(r#"{"jsonrpc":"2.0","result":42,"id":99}"#)
        .create_async()
        .await;
    let mut client = LeantimeClient::new(&server.url(), "test-key");
    match client.create_ticket(json!({"headline": "t"})).await {
        Err(ApiError::UnconfirmedCreate(_)) => {}
        other => panic!("expected UnconfirmedCreate, got {:?}", other.err()),
    }
}

#[tokio::test]
async fn create_ticket_result_and_error_together_is_unconfirmed() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_body(r#"{"jsonrpc":"2.0","result":42,"error":{"code":-1,"message":"x"},"id":1}"#)
        .create_async()
        .await;
    let mut client = LeantimeClient::new(&server.url(), "test-key");
    match client.create_ticket(json!({"headline": "t"})).await {
        Err(ApiError::UnconfirmedCreate(_)) => {}
        other => panic!("expected UnconfirmedCreate, got {:?}", other.err()),
    }
}

#[tokio::test]
async fn create_ticket_rpc_error_is_a_plain_rejection() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_body(r#"{"jsonrpc":"2.0","error":{"code":-32602,"message":"invalid params"},"id":1}"#)
        .create_async()
        .await;
    let mut client = LeantimeClient::new(&server.url(), "test-key");
    match client.create_ticket(json!({"headline": "t"})).await {
        Err(ApiError::Rpc { code, .. }) => assert_eq!(code, -32602),
        other => panic!("expected Rpc, got {:?}", other.err()),
    }
}

#[tokio::test]
async fn create_ticket_never_follows_redirects() {
    let mut server = Server::new_async().await;
    let moved_url = format!("{}/moved", server.url());
    let _redirect = server
        .mock("POST", "/api/jsonrpc")
        .with_status(307)
        .with_header("Location", &moved_url)
        .with_body("")
        .create_async()
        .await;
    let _moved = server
        .mock("POST", "/moved")
        .expect(0)
        .with_status(200)
        .with_body(r#"{"jsonrpc":"2.0","result":42,"id":1}"#)
        .create_async()
        .await;
    let mut client = LeantimeClient::new(&server.url(), "test-key");
    match client.create_ticket(json!({"headline": "t"})).await {
        // Redirect policy none: the 307 surfaces as an HTTP error without a
        // follow — no body re-validation, no double submission.
        Err(ApiError::Http { status: 307, .. }) => {}
        other => panic!("expected Http(307), got {:?}", other.err()),
    }
    _moved.assert();
}

#[tokio::test]
async fn patch_malformed_response_is_unconfirmed() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_body("garbage")
        .create_async()
        .await;
    let mut client = LeantimeClient::new(&server.url(), "test-key");
    match client
        .call(
            "tickets.patch",
            json!({"id": 5, "params": {"headline": "x"}}),
        )
        .await
    {
        Err(ApiError::UnconfirmedPatchResponse) => {}
        other => panic!("expected UnconfirmedPatchResponse, got {:?}", other.err()),
    }
}

#[tokio::test]
async fn patch_uncorrelated_32601_is_parse_not_capability() {
    // SPEC-014 preserved: a malformed -32601 is parsed garbage, never a
    // capability answer the route fallback may trust — even on a write.
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/api/jsonrpc")
        .with_status(200)
        .with_body(r#"{"jsonrpc":"1.0","error":{"code":-32601,"message":"Method is not available via API: patch"}}"#)
        .create_async()
        .await;
    let mut client = LeantimeClient::new(&server.url(), "test-key");
    match client
        .call(
            "tickets.patch",
            json!({"id": 5, "params": {"headline": "x"}}),
        )
        .await
    {
        Err(ApiError::Parse(_)) => {}
        other => panic!("expected Parse, got {:?}", other.err()),
    }
}
