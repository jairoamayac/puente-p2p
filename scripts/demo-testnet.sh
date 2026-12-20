#!/usr/bin/env bash
# Deploys p2p-escrow on Stellar testnet and runs one full trade, printing every transaction.
# Requires the Stellar CLI (v27+). Uses a test token (TUSDC) issued by a throwaway account.
set -euo pipefail
NET=testnet
ORACLE=CCSSOHTBL3LEWUCBBEB5NJFC2OKFRC74OWEIJIZLRJBGAAU4VMU5NV4W   # Reflector fiat rates (testnet)
WASM=target/wasm32v1-none/release/p2p_escrow.wasm
OUT=deployments/testnet.json

key() { stellar keys address "$1" 2>/dev/null || { stellar keys generate "$1" --network $NET --fund >/dev/null; stellar keys address "$1"; }; }
inv() { local src=$1 id=$2; shift 2; stellar contract invoke --id "$id" --source "$src" --network $NET -- "$@"; }
ro()  { local id=$1; shift; stellar contract invoke --id "$id" --source p2p-admin --network $NET --send no -- "$@"; }

ADMIN=$(key p2p-admin); ISSUER=$(key p2p-issuer); SELLER=$(key p2p-seller)
BUYER=$(key p2p-buyer); ARBITER=$(key p2p-arbiter)
ASSET="TUSDC:$ISSUER"

echo "== Test token $ASSET"
TOKEN=$(stellar contract id asset --asset "$ASSET" --network $NET)
stellar contract asset deploy --asset "$ASSET" --source p2p-issuer --network $NET >/dev/null 2>&1 || true
for who in p2p-admin p2p-seller p2p-buyer; do
  stellar tx new change-trust --source $who --line "$ASSET" --network $NET >/dev/null 2>&1 || true
done
inv p2p-issuer "$TOKEN" mint --to "$SELLER" --amount 1000000000   # 100 TUSDC

echo "== Build and deploy"
stellar contract build >/dev/null
ESCROW=$(stellar contract deploy --wasm $WASM --source p2p-admin --network $NET -- \
  --admin "$ADMIN" --token "$TOKEN" --arbitrator "$ARBITER" --oracle "\"$ORACLE\"" \
  --max_deviation_bps 1500 --payment_window 1800 --fee_bps 50)
echo "escrow: $ESCROW"

echo "== Market price for ARS from Reflector (ARS per token, 7 decimals)"
REF=$(ro "$ESCROW" market_price --fiat ARS | tr -d '"')
echo "$REF"
PRICE=$(( REF + REF / 50 ))     # list 2 % above market

echo "== Seller locks 25 TUSDC at $PRICE"
ID=$(inv p2p-seller "$ESCROW" create_order --seller "$SELLER" --amount 250000000 \
  --fiat ARS --price "$PRICE" --method '"Mercado Pago"')
echo "order $ID"

echo "== Buyer takes it, pays off-chain, anchors the receipt hash"
inv p2p-buyer "$ESCROW" take_order --buyer "$BUYER" --id "$ID"
RECEIPT=$(printf 'demo receipt for order %s' "$ID" | shasum -a 256 | cut -d' ' -f1)
inv p2p-buyer "$ESCROW" mark_paid --buyer "$BUYER" --id "$ID" --payment_proof "$RECEIPT"

echo "== Seller confirms and releases"
inv p2p-seller "$ESCROW" release --seller "$SELLER" --id "$ID"
ro "$ESCROW" get_order --id "$ID"

echo "== A price 50 % above market is rejected by the contract"
if inv p2p-seller "$ESCROW" create_order --seller "$SELLER" --amount 10000000 \
     --fiat ARS --price $(( REF * 3 / 2 )) --method '"Mercado Pago"' 2>/dev/null; then
  echo "unexpected: accepted"; exit 1
else echo "rejected (PriceOutOfBand)"; fi

mkdir -p deployments
cat > $OUT <<JSON
{
  "network": "testnet",
  "p2p_escrow": "$ESCROW",
  "token": "$TOKEN",
  "token_asset": "$ASSET",
  "oracle": "$ORACLE",
  "admin": "$ADMIN",
  "arbitrator": "$ARBITER",
  "demo_order": $ID,
  "deployed_at": "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
}
JSON
echo "== Saved $OUT"
echo "https://stellar.expert/explorer/testnet/contract/$ESCROW"
