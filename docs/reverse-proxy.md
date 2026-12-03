# Behind a reverse proxy

If you run Solde with Docker Compose, the bundled `compose.https.yaml` overlay
already does this with Caddy; see
[HTTPS with Docker Compose](self-hosting.md#https-with-docker-compose). This page
is for an existing proxy or another deployment.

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

Everything above works with the current server. Bank connections add one
long-lived response, the sync event stream, and a planned feature (the Enable
Banking consent callback) will need more. The callback **does not exist yet**:
the sync engine does not complete `Redirect` challenges, so the notes on it
prepare a deployment rather than describe a working setup.

### Server-Sent Events

`GET /api/v1/events` streams sync events (2FA challenges, job states; see
[api/connections.md](api/connections.md)) and stays open. A buffering proxy
would hold the events back, so the 2FA prompt would arrive late or never. The
server already sends `X-Accel-Buffering: no` on that response and a comment
every 15 seconds while idle.

- **nginx**: honours `X-Accel-Buffering: no` by default; if your setup
  ignores it, add `proxy_buffering off;` for `/api/v1/events`. Keep
  `proxy_read_timeout` above 15 seconds (the default 60 is fine).
- **Caddy**: streams `text/event-stream` responses without buffering.
- **Traefik**: forwards streaming responses; check that no timeout on the
  route is shorter than 15 seconds.

When the stream is cut anyway, clients are expected to fall back to polling
the job and challenge routes, so syncing still works, only more slowly.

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
