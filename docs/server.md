# nib-server

The cloud side of nib: users, tablets signed in to them, and the library they sync. Axum with sqlx on Postgres. The API is described by an
OpenAPI spec generated from the code (oasgen), and `nib-client` is a typed client generated from that spec
(progenitor).

| Crate | What |
|---|---|
| `crates/nib-server` | The server: `src/users.rs` (sign-in, users), `src/devices.rs` (tablet sign-in), `src/auth.rs` (passwords, tokens, extractors), `migrations/` |
| `crates/nib-client` | Typed client, generated at build time from `openapi/openapi.json` |
| `crates/nib-sync` | Keeps a library folder in step with the server over the live connection (the tablet uses it), see [Sync](#sync) |
| `crates/nib-render` | The tablet's drawing code (ink, the notebook and notes formats, document pages), which the server draws [previews](#previews) with |
| `crates/nib-e2e` | Tests that drive the real server through the client, against Postgres |
| `web/` | The web UI (Nuxt 4, Nuxt UI): see `web/README.md` |
| `deploy/helm/nib` | Helm chart for both, see [Deploying](#deploying) |

Everything nib-server serves is under `/api` (`BASE` in `lib.rs`): `/api/me`, `/api/openapi.json`, and so on. The spec's
paths are relative to that (its `servers` entry says so), so a client's base URL ends in `/api`. One prefix lets a
reverse proxy put the API and the web UI on one host without rewriting paths: the Nuxt dev server in development, the
chart's HTTPRoute in production.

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
| `NIB_TABLET_BUNDLE` | (none) | A `.tar.gz` of what `scripts/tablet/deploy.sh` copies to `/data/nib` (`scripts/tablet/build.sh` makes it: `nib-tablet-bundle.tar.gz`). Install links install it as well as signing in, and signed-in tablets update to it (below) |
| `NIB_DEV_UPDATES` | off | `1`: admins can publish a tablet build to the running server (`scripts/tablet/publish.sh`). It replaces the file at `NIB_TABLET_BUNDLE` when that is set, otherwise it lasts until the server stops |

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
unpacks the bundle into `/data/nib` first (where nib lives, so it can start before the passcode unlocks `/home`: `docs/tablet.md`, Starting at boot). nib reads the account file at startup, and again when Settings > Sync &
account opens while it is signed out. `/api/install/{secret}` is
plain axum (`install.rs`), not in the spec: it serves shell, and a used or expired link gets a 404 whose body is
`exit 1`.

## Tablet updates

The server holds one tablet build: the bundle from `build.sh`, read from `NIB_TABLET_BUNDLE` at startup and kept in
memory (`updates.rs`). A bundle is a .tar.gz of plain files at its top level, nib-tablet among them, and a `version`
file naming the build (`<commit>[-dirty] <UTC date and time>`, also compiled into nib-tablet as `NIB_BUILD`). One
without a `version` is named after its SHA-256.

- `GET /updates/tablet` (signed in): the build's `version`, `sha256`, `size` and `published_at`; 404 when there is
  none.
- `GET /updates/tablet/bundle` (signed in): the bundle. Plain axum, not in the spec.
- `PUT /updates/tablet` (admins, and only with `NIB_DEV_UPDATES`; 404 otherwise): publish a build, the request body
  being the bundle, up to 256 MiB. The server checks it is a bundle (400 if not) before it replaces the old one.
  Plain axum, not in the spec.

The tablet's side is Settings > About: opening it asks for the build, and when it isn't the one running, Install
downloads it, checks its SHA-256, puts it in place and restarts nib into it (`docs/tablet.md`, "Updates").

Development, with the tablet signed in to a server on your computer:

```sh
# once; BIND_ADDR so the tablet can reach it; NIB_TABLET_BUNDLE too, to keep the build across restarts
NIB_DEV_UPDATES=1 BIND_ADDR=0.0.0.0:3000 cargo run -p nib-server
scripts/tablet/build.sh                          # each change, in WSL
NIB_SERVER=http://<your computer>:3000 scripts/tablet/publish.sh
```

`publish.sh` signs in as an admin (asking for the email and password, or `NIB_EMAIL`/`NIB_PASSWORD`) and prints a
token to reuse as `NIB_TOKEN`. Then tap Install under Settings > About on the tablet. In production, ship a build by
changing the bundle image (`server.tabletBundle.image`); tablets offer it once the server restarts with it.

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
  the model declines, the API answers with another; only for models that support it). `handwriting` (optional) names
  the model that reads handwriting when MyScript isn't set up (below): best a small, cheap one.
  The model must read images, and with Outline set up use tools (below). With no file, there are no models and Ask
  answers that it can't.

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
- **Tools**: `Ai::converse` runs a conversation with tools: it asks, runs the tools the model asks for, gives it what
  they returned and asks again, at most 8 requests (the last with `tool_choice: none`), both for Anthropic
  (`tool_use` blocks; thinking blocks are sent back as they came) and OpenAI-style providers (`tool_calls`). Each
  round's first 240 characters are held back until it is clear no tool use follows: text before one ("Let me look
  that up.") is an aside, kept out of the answer. With Outline set up the Ask brush gets its two tools, and the
  question's `<question>` reading may come in such an aside.

## Outline

An [Outline](https://www.getoutline.com) wiki, read from the tablet through nib-server (`outline.rs`): the tablet's
Outline app browses, searches and reads it and asks questions answered from it, and the Ask brush can look things
up in it. The tablet never sees Outline's address or key.

- **Set up** with `OUTLINE_URL` (the wiki's address; `https://` is assumed, a trailing `/api` is fine) and
  `OUTLINE_API_KEY` (from Outline's Settings > API; a read-only key is enough). Without them the endpoints answer
  409 and the Ask brush has no lookup. In the chart: `server.outline.url` and `server.outline.apiKey` (or
  `server.outline.existingSecret`). One wiki for the server, read with that key, whoever asks.
- **Endpoints** (in the spec, tag `outline`): `GET /api/outline/collections`, `GET /api/outline/collections/{id}`
  (its documents in order, each with its depth), `GET /api/outline/search?query=` and `GET
  /api/outline/documents/{id}` (an id or Outline's short url id). A document comes as blocks of plain text (`h1`,
  `h2`, `h3`, `p`, `item` with its depth and mark, `quote`, `code`, `row`, `rule`), read from its Markdown here
  with pulldown-cmark (Outline's `:::` notices become quotes, images are left out), and the documents it links to.
- **`POST /api/outline/ask`** (not in the spec: a stream) takes `{question, history: [{question, answer}]}` (the
  last 10 are used, for follow-ups) and asks the user's model with two tools, `search_notes` and `read_note`.
  It answers `application/x-ndjson`: `{"step": ...}` as the model looks things up (`Searching for "Vex"`),
  `{"source": {id, title}}` for each document it read, `{"text": ...}` as the answer comes, then `{"done": true}` or
  `{"error": ...}`. Nothing is kept: the tablet holds the conversation while its page is open.

## Handwriting

The tablet's write-to-search field (the Outline app's) sends the pen's strokes to `POST /api/handwriting` (in the
spec: `{strokes: [{x, y, t}], dpi}`, panel pixels and epoch milliseconds) and gets `{text, engine}` back
(`handwriting.rs`).

- **MyScript** reads the strokes themselves, as reMarkable's conversion does: set `MYSCRIPT_APPLICATION_KEY` and
  `MYSCRIPT_HMAC_KEY` (from developer.myscript.com) and optionally `MYSCRIPT_LANG` (default `en_US`). The first
  2,000 requests a month are free (their developer tier, which they label for testing and development), then about
  $10 per 1,000; each reading is one request. The request is the one MyScript's own client (iinkTS) makes: `POST
  https://cloud.myscript.com/api/v4.0/iink/recognize`, `Accept: text/plain`, the body signed with HMAC-SHA512 (key:
  application key + HMAC key) in the `hmac` header, positions scaled to millimetres by `scaleX`/`scaleY`.
- **Otherwise**, or when MyScript fails, a model reads a picture of the strokes cropped to them (a few hundred
  tokens): the AI configuration's `handwriting` model, else the user's Ask model. With neither, 409.

## Sync

Every device signed in to an account has the same library. Server: `sync.rs` (endpoints), tables `sync_entries` and
`sync_blobs` (migration 0004). Device: the `nib-sync` crate.

- **Model.** The server keeps each user's library as entries by path: a file (the SHA-256 of its contents), a folder,
  or a tombstone for a deleted path, which is how other devices learn of deletes. Contents are kept by hash, per user
  (so nobody learns what another user has by guessing a hash), in Postgres. Every change takes the user's next change
  number (`users.sync_rev`, its row locked until the change commits, so changes become visible in order); a device
  keeps the last number it has seen and asks for what came after it.
- **Endpoints.** `GET /sync/changes?since=N` (a page of 500, oldest first; `rev` lower than `since` means the server's
  library was reset and the device starts over); `POST /sync/blobs/missing` (which hashes the server lacks; those it has
  are kept another day); `PUT /sync/blobs/{hash}` (the body must hash to it; up to 256 MiB) and `GET
  /sync/blobs/{hash}`, plain axum (raw bytes, not in the spec); `POST /sync/push`.
- **Never overwritten unseen.** Each pushed change names the `rev` it was made to (`base_rev`, 0 for a path new to the
  device). If the path changed since, the answer is `conflict` with what the server has, and the device settles it
  and pushes again. A change to what the server already has is taken whatever its base. `missing`: upload the
  contents first. `refused`: a path the server won't keep (`..`, absolute, empty parts). A folder is deleted only once
  nothing in it is left.
- **Contents no entry uses** are deleted a day later, hourly (`sync::collect_garbage`), so a file deleted and restored
  within the day isn't uploaded again. There is no version history yet.
- **The device side** (`nib-sync`): `.sync` in the library root is its manifest, each path as it was when last in step
  (rev, hash, and the size and modified time it had then, so an untouched file isn't read to tell). A pass fetches the
  changes and settles each: the same here already, noted; unchanged here, taken (written through a temporary file,
  renamed into place only if the file is still as it was); changed on both sides, nothing is lost: the local edit moves
  aside to `Name (<device> copy).ext` (a sidecar `x.pdf.nib` takes a copy of `x.pdf` with it) and is sent as a new
  file, and an edit beats a delete either way. Then it sends its own changes: folders first, deletions last, contents
  uploaded first. Hidden names (a leading dot: the manifest, Trash, settings, account) and `*.tmp` aren't synced.
  Files an app has open are *held*: their server changes wait in the manifest until let go. A pass runs when the live
  connection opens or says the library changed, when the device pokes it (a save), when a scan every 20 s finds a
  change, and every 10 minutes regardless. `cargo test -p nib-e2e --test sync` runs two devices against the server.

## Files in the web UI

The web UI's Files page (`web/app/pages/files.vue`) shows the synced library and changes it like any other device
would (`files.rs`). Each change is one sync change (`sync::Changes`: the user's row locked, one `rev`, one `sync`
event), so tablets pick it up at once and the page itself refreshes on that event (`useLive`), in every tab.

- `GET /files`: every live entry, with the `rev` it is current to. Sidecars (`x.pdf.nib`) are in it; the page shows
  them as a "Notes" badge on their document rather than as files.
- `POST /files/folder`, `/files/move` and `/files/delete` (in the spec). A move takes a folder's contents or a
  document's sidecar along, and refuses a taken name (409) or a folder into itself; a delete takes contents too.
  Names follow the tablet's rules (no `/`, no leading dot, no `.tmp`). Deleted here, a file is gone from tablets
  too; their own Trash only catches what is deleted on them.
- `PUT /files/upload?path=` and `GET /files/download?path=` are plain axum, raw bytes (up to 256 MiB). An upload goes
  into an existing folder and never replaces anything: a taken name becomes `Name 2.ext`. A download names the file
  in `Content-Disposition` and is typed by its extension.
- `cargo test -p nib-e2e --test files` drives these alongside a syncing device.

### Previews

`GET /files/preview?path=` (`previews.rs`, plain axum) is a 360 x 450 PNG of a file, drawn from the contents the
server holds by `nib-render`, the code the tablet draws its file cards with, so the web shows what the tablet
does, in colour. The Files page shows them as cards (and keeps a table, a button away).

- A notebook: its first page, ruled if it is, its visible layers' ink in colour (an endless page's ink shifted
  into view, as on the tablet). A map (the Maps app's `.map`): all of it, fitted. A PDF: the page it was left at, from the head of its notes (`<file>.pdf.nib`). An
  EPUB: its cover, else its first page. Anything else, or a file that won't draw, is a 404 and the page shows the
  type's icon.
- **PDF, EPUB and images need the `documents` feature** (`cargo build -p nib-server --features documents`), which builds
  MuPDF from source (a C compiler and libclang; on Windows `scripts\win-cargo`). It is off by default: MuPDF is
  AGPL-3.0, and a server built with it must offer its source to the people who use it. Without it, documents
  are 404 like any file without a preview.
- The `ETag` names what the preview is drawn from (the file's hash, and its notes' for a PDF, and the preview
  version): `Cache-Control: private, no-cache`, so browsers ask every time and get 304 for one query until the
  file changes. The page puts the hashes in the address (`&v=`, ignored by the server) so a changed file is a new
  picture. Drawn pictures are kept in memory per process (96 MiB, with the viewer's pages), and so are the files
  they were drawn from (192 MiB: a viewer asks for page after page of one); two are drawn at a time, and a
  document is read whole into memory to draw it. Bump `VERSION` in `previews.rs` when pictures are drawn
  differently.

### The viewer

Clicking a notebook, map, PDF, EPUB or image on the Files page opens it big, at `/view?path=` (`web/app/pages/view.vue`):
every page down one column, a page box, zoom (six page widths, kept in a cookie) and Download. Keys: Esc back to
the folder, `+`/`-` zoom, arrows (or Alt+up/down) a page at a time. Pages load as they scroll into view and are
named by the file's and its notes' hashes, so an edit on a tablet shows as soon as it syncs.

- `GET /files/view?path=` (in the spec): `kind`, `pages` and the first page's `aspect` (height over width). A
  notebook is one page: all of it (an A4 page, or for an endless one everything written on it, cut at 12 widths
  tall). A document has its pages as the tablet's reader lays them out: an EPUB reflowed to the panel's page at
  the font size in its notes. A map is one page: all of it. Counts are kept per file and notes version. 404 for
  anything else.
- `GET /files/page?path=&page=&width=` (plain axum): one page as a PNG, `width` rounded up to 480, 800, 1200,
  1600 or 2000 pixels (so each page is drawn once for many screens), as tall as the page is. A document's notes
  (`<file>.nib`) are drawn on it: the visible layers' ink, highlighter included, where it was written. ETags and
  caching as for previews.
- PDF, EPUB and images need the `documents` feature, as previews do: without it the viewer says the file can't be shown
  and offers the download.

### Exporting maps

A map's menu on the Files page, and the viewer's Export PNG button, save all of the map as a PNG at 1x (a map pixel
to a pixel: as the tablet shows it at 100 %, about 229 dpi), 2x or 4x (for print).

- `GET /files/export?path=&scale=` (plain axum, `previews.rs`): the PNG, as a download named after the map. `scale`
  is 1, 2 or 4 (else 400); a file that isn't a map is 404 (a type without pictures) or 400. The map is drawn in
  strips straight into the PNG encoder (`nib_render::map::export_png`), its coast, symbols and ink in full, and
  the PNG is streamed out as it is written, so neither the picture nor the file is ever all in memory. One too
  big (over 65 535 pixels across, `EXPORT_MAX`) is a 400 saying so, before anything is sent. A large export takes
  minutes, so they run one at a time, apart from the previews' drawing. Not cached: exports are rare and large.
- The page fetches it rather than navigating to it (`useMapExport`), so a refusal shows as a toast.

## The live connection

`GET /api/live` (`live.rs`, plain axum) is a WebSocket each device keeps open, so the server tells it things as they
happen instead of being polled. It is meant for everything instant: today "your library changed" and messages between
one user's devices; screen sharing and notifications are to come this way.

- JSON text frames with a `type`. The server says `hello` first (`user`, `device`: the connection's token id, `rev`:
  the newest library change, `ping`: seconds), then `sync` (`rev`, `device`: who changed it; every connection hears
  it, its own too, since the web UI's tabs share one token, and a syncing device skips its own by `hello`'s id),
  `message` (`from`, `to`, `body`) and `resync` (events may have been lost: ask for what you need). A device may send
  `send` (`to`: a device id or null for all its other ones; `body`: any JSON up to 4000 bytes). Unknown types are
  ignored both ways, so either side can be newer.
- Authenticated like any request. Signed in by the web UI's cookie instead of a bearer token, the `Origin` must be
  `PUBLIC_URL`'s, so another site's page can't open one with your cookie.
- The server pings every 30 s and drops a connection silent for 90 s; on each ping it checks the token, and a revoked
  one gets close code 4001 (signed out). Devices reconnect with backoff (1 s doubling to 5 minutes); a server without
  `/live` (404) is polled for changes every minute instead.
- **Many replicas.** Events go through Postgres `LISTEN`/`NOTIFY` on channel `nib_live` (`live::publish`). Published in
  a transaction, an event goes out when it commits, so a device never hears of a change it can't read yet. Each
  process has one listening connection and fans events out to its own sockets (`live::Hub`); after that connection
  drops and comes back, every socket gets `resync`.
- **Not HTTP/3.** WebSocket over HTTP/1.1 goes through any proxy and needs nothing new on the tablet (it is an
  upgrade of a `reqwest` request, through the same rustls setup). Streams of their own per feature (screen frames
  apart from control messages) would be the reason to move to WebTransport; `NOTIFY` payloads (8000 bytes) are also
  too small for screen frames, which will need a relay of their own between replicas (or sticky sessions).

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
- Sync: nothing uses messages between devices yet, and the web UI has no version history or Trash.

## Deploying

Two images (three with the tablet bundle) and a Helm chart, `deploy/helm/nib`. The chart needs the
[Gateway API](https://gateway-api.sigs.k8s.io) and a Gateway to attach to, and [cert-manager](https://cert-manager.io)
for TLS to Postgres.

```sh
helm install nib deploy/helm/nib \
  --set route.host=nib.example.com \
  --set route.gateway.name=<your Gateway> --set route.gateway.namespace=<its namespace> \
  --set route.tls.clusterIssuer=<your ClusterIssuer>
```

- **Images**: `.github/workflows/images.yml` builds both and pushes them to `ghcr.io/decduck/nib-server` and
  `ghcr.io/decduck/nib-web`, the chart's default repositories. A push to master is tagged `master` and
  `sha-<commit>`; a tag `v<version>` is tagged `<version>`, `<major>.<minor>` and `latest`, and must match the
  chart's `appVersion` (the workflow fails otherwise), which is the tag the chart uses by default. So a release is:
  bump `appVersion` in `Chart.yaml`, commit, tag `v<appVersion>`, push the tag. To run an unreleased build, set
  `server.image.tag` and `web.image.tag` to `sha-<commit>`. Pull requests build both and push nothing. The images
  are linux/amd64. To build your own: `docker build -f crates/nib-server/Dockerfile -t <registry>/nib-server:<tag> .`
  (from the repository root) and `docker build -t <registry>/nib-web:<tag> web`, then set `server.image.repository`
  and `web.image.repository`. nib-server's image is distroless (no shell), runs as `nonroot` and checks its queries against
  `.sqlx/`, so the build needs no database. The web image is the self-contained Nuxt build on `node:24-slim`, run as
  `node`. Both run with a read-only root filesystem and no capabilities.
- **Routing**: one HTTPRoute for one host (`route.host`) on a shared Gateway (`route.gateway.name`, `namespace`):
  `/api` goes to nib-server unchanged, everything else to the web UI, and a second route on the Gateway's `http`
  listener (`route.gateway.httpListener`; empty for none) redirects to https. The web UI's server-side rendering
  calls nib-server through its Service (`NUXT_API_URL`), not through the Gateway. The chart refuses to render if the
  Gateway API isn't there; `route.enabled: false` to route it yourself.
- **The Gateway's listener**: the Gateway needs an HTTPS listener for `route.host`, named
  `https-<host with dots as dashes>` (or `route.gateway.httpsListener`), whose `certificateRefs` name the release's
  certificate Secret (`route.tls.secretName`, default `<release>-nib-tls`, in the release's namespace) and whose
  `allowedRoutes` let the release's namespace in. The chart doesn't make it: the Gateway's own chart does.
- **Certificate**: cert-manager issues it from `route.tls.clusterIssuer` (a Certificate in the release's namespace);
  empty, put it in the Secret yourself. With the Gateway in another namespace, a ReferenceGrant lets it read the
  Secret.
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
- **First admin** (optional): `server.admin.email`, `name` and `password` (or `existingSecret`, the password under
  `existingSecretKey`). An init container runs `nib-server add-user --admin --if-missing` at every start, so it makes
  the admin once and leaves the account alone afterwards: changing the password there changes nothing. Without it,
  make the admin with `kubectl exec` as the chart's notes say.
- **Other settings**: `server.outline` (above), `server.myscript` (handwriting, `applicationKey`/`hmacKey` or an
  `existingSecret` with `MYSCRIPT_APPLICATION_KEY` and `MYSCRIPT_HMAC_KEY`, and `lang`) and `server.devUpdates`
  (`NIB_DEV_UPDATES`). The keys given as values go in one Secret the chart keeps, `<release>-nib-server`.
- **Ask** (optional): `server.ai.config` is the AI configuration above, as YAML; the chart mounts it as JSON and sets
  `NIB_AI_CONFIG`. The API keys go in `server.ai.apiKeys` (a Secret the chart keeps, e.g. `ANTHROPIC_API_KEY`) or a
  Secret of yours, `server.ai.existingSecret`; either way each key becomes an environment variable for
  `api_key_env` to name.
- **Uploads and WebSockets**: synced files go up whole (up to 256 MiB) and each tablet keeps a WebSocket open at
  `/api/live`, pinged every 30 s. If your Gateway's default request timeout cuts those off, set `route.apiTimeouts`
  (the `/api` rule's HTTPRoute `timeouts`, e.g. `request: 0s` for none). Body size limits aren't in the Gateway API:
  set your implementation's own.
- **PUBLIC_URL** comes from `publicUrl`, or `https://<route.host>`.
- **First admin**: `kubectl exec -i deploy/<release>-nib-server -- nib-server add-user you@example.com "Your Name"
  --admin`, with the password on stdin; `nib-server set-password <email>` the same way for a forgotten one. The
  chart's notes print the exact commands.
- **Probes**: nib-server on `/api/health`, the web UI on `/login`, Postgres with `pg_isready`.
- **Watch out**: `/api/*` belongs to nib-server, so nothing in the web UI may serve under it. Nuxt Icon's endpoint is
  moved to `/_nuxt_icon` for this reason (`nuxt.config.ts`).
