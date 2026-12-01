//! S7 / T1: serve a page and the **real** `solde_api` router through a Tauri URI
//! scheme, with no TCP listener anywhere.
//!
//! `S7_MODE` picks the pass: `t1` (default), `isolation`, `limits`, `restart`.
//! Results land in `S7_DATA_DIR` (a temporary directory by default) as
//! `<mode>.json`; the app never writes inside the checkout.

use std::sync::Arc;

use axum::body::{Body, to_bytes};
use tauri::http::{Request, Response, StatusCode};
use tauri_spike::{data_dir, sqlite_url};

const PAGE_T1: &str = include_str!("../../ui/pages/t1.html");
const PAGE_ISOLATION: &str = include_str!("../../ui/pages/isolation.html");
const PAGE_LIMITS: &str = include_str!("../../ui/pages/limits.html");
const PAGE_RESTART: &str = include_str!("../../ui/pages/restart.html");

fn empty(status: StatusCode) -> Response<Vec<u8>> {
    let mut response = Response::new(Vec::new());
    *response.status_mut() = status;
    response
}

fn html(page: String) -> Response<Vec<u8>> {
    let mut response = Response::new(page.into_bytes());
    *response.status_mut() = StatusCode::OK;
    if let Ok(value) = "text/html; charset=utf-8".parse() {
        response.headers_mut().insert("content-type", value);
    }
    response
}

fn json(body: String) -> Response<Vec<u8>> {
    let mut response = Response::new(body.into_bytes());
    *response.status_mut() = StatusCode::OK;
    if let Ok(value) = "application/json".parse() {
        response.headers_mut().insert("content-type", value);
    }
    response
}

/// Echoes the headers the WebView really sends, so the probe can tell whether
/// `Origin`, `Referer` and the session cookie make it through the transport.
///
/// Credential-bearing values are redacted: the point is to know that a cookie
/// travelled, not to copy a session token into a results file.
fn headers_json(headers: &tauri::http::HeaderMap, method: &tauri::http::Method) -> String {
    let mut names: Vec<String> = headers
        .keys()
        .map(|name| name.as_str().to_string())
        .collect();
    names.sort();
    names.dedup();

    let mut out = String::from("{\n");
    for name in names {
        let raw = headers
            .get(name.as_str())
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        let value = match name.as_str() {
            // Keep the cookie names: they say whether `__Host-solde_session`
            // arrived, which is the whole question.
            "cookie" => {
                let cookie_names: Vec<&str> = raw
                    .split(';')
                    .filter_map(|pair| pair.split('=').next())
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .collect();
                format!("<redacted, names: {}>", cookie_names.join(", "))
            }
            "authorization" | "set-cookie" => "<redacted>".to_string(),
            _ => raw.to_string(),
        };
        let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
        out.push_str(&format!("  \"{name}\": \"{escaped}\",\n"));
    }
    out.push_str(&format!("  \"_method\": \"{method}\"\n}}"));
    out
}

/// Outcome of one in-process call made the way the desktop host will.
struct CallResult {
    status: u16,
    body: String,
    session_token: Option<String>,
}

/// The session token the API just minted, read from `Set-Cookie` — the host
/// keeps it in memory and never shows it to the page.
fn minted_session(headers: &tauri::http::HeaderMap) -> Option<String> {
    headers
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|value| {
            let pair = value.split(';').next()?;
            let (name, token) = pair.split_once('=')?;
            matches!(name, "__Host-solde_session" | "solde_session").then(|| token.to_string())
        })
}

async fn call(
    router: &axum::Router,
    token: Option<&str>,
    method: &str,
    path: &str,
    body: Option<serde_json::Value>,
) -> CallResult {
    let mut builder = Request::builder().method(method).uri(path);
    let payload = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            value.to_string()
        }
        None => String::new(),
    };
    let Ok(mut request) = builder.body(Body::from(payload)) else {
        return CallResult {
            status: 0,
            body: "could not build the request".to_string(),
            session_token: None,
        };
    };
    if let Some(token) = token {
        request
            .extensions_mut()
            .insert(solde_api::DesktopSession::new(token.to_string()));
    }

    match tower::ServiceExt::oneshot(router.clone(), request).await {
        Ok(response) => {
            let (parts, body) = response.into_parts();
            let bytes = to_bytes(body, 8 * 1024 * 1024).await.unwrap_or_default();
            CallResult {
                status: parts.status.as_u16(),
                body: String::from_utf8_lossy(&bytes).to_string(),
                session_token: minted_session(&parts.headers),
            }
        }
        Err(_) => CallResult {
            status: 0,
            body: "router error".to_string(),
            session_token: None,
        },
    }
}

fn json_field(body: &str, field: &str) -> Option<serde_json::Value> {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| value.get(field).cloned())
}

