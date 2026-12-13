#!/usr/bin/env bash
set -euo pipefail

repo_root=$(cd "$(dirname "$0")/.." && pwd)
workdir=$(mktemp -d)
trap 'rm -rf "$workdir"' EXIT

cat > "$workdir/deployments.json" <<'EOF'
{
  "network": "testnet",
  "contracts": {
    "identity-oracle": { "address": "CIDENTITY123" },
    "credit-oracle": { "address": "CCREDIT123" },
    "revocation-registry": { "address": "CREVOC123" },
    "governance": { "address": "CGOVERNANCE123" },
    "score-range-verifier": { "address": "CVERIFIER123" }
  }
}
EOF

# Deployments file for verify-deployment.sh (looks for deployments.testnet.json in repo root)
cp "$workdir/deployments.json" "$repo_root/deployments.testnet.json"

mkdir -p "$workdir/bin"
cat > "$workdir/bin/stellar" <<'STELLAR_EOF'
#!/usr/bin/env bash
set -euo pipefail

if [[ "$1" == "keys" && "$2" == "address" ]]; then
  echo "GBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"
  exit 0
fi

if [[ "$1" == "contract" && "$2" == "build" ]]; then
  exit 0
fi

if [[ "$1" == "contract" && "$2" == "deploy" ]]; then
  echo "CDEPLOYED123"
  exit 0
fi

if [[ "$1" == "contract" && "$2" == "invoke" ]]; then
  full="$*"

  if [[ "$full" == *"get_revocation_registry"* ]]; then
    if [[ -n "$DEPLOYMENTS_FILE" && -f "$DEPLOYMENTS_FILE" ]]; then
      address=$(jq -r '.contracts["revocation-registry"].address' "$DEPLOYMENTS_FILE" 2>/dev/null || echo "CREVOC123")
      echo "$address"
    else
      echo "CREVOC123"
    fi
    exit 0
  fi

  if [[ "$full" == *"get_identity_oracle"* ]]; then
    if [[ -n "$DEPLOYMENTS_FILE" && -f "$DEPLOYMENTS_FILE" ]]; then
      address=$(jq -r '.contracts["identity-oracle"].address' "$DEPLOYMENTS_FILE" 2>/dev/null || echo "CIDENTITY123")
      echo "$address"
    else
      echo "CIDENTITY123"
    fi
    exit 0
  fi

  if [[ "$full" == *"get_admin"* ]]; then
    if [[ -n "$DEPLOYMENTS_FILE" && -f "$DEPLOYMENTS_FILE" ]]; then
      address=$(jq -r '.contracts["governance"].address' "$DEPLOYMENTS_FILE" 2>/dev/null || echo "CGOVERNANCE123")
      echo "$address"
    else
      echo "CGOVERNANCE123"
    fi
    exit 0
  fi

  exit 0
fi

printf 'unexpected stellar invocation: %s\n' "$*" >&2
exit 1
STELLAR_EOF
chmod +x "$workdir/bin/stellar"

export PATH="$workdir/bin:$PATH"
export DEPLOYMENTS_FILE="$workdir/deployments.json"
export NETWORK=testnet

output=$(cd "$repo_root" && bash scripts/deploy.sh --resume --network testnet 2>&1)

if ! grep -q "Skipping identity-oracle (already deployed: CIDENTITY123)" <<<"$output"; then
  echo "Expected resume mode to reuse the nested identity address" >&2
  echo "$output" >&2
  exit 1
fi

if ! grep -q "Skipping credit-oracle (already deployed: CCREDIT123)" <<<"$output"; then
  echo "Expected resume mode to reuse the nested credit address" >&2
  echo "$output" >&2
  exit 1
fi

if ! grep -q "Skipping revocation-registry (already deployed: CREVOC123)" <<<"$output"; then
  echo "Expected resume mode to reuse the nested revocation address" >&2
  echo "$output" >&2
  exit 1
fi

echo "deploy resume parsing test passed"