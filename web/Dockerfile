# syntax=docker/dockerfile:1
# The nib web UI. Build from this folder:
#   docker build -t nib-web web

FROM node:24-bookworm-slim AS build
WORKDIR /app
# The version in package.json's packageManager.
RUN npm install -g pnpm@12.23.0
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml .npmrc ./
# Scripts run with the sources (`nuxt prepare` needs them): `nuxt build` does it.
RUN --mount=type=cache,target=/root/.local/share/pnpm/store     pnpm install --frozen-lockfile --ignore-scripts
COPY . .
RUN pnpm build

# The build output is self-contained: no node_modules needed.
FROM node:24-bookworm-slim
WORKDIR /app
COPY --from=build /app/.output ./.output
ENV NODE_ENV=production HOST=0.0.0.0 PORT=3000
USER node
EXPOSE 3000
CMD ["node", ".output/server/index.mjs"]