/// The S7 criterion: two members in turn, with no cookie anywhere and the
/// session token held by the host.
async fn run_nocookie(router: &axum::Router, setup_code: &str) -> String {
    let mut out = serde_json::Map::new();
    out.insert("cookieUsed".to_string(), serde_json::json!(false));

    let anon = call(router, None, "GET", "/api/v1/me", None).await;

    let setup = call(
        router,
        None,
        "POST",
        "/api/v1/setup",
        Some(serde_json::json!({
            "setup_code": setup_code,
            "household_name": "Isolation household",
            "name": "Alice Admin",
            "email": "alice@example.invalid",
            "password": "correct horse battery staple",
        })),
    )
    .await;
    let alice = setup.session_token.clone();
    let alice_me = call(router, alice.as_deref(), "GET", "/api/v1/me", None).await;

    let account = call(
        router,
        alice.as_deref(),
        "POST",
        "/api/v1/accounts",
        Some(serde_json::json!({
            "kind": "checking",
            "name": "Alice private account",
            "currency": "EUR",
            "balance_minor": 12345,
        })),
    )
    .await;
    let account_id = json_field(&account.body, "id").and_then(|id| id.as_str().map(str::to_string));

    let invite = call(
        router,
        alice.as_deref(),
        "POST",
        "/api/v1/invitations",
        Some(serde_json::json!({ "role": "member" })),
    )
    .await;
    let invitation = json_field(&invite.body, "token");

    let logout = call(
        router,
        alice.as_deref(),
        "POST",
        "/api/v1/auth/logout",
        Some(serde_json::json!({})),
    )
    .await;
    let alice_after = call(router, alice.as_deref(), "GET", "/api/v1/me", None).await;

    let accept = call(
        router,
        None,
        "POST",
        "/api/v1/invitations/accept",
        Some(serde_json::json!({
            "token": invitation,
            "name": "Bob Member",
            "email": "bob@example.invalid",
            "password": "another correct horse battery",
        })),
    )
    .await;
    let bob = accept.session_token.clone();

    let bob_me = call(router, bob.as_deref(), "GET", "/api/v1/me", None).await;
    let bob_accounts = call(router, bob.as_deref(), "GET", "/api/v1/accounts", None).await;
    let bob_list: Vec<serde_json::Value> =
        serde_json::from_str(&bob_accounts.body).unwrap_or_default();

    let mut hidden_detail = None;
    let mut hidden_transactions = None;
    let mut appears_in_list = None;
    if let Some(id) = &account_id {
        hidden_detail = Some(
            call(
                router,
                bob.as_deref(),
                "GET",
                &format!("/api/v1/accounts/{id}"),
                None,
            )
            .await
            .status,
        );
        hidden_transactions = Some(
            call(
                router,
                bob.as_deref(),
                "GET",
                &format!("/api/v1/accounts/{id}/transactions"),
                None,
            )
            .await
            .status,
        );
        appears_in_list = Some(bob_accounts.body.contains(id.as_str()));
    }

    let verdict = match (hidden_detail, hidden_transactions, appears_in_list) {
        (Some(detail), Some(transactions), Some(visible)) => {
            let passed = anon.status == 401
                && setup.status == 201
                && alice_me.status == 200
                && account.status == 201
                && invite.status == 201
                && logout.status == 204
                && alice_after.status == 401
                && accept.status == 201
                && bob_me.status == 200
                && bob_accounts.status == 200
                && bob_list.is_empty()
                && detail == 404
                && transactions == 404
                && !visible;
            if passed { "PASS" } else { "FAIL" }
        }
        _ => "FAIL",
    };

    out.insert("meAnonymous".to_string(), serde_json::json!(anon.status));
    out.insert("setupAlice".to_string(), serde_json::json!(setup.status));
    out.insert(
        "aliceTokenLength".to_string(),
        serde_json::json!(alice.as_ref().map(String::len)),
    );
    out.insert("aliceMe".to_string(), serde_json::json!(alice_me.status));
    out.insert(
        "aliceAccount".to_string(),
        serde_json::json!(account.status),
    );
    out.insert(
        "aliceInvitation".to_string(),
        serde_json::json!(invite.status),
    );
    out.insert(
        "invitationTokenLength".to_string(),
        serde_json::json!(
            invitation
                .as_ref()
                .and_then(|value| value.as_str())
                .map(str::len)
        ),
    );
    out.insert("aliceLogout".to_string(), serde_json::json!(logout.status));
    out.insert(
        "meAfterLogout".to_string(),
        serde_json::json!(alice_after.status),
    );
    out.insert("acceptBob".to_string(), serde_json::json!(accept.status));
    out.insert(
        "bobTokenLength".to_string(),
        serde_json::json!(bob.as_ref().map(String::len)),
    );
    out.insert("bobMe".to_string(), serde_json::json!(bob_me.status));
    out.insert(
        "bobAccountsStatus".to_string(),
        serde_json::json!(bob_accounts.status),
    );
    out.insert(
        "bobAccountCount".to_string(),
        serde_json::json!(bob_list.len()),
    );
    out.insert(
        "bobReadsAliceAccount".to_string(),
        serde_json::json!(hidden_detail),
    );
    out.insert(
        "bobReadsAliceTransactions".to_string(),
        serde_json::json!(hidden_transactions),
    );
    out.insert(
        "aliceAccountVisibleInBobList".to_string(),
        serde_json::json!(appears_in_list),
    );
    out.insert("verdict".to_string(), serde_json::json!(verdict));

    serde_json::to_string_pretty(&serde_json::Value::Object(out))
        .unwrap_or_else(|_| "{\"verdict\": \"FAIL\"}".to_string())
}

