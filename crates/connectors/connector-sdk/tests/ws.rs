// SPDX-License-Identifier: AGPL-3.0-or-later
//! `WsClient` contract, offline against `testkit::ScriptedWs`.

use solde_connector_sdk::ConnectorError;
use solde_connector_sdk::http::Url;
use solde_connector_sdk::testkit::{ScriptedWs, WsStep, block_on};
use solde_connector_sdk::ws::{WsMessage, WsRequest};

fn url(s: &str) -> Url {
    match Url::parse(s) {
        Ok(u) => u,
        Err(e) => panic!("bad test URL: {e}"),
    }
}

#[test]
fn replays_frames_records_sent_and_ends_with_none() {
    let script = ScriptedWs::new(vec![vec![
        WsStep::Message(WsMessage::text("connected")),
        WsStep::Message(WsMessage::Binary(vec![1, 2, 3])),
    ]]);
    let client = script.client();
    block_on(async {
        let mut conn = client
            .connect(WsRequest::new(url("wss://ws.bank.invalid/api/12345678901")))
            .await
            .unwrap();
        conn.send(WsMessage::text("sub 1")).await.unwrap();
        assert_eq!(
            conn.recv().await.unwrap(),
            Some(WsMessage::text("connected"))
        );
        assert_eq!(
            conn.recv().await.unwrap(),
            Some(WsMessage::Binary(vec![1, 2, 3]))
        );
        assert_eq!(conn.recv().await.unwrap(), None);
        conn.close().await.unwrap();
        conn.close().await.unwrap();
        assert!(conn.send(WsMessage::text("late")).await.is_err());
    });
    assert_eq!(script.sent(), vec![WsMessage::text("sub 1")]);
    assert_eq!(script.closed(), 1);
    assert_eq!(
        script.connects(),
        vec!["ws.bank.invalid/api/{id}".to_owned()]
    );
}

#[test]
fn refuses_plain_ws() {
    let script = ScriptedWs::new(vec![vec![]]);
    let err = block_on(
        script
            .client()
            .connect(WsRequest::new(url("ws://ws.bank.invalid/"))),
    )
    .err()
    .unwrap();
    assert!(matches!(err, ConnectorError::Broken { .. }));
    assert!(script.connects().is_empty());
}

#[test]
fn scripted_failure_and_exhausted_scripts_are_errors() {
    let script = ScriptedWs::new(vec![vec![WsStep::Fail(ConnectorError::Network(
        "reset".to_owned(),
    ))]]);
    let client = script.client();
    block_on(async {
        let mut conn = client
            .connect(WsRequest::new(url("wss://ws.bank.invalid/")))
            .await
            .unwrap();
        assert!(matches!(conn.recv().await, Err(ConnectorError::Network(_))));
        let second = client
            .connect(WsRequest::new(url("wss://ws.bank.invalid/")))
            .await;
        assert!(second.is_err());
    });
}

#[test]
fn debug_never_shows_payload_query_or_headers() {
    let secret = "CANARY-7f3a9c";
    let msg = WsMessage::text(format!("token {secret}"));
    let req = WsRequest::new(url(&format!("wss://ws.bank.invalid/x?t={secret}")))
        .header("Authorization", secret);
    let shown = format!("{msg:?} {req:?} {:?}", ScriptedWs::new(vec![]).client());
    assert!(!shown.contains(secret), "{shown}");
}
