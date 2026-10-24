#!/usr/bin/env bash
# Run the gateway's integration tests against a REAL, isolated Postgres + Redis.
#
# Why this exists: every database-backed test skips itself silently when
# AEGIS_TEST_DATABASE_URL is unset, so a plain `cargo test` reports green while those
# suites never run. The first time they were run against a real database (2026-10-24),
# 11 of them failed. This script makes the real run the easy one.
#
# Safety: it never touches the development database. It creates (once) and uses a
# separate `aegis_test` database on the local compose Postgres, and Redis logical DB 15.
#
#   bash scripts/test-integration.sh            # all integration suites
#   bash scripts/test-integration.sh tenant     # only suites whose name contains "tenant"

set -euo pipefail

cd "$(dirname "$0")/.."

PG_CONTAINER="${PG_CONTAINER:-aegis-postgres-1}"
TEST_DB="${TEST_DB:-aegis_test}"
PG_USER="${PG_USER:-aegis}"
PG_PASSWORD="${PG_PASSWORD:-aegis_dev_password}"

if ! docker ps --format '{{.Names}}' | grep -qx "$PG_CONTAINER"; then
  echo "Postgres container '$PG_CONTAINER' is not running."
  echo "Start the local stack first:  docker compose -f infra/docker-compose.yml up -d"
  exit 1
fi

exists=$(docker exec "$PG_CONTAINER" psql -U "$PG_USER" -d postgres -tAc \
  "SELECT 1 FROM pg_database WHERE datname = '$TEST_DB'")
if [ "$exists" != "1" ]; then
  echo "Creating isolated test database '$TEST_DB'"
  docker exec "$PG_CONTAINER" psql -U "$PG_USER" -d postgres -c "CREATE DATABASE $TEST_DB" >/dev/null
fi

export AEGIS_TEST_DATABASE_URL="postgres://$PG_USER:$PG_PASSWORD@localhost:5432/$TEST_DB"
export AEGIS_TEST_REDIS_URL="${AEGIS_TEST_REDIS_URL:-redis://localhost:6379/15}"

filter="${1:-}"
if [ -n "$filter" ]; then
  targets=()
  for f in apps/gateway/tests/*.rs; do
    name=$(basename "$f" .rs)
    case "$name" in *"$filter"*) targets+=(--test "$name") ;; esac
  done
  cargo test -p aegis-gateway "${targets[@]}" --no-fail-fast
else
  cargo test -p aegis-gateway --tests --no-fail-fast
fi
