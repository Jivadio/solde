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
