# S2 web tool (remote browser)

Throwaway page for the S2 spike, so the maintainer can do the Banque Populaire
login from a browser instead of the terminal. Not shipped, not a connector.

A headless Chromium on the machine running this tool opens the bank's login
page. The page shows its screenshots and relays your clicks and typing to it:
you type the identifier, click the virtual keypad and approve Sécur'Pass on
your phone yourself. Right after login the tool closes the browser, hands the
session (on stdin, never argv or env) to the Rust probe
(`s2-banque-populaire --state-stdin`), which replays the chain, reads
accounts and transactions and probes the SSO session at the delays you pick.
The scrubbed report (counters, shapes, durations, error codes: no IBAN, name,
label or amount) is rewritten after each stage in `--report`
(default `~/.hermes/cache/scratch/s2-report.json`) and shown in the page.

## Rules the tool follows

- The identifier, keypad clicks and typing are never read, logged or stored:
  no access log, no body logging, frames only in memory (`page.screenshot()`
  returns a buffer), no trace or video, a non-persistent browser profile.
- Listens on one LAN address only (`--host`, wildcard addresses are refused),
  plain HTTP: use it at home, never over the Internet. No port-forward, no
  tunnel, no DNS.
- One-time link: the token comes from the `S2_WEB_TOKEN` env var (at least 32
  characters), is consumed by the first visit and swapped for an HttpOnly
  cookie. One session. `Host` and `Origin` are checked.
- Stops by itself after 30 min without input before the login ends, 15 min
  after login to finish it, and 10 min after the probes end. `POST /api/stop`
  (the "Arrêter" button) or SIGTERM stops it at any time.
- The browser may only reach `https://*.banquepopulaire.fr` (no port, no
  apex), the same rule as `driver/login.mjs` and `src/site.rs`. It goes out
  through `HTTPS_PROXY`.

## Run

```sh
npm --prefix spikes/s2-banque-populaire/web install
npx --prefix spikes/s2-banque-populaire/web playwright install chromium-headless-shell
cargo build --release -p solde-spike-s2-banque-populaire
S2_WEB_TOKEN=$(openssl rand -hex 24) node spikes/s2-banque-populaire/web/server.mjs \
  --host <LAN IP> --port 8765 --probe-bin target/release/s2-banque-populaire
# open http://<LAN IP>:8765/?t=<token>
```

Test (no real network): `npm --prefix spikes/s2-banque-populaire/web test`
runs a fake login page on loopback and a stub in place of the Rust probe.
