# S7 — Tauri 2 desktop transport

*Task S7 of the V1 plan (issue #37). Status: transport and OS keyring measured on
Windows and macOS, deep links measured on both; session without cookies, the
Enable Banking callback and Linux with a real WebView remain open. Probe:
`spikes/tauri/`.*

The question is whether the desktop app can reuse the Axum API **in-process**
through a URI scheme instead of a loopback listener (T1), and what that implies
for sessions, the OS keyring and an OS-delivered callback (T2 being the
loopback fallback).

## 0. Verdict

| Criterion | Verdict | Evidence |
| --- | --- | --- |
| T1: URI scheme → `Router` in-process, no listener | **pass on Windows and macOS** | every API call answered by the real `solde_api::router`; zero TCP/UDP sockets owned by the process |
| Session carried by the `__Host-` cookie | **platform dependent** | works under WebView2, fails under WKWebView |
| Two members isolated in turn | **pass on Windows, with cookies** | Bob lists no account and gets `404 not_found` on Alice's account and its transactions |
| Session without cookies | **demonstrated in-process, UI not wired** | the host passes the session token as a request extension; two members stay isolated with no cookie at all (§3) |
| OS keyring | **pass on Windows, macOS and Linux** | write, read, delete, and a missing entry reported as `NoEntry` |
| Deep link delivered to the running app | **pass on Windows and macOS** | cold start and warm delivery both reach the app; exactly one instance |
| Callback `state` consumed once | **prototype only** | transport replays are delivered twice by design; the application must consume the state |
| Enable Banking callback | **not resolved** | a URI scheme cannot satisfy the provider's HTTPS requirement |

## 1. What was measured, and where

| Platform | Build | Engine |
| --- | --- | --- |
| Windows 11 10.0.26300 | `tauri` 2.13.0, `wry` 0.58.2, Rust 1.97.1 MSVC | WebView2 158.0.4370.45 |
| macOS 26.4 arm64 | `tauri` 2.13.0, `wry` 0.58.2, `tauri-cli` 2.13.0 | WKWebView |
| Debian 12 (container) | — | no display server |

Every macOS figure below was reproduced with `spikes/tauri/` itself, from the
pull request branch, once the window URL became platform dependent (§10).
Linux was only usable for the keyring: a container has no display server, so
neither a WebView nor a deep link can be exercised there.

The window has to load the scheme the way its WebView exposes it: WebView2 on
Windows serves a custom scheme under `http://<scheme>.localhost`, while WKWebView
and WebKitGTK use `<scheme>://localhost`. Loading the Windows form elsewhere
means the page never reaches the handler.

## 2. Transport (T1)

The probe registers a `solde` scheme. `/` serves the page; every other path is
converted into an `http::Request` and passed to `solde_api::router(...)` with
`tower::ServiceExt::oneshot`. No listener is created at any point.

| Observation | Windows | macOS |
| --- | --- | --- |
| `location.origin` | `http://solde.localhost` | `solde://localhost` |
| `isSecureContext` | `true` | `true` |
| TCP/UDP sockets owned by the app | none | none |
| New `LISTEN` socket on the machine | none | none |
| `GET /api/v1/meta` | 200 JSON | 200 JSON |
| Unknown API path | 404 JSON `not_found` | 404 JSON `not_found` |
| `GET /api/v1/me` without a session | 401 | 401 |
| `POST /api/v1/setup` | 201 | 201 |
| `GET /api/v1/me` after setup | 200 | **401** |

The transport itself behaves identically on both platforms: the same statuses,
the same JSON errors, and no socket. What differs is the cookie store of the
WebView (§3).

The API expects `ConnectInfo<SocketAddr>` for client addresses. An in-process
call has none, and `ClientIp` falls back to `0.0.0.0`. That does not break the
transport, but it makes every local caller share one rate-limit bucket: after a
setup, seven wrong logins answered `401 ×4` then `429 ×3` on both platforms.

## 3. Sessions

On Windows the `Set-Cookie: __Host-solde_session=…; Path=/; HttpOnly;
SameSite=Strict; Max-Age=1209600; Secure` emitted by the API is stored and sent
back by the next request, including after the process is restarted with the same
database and the same WebView profile.

On macOS the header is emitted and never stored: the following request arrives
without any `cookie` header, both in the same run and after a restart. WKWebView
does not treat a custom scheme as an origin it keeps cookies for.

This is the reason the "session without cookies" requirement of the issue is not
satisfied yet. It is not a transport failure: the transport answers correctly,
the session mechanism does not survive one of the two platforms.

Two further observations matter for the design:

- **`Origin` is not portable.** WebView2 sends `origin: http://solde.localhost`
  and a `Referer` on same-origin POSTs; WKWebView sends neither. A desktop flow
  must not base a decision on `Origin`.
- **`document.cookie` is empty on both**, as expected for `HttpOnly`. A cookie
  round-trip can only be proven by the next request's `Cookie` header.

The API has no desktop sign-in: `POST /api/v1/auth/login` returns a cookie and
nothing else, and creating an API token (`POST /api/v1/tokens`) already requires
a browser session. Dressing a request with a client-supplied header such as
`X-Desktop-Client` would not be trust: any process can send it.

### The desktop credential that replaces the cookie

The probe now carries a session the way a desktop host can, without any cookie
and without a new endpoint:

1. the host calls `POST /api/v1/auth/login` **in-process**;
2. it reads the session token from the `Set-Cookie` response header and keeps it
   in Rust memory — the page never sees it;
3. every later call attaches `solde_api::DesktopSession` as a **request
   extension**;
4. `Auth` resolves that extension through the same `session_viewer` as the
   cookie, so there is one session store, one expiry and one logout path.

An extension is not a header: a network caller cannot produce one, so the router
the server exposes over TCP can never accept it. Nothing new appears in the
OpenAPI document either, because no route or payload changed.

`S7_MODE=nocookie` runs the whole scenario in Rust, `PASS` on Windows: Alice sets
the household up, reads `/me`, creates a private account, invites Bob and logs
out; Bob joins with a fresh token, reads `/me`, lists **no** account and gets
`404 not_found` on Alice's account and on its transactions. `cookieUsed` is
`false` and the results only record token **lengths**.

What is still missing is the UI side: the probe drives the bridge from Rust, so
the page is not yet talking to it, and a WebView with no cookie support is not
yet proven to render a signed-in desktop app.

## 4. Two members in turn

On Windows, in one window and one WebView profile:

| Step | Result |
| --- | --- |
| Alice sets the household up | 201 |
| Alice creates a private account | 201, `permission: owner` |
| Alice invites Bob as `member` | 201, 64-character token |
| Alice logs out | 204, then `/me` 401 |
| Bob accepts the invitation | 201, `/me` returns *Bob Member* |
| Bob lists accounts | 200 `[]` |
| Bob reads Alice's account | **404 `not_found`** |
| Bob reads Alice's transactions | **404 `not_found`** |
| Restart, same database | `/me` returns Bob, still 200 |

The server-side rule holds: an account the viewer cannot see answers `NotFound`,
never `Forbidden`, even when the viewer is Bob on a desktop.

This proves isolation **through the desktop transport**, not the no-cookie
criterion: the session is still the cookie.

## 5. OS keyring

`src/bin/keyring.rs` writes a 64-byte secret, reads it back, deletes it, then
checks the deletion. Results:

| Platform | Backend | Result |
| --- | --- | --- |
| Windows | Credential Manager | set / get / delete ok, `NoEntry` after delete, no residue |
| macOS | Keychain | set / get / delete ok, `NoEntry`, no prompt shown to the process |
| Debian container, no Secret Service | — | `NoDefaultStore`, a clean error, no panic |
| Debian container, `gnome-keyring` + `dbus-run-session` | Secret Service | set / get / delete ok, `NoEntry` |

Two limits of this measurement: it uses a generic secret, not a real
`MasterKey`, and on macOS the absence of a Keychain prompt was inferred from the
process finishing on its own, not observed.

The architecture keeps `MasterKey` reachable only through `sync`; any keyring
integration therefore belongs behind that re-export, not in `api`, `services` or
the desktop crate directly.

## 6. Deep links

| Observation | Windows | macOS |
| --- | --- | --- |
| Cold start (no instance running) | app starts with the URL in `argv` | `get_current()` returns the URL |
| Warm delivery (app running) | a second process forwards `argv` and exits | `on_open_url` fires in the running process |
| Instances after delivery | 1 | 1 |
| Same URL delivered twice | delivered twice | delivered twice |
| URL shape | `scheme://host/?query` — a `/` is inserted before the query | `scheme://host?query` — host `callback`, empty path |

Consequences:

- The handler must read **both** the start-up list and the warm event; on macOS a
  cold-start URL only arrives through `get_current`.
- `callback` is a **host**, not a path. Code that compares a path must not assume
  `/callback`.
- The transport performs no de-duplication: a replayed callback reaches the
  handler again. Single use is the application's responsibility, which the SDK
  does not provide — `RedirectTarget::verify` compares the state, it does not
  consume it.

`src/bin/callback.rs` prototypes the missing piece: one lock, compare-and-delete
on `(state, owner, job)` with an expiry. Eight concurrent deliveries of one state
gave exactly one acceptance; a wrong owner was refused without consuming the
state; an expired state was refused and then dropped.

## 7. Request size

Tauri/Wry materialises the whole request body (`Vec<u8>`) before the handler
runs, so nothing upstream bounds it. Downstream, Axum's default 2 MiB limit
applies:

| Body | Status |
| --- | --- |
| 2 097 152 bytes (2 MiB) | accepted — reaches the handler |
| 2 097 153 bytes | rejected, `422 invalid_body` |
| 3 145 728 bytes | rejected, `422 invalid_body` |

`ApiJson` maps every rejection, `PayloadTooLarge` included, to
`ApiError::InvalidBody`: a client cannot tell "too large" from "wrong fields".
Requests above the limit also skip the login limiter, because extraction runs
before the handler. Both are worth an explicit decision rather than an accident.

## 8. What this changes in the plan

1. **The transport is not the risk any more.** T1 works on both desktop
   platforms tested, with the real router and no listener. Keep it.
2. **Cookies cannot carry the desktop session.** They work on Windows and fail
   on macOS, so the desktop sign-in has to stop depending on them. This is now
   the blocking design question, not a detail.
3. **Do not treat a request property as trust.** A header, an origin or a
   synthetic address can all be produced by anything running in the same
   process; only a secret held outside the page is worth something.
4. **Rate limiting needs a deliberate answer for in-process calls.** Today every
   local caller shares one bucket and there is no client address to key on.
5. **Deep-link handling is two code paths**, not one, and `state` must be
   consumed by the application.
6. **The Enable Banking callback is still unsolved.** A URI scheme does not give
   the provider the HTTPS endpoint it requires; that decision belongs to
   ADR-0004, together with the local TLS listener versus a hosted relay.

## 9. Still to measure

- Linux with a real WebView: transport, keyring prompts and `xdg` deep links.
- Wiring the UI to the desktop credential: the probe drives the bridge from Rust
  today, so a signed-in page still has to be shown working without cookies.
- A real `MasterKey` in the OS keyring, including the refused or locked cases.
- The Enable Banking callback against the sandbox, or a no-go decision.
- Whether `1 MiB` bodies are worth accepting at all on the desktop path.

## 10. What the first review changed

The first pull request run on macOS found the probe still assuming WebView2's
window URL, which made every pass hang there. Four corrections followed; they do
not change any verdict above, they make the probe reproduce them.

1. **The window URL is platform dependent.** `http://<scheme>.localhost` is a
   WebView2 mapping only; WKWebView and WebKitGTK need `<scheme>://localhost`.
   Both now come from one `cfg!(windows)` branch.
2. **macOS deep links need a bundle.** `register_all()` cannot teach
   LaunchServices a scheme; only `CFBundleURLTypes` in a bundled `.app` does, and
   the bundle has to live under the home directory — from `/tmp`, `open` answers
   `kLSApplicationNotFoundErr (-10814)`. An app started that way does not inherit
   `S7_DATA_DIR` either, so its log lands in the user's temporary directory.
3. **The isolation pass reports its blocker.** When the WebView keeps no cookie,
   it now stops with `verdict = "BLOCKED_NO_SESSION"` instead of carrying on and
   reporting a body error for an invitation that was never created.
4. **Results and logs redact credentials.** A `Cookie` header is reported by
   cookie name only, `Authorization` and `Set-Cookie` are dropped, and callback
   URLs keep their shape with the length of each query value. A probe run must
   never leave a session token or an OAuth code in a file.
5. **The session no longer needs a cookie.** A desktop host attaches
   `solde_api::DesktopSession` as a request extension, which a network caller
   cannot produce, and `Auth` resolves it through the existing session store.
   `S7_MODE=nocookie` proves two members in turn with `cookieUsed: false`, and
   `crates/api/tests/http.rs` covers the same path on both backends.

