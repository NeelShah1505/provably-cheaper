#!/usr/bin/env bash
# Browser end-to-end journeys against a real gateway, a real dashboard build and an isolated
# database — never the development database.
#
#   bash scripts/e2e.sh            # build, start everything, run apps/web/e2e, tear down
#
# What runs:
#   * Postgres database `aegis_e2e` on the local compose Postgres, recreated every run, and
#     Redis logical DB 8 (flushed). Neither is used by anything else.
#   * A fake OpenAI-compatible provider (apps/web/e2e/fake-provider.mjs) on :18081. The
#     journeys attach it to their org as a BYOK credential via the dev-only `e2e_seed`
#     binary, so no request ever leaves the machine and no key is needed.
#   * The gateway (debug build) on :18080, started from a scratch directory so dotenvy
#     cannot pick up the repository's `.env` (which may hold real provider keys).
#   * The dashboard built against that gateway and served by `next start` on :3100.

set -euo pipefail
cd "$(dirname "$0")/.."
ROOT="$PWD"

PG_CONTAINER="${PG_CONTAINER:-aegis-postgres-1}"
REDIS_CONTAINER="${REDIS_CONTAINER:-aegis-redis-1}"
DB=aegis_e2e
GATEWAY_PORT=18080
WEB_PORT=3100
FAKE_PORT=18081

docker exec "$PG_CONTAINER" psql -U aegis -d postgres -q -c "DROP DATABASE IF EXISTS $DB" -c "CREATE DATABASE $DB"
docker exec "$REDIS_CONTAINER" redis-cli -n 8 FLUSHDB >/dev/null

export AEGIS_ENV=dev
export DATABASE_URL="postgres://aegis:aegis_dev_password@localhost:5432/$DB"
export REDIS_URL="redis://localhost:6379/8"
export AEGIS_BIND="127.0.0.1:$GATEWAY_PORT"
export PORT="$GATEWAY_PORT"
export AEGIS_BASE_URL="http://127.0.0.1:$GATEWAY_PORT"
export AEGIS_APP_URL="http://127.0.0.1:$WEB_PORT"
export RUST_LOG="${RUST_LOG:-warn}"

cargo build -q -p aegis-gateway --bin aegis-gateway --bin e2e_seed

SCRATCH="$(mktemp -d)"
LOGS="$SCRATCH/logs"
mkdir -p "$LOGS"
pids=()
cleanup() {
  for pid in "${pids[@]:-}"; do kill "$pid" 2>/dev/null || true; done
  wait 2>/dev/null || true
}
trap cleanup EXIT

node apps/web/e2e/fake-provider.mjs "$FAKE_PORT" >"$LOGS/fake.log" 2>&1 &
pids+=($!)

(cd "$SCRATCH" && exec "$ROOT/target/debug/aegis-gateway") >"$LOGS/gateway.log" 2>&1 &
pids+=($!)
for _ in $(seq 1 60); do
  curl -sf "http://127.0.0.1:$GATEWAY_PORT/ready" >/dev/null && break
  sleep 1
done
curl -sf "http://127.0.0.1:$GATEWAY_PORT/ready" >/dev/null || {
  echo "gateway did not become ready; log: $LOGS/gateway.log"
  tail -20 "$LOGS/gateway.log"
  exit 1
}

cd apps/web
NEXT_PUBLIC_AEGIS_API_URL="http://127.0.0.1:$GATEWAY_PORT" \
NEXT_PUBLIC_SITE_URL="http://127.0.0.1:$WEB_PORT" \
  npm run build >"$LOGS/web-build.log" 2>&1 || { tail -30 "$LOGS/web-build.log"; exit 1; }

E2E_GATEWAY_URL="http://127.0.0.1:$GATEWAY_PORT" \
E2E_FAKE_PROVIDER_URL="http://127.0.0.1:$FAKE_PORT/v1" \
E2E_SEED="$ROOT/target/debug/e2e_seed" \
E2E_PORT="$WEB_PORT" \
  npx playwright test "$@"
