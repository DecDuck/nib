# nib web

The web UI for nib-server: sign in, browse and manage the synced library (upload, download, new folder, rename,
move, delete), see and sign out your tablets, enter a tablet's sign-in code, and (for admins) add and remove users. Nuxt 4 with Nuxt UI, black on white like the tablet.

```sh
pnpm install
pnpm dev          # http://localhost:3001; needs nib-server on :3000 (see docs/server.md)
```

To have tablets send people to this UI's `/link` page, run nib-server with `PUBLIC_URL=http://localhost:3001`. That
page also makes the "Set up over USB" command (`POST /api/devices/install`).

In the browser, every API call goes to `/api` on this origin. In development the dev server is a reverse proxy for it
(`nitro.devProxy` in `nuxt.config.ts`, to `NIB_API_URL`, default `http://127.0.0.1:3000`); in production the ingress
sends `/api` to nib-server. During server-side rendering, calls go straight to nib-server at `NUXT_API_URL`. Nothing in
this app may serve under `/api`.

| File | What |
|---|---|
| `app/composables/api.ts` | `useApi()` (`$fetch` signed in by the session cookie, with the CSRF header), API types |
| `app/composables/useLive.ts` | The live connection (`/api/live`, a WebSocket through the same proxy): calls back when the library changes, reconnecting with backoff |
| `app/composables/useAuth.ts` | Sign in and out, the signed-in user |
| `app/middleware/auth.global.ts` | Every page needs a signed-in user unless its meta says `public: true`; `admin: true` needs an admin |
| `app/pages/files.vue` | The library: `?path=` is the folder shown. Its table renders in the browser only (dates in the browser's time zone) |
| `app/types/api.d.ts` | Generated from nib-server's OpenAPI spec: `pnpm gen:api` after the API changes |

`.npmrc` points at the public npm registry: the corporate one needs a VPN that cuts the tablet off.

`pnpm lint`, `pnpm typecheck` and `pnpm build` should all pass before a change is done. The production image is
`Dockerfile` (see "Deploying" in `docs/server.md`).
