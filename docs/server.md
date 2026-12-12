# nib-server

The cloud side of nib: users, and tablets signed in to them. Axum with sqlx on Postgres. The API is described by an
OpenAPI spec generated from the code (oasgen), and `nib-client` is a typed client generated from that spec
(progenitor).

| Crate | What |
|---|---|
| `crates/nib-server` | The server: `src/users.rs` (sign-in, users), `src/devices.rs` (tablet sign-in), `src/auth.rs` (passwords, tokens, extractors), `migrations/` |
| `crates/nib-client` | Typed client, generated at build time from `openapi/openapi.json` |
| `crates/nib-e2e` | Tests that drive the real server through the client, against Postgres |
| `web/` | The web UI (Nuxt 4, Nuxt UI): see `web/README.md` |
| `deploy/helm/nib` | Helm chart for both, see [Deploying](#deploying) |

Everything nib-server serves is under `/api` (`BASE` in `lib.rs`): `/api/me`, `/api/openapi.json`, and so on. The spec's
paths are relative to that (its `servers` entry says so), so a client's base URL ends in `/api`. One prefix lets a
reverse proxy put the API and the web UI on one host without rewriting paths: the Nuxt dev server in development, the
ingress in production.

## Running it

```sh
docker compose up -d                 # Postgres 18 on localhost:5432 (NIB_PG_PORT to change)
cp .env.example .env                 # DATABASE_URL, BIND_ADDR, PUBLIC_URL, the Ask brush's key
cp ai.example.json ai.json           # the Ask brush's models (optional; see "Ask: language models")
cargo run -p nib-server -- add-user you@example.com "Your Name" --admin   # asks for a password
cargo run -p nib-server              # http://127.0.0.1:3000/api, spec at /api/openapi.json
cd web && pnpm install && pnpm dev   # http://localhost:3001: use this
```

In development, open the web UI on port 3001. Its dev server is a reverse proxy for nib-server: `/api/**` goes to
`http://127.0.0.1:3000` (`NIB_API_URL` to change), so the browser only ever talks to one origin, as it will in
production.

The server applies migrations when it starts. `add-user` reads the password from `NIB_PASSWORD` if set, otherwise from
the first line of stdin. It is the only way to make the first admin; after that admins add users through the API.

| Variable | Default | What |
|---|---|---|
| `DATABASE_URL` | (required) | Postgres connection string |
| `BIND_ADDR` | `127.0.0.1:3000` | Where the server listens |
| `PUBLIC_URL` | `http://<BIND_ADDR>` | Where people reach nib: the web UI (`http://localhost:3001` in development). The tablet shows `<PUBLIC_URL>/link` next to its code, and install links point here |
| `NIB_TABLET_BUNDLE` | (none) | A `.tar.gz` of what `scripts/tablet/deploy.sh` copies to `/home/root/nib` (`scripts/tablet/build.sh` makes it: `nib-tablet-bundle.tar.gz`). Install links install it as well as signing in |

## Users and tokens

- A user has an email (matched without case), a name, an Argon2id password hash and a role: `admin` or `user`.
  Admins list, add and remove users (`/users`); an admin can't remove themselves, so one is always left. Everyone
  else can only see themselves (`/me`) and their own devices.
- Every authenticated request sends `Authorization: Bearer <token>`, or the web UI's session cookie (below). Tokens
  are opaque random strings (`nib_` and 64 hex digits), not JWTs. The server stores only their SHA-256, so each one
  can be revoked and a leaked database signs no one in. Two kinds:
  - **session**: from `POST /auth/login` with an email and password; lasts 30 days; `POST /auth/logout` revokes it.
    The web UI uses `POST /session` instead, which puts the token in an httpOnly cookie (`nib_session`,
    SameSite=Lax, Secure when `PUBLIC_URL` is https) rather than the response, so page scripts never see it;
    `DELETE /session` signs out and clears it. A request signed in by the cookie that changes anything (not GET or
    HEAD) must also send an `X-Nib-Csrf` header (any value), which a form on another site can't. `/session` is plain
    axum (`session.rs`), not in the spec.
  - **device**: from the tablet sign-in below; doesn't expire; listed at `GET /devices` and revoked with
    `DELETE /devices/{id}`.
- Removing a user removes their tokens and devices with them.
- Passwords: `POST /me/password` changes your own (with the current one, which counts against the limit below);
  your other password sign-ins end, the one you made it from and your devices stay. Admins set anyone's with
  `PUT /users/{id}/password` (they forgot it), which ends all their password sign-ins and lifts the limit; the CLI
  does the same for a locked-out admin: `nib-server set-password <email>`. Devices never held the password, so they
  stay signed in either way.
- Wrong passwords are limited per email: after 5 in 15 minutes, signing in as that email gets 429 until the oldest
  leaves the window, even with the right password (`users::sign_in`, the `login_failures` table). Per email, not per
  address, because behind a proxy every request can share one; the cost is that someone guessing can keep a user out
  for a while, never sign in as them. An unknown email takes as long to refuse as a wrong password.
- Handlers take `CurrentUser` (any signed-in user, else 401) or `Admin` (else 403) as an argument. Operations listed
  in `PUBLIC` in `lib.rs` need no token; the spec marks every other one with the `bearer` scheme.

## Tablet sign-in with a code

The tablet never handles a password. It uses the OAuth device flow (RFC 8628), simplified:

1. The tablet calls `POST /devices/codes` with its name and gets a short `user_code` (8 letters shown as
   `BCDF-GHJK`: no vowels, so no words, and no letters that look like digits), a secret `device_code`, the
   `verification_uri` (`<PUBLIC_URL>/link`), `verification_uri_complete` (the same with `?code=`, which the tablet
   shows as a QR code) and a poll `interval` (5 s). The code lasts 10 minutes.
2. The tablet shows the code and the address. The person opens it in any browser, signs in to the web UI if they
   aren't already, and enters the code there, which calls `POST /devices/approve`. Case, spaces and the dash don't
   matter. The address can carry the code (`/link?code=BCDF-GHJK`) to fill it in.
3. The tablet polls `POST /devices/token` with `device_code`. The status is `pending` until the code is approved,
   then `approved` with the token and the user (exactly once: the code is used up), or `expired`. A used or unknown
   code gives 404.

The tablet only needs the server's address typed once (Settings > Sync & account). A bare name gets `https://`; an IP
address, `localhost` or a `.local` name gets `http://`.

## Setting a tablet up over USB

To skip typing the address too, the web UI's "Sign in a device" page makes a setup command (`POST /devices/install`):

```sh
curl -fsSL <PUBLIC_URL>/api/install/<secret> | ssh root@10.11.99.1 sh
```

(and the same inside `cmd /c "..."` for Windows, whose PowerShell 5 pipe mangles bytes). The computer fetches a shell
script and the tablet, plugged in over USB, runs it. The link is a device code approved ahead of time for the signed-in
user, so it works once and for 10 minutes. Fetching it makes the device token. The script writes
`/home/root/nib/data/.account` (`server=` and `token=` lines, mode 600) and, when the server has `NIB_TABLET_BUNDLE`,
unpacks the bundle into `/home/root/nib` first. nib reads the account file at startup, and again when Settings > Sync &
account opens while it is signed out. `/api/install/{secret}` is
plain axum (`install.rs`), not in the spec: it serves shell, and a used or expired link gets a 404 whose body is
`exit 1`.

## Ask: language models

The notebook's Ask brush (see `docs/tablet.md`) asks a language model through nib-server, which keeps the
conversations: `ai.rs` (models and providers), `ask.rs` (the endpoints), table `ask_exchanges`.

- **Models** are set up by the admin in a JSON file named by `NIB_AI_CONFIG` (in the chart: `server.ai.config`):
  providers, each with its models, and the `default`. Two kinds of provider: `anthropic` (the Messages API) and
  `openai`, any server with OpenAI's chat completions API (OpenAI, OpenRouter, Ollama, vLLM, LM Studio, Gemini's
  compatible endpoint, ...); `base_url` points at it. A provider's `api_key_env` names the environment variable with
  its key, so the file holds no secrets; while that variable is unset or empty the provider is left out (the server
  says so as it starts), and with no models left the tablet hides the Ask brush. Per model: `label`, `max_tokens` (default 4096; sent to OpenAI's own API as
  `max_completion_tokens`, which also counts a reasoning model's thinking, so give those more), `effort` (Anthropic's
  effort; for `openai` providers `reasoning_effort`, only for reasoning models) and, for Anthropic, `fallbacks` (if
  the model declines, the API answers with another; only for models that support it).
  The model must read images. With no file, there are no models and Ask answers that it can't.

  ```json
  {
    "default": "anthropic/claude-opus-5-5",
    "providers": [
      { "id": "anthropic", "kind": "anthropic", "api_key_env": "ANTHROPIC_API_KEY",
        "models": [{ "id": "claude-opus-5-5", "label": "Claude Opus 5.5", "effort": "low", "fallbacks": true }] },
      { "id": "local", "kind": "openai", "base_url": "http://localhost:11434/v1",
        "models": [{ "id": "qwen3-vl", "label": "Qwen3-VL (local)" }] }
    ]
  }
  ```
