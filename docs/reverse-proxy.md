# Behind a reverse proxy

Put Solde behind a reverse proxy (nginx, Caddy, Traefik...) to get HTTPS, so
the session cookie is sent over a trusted connection. This page gives a working
configuration for each of the three, then explains the settings that matter.

[`self-hosting.md`](self-hosting.md) covers the server side in general: the
`SOLDE_*` settings, Docker Compose, backups and upgrades. Read the
[reverse proxy section](self-hosting.md#behind-a-reverse-proxy) there first.

## What the proxy must do

- **Terminate HTTPS.** The session cookie is `__Host-`-prefixed and `Secure`:
  browsers only send it over HTTPS. A proxy that terminates TLS must forward
  the request as plain HTTP to Solde on loopback, and that is fine.
- **Pass the `Host` header through**, unchanged.
- **Tell Solde which addresses are proxies** with `SOLDE_TRUSTED_PROXIES`
  (comma-separated IPs or CIDR ranges). Solde then reads the real client address
  from `X-Forwarded-For`, but only on requests coming from those addresses;
  from anyone else the header is ignored, so it cannot be forged. Use the
  address the server actually sees: with Docker's port publishing it is usually
  the Compose network gateway (see
  [`self-hosting.md`](self-hosting.md#behind-a-reverse-proxy)).
- **Not cache `/api` responses.** Solde marks them `no-store`; do not override
  it.
- **Not rewrite unknown `/api` paths.** They must stay JSON 404s, never fall
  back to the web app.

Keep `SOLDE_BIND_ADDRESS=127.0.0.1` when the proxy runs on the same host, so
only the proxy can reach Solde. In Compose that is the default:
`${SOLDE_BIND_ADDRESS:-127.0.0.1}:${SOLDE_PORT:-8080}:8080`.

Login, setup and invitation attempts are limited per client address (5 a minute
per IPv4 address or IPv6 /64, 60 a minute in total). Behind a proxy every
request seems to come from the proxy, so `SOLDE_TRUSTED_PROXIES` is what keeps
that limit meaningful: without it, one household member could exhaust everyone's
budget.

## nginx

```nginx
server {
    listen 443 ssl;
    http2 on;
    server_name solde.example.com;

    ssl_certificate     /etc/letsencrypt/live/solde.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/solde.example.com/privkey.pem;

    location / {
        proxy_pass http://127.0.0.1:8080;

        # Host and client address, the latter for SOLDE_TRUSTED_PROXIES.
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
    }
}
```

nginx does not cache proxied responses unless you configure `proxy_cache`, and
it passes `Set-Cookie` through unchanged. Leave both alone.

## Caddy

```caddyfile
solde.example.com {
	reverse_proxy 127.0.0.1:8080
}
```

Caddy gets a certificate automatically, passes the `Host` header and appends the
client address to `X-Forwarded-For` on its own. Set
`SOLDE_TRUSTED_PROXIES` to the address Caddy connects from (loopback here).

## Traefik

With Traefik as a container in the same Compose project:

```yaml
services:
  solde:
    image: ghcr.io/jivadio/solde:latest
    # ... the rest of the Solde service from compose.yaml
    labels:
      - "traefik.enable=true"
      - "traefik.http.routers.solde.rule=Host(`solde.example.com`)"
      - "traefik.http.routers.solde.entrypoints=websecure"
      - "traefik.http.routers.solde.tls.certresolver=letsencrypt"
      - "traefik.http.services.solde.loadbalancer.server.port=8080"
```

Declare the `websecure` entrypoint and the `letsencrypt` certificate resolver in
Traefik's own static configuration (see the Traefik documentation). Here the
server sees Traefik's container address, so `SOLDE_TRUSTED_PROXIES` must be that
address, not loopback.

## Future (not implemented): SSE and Enable Banking callback

Everything above works with the current server, which answers plain
request/response. Two planned features will need more from a proxy. **Neither
exists yet**: the banking connections API is not exposed, the sync engine
refuses `Redirect` challenges, and the server sends no Server-Sent Events. The
notes below are here to prepare a deployment, not to describe a working setup;
recheck them against the documentation of the release that ships the feature.

### Server-Sent Events

If a future release streams events over SSE, a buffering proxy would hold them
back. The usual settings are:

- **nginx**: `proxy_buffering off;` for the streamed location (or let the app
  send `X-Accel-Buffering: no`), and a read timeout longer than the stream's
  idle time.
- **Caddy**: disable response flushing delays for that route
  (`flush_interval -1`).
- **Traefik**: reads and forwards streaming responses, but check its timeouts
  for the route.

Do not turn these on today: nothing streams, so they only weaken caching and
timeout behaviour for no benefit.

### Enable Banking callback

The consent flow redirects the user's browser back to this instance. When it
ships:

- The redirect URL must be reachable over **public HTTPS**, even for a local
  deployment; it is registered with Enable Banking and matched exactly.
- The proxy must pass the callback path and its **query string** through
  unchanged, and must not cache the response.
- The `state` parameter is single-use and verified by Solde; never log or
  rewrite the query string.

No callback route exists today, so do not register one yet. The design is in
[`spikes/enable-banking.md`](spikes/enable-banking.md).