fn main() {
    let mode = std::env::var("S7_MODE").unwrap_or_else(|_| "t1".to_string());
    let page_template = match mode.as_str() {
        "isolation" => PAGE_ISOLATION,
        "limits" => PAGE_LIMITS,
        "restart" => PAGE_RESTART,
        _ => PAGE_T1,
    };

    let dir = data_dir();
    let db_url = sqlite_url(&dir.join("solde.db"));
    let results_key = mode.clone();

    let store = match tauri::async_runtime::block_on(solde_storage::connect(&db_url)) {
        Ok(store) => store,
        Err(err) => {
            eprintln!("could not open {db_url}: {err}");
            std::process::exit(1);
        }
    };

    let setup_code = match solde_api::SetupCode::generate() {
        Ok(code) => code,
        Err(_) => {
            eprintln!("could not generate a setup code");
            std::process::exit(1);
        }
    };
    let setup_code_text = setup_code.expose().to_string();

    let api = match solde_api::router(
        store,
        solde_api::ApiConfig {
            setup_code: Some(setup_code),
            ..Default::default()
        },
    ) {
        Ok(router) => Arc::new(router),
        Err(_) => {
            eprintln!("could not build the API router (password hasher unavailable)");
            std::process::exit(1);
        }
    };

    // The no-cookie pass never opens a window: the desktop host is Rust, so the
    // whole scenario runs where the secret already lives.
    if mode == "nocookie" {
        let report = tauri::async_runtime::block_on(run_nocookie(&api, &setup_code_text));
        let path = tauri_spike::write_results("nocookie", report.as_bytes());
        println!("results: {}", path.display());
        return;
    }

    let page = page_template.replace("__SETUP_CODE__", &setup_code_text);
    let builder = tauri::Builder::default().register_asynchronous_uri_scheme_protocol(
        "solde",
        move |_context, request, responder| {
            let api = api.clone();
            let page = page.clone();
            let results_key = results_key.clone();

            tauri::async_runtime::spawn(async move {
                let (parts, body) = request.into_parts();
                let path = parts.uri.path().to_string();

                if path == "/" {
                    responder.respond(html(page));
                    return;
                }

                if path == "/__headers" {
                    responder.respond(json(headers_json(&parts.headers, &parts.method)));
                    return;
                }

                if path == "/__probe" {
                    let bytes = to_bytes(Body::from(body), 4 * 1024 * 1024)
                        .await
                        .unwrap_or_default();
                    let written = tauri_spike::write_results(&results_key, &bytes);
                    eprintln!("results: {}", written.display());
                    responder.respond(empty(StatusCode::NO_CONTENT));
                    return;
                }

                let api_request = Request::from_parts(parts, Body::from(body));
                match tower::ServiceExt::oneshot(api.as_ref().clone(), api_request).await {
                    Ok(response) => {
                        let (parts, body) = response.into_parts();
                        let bytes = to_bytes(body, 16 * 1024 * 1024).await.unwrap_or_default();
                        let mut out = Response::new(bytes.to_vec());
                        *out.status_mut() = parts.status;
                        *out.headers_mut() = parts.headers;
                        responder.respond(out);
                    }
                    Err(_) => responder.respond(empty(StatusCode::INTERNAL_SERVER_ERROR)),
                }
            });
        },
    );

    let app = builder
        .setup(|app| {
            // The page is served by the probe scheme, not by the asset protocol:
            // that is the whole point of T1. WebView2 (Windows) exposes a custom
            // scheme as `http://<scheme>.localhost`; WKWebView (macOS) and
            // WebKitGTK (Linux) use `<scheme>://localhost`.
            let url = if cfg!(windows) {
                tauri::WebviewUrl::External(
                    "http://solde.localhost/"
                        .parse()
                        .map_err(std::io::Error::other)?,
                )
            } else {
                tauri::WebviewUrl::CustomProtocol(
                    "solde://localhost/"
                        .parse()
                        .map_err(std::io::Error::other)?,
                )
            };
            tauri::WebviewWindowBuilder::new(app, "main", url)
                .title("solde S7 probe")
                .inner_size(720.0, 520.0)
                .build()?;
            Ok(())
        })
        .build(tauri::generate_context!());

    match app {
        Ok(app) => app.run(|_handle, _event| {}),
        Err(err) => {
            eprintln!("could not start the webview: {err}");
            std::process::exit(1);
        }
    }
}
