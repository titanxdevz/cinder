#!/usr/bin/env bash
set -euo pipefail

BIN="${CINDER_BIN:-./target/release/cinder}"
HOST="127.0.0.1"
PORT="${CINDER_TEST_PORT:-12333}"
PASSWORD="${CINDER_TEST_PASSWORD:-smoke-test-secret}"
BASE_URL="http://${HOST}:${PORT}"
LOG_FILE="$(mktemp -t cinder-smoke.XXXXXX.log)"
SERVER_PID=""
FAILED=0

cleanup() {
  if [[ -n "${SERVER_PID}" ]] && kill -0 "${SERVER_PID}" 2>/dev/null; then
    kill "${SERVER_PID}" 2>/dev/null || true
    for _ in $(seq 1 20); do
      if ! kill -0 "${SERVER_PID}" 2>/dev/null; then
        break
      fi
      sleep 0.1
    done
    if kill -0 "${SERVER_PID}" 2>/dev/null; then
      kill -9 "${SERVER_PID}" 2>/dev/null || true
    fi
    wait "${SERVER_PID}" 2>/dev/null || true
  fi
  rm -f "${LOG_FILE}"
}
trap cleanup EXIT INT TERM

if [[ ! -x "${BIN}" ]]; then
  echo "[FAIL] Binary not found or not executable: ${BIN}"
  echo "       Run 'cargo build --release' first or set CINDER_BIN."
  exit 1
fi

pass() { printf '[PASS] %s\n' "$1"; }
fail() { printf '[FAIL] %s\n' "$1"; FAILED=$((FAILED + 1)); }

CINDER_HOST="${HOST}" CINDER_PORT="${PORT}" CINDER_PASSWORD="${PASSWORD}" \
  "${BIN}" serve >"${LOG_FILE}" 2>&1 &
SERVER_PID=$!

# Wait for server readiness
READY=0
for _ in $(seq 1 50); do
  if ! kill -0 "${SERVER_PID}" 2>/dev/null; then
    echo "[FAIL] Server exited unexpectedly. Log output:"
    cat "${LOG_FILE}"
    exit 1
  fi
  if curl -sf "${BASE_URL}/version" >/dev/null 2>&1; then
    READY=1
    break
  fi
  sleep 0.1
done

if [[ "${READY}" -ne 1 ]]; then
  echo "[FAIL] Server did not become ready on ${BASE_URL} within 5s. Log output:"
  cat "${LOG_FILE}"
  exit 1
fi

# 0. CLI diagnostics (cinder doctor)
if "${BIN}" doctor >/dev/null 2>&1; then
  pass "CLI cinder doctor -> exit 0"
else
  fail "CLI cinder doctor -> non-zero exit"
fi

# 1. GET /version
ver_body="$(curl -sS -w '\n%{http_code}' "${BASE_URL}/version")"
ver_code="$(tail -n1 <<<"${ver_body}")"
ver_text="$(sed '$d' <<<"${ver_body}")"
if [[ "${ver_code}" == "200" && -n "${ver_text}" ]]; then
  pass "GET /version -> ${ver_code} (${ver_text})"
else
  fail "GET /version -> ${ver_code} (${ver_text})"
fi

# 2. Auth 401 rejection on /v4/info
unauth_code="$(curl -sS -o /dev/null -w '%{http_code}' "${BASE_URL}/v4/info")"
wrong_code="$(curl -sS -o /dev/null -w '%{http_code}' -H "Authorization: wrong-password" "${BASE_URL}/v4/info")"
if [[ "${unauth_code}" == "401" && "${wrong_code}" == "401" ]]; then
  pass "Auth rejection on /v4/info -> missing=${unauth_code}, wrong=${wrong_code}"
else
  fail "Auth rejection on /v4/info -> missing=${unauth_code}, wrong=${wrong_code} (expected 401/401)"
fi

# 3. GET /v4/info
info_body="$(curl -sS -w '\n%{http_code}' -H "Authorization: ${PASSWORD}" "${BASE_URL}/v4/info")"
info_code="$(tail -n1 <<<"${info_body}")"
info_json="$(sed '$d' <<<"${info_body}")"
if [[ "${info_code}" == "200" && "${info_json}" == *"sourceManagers"* ]]; then
  pass "GET /v4/info -> ${info_code}"
else
  fail "GET /v4/info -> ${info_code} (body: ${info_json})"
fi

# 4. GET /v4/stats
stats_body="$(curl -sS -w '\n%{http_code}' -H "Authorization: ${PASSWORD}" "${BASE_URL}/v4/stats")"
stats_code="$(tail -n1 <<<"${stats_body}")"
stats_json="$(sed '$d' <<<"${stats_body}")"
if [[ "${stats_code}" == "200" && "${stats_json}" == *"players"* && "${stats_json}" == *"memory"* ]]; then
  pass "GET /v4/stats -> ${stats_code}"
else
  fail "GET /v4/stats -> ${stats_code} (body: ${stats_json})"
fi

# 5. GET /v4/decodetrack error handling
decode_body="$(curl -sS -w '\n%{http_code}' -H "Authorization: ${PASSWORD}" "${BASE_URL}/v4/decodetrack?encodedTrack=not_valid_base64!!!")"
decode_code="$(tail -n1 <<<"${decode_body}")"
if [[ "${decode_code}" == "400" || "${decode_code}" == "422" || "${decode_code}" == "500" ]]; then
  pass "GET /v4/decodetrack invalid input -> ${decode_code}"
else
  fail "GET /v4/decodetrack invalid input -> ${decode_code} (expected 400/422/500)"
fi

# 6. GET /v4/sessions/test/players
players_code="$(curl -sS -o /dev/null -w '%{http_code}' -H "Authorization: ${PASSWORD}" "${BASE_URL}/v4/sessions/test/players")"
if [[ "${players_code}" == "200" || "${players_code}" == "404" ]]; then
  pass "GET /v4/sessions/test/players -> ${players_code}"
else
  fail "GET /v4/sessions/test/players -> ${players_code} (expected 200 or 404)"
fi

# 7. GET /v4/health
health_body="$(curl -sS -w '\n%{http_code}' "${BASE_URL}/v4/health")"
health_code="$(tail -n1 <<<"${health_body}")"
health_json="$(sed '$d' <<<"${health_body}")"
if [[ "${health_code}" == "200" && "${health_json}" == *"ok"* ]]; then
  pass "GET /v4/health -> ${health_code}"
else
  fail "GET /v4/health -> ${health_code} (body: ${health_json})"
fi

# 8. GET /v4/presets
presets_body="$(curl -sS -w '\n%{http_code}' -H "Authorization: ${PASSWORD}" "${BASE_URL}/v4/presets")"
presets_code="$(tail -n1 <<<"${presets_body}")"
if [[ "${presets_code}" == "200" ]]; then
  pass "GET /v4/presets -> ${presets_code}"
else
  fail "GET /v4/presets -> ${presets_code}"
fi

# 9. GET /metrics
metrics_body="$(curl -sS -w '\n%{http_code}' "${BASE_URL}/metrics")"
metrics_code="$(tail -n1 <<<"${metrics_body}")"
metrics_text="$(sed '$d' <<<"${metrics_body}")"
if [[ "${metrics_code}" == "200" && -n "${metrics_text}" ]]; then
  pass "GET /metrics -> ${metrics_code}"
else
  fail "GET /metrics -> ${metrics_code}"
fi

if [[ "${FAILED}" -ne 0 ]]; then
  echo "Smoke test finished with ${FAILED} failure(s). Server log:"
  cat "${LOG_FILE}"
  exit 1
fi

echo "All smoke tests passed."
