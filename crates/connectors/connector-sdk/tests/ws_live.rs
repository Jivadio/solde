// SPDX-License-Identifier: AGPL-3.0-or-later
//! `WsClient` in Live and Record modes against a local WebSocket server, and
//! the recording replayed offline.

// The SDK's own tests exercise what bank crates may not use (building
// clients, local servers, temp files); the bans target bank crates only.
#![allow(clippy::disallowed_types, clippy::disallowed_methods)]
// The handshake callback's error type is fixed by tungstenite.
#![allow(clippy::result_large_err)]

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use solde_connector_sdk::ConnectorError;
use solde_connector_sdk::http::Url;
use solde_connector_sdk::testkit::{CANARY, assert_no_canary, block_on, capture_logs};
use solde_connector_sdk::ws::{
    MAX_FRAME_BYTES, WsClient, WsConfig, WsFixtureSet, WsMessage, WsRequest,
};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;

/// A fake bank speaking a Trade Republic-like protocol on 127.0.0.1. The
/// path picks the scenario; returns the `ws://` base URL.
async fn spawn_bank() -> Url {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a loopback port");
    let addr = listener.local_addr().expect("local address");
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut path = String::new();
                let check = |req: &Request, resp: Response| {
                    path = req.uri().path().to_owned();
                    match path.as_str() {
                        "/slow-down" => {
                            let mut refused = ErrorResponse::new(None);
                            *refused.status_mut() = StatusCode::TOO_MANY_REQUESTS;
                            refused
                                .headers_mut()
                                .insert("retry-after", "7".parse().expect("header"));
                            Err(refused)
                        }
                        "/forbidden" => {
                            let mut refused = ErrorResponse::new(None);
                            *refused.status_mut() = StatusCode::FORBIDDEN;
                            Err(refused)
                        }
                        _ => {
                            // The secret reached the server in the header.
                            let auth = req
                                .headers()
                                .get("authorization")
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or_default();
                            assert!(auth.contains(CANARY), "missing authorization header");
                            Ok(resp)
                        }
                    }
                };
                let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(tcp, check).await else {
                    return;
                };
                match path.as_str() {
                    "/huge" => {
                        let big = "x".repeat(MAX_FRAME_BYTES + 1);
                        let _ = ws.send(Message::text(big)).await;
                    }
                    "/quiet" => {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                    _ => {
                        // Handshake frame, then one subscription.
                        let hello = ws.next().await;
                        assert!(
                            matches!(&hello, Some(Ok(Message::Text(t))) if t.starts_with("connect 31 ")),
                            "unexpected first frame"
                        );
                        let _ = ws.send(Message::text("connected")).await;
                        let sub = ws.next().await;
                        assert!(
                            matches!(&sub, Some(Ok(Message::Text(t))) if t.contains(CANARY)),
                            "the subscription must carry the token"
                        );
                        let accounts = json!({"accounts": [{
                            "accountNumber": "12345678901",
                            "iban": "FR00TEST000000000000000001A",
                            "holder": {"firstName": "Alice"},
                            "label": "MRS A EXAMPLE",
                            "balance": 12345
                        }], "sessionToken": format!("tok-{CANARY}")});
                        let _ = ws.send(Message::text(format!("1 A {accounts}"))).await;
                        let _ = ws.send(Message::Ping(vec![1].into())).await;
                        let session = json!({"type": "session", "accessToken": "tok-abc"});
                        let _ = ws.send(Message::text(session.to_string())).await;
                        let refresh = format!(r#"{{"refreshToken":"{CANARY}-refresh"}}"#);
                        let _ = ws.send(Message::binary(refresh.into_bytes())).await;
                        let _ = ws.close(None).await;
                    }
                }
            });
        }
    });
    Url::parse(&format!("ws://{addr}/")).expect("mock URL")
}

fn request(base: &Url, path: &str) -> WsRequest {
    WsRequest::new(base.join(path).expect("URL"))
        .header("authorization", &format!("Bearer {CANARY}"))
}

