//! S7 / deep links: does a scheme URL reach the app, both when it is already
//! running and when it starts cold, and do two deliveries of the same URL both
//! reach the handler (they do — single use is the application's job)?
//!
//! `S7_REGISTER_SCHEME=1` registers the scheme with the OS first. On macOS that
//! does nothing: LaunchServices only learns a scheme from a bundled `.app`.
//!
//! Values in the URL (`code`, `state`) are redacted in the log.

use tauri_plugin_deep_link::DeepLinkExt as _;
use tauri_spike::{data_dir, log_line, redact_url};

const SCHEME: &str = "solde-s7probe";

fn main() {
    let log = data_dir().join("deeplink.log");
    log_line(&log, &format!("START pid={}", std::process::id()));

    // On Windows the shell starts the executable with the URL as an argument.
    for arg in std::env::args().skip(1) {
        log_line(&log, &format!("startup-arg: {}", redact_url(&arg)));
    }

    let forward_log = log.clone();
    let setup_log = log.clone();
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(
            move |_app, argv, _cwd| {
                let args: Vec<String> = argv.iter().map(|arg| redact_url(arg)).collect();
                log_line(&forward_log, &format!("FORWARDED argv={args:?}"));
            },
        ))
        .plugin(tauri_plugin_deep_link::init())
        .setup(move |app| {
            if std::env::var("S7_REGISTER_SCHEME").as_deref() == Ok("1") {
                match app.deep_link().register_all() {
                    Ok(()) => log_line(&setup_log, "registered scheme"),
                    Err(err) => log_line(&setup_log, &format!("register failed: {err}")),
                }
            }

            // macOS hands a URL opened while the app runs through this event.
            let event_log = setup_log.clone();
            let _listener = app.deep_link().on_open_url(move |event| {
                for url in event.urls() {
                    log_line(
                        &event_log,
                        &format!("OPEN-URL {}", redact_url(url.as_str())),
                    );
                }
            });

            // ... and the URL that started the app through `get_current`.
            match app.deep_link().get_current() {
                Ok(Some(urls)) => {
                    for url in urls {
                        log_line(
                            &setup_log,
                            &format!("GET-CURRENT {}", redact_url(url.as_str())),
                        );
                    }
                }
                Ok(None) => log_line(&setup_log, "GET-CURRENT none"),
                Err(err) => log_line(&setup_log, &format!("GET-CURRENT error: {err}")),
            }

            let url = tauri::WebviewUrl::App("index.html".into());
            tauri::WebviewWindowBuilder::new(app, "main", url)
                .title(SCHEME)
                .inner_size(420.0, 220.0)
                .build()?;

            log_line(&setup_log, "setup done");
            Ok(())
        });

    match builder.build(tauri::generate_context!()) {
        Ok(app) => app.run(|_handle, _event| {}),
        Err(err) => {
            log_line(&log, &format!("BUILD-FAILED {err}"));
            eprintln!("could not start the webview: {err}");
            std::process::exit(1);
        }
    }
}
