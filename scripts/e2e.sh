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
#
# Two runs can share a machine when each sets its own E2E_DB, E2E_REDIS_DB and ports
# (E2E_GATEWAY_PORT, E2E_WEB_PORT, E2E_FAKE_PORT). The database name must contain "e2e":
# the script drops and recreates it.

set -euo pipefail
cd "$(dirname "$0")/.."
ROOT="$PWD"

PG_CONTAINER="${PG_CONTAINER:-aegis-postgres-1}"
REDIS_CONTAINER="${REDIS_CONTAINER:-aegis-redis-1}"
DB="${E2E_DB:-aegis_e2e}"
REDIS_DB="${E2E_REDIS_DB:-8}"
GATEWAY_PORT="${E2E_GATEWAY_PORT:-18080}"
WEB_PORT="${E2E_WEB_PORT:-3100}"
FAKE_PORT="${E2E_FAKE_PORT:-18081}"

case "$DB" in
  *e2e*) ;;
  *) echo "refusing: E2E_DB must contain 'e2e' (it is dropped and recreated): $DB"; exit 1 ;;
esac
if [ "$REDIS_DB" = "0" ]; then
  echo "refusing: Redis DB 0 is the development database"; exit 1
fi

docker exec "$PG_CONTAINER" psql -U aegis -d postgres -q -c "DROP DATABASE IF EXISTS $DB" -c "CREATE DATABASE $DB"
docker exec "$REDIS_CONTAINER" redis-cli -n "$REDIS_DB" FLUSHDB >/dev/null

export AEGIS_ENV=dev
export DATABASE_URL="postgres://aegis:aegis_dev_password@localhost:5432/$DB"
export REDIS_URL="redis://localhost:6379/$REDIS_DB"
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