- **Each user picks** one in the web UI (Overview > Ask): `GET /api/ai/models`, `PUT /api/me/model` (`users.ai_model`,
  null = the default). A pick that is no longer set up falls back to the default.
- **`POST /api/ask`** (plain axum, not in the spec: a stream) takes `{thread, document, page, image}`: the file's
  thread id, its name, the page (documents) and a PNG of the page with the question boxed in red, base64 (up to
  12 MiB). It answers `application/x-ndjson`: `{"text": ...}` lines as the reply comes, then `{"done": true}` or
  `{"error": ...}`. A refusal before streaming is the usual JSON error (409 when no model is set up).
- **Threads**: one per notebook or document (the id is kept in the file). The model is shown the thread's last 20
  exchanges as text, then the new page. It reads the handwritten question itself and writes its reading first,
  between `<question>` tags; the server keeps that as the exchange's question and sends on only the reply. An
  exchange is kept once its reply is complete, and not if the tablet stopped listening.

## Changing the API or the schema

- **Migrations**: add `crates/nib-server/migrations/NNNN_name.sql`; never edit one that has been applied anywhere.
  `sqlx migrate run` (from `crates/nib-server`) applies them to your `DATABASE_URL`; the server also applies them at
  startup.
- **Queries** use sqlx's `query!` macros, which check each query against the database at compile time. With
  `DATABASE_URL` set they ask that database, so it must be migrated (a fresh, empty one fails the build: set
  `SQLX_OFFLINE=true` to build against `.sqlx/` anyway). Without it they use the saved descriptions in `.sqlx/`, so
  the workspace builds without Postgres. After changing a query or the schema, refresh `.sqlx/` and commit it:
  `cargo sqlx prepare --workspace -- -p nib-server -p nib-e2e`. A plain `--workspace` also checks nib-tablet, which
  needs `scripts\win-cargo` on Windows.
