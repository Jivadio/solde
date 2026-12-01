//! Shared helpers for the S7 probes: where they keep their throwaway state and
//! how they report results.

use std::path::{Path, PathBuf};

/// Directory holding the probe database, results and logs.
///
/// `S7_DATA_DIR` overrides it; otherwise it is a temporary directory, so a
/// probe run never writes inside the checkout.
pub fn data_dir() -> PathBuf {
    let dir = std::env::var_os("S7_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("s7-tauri-spike"));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// A SQLite URL for `path`, with the forward slashes SQLx expects.
pub fn sqlite_url(path: &Path) -> String {
    format!("sqlite:{}", path.display().to_string().replace('\\', "/"))
}

/// Writes one results document, overwriting the previous run.
pub fn write_results(name: &str, contents: &[u8]) -> PathBuf {
    let path = data_dir().join(format!("{name}.json"));
    if let Err(err) = std::fs::write(&path, contents) {
        eprintln!("could not write {}: {err}", path.display());
    }
    path
}

/// Appends one line to a probe log, ignoring a missing directory.
pub fn log_line(path: &Path, line: &str) {
    use std::io::Write as _;

    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}

/// Keeps the shape of a URL — scheme, host, path and query parameter names —
/// and drops every value. A callback URL carries a `code` and a `state`, and
/// both must stay out of logs and results.
pub fn redact_url(raw: &str) -> String {
    let Some((base, query)) = raw.split_once('?') else {
        return raw.to_string();
    };

    let pairs: Vec<String> = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let name = pair.split('=').next().unwrap_or(pair);
            let value_len = pair
                .split_once('=')
                .map(|(_, value)| value.len())
                .unwrap_or(0);
            format!("{name}=<{value_len} bytes>")
        })
        .collect();

    if pairs.is_empty() {
        base.to_string()
    } else {
        format!("{base}?{}", pairs.join("&"))
    }
}
