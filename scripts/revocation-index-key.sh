#!/usr/bin/env bash
# Generate a public LedgerKey XDR for `stellar contract restore --key-xdr`.
# Usage: bash scripts/revocation-index-key.sh CONTRACT ISSUER INDEX|count
set -euo pipefail
if [[ $# -ne 3 ]]; then
  echo 'Usage: bash scripts/revocation-index-key.sh CONTRACT ISSUER INDEX|count' >&2
  exit 2
fi
contract=$1
issuer=$2
position=$3
if [[ $position == count ]]; then
  key_json=$(jq -cn --arg issuer "$issuer" '[{"symbol":"IssuerRevokedCount"},{"address":$issuer}]')
else
  if [[ ! $position =~ ^[0-9]{1,10}$ ]]; then
    echo 'INDEX must be a u32 decimal integer or count' >&2
    exit 2
  fi
  index=$((10#$position))
  if (( index > 4294967295 )); then
    echo 'INDEX exceeds u32' >&2
    exit 2
  fi
  key_json=$(jq -cn --arg issuer "$issuer" --argjson index "$index" '[{"symbol":"IssuerRevokedIndex"},{"address":$issuer},{"u32":$index}]')
fi
ledger_key=$(jq -cn --arg contract "$contract" --argjson key "$key_json" '{contract_data:{contract:$contract,key:{vec:$key},durability:"persistent"}}')
stellar xdr encode --type LedgerKey "$ledger_key"
