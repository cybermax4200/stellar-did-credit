#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

contract=CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC
issuer=GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF
for position in 0 42 4294967295 count; do
  key=$(bash scripts/revocation-index-key.sh "$contract" "$issuer" "$position")
  decoded=$(stellar xdr decode --type LedgerKey "$key")
  if [[ $position == count ]]; then
    jq -e --arg contract "$contract" --arg issuer "$issuer" \
      '.contract_data.contract == $contract and .contract_data.durability == "persistent" and .contract_data.key.vec == [{"symbol":"IssuerRevokedCount"},{"address":$issuer}]' <<< "$decoded" >/dev/null
  else
    jq -e --arg contract "$contract" --arg issuer "$issuer" --argjson position "$position" \
      '.contract_data.contract == $contract and .contract_data.durability == "persistent" and .contract_data.key.vec == [{"symbol":"IssuerRevokedIndex"},{"address":$issuer},{"u32":$position}]' <<< "$decoded" >/dev/null
  fi
done
for invalid in -1 4294967296 abc; do
  if bash scripts/revocation-index-key.sh "$contract" "$issuer" "$invalid" >/dev/null 2>&1; then
    echo "Unexpectedly accepted invalid index: $invalid" >&2
    exit 1
  fi
done
if bash scripts/revocation-index-key.sh "$contract" invalid 0 >/dev/null 2>&1; then
  echo 'Unexpectedly accepted an invalid issuer address' >&2
  exit 1
fi
echo 'Revocation ledger-key encoding checks passed.'
