#!/usr/bin/env bash
# Preview a frozen portfolio against a broker account. Never submits orders.
#
#   KWN_TOKEN=kwn_... KWN_ACCOUNT=<broker account uuid> ./examples/bot_integration.sh
#
# Create the token in Settings > API tokens (or POST /api/v1/tokens).
set -euo pipefail

: "${KWN_TOKEN:?set KWN_TOKEN to an API token}"
: "${KWN_ACCOUNT:?set KWN_ACCOUNT to a broker account id}"
BASE="${KWN_URL:-http://127.0.0.1:8000}/api/v1"
AUTH="Authorization: Bearer $KWN_TOKEN"

portfolio=$(curl -fsS -H "$AUTH" "$BASE/portfolios/latest")
id=$(jq -r .id <<<"$portfolio")
echo "latest portfolio: $id" >&2

# submit:false is a read-only preview; send true only on an account you mean to trade.
curl -fsS -X POST -H "$AUTH" -H 'content-type: application/json' \
  -d "{\"portfolio_id\":\"$id\",\"submit\":false}" \
  "$BASE/brokers/$KWN_ACCOUNT/execute" | jq .