/// Runs the scenario a connector would: hello, subscribe, read to the end.
async fn run_session(client: &WsClient, req: WsRequest) -> Vec<WsMessage> {
    let mut conn = client.connect(req).await.expect("connect");
    conn.send(WsMessage::text(r#"connect 31 {"locale":"en"}"#))
        .await
        .expect("send hello");
    let mut frames = vec![conn.recv().await.expect("recv").expect("hello answer")];
    let sub = format!(r#"sub 1 {{"type":"accounts","token":"{CANARY}"}}"#);
    conn.send(WsMessage::text(sub)).await.expect("send sub");
    while let Some(frame) = conn.recv().await.expect("recv") {
        frames.push(frame);
    }
    conn.close().await.expect("close");
    conn.close().await.expect("close twice");
    frames
}

#[test]
fn live_frames_errors_and_redacted_logs() {
    let (_, logs) = capture_logs(|| {
        block_on(async {
            let base = spawn_bank().await;
            let client = WsClient::new(
                WsConfig::live()
                    .with_plain_ws()
                    .with_timeout(Duration::from_millis(500)),
            )
            .unwrap();

            let url = base
                .join(&format!("api/12345678901?token={CANARY}"))
                .unwrap();
            let frames = run_session(&client, request(&url, "")).await;
            assert_eq!(frames.len(), 4, "{frames:?}");
            assert_eq!(frames[0], WsMessage::text("connected"));
            let WsMessage::Text(accounts) = &frames[1] else {
                panic!("expected text")
            };
            assert!(accounts.starts_with("1 A {") && accounts.contains("12345678901"));
            assert!(matches!(&frames[3], WsMessage::Binary(b) if !b.is_empty()));

            let err = client
                .connect(request(&base, "slow-down"))
                .await
                .err()
                .unwrap();
            assert_eq!(
                err,
                ConnectorError::RateLimited {
                    retry_after: Some(Duration::from_secs(7))
                }
            );
            let err = client
                .connect(request(&base, "forbidden"))
                .await
                .err()
                .unwrap();
            assert_eq!(
                err,
                ConnectorError::Network("WebSocket handshake refused (status 403)".to_owned())
            );

            let mut huge = client.connect(request(&base, "huge")).await.unwrap();
            assert_eq!(
                huge.recv().await.unwrap_err(),
                ConnectorError::broken("WebSocket frame too large")
            );

            let mut quiet = client.connect(request(&base, "quiet")).await.unwrap();
            assert_eq!(
                quiet.recv().await.unwrap_err(),
                ConnectorError::Network("timeout".to_owned())
            );
        })
    });
    assert!(logs.contains("path=/api/{id}"), "{logs}");
    assert!(logs.contains("ws connected"), "{logs}");
    assert_no_canary(&logs, "logs");
    for leaked in ["token=", "12345678901", "tok-abc", "Alice", "connected\""] {
        assert!(!logs.contains(leaked), "{leaked} leaked into logs:\n{logs}");
    }
}

#[test]
fn record_scrubs_then_replays_offline() {
    let dir = std::env::temp_dir().join(format!("solde-sdk-ws-record-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    let live = block_on(async {
        let base = spawn_bank().await;
        let client = WsClient::new(WsConfig::record(&dir).unwrap().with_plain_ws()).unwrap();
        let url = base.join(&format!("?lang=fr&token={CANARY}")).unwrap();
        run_session(&client, request(&url, "")).await
    });
    assert_eq!(live.len(), 4);

    let names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["0000-ws.json"]);
    let recorded = std::fs::read_to_string(dir.join(&names[0])).unwrap();
    assert_no_canary(&recorded, "the recorded frames");
    for leaked in [
        "tok-abc",
        "Alice",
        "FR00TEST",
        "MRS A EXAMPLE",
        "12345678901",
        "authorization",
        "Bearer",
        "connect 31",
        "sub 1",
    ] {
        assert!(
            !recorded.contains(leaked),
            "{leaked} leaked into the fixture:\n{recorded}"
        );
    }

    // Replay the recording offline: same frames, scrubbed.
    block_on(async {
        let client = WsClient::replay(WsFixtureSet::from_dir(&dir).unwrap()).unwrap();
        let url = Url::parse("wss://bank.invalid/?lang=fr&token=SCRUBBED").unwrap();
        let frames = run_session(&client, WsRequest::new(url)).await;
        assert_eq!(frames.len(), 4, "{frames:?}");
        assert_eq!(frames[0], WsMessage::text("connected"));
        let WsMessage::Text(accounts) = &frames[1] else {
            panic!("expected text")
        };
        let payload: Value = serde_json::from_str(accounts.strip_prefix("1 A ").unwrap()).unwrap();
        let account = &payload["accounts"][0];
        assert_eq!(account["iban"], "FR7600000000000000000000001");
        assert_eq!(account["accountNumber"], "ID00000001");
        assert_eq!(account["balance"], 12345);
        assert_eq!(payload["sessionToken"], "SCRUBBED");
        let WsMessage::Text(session) = &frames[2] else {
            panic!("expected text")
        };
        let session: Value = serde_json::from_str(session).unwrap();
        assert_eq!(session["type"], "session");
        assert_eq!(session["accessToken"], "SCRUBBED");
        assert_eq!(
            frames[3],
            WsMessage::Binary(br#"{"refreshToken":"SCRUBBED"}"#.to_vec())
        );

        // Strict: one recorded connection, one replayed connection.
        let again = Url::parse("wss://bank.invalid/?lang=fr&token=SCRUBBED").unwrap();
        assert!(client.connect(WsRequest::new(again)).await.is_err());
    });

    std::fs::remove_dir_all(&dir).unwrap();
}