- **Endpoints**: register the handler in `build()` in `lib.rs`, add it to `PUBLIC` if it needs no token, then
  regenerate the spec, which the client is built from: `cargo run -p nib-server --bin export-openapi`.
  `openapi/` is gitignored, so do this once after checking out.

## Tests

`cargo test -p nib-server` has unit tests that need no database. `cargo test -p nib-e2e` needs `docker compose up -d`
and `DATABASE_URL`: each `#[sqlx::test]` gets a fresh database with the migrations applied, starts the server on a free
port, and drives it through `nib-client`.

## Not done yet

- No way to change a name or role except removing and adding the user.

## Deploying

Two images (three with the tablet bundle) and a Helm chart, `deploy/helm/nib`. The chart needs
[cert-manager](https://cert-manager.io) in the cluster, for the ingress certificate and for TLS to Postgres.

```sh
docker build -f crates/nib-server/Dockerfile -t <registry>/nib-server:<tag> .   # from the repository root
docker build -t <registry>/nib-web:<tag> web
helm install nib deploy/helm/nib \
  --set server.image.repository=<registry>/nib-server --set web.image.repository=<registry>/nib-web \
  --set server.image.tag=<tag> --set web.image.tag=<tag> \
  --set ingress.host=nib.example.com --set ingress.tls.certManager.issuer=<your ClusterIssuer>
```

- **Images**: `values.yaml` has placeholder repositories (`registry.example.com/nib/...`); the tags default to the
  chart's `appVersion`. nib-server's image is distroless (no shell), runs as `nonroot` and checks its queries against
  `.sqlx/`, so the build needs no database. The web image is the self-contained Nuxt build on `node:24-slim`, run as
  `node`. Both run with a read-only root filesystem and no capabilities.
- **Routing**: one ingress for one host. `/api` goes to nib-server unchanged, everything else to the web UI. The web
  UI's server-side rendering calls nib-server through its Service (`NUXT_API_URL`), not through the ingress.
- **Ingress certificate**: `ingress.tls.certManager.issuer` names the issuer (a ClusterIssuer; set `issuerKind:
  Issuer` for one in the release's namespace), and cert-manager keeps the certificate in `ingress.tls.secretName`
  (default `<release>-nib-tls`). With no issuer, put a certificate in that Secret yourself; `ingress.tls.enabled:
  false` for plain http.
- **Postgres** (`postgres.enabled`, the default): one `postgres:18` StatefulSet with a volume
  (`postgres.persistence`). The password is made up on first install and kept in a Secret (or `postgres.password`,
  or `postgres.existingSecret`); the Secret and the volume stay when the release is uninstalled. nib-server gets the
  connection as `DATABASE_URL` plus the standard `PGUSER`/`PGPASSWORD` variables, so the password needs no URL
  escaping.
- **TLS to Postgres** (`postgres.tls.enabled`, the default): the chart makes a CA of its own with cert-manager
  (self-signed issuer, CA certificate, CA issuer) and a certificate for the Postgres Service. Postgres accepts only
  TLS 1.3 over the network (its `pg_hba.conf` has only `hostssl` lines), and nib-server connects with
  `PGSSLMODE=verify-full` against that CA. A sidecar reloads Postgres when cert-manager renews the certificate.
  The chart refuses to render if cert-manager's API isn't there.
- **Your own Postgres**: `postgres.enabled=false` and `server.database.url` (the chart keeps it in a Secret) or
  `server.database.existingSecret` (and `existingSecretKey`, default `DATABASE_URL`). sqlx speaks TLS (rustls, with
  the webpki roots): add `sslmode=verify-full` to the URL, and `sslrootcert=<path>` for a private CA. Migrations run
  when the server starts; a Postgres advisory lock keeps replicas from racing.
- **Tablet bundle** (optional): setup commands install nib as well as signing in when the server has a bundle. Build
  it into an image and name it in `server.tabletBundle.image`; an init container copies it where nib-server reads it:
  `scripts/tablet/build.sh`, then `docker build -f deploy/tablet-bundle/Dockerfile -t <registry>/nib-tablet-bundle:<tag>
  target`.
- **Ask** (optional): `server.ai.config` is the AI configuration above, as YAML; the chart mounts it as JSON and sets
  `NIB_AI_CONFIG`. The API keys go in `server.ai.apiKeys` (a Secret the chart keeps, e.g. `ANTHROPIC_API_KEY`) or a
  Secret of yours, `server.ai.existingSecret`; either way each key becomes an environment variable for
  `api_key_env` to name.
- **PUBLIC_URL** comes from `publicUrl`, or `https://<ingress.host>` (`http://` with `ingress.tls.enabled: false`).
- **First admin**: `kubectl exec -i deploy/<release>-nib-server -- nib-server add-user you@example.com "Your Name"
  --admin`, with the password on stdin; `nib-server set-password <email>` the same way for a forgotten one. The
  chart's notes print the exact commands.
- **Probes**: nib-server on `/api/health`, the web UI on `/login`, Postgres with `pg_isready`.
- **Watch out**: `/api/*` belongs to nib-server, so nothing in the web UI may serve under it. Nuxt Icon's endpoint is
  moved to `/_nuxt_icon` for this reason (`nuxt.config.ts`).
