# S7 probe — Tauri 2 desktop transport

Throwaway probe for the S7 feasibility spike (issue #37). It answers four
questions before the desktop app is designed:

1. can a Tauri 2 window reach the Axum API **in-process**, with no loopback
   listener?
2. does the session survive the way the desktop app needs it to?
3. does the OS keyring actually behave on each platform?
4. how does an OS-delivered callback URL arrive?

This crate is **not a product feature**. It is not a workspace member (see
`exclude` in the root `Cargo.toml`), it keeps its own lockfile, and CI never
builds it. Read the results in
[`docs/spikes/S7-tauri.md`](../../docs/spikes/S7-tauri.md).

## What is in here

| Path | What it probes |
| --- | --- |
| `src/bin/t1.rs` | Registers a `solde` URI scheme that serves the page *and* forwards `/api/*` to the real `solde_api::router` through `tower`'s `oneshot`. No socket is ever opened. |
| `src/bin/deeplink.rs` | Single-instance plus deep links: cold start through `get_current`, warm delivery through `on_open_url`. |
| `src/bin/keyring.rs` | Write, read, delete one opaque secret in the OS credential store, then check the missing-entry path. |
| `src/bin/callback.rs` | A single-use callback `state` registry: concurrent replay, wrong owner, expiry. |
| `ui/pages/*.html` | The pages the `t1` probe runs, one per pass. |
| `build.rs` | Generates the placeholder window icons `tauri-build` insists on, so the checkout stays text-only. |

## Running a probe

Everything is written to `S7_DATA_DIR` (a temporary directory by default), so a
run never touches the checkout.

```sh
cd spikes/tauri
cargo run --bin t1          # transport + session (pass "t1")
cargo run --bin keyring     # OS credential store
cargo run --bin callback    # single-use state
```

`t1` picks its pass through `S7_MODE`:

| `S7_MODE` | Pass |
| --- | --- |
| `t1` (default) | `/meta`, unknown paths, `/me`, setup, then a login flood for the rate limiter |
| `isolation` | Alice sets up and owns a private account, invites Bob, logs out, Bob joins — Bob must not see Alice's account |
| `limits` | body sizes around the API limit, and the headers the WebView really sends |
| `restart` | run after `t1` or `isolation` with the same data directory and the same WebView profile |
| `nocookie` | the whole two-members-in-turn scenario run from Rust, with the session token held by the host as a request extension and no cookie at all. No window is opened, so nothing reaches the page |

Each pass writes `<mode>.json` in `S7_DATA_DIR`, except `restart` which writes
`restart.json`. The window can be closed as soon as the file appears; the
`nocookie` pass exits on its own.

```sh
# Windows (PowerShell)
$env:S7_DATA_DIR = "$env:TEMP\s7-run"; $env:S7_MODE = "isolation"
cargo run --bin t1

# macOS / Linux
S7_DATA_DIR=/tmp/s7-run S7_MODE=isolation cargo run --bin t1
```

Delete `solde.db` in that directory between passes that bootstrap a household:
`setup` can only run once per database.

### Deep links

On Windows and Linux, registering the scheme is enough:

```sh
S7_REGISTER_SCHEME=1 cargo run --bin deeplink   # registers the scheme once
```

Then, with the app closed or open:

```sh
start solde-s7probe://callback?code=fake&state=FAKE       # Windows (cmd)
xdg-open 'solde-s7probe://callback?code=fake&state=FAKE'  # Linux
```

On **macOS**, `register_all()` does nothing: LaunchServices learns a scheme only
from the `CFBundleURLTypes` of a bundled `.app`, and the bundler needs a single
main binary — which is why this crate sets `default-run = "deeplink"`.

```sh
cargo tauri build --debug --bundles app \
  -c '{"bundle":{"active":true,"targets":["app"],"icon":["icons/icon.png"]}}'
```

Then copy the `.app` **under your home directory** (LaunchServices does not bind
a scheme for an app kept in `/tmp`, and `open` fails with
`kLSApplicationNotFoundErr (-10814)`), open it once, and quit it:

```sh
cp -R target/debug/bundle/macos/*.app ~/
open ~/solde-s7-probe.app        # once, so LaunchServices registers the scheme
open 'solde-s7probe://callback?code=fake&state=FAKE'
```

Delivery is logged in `S7_DATA_DIR/deeplink.log`; on Windows the shell starts the
executable with the URL as an argument. An app started by LaunchServices does
**not** inherit `S7_DATA_DIR`, so its log lands in
`$(getconf DARWIN_USER_TEMP_DIR)s7-tauri-spike/deeplink.log`.

URL values (`code`, `state`) are **redacted** in the log: only the shape of the
URL and the length of each value are kept.

**Registering the scheme leaves a trace**: an `HKCU\Software\Classes\<scheme>`
key on Windows, a LaunchServices entry on macOS, a desktop file on Linux. Remove
it when you are done; on macOS, `lsregister -u <path to the .app>` before
deleting the bundle.

## Deliberate limits

- No installer and no code signing: the probes run from `target/`, except the
  macOS deep-link bundle, which is ad-hoc signed and only lives under the home
  directory for the duration of the test.
- The setup code is handed to the page through the probe's own page, not through
  a log, because the probe drives the API directly.
- Credential-bearing values are redacted in every result: a `Cookie` header shows
  the cookie names only, and callback URLs show their query parameter lengths.
- The probes talk to a throwaway SQLite database filled with obviously fake
  people. Never point them at a real instance.
- `t1` proves the transport. The **`nocookie`** pass proves the session side, but
  it drives the API from Rust: the page is not wired to that bridge yet, so a
  WebView with no cookie support is not yet shown rendering a signed-in app.
  The `isolation` pass stops with `verdict = "BLOCKED_NO_SESSION"` when the
  WebView keeps no cookie.
