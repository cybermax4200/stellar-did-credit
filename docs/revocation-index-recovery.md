# Revocation-index archival recovery

`list_revoked` and `list_revoked_for_issuer` skip index positions that are
genuinely missing. A persistent key that has been **archived** is different:
Soroban may reject access before the contract can return a value. Restore the
archived ledger entry before retrying the page. Do not treat an error or a
short page as evidence that a credential is not revoked; use `is_revoked` and
ensure its own storage is live.

## Restore an archived position

This requires `stellar`, `jq`, a configured network and a funded signing
identity. The key generator works locally; restoration is a separate, signed
transaction that incurs network fees. Never paste a secret key into a command,
issue, or log.

```sh
key_xdr=$(bash scripts/revocation-index-key.sh "$CONTRACT_ID" "$ISSUER_ADDRESS" 0)
stellar contract restore --network testnet --source-account "$SIGNER_ALIAS" \
  --id "$CONTRACT_ID" --durability persistent --key-xdr "$key_xdr"
```

Replace `0` with the archived index position and choose the correct network.
If the count key has archived, use `count` instead of the index. If multiple
positions or the contract instance are archived, each relevant footprint must
be restored. See the [Stellar CLI restoration guide](https://developers.stellar.org/docs/tools/cli/cookbook/restore-contract-storage).
Then retry the original read with the original page and limit.

## Prevent future archival

Before entries expire, invoke `extend_revocation_ttl(issuer, start_index,
count)` in batches of at most 100 positions. It is permissionless; the
transaction source pays fees. The return value is the number of present
entries visited, not necessarily the number whose TTL changed. Advance by the
requested positional range, not the number returned, because gaps are possible.
The helper cannot restore archived entries: restore them first as above.

Listing uses the same positional pagination rule: advance by the requested
bounded limit even when a page contains fewer results. An empty page alone
does not mean there are no later revocations; compare the position against
`get_revocation_count`.
