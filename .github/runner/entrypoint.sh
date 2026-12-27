#!/usr/bin/env bash
set -euo pipefail

RUNNER_DIR="/home/runner/actions-runner"
STATE_DIR="/home/runner/runner-state"

GITHUB_OWNER="${GITHUB_OWNER:-maonb}"
GITHUB_REPO="${GITHUB_REPO:-SerialBroker}"
REPO_URL="https://github.com/${GITHUB_OWNER}/${GITHUB_REPO}"
RUNNER_NAME="${RUNNER_NAME:-serialbroker-docker-$(hostname)}"
RUNNER_LABELS="${RUNNER_LABELS:-serialbroker,docker,ubuntu-24.04}"
RUNNER_GROUP="${RUNNER_GROUP:-Default}"
FORCE_RECONFIGURE="${FORCE_RECONFIGURE:-false}"
DEREGISTER_ON_STOP="${DEREGISTER_ON_STOP:-false}"

export PATH="/home/runner/.cargo/bin:${PATH}"

cd "${RUNNER_DIR}"

# Ensure named Docker volume mount points are owned by runner
for dir in "${STATE_DIR}" "${RUNNER_DIR}/_work" "/home/runner/.cargo/registry" "/home/runner/.cargo/git"; do
  mkdir -p "${dir}" 2>/dev/null || sudo mkdir -p "${dir}"
  if [[ ! -w "${dir}" ]]; then
    sudo chown "$(id -u):$(id -g)" "${dir}"
  fi
done

STATE_FILES=(.runner .credentials .credentials_rsaparams .path .env)

save_state() {
  for f in "${STATE_FILES[@]}"; do
    if [[ -f "${RUNNER_DIR}/${f}" ]]; then
      cp -f "${RUNNER_DIR}/${f}" "${STATE_DIR}/${f}"
      chmod 600 "${STATE_DIR}/${f}" 2>/dev/null || true
    fi
  done
}

restore_state() {
  if [[ -f "${STATE_DIR}/.runner" && -f "${STATE_DIR}/.credentials" ]]; then
    echo "==> Restoring persisted runner credentials from ${STATE_DIR}..."
    for f in "${STATE_FILES[@]}"; do
      if [[ -f "${STATE_DIR}/${f}" ]]; then
        cp -f "${STATE_DIR}/${f}" "${RUNNER_DIR}/${f}"
      fi
    done
    return 0
  fi
  return 1
}

fetch_token_from_pat() {
  local api_url="https://api.github.com/repos/${GITHUB_OWNER}/${GITHUB_REPO}/actions/runners/$1"
  local resp
  resp="$(curl -fsSL -X POST \
    -H "Accept: application/vnd.github+json" \
    -H "Authorization: Bearer ${GITHUB_PAT}" \
    -H "X-GitHub-Api-Version: 2022-11-28" \
    "${api_url}")"
  printf '%s' "${resp}" | jq -er '.token'
}

if [[ "${FORCE_RECONFIGURE}" == "true" ]]; then
  echo "==> FORCE_RECONFIGURE=true: clearing local runner state..."
  rm -f "${RUNNER_DIR}/.runner" "${RUNNER_DIR}/.credentials" "${RUNNER_DIR}/.credentials_rsaparams"
  rm -f "${STATE_DIR}/.runner" "${STATE_DIR}/.credentials" "${STATE_DIR}/.credentials_rsaparams"
fi

if [[ ! -f "${RUNNER_DIR}/.runner" ]]; then
  restore_state || true
fi

if [[ ! -f "${RUNNER_DIR}/.runner" ]]; then
  REG_TOKEN=""
  if [[ -n "${GITHUB_PAT:-}" ]]; then
    echo "==> Requesting runner registration token via GITHUB_PAT for ${GITHUB_OWNER}/${GITHUB_REPO}..."
    REG_TOKEN="$(fetch_token_from_pat registration-token)"
  elif [[ -n "${RUNNER_TOKEN:-}" ]]; then
    REG_TOKEN="${RUNNER_TOKEN}"
  else
    cat >&2 <<EOF
ERROR: Runner is not registered yet and neither RUNNER_TOKEN nor GITHUB_PAT is set.

Configure .github/runner/.env (copied from .env.example) with ONE of:
  1. RUNNER_TOKEN=<token>
     Get a registration token from:
     ${REPO_URL}/settings/actions/runners/new?arch=x64&os=linux
  2. GITHUB_PAT=<token>
     Fine-grained PAT with "Administration: Read and write" on ${GITHUB_OWNER}/${GITHUB_REPO}
     (or classic PAT with "repo" scope).
EOF
    exit 1
  fi

  echo "==> Registering GitHub Actions runner '${RUNNER_NAME}' with ${REPO_URL}..."
  ./config.sh \
    --unattended \
    --url "${REPO_URL}" \
    --token "${REG_TOKEN}" \
    --name "${RUNNER_NAME}" \
    --runnergroup "${RUNNER_GROUP}" \
    --labels "${RUNNER_LABELS}" \
    --work "_work" \
    --replace

  save_state
  echo "==> Runner registered and credentials saved to persistent volume."
fi

cleanup() {
  echo "==> Stopping GitHub Actions runner..."
  if [[ -n "${RUNNER_PID:-}" ]] && kill -0 "${RUNNER_PID}" 2>/dev/null; then
    kill -TERM "${RUNNER_PID}" 2>/dev/null || true
    wait "${RUNNER_PID}" 2>/dev/null || true
  fi

  if [[ "${DEREGISTER_ON_STOP}" == "true" && -n "${GITHUB_PAT:-}" ]]; then
    echo "==> Deregistering runner from ${REPO_URL}..."
    REMOVE_TOKEN="$(fetch_token_from_pat remove-token || true)"
    if [[ -n "${REMOVE_TOKEN}" ]]; then
      ./config.sh remove --token "${REMOVE_TOKEN}" || true
      rm -f "${STATE_DIR}/.runner" "${STATE_DIR}/.credentials" "${STATE_DIR}/.credentials_rsaparams"
    fi
  fi
}

trap cleanup SIGINT SIGTERM

echo "==> Starting GitHub Actions runner '${RUNNER_NAME}' for ${REPO_URL}..."
./run.sh &
RUNNER_PID=$!
wait "${RUNNER_PID}"
