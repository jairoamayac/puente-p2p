# Puente: P2P dollars ↔ local currency on Stellar

> Working name. Built for **Build Your Bridge** (Stellar Chile × Rise In) and
> **Stellar Hacks: Full Orbit** (SDF), December 2026.

In Venezuela, Argentina and Colombia people buy and sell dollars peer to peer every day,
through WhatsApp groups and P2P desks. They pay in local currency (Pago Móvil, Mercado Pago,
Nequi) and hope the other side sends the dollars. Scams happen in two ways: the seller never
releases, or the buyer fakes a payment. Prices are typed by hand, and a missing zero costs real
money.

**Puente** puts the dollar side in a Soroban escrow contract:

1. **The seller locks USDC** in an order at a price in local currency.
   If a Reflector fiat oracle quotes that currency, the contract **rejects prices more than
   15 % away from the market rate**.
2. **A buyer takes the order** and has a payment window (30 min) to pay off-chain.
3. **The buyer marks it paid** and anchors the **SHA-256 of the payment receipt** on-chain.
4. **The seller confirms the money arrived and releases**. The contract sends the USDC to the
   buyer minus a 0.5 % fee.

If they disagree, either side opens a **dispute** and an **arbitrator** sends the funds to one
side or the other. A buyer who doesn't pay in time loses the order, and the seller can take
the funds back. Nobody, not even the platform, can take the locked funds.

```
seller ──create_order──► [ escrow: USDC locked ] ◄──take_order── buyer
                                  │                                │
                                  │          pays in COP/VES/ARS   │
                                  │ ◄───────── off-chain ──────────┤
                                  │ ◄──mark_paid(receipt hash)─────┘
seller ──release──────────────────┴──────────► USDC to buyer (− fee)
          (or dispute → arbitrator → resolve)
```

## Live on testnet

| | |
|---|---|
| Escrow contract | [`CCNUMK3D5FZQ7LRGL6YZPFF56SUC33BRG3Q6UUUUZ4ZZHGKTNRPPGUMW`](https://stellar.expert/explorer/testnet/contract/CCNUMK3D5FZQ7LRGL6YZPFF56SUC33BRG3Q6UUUUZ4ZZHGKTNRPPGUMW) |
| Price oracle | Reflector fiat rates, testnet [`CCSSOHTB…NV4W`](https://stellar.expert/explorer/testnet/contract/CCSSOHTBL3LEWUCBBEB5NJFC2OKFRC74OWEIJIZLRJBGAAU4VMU5NV4W) |
| Token | `TUSDC`, a **test** dollar token issued for this demo (SAC `CCD3QH5D…XUYN`) |

One full trade (order 1, 25 TUSDC for ARS via Mercado Pago, 2 % above the Reflector rate):

| Step | Transaction |
|---|---|
| Deploy | [a457aa0e…](https://stellar.expert/explorer/testnet/tx/a457aa0ef1dfd904fdee822e330db77f9ab7fbd248f9bdf9b63978d17453d062) |
| `create_order`: USDC locked, `ref_price` from Reflector stored | [bcf8b344…](https://stellar.expert/explorer/testnet/tx/bcf8b3441d024a80ba18f1d174bbd73c7c097c0c5cdad08b0d6e05c696f5a024) |
| `take_order` | [99bd6f9e…](https://stellar.expert/explorer/testnet/tx/99bd6f9e201bf11dc49f50db94042059483972044d49f0a7d9a73302e5877057) |
| `mark_paid` with receipt hash | [4c732a05…](https://stellar.expert/explorer/testnet/tx/4c732a051a9157111509d25546411fb65dead65342e5f81001046f257de5fbfc) |
| `release`: 24.875 to buyer, 0.125 fee | [9c5a9c26…](https://stellar.expert/explorer/testnet/tx/9c5a9c267566d819fe42b29b430c75604e03f1325be43736cdb2a1a8c880371c) |

The same script then tries an order at 50 % above market, and the contract rejects it
(`PriceOutOfBand`).

**Currencies.** On mainnet the Reflector fiat oracle quotes **COP, VES, ARS, BRL, MXN, PEN, CLP**
and more. The testnet oracle only quotes EUR, GBP, CHF, CAD, MXN, ARS, BRL, THB and XAU, so the
demo trades ARS. For currencies the oracle doesn't quote, the band check is skipped and the
order stores `ref_price: null`. Quotes older than one hour are ignored.

## Contract

`contracts/p2p-escrow`, Rust, `soroban-sdk` 29.

| Function | Who | What |
|---|---|---|
| `create_order(seller, amount, fiat, price, method)` | seller | Locks tokens and checks the price against Reflector |
| `take_order(buyer, id)` | buyer | Starts the payment window |
| `mark_paid(buyer, id, payment_proof)` | buyer | Anchors the receipt hash, before the deadline |
| `release(seller, id)` | seller | Sends tokens to the buyer, minus the fee |
| `abandon(buyer, id)` | buyer | Backs out before paying; the order reopens |
| `cancel(seller, id)` | seller | Refunds an open order, or a taken one whose window expired |
| `dispute(caller, id)` | seller or buyer | Freezes a paid order |
| `resolve(id, to_buyer)` | arbitrator | Settles a dispute |
| `get_order`, `order_count`, `market_price`, `get_config` | anyone | Read-only |

Every state change emits an event (`order_created`, `order_taken`, `order_paid`,
`order_released`, `order_cancelled`, `order_disputed`, `order_reopened`), so an indexer or
a frontend can rebuild the order book without a backend.

Prices are local currency per whole token, with 7 decimals (`PRICE_SCALE = 10^7`). Reflector
quotes USD per unit of fiat with 14 decimals, so the market price is `10^14 · 10^7 / quote`.

## Run it

Requirements: Rust (toolchain pinned in `rust-toolchain.toml`) and the
[Stellar CLI](https://developers.stellar.org/docs/tools/cli) v27+.

```bash
cargo test                     # 15 unit tests, including a mock Reflector oracle
stellar contract build         # release WASM
./scripts/demo-testnet.sh      # deploys to testnet and runs one full trade
```

The script creates throwaway testnet accounts (`p2p-admin`, `p2p-seller`, `p2p-buyer`,
`p2p-arbiter`, `p2p-issuer`), issues the test token and saves the IDs in
`deployments/testnet.json`.

## Stellar tools used

- **Soroban** smart contract (Rust, `soroban-sdk` 29) with constructor and typed events
- **Reflector** SEP-40 fiat oracle, called cross-contract to bound order prices
- **Stellar Asset Contract** for the dollar token
- **Stellar CLI** for build, deploy, invoke and the end-to-end script
- **Stellar Expert** and **Stellar Lab** to verify every step without an account

## Known limits

- The off-chain payment is **attested by the buyer and confirmed by the seller**, not proven by
  the contract. The receipt hash lets the arbitrator check the receipt later.
- The arbitrator is one address set at deploy time. A multisig or a panel comes later.
- An order is taken whole. Partial fills come later.
- Testnet only. The token in the demo is a test token, not Circle's USDC.

## Roadmap (Full Orbit, until 29 Dec)

- [ ] Web app: order book, create, take, mark paid and release, with **Stellar Wallets Kit**
      (Freighter, xBull, Albedo) so each person signs in the browser
- [ ] Generated TypeScript bindings for the contract
- [ ] Partial fills and seller reputation from on-chain history
- [ ] Testnet USDC (Circle) instead of the test token
- [ ] Evaluate **Trustless Work** for disputes with milestones

## License

Apache-2.0.
