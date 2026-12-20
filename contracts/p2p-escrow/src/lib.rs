//! # p2p-escrow
//!
//! Peer-to-peer exchange between a Stellar token (USDC) and a local currency (COP, VES, ARS...).
//!
//! 1. The seller locks tokens in an order, at a price in local currency per token.
//! 2. A buyer takes the order and pays the seller off-chain (bank transfer, Nequi, Pago Movil).
//! 3. The buyer marks the order as paid, with the SHA-256 of the payment receipt.
//! 4. The seller confirms they received the money and releases the tokens to the buyer.
//!
//! If they disagree, either side opens a dispute and the arbitrator decides who gets the tokens.
//! If a Reflector fiat-rate oracle is configured and quotes the order's currency, an order whose
//! price is too far from the market rate is rejected, which protects both sides from typos and
//! from scams built on absurd prices.
#![no_std]
#![allow(clippy::too_many_arguments)] // the constructor takes the whole config

use soroban_sdk::{
    contract, contractclient, contracterror, contractevent, contractimpl, contracttype, token,
    Address, BytesN, Env, String, Symbol,
};

/// Prices are expressed in local currency per one whole token, with 7 decimals
/// (the same precision as Stellar tokens). `40_0000000` means 40 local units per token.
pub const PRICE_SCALE: i128 = 10_000_000;
const BPS: i128 = 10_000;
/// An oracle quote older than this is ignored.
const MAX_QUOTE_AGE: u64 = 3_600;

const DAY_LEDGERS: u32 = 17_280;
const BUMP_THRESHOLD: u32 = 30 * DAY_LEDGERS;
const BUMP_TO: u32 = 60 * DAY_LEDGERS;

// ---------------------------------------------------------------- Reflector (SEP-40)

/// Asset identifier used by Reflector oracles. The fiat oracle quotes `Other(symbol)`.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Asset {
    Stellar(Address),
    Other(Symbol),
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PriceData {
    pub price: i128,
    pub timestamp: u64,
}

/// Subset of the SEP-40 interface implemented by Reflector.
#[contractclient(name = "OracleClient")]
pub trait Sep40Oracle {
    fn decimals(env: Env) -> u32;
    fn lastprice(env: Env, asset: Asset) -> Option<PriceData>;
}

// ---------------------------------------------------------------- types

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    InvalidAmount = 1,
    InvalidPrice = 2,
    OrderNotFound = 3,
    WrongStatus = 4,
    NotSeller = 5,
    NotBuyer = 6,
    SelfTrade = 7,
    PaymentWindowClosed = 8,
    PaymentWindowOpen = 9,
    PriceOutOfBand = 10,
    InvalidConfig = 11,
    NotParty = 12,
}

#[contracttype]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    /// Tokens locked, waiting for a buyer.
    Open,
    /// A buyer took it and must pay before `deadline`.
    Taken,
    /// The buyer says they paid; the seller must release or dispute.
    Paid,
    /// Tokens went to the buyer.
    Released,
    /// Tokens went back to the seller.
    Cancelled,
    /// Waiting for the arbitrator.
    Disputed,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Order {
    pub id: u64,
    pub seller: Address,
    pub buyer: Option<Address>,
    /// Token amount locked, in stroops (7 decimals).
    pub amount: i128,
    /// Local currency code, e.g. `COP`, `VES`, `ARS`.
    pub fiat: Symbol,
    /// Local currency per token, scaled by `PRICE_SCALE`.
    pub price: i128,
    /// How the buyer must pay, e.g. "Nequi", "Pago Movil", "Bancolombia".
    pub method: String,
    /// Market price from the oracle when the order was created, if there was one.
    pub ref_price: Option<i128>,
    pub status: Status,
    pub created_at: u64,
    /// Last moment for the buyer to mark the order as paid. Zero while open.
    pub deadline: u64,
    /// SHA-256 of the payment receipt the buyer shared with the seller.
    pub payment_proof: Option<BytesN<32>>,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    pub admin: Address,
    pub token: Address,
    pub arbitrator: Address,
    pub oracle: Option<Address>,
    /// Maximum distance from the oracle price, in basis points (1500 = 15 %).
    pub max_deviation_bps: u32,
    /// Seconds the buyer has to pay after taking an order.
    pub payment_window: u64,
    /// Fee charged on release, in basis points, paid to `admin`.
    pub fee_bps: u32,
}

#[contracttype]
enum DataKey {
    Config,
    NextId,
    Order(u64),
}

// ---------------------------------------------------------------- events

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrderCreated {
    #[topic]
    pub id: u64,
    pub seller: Address,
    pub amount: i128,
    pub fiat: Symbol,
    pub price: i128,
    pub ref_price: Option<i128>,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrderTaken {
    #[topic]
    pub id: u64,
    pub buyer: Address,
    pub deadline: u64,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrderReopened {
    #[topic]
    pub id: u64,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrderPaid {
    #[topic]
    pub id: u64,
    pub payment_proof: BytesN<32>,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrderReleased {
    #[topic]
    pub id: u64,
    pub buyer: Address,
    pub amount: i128,
    pub fee: i128,
    pub by_arbitrator: bool,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrderCancelled {
    #[topic]
    pub id: u64,
    pub refunded: i128,
    pub by_arbitrator: bool,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrderDisputed {
    #[topic]
    pub id: u64,
    pub by: Address,
}

// ---------------------------------------------------------------- contract

#[contract]
pub struct P2pEscrow;

#[contractimpl]
impl P2pEscrow {
    pub fn __constructor(
        env: Env,
        admin: Address,
        token: Address,
        arbitrator: Address,
        oracle: Option<Address>,
        max_deviation_bps: u32,
        payment_window: u64,
        fee_bps: u32,
    ) -> Result<(), Error> {
        if fee_bps > 500 || max_deviation_bps == 0 || payment_window == 0 {
            return Err(Error::InvalidConfig);
        }
        let config = Config {
            admin,
            token,
            arbitrator,
            oracle,
            max_deviation_bps,
            payment_window,
            fee_bps,
        };
        env.storage().instance().set(&DataKey::Config, &config);
        env.storage().instance().set(&DataKey::NextId, &1u64);
        Ok(())
    }

    /// Locks `amount` tokens from `seller` and opens an order.
    pub fn create_order(
        env: Env,
        seller: Address,
        amount: i128,
        fiat: Symbol,
        price: i128,
        method: String,
    ) -> Result<u64, Error> {
        seller.require_auth();
        if amount <= 0 {
            return Err(Error::InvalidAmount);
        }
        if price <= 0 {
            return Err(Error::InvalidPrice);
        }
        let config = config(&env);
        let ref_price = reference_price(&env, &config, &fiat);
        if let Some(reference) = ref_price {
            let distance = (price - reference).abs() * BPS / reference;
            if distance > config.max_deviation_bps as i128 {
                return Err(Error::PriceOutOfBand);
            }
        }

        token::TokenClient::new(&env, &config.token).transfer(
            &seller,
            env.current_contract_address(),
            &amount,
        );

        let id: u64 = env.storage().instance().get(&DataKey::NextId).unwrap_or(1);
        env.storage().instance().set(&DataKey::NextId, &(id + 1));
        let order = Order {
            id,
            seller: seller.clone(),
            buyer: None,
            amount,
            fiat: fiat.clone(),
            price,
            method,
            ref_price,
            status: Status::Open,
            created_at: env.ledger().timestamp(),
            deadline: 0,
            payment_proof: None,
        };
        save(&env, &order);
        OrderCreated {
            id,
            seller,
            amount,
            fiat,
            price,
            ref_price,
        }
        .publish(&env);
        Ok(id)
    }

    /// The buyer commits to pay; the payment window starts.
    pub fn take_order(env: Env, buyer: Address, id: u64) -> Result<(), Error> {
        buyer.require_auth();
        let mut order = load(&env, id)?;
        if order.status != Status::Open {
            return Err(Error::WrongStatus);
        }
        if buyer == order.seller {
            return Err(Error::SelfTrade);
        }
        order.deadline = env.ledger().timestamp() + config(&env).payment_window;
        order.buyer = Some(buyer.clone());
        order.status = Status::Taken;
        save(&env, &order);
        OrderTaken {
            id,
            buyer,
            deadline: order.deadline,
        }
        .publish(&env);
        Ok(())
    }

    /// The buyer says they paid off-chain and anchors the receipt hash.
    pub fn mark_paid(
        env: Env,
        buyer: Address,
        id: u64,
        payment_proof: BytesN<32>,
    ) -> Result<(), Error> {
        buyer.require_auth();
        let mut order = load(&env, id)?;
        if order.status != Status::Taken {
            return Err(Error::WrongStatus);
        }
        if order.buyer.as_ref() != Some(&buyer) {
            return Err(Error::NotBuyer);
        }
        if env.ledger().timestamp() > order.deadline {
            return Err(Error::PaymentWindowClosed);
        }
        order.payment_proof = Some(payment_proof.clone());
        order.status = Status::Paid;
        save(&env, &order);
        OrderPaid { id, payment_proof }.publish(&env);
        Ok(())
    }

    /// The seller confirms the local-currency payment arrived and releases the tokens.
    pub fn release(env: Env, seller: Address, id: u64) -> Result<(), Error> {
        seller.require_auth();
        let mut order = load(&env, id)?;
        if order.seller != seller {
            return Err(Error::NotSeller);
        }
        if order.status != Status::Paid && order.status != Status::Taken {
            return Err(Error::WrongStatus);
        }
        pay_buyer(&env, &mut order, false);
        Ok(())
    }

    /// The buyer backs out before paying; the order is open again.
    pub fn abandon(env: Env, buyer: Address, id: u64) -> Result<(), Error> {
        buyer.require_auth();
        let mut order = load(&env, id)?;
        if order.status != Status::Taken {
            return Err(Error::WrongStatus);
        }
        if order.buyer.as_ref() != Some(&buyer) {
            return Err(Error::NotBuyer);
        }
        reopen(&env, &mut order);
        Ok(())
    }

    /// The seller cancels an open order, or one whose buyer let the payment window expire,
    /// and gets the tokens back.
    pub fn cancel(env: Env, seller: Address, id: u64) -> Result<(), Error> {
        seller.require_auth();
        let mut order = load(&env, id)?;
        if order.seller != seller {
            return Err(Error::NotSeller);
        }
        match order.status {
            Status::Open => {}
            Status::Taken if env.ledger().timestamp() > order.deadline => {}
            Status::Taken => return Err(Error::PaymentWindowOpen),
            _ => return Err(Error::WrongStatus),
        }
        refund_seller(&env, &mut order, false);
        Ok(())
    }

    /// Either side disputes a paid order: the buyer says they paid, the seller says the money
    /// never arrived.
    pub fn dispute(env: Env, caller: Address, id: u64) -> Result<(), Error> {
        caller.require_auth();
        let mut order = load(&env, id)?;
        if order.status != Status::Paid {
            return Err(Error::WrongStatus);
        }
        if caller != order.seller && order.buyer.as_ref() != Some(&caller) {
            return Err(Error::NotParty);
        }
        order.status = Status::Disputed;
        save(&env, &order);
        OrderDisputed { id, by: caller }.publish(&env);
        Ok(())
    }

    /// The arbitrator settles a dispute after reviewing the evidence.
    pub fn resolve(env: Env, id: u64, to_buyer: bool) -> Result<(), Error> {
        config(&env).arbitrator.require_auth();
        let mut order = load(&env, id)?;
        if order.status != Status::Disputed {
            return Err(Error::WrongStatus);
        }
        if to_buyer {
            pay_buyer(&env, &mut order, true);
        } else {
            refund_seller(&env, &mut order, true);
        }
        Ok(())
    }

    pub fn get_order(env: Env, id: u64) -> Result<Order, Error> {
        load(&env, id)
    }

    pub fn order_count(env: Env) -> u64 {
        env.storage()
            .instance()
            .get::<_, u64>(&DataKey::NextId)
            .unwrap_or(1)
            - 1
    }

    pub fn get_config(env: Env) -> Config {
        config(&env)
    }

    /// Market price (local currency per token, scaled by `PRICE_SCALE`) for `fiat`, if the
    /// oracle quotes it and the quote is fresh.
    pub fn market_price(env: Env, fiat: Symbol) -> Option<i128> {
        reference_price(&env, &config(&env), &fiat)
    }
}

// ---------------------------------------------------------------- helpers

fn config(env: &Env) -> Config {
    env.storage().instance().extend_ttl(BUMP_THRESHOLD, BUMP_TO);
    env.storage().instance().get(&DataKey::Config).unwrap()
}

fn load(env: &Env, id: u64) -> Result<Order, Error> {
    let key = DataKey::Order(id);
    let order = env
        .storage()
        .persistent()
        .get(&key)
        .ok_or(Error::OrderNotFound)?;
    env.storage()
        .persistent()
        .extend_ttl(&key, BUMP_THRESHOLD, BUMP_TO);
    Ok(order)
}

fn save(env: &Env, order: &Order) {
    let key = DataKey::Order(order.id);
    env.storage().persistent().set(&key, order);
    env.storage()
        .persistent()
        .extend_ttl(&key, BUMP_THRESHOLD, BUMP_TO);
}

/// Oracle quotes are USD per one unit of `fiat`. The token is a USD stablecoin, so the market
/// price in local currency per token is `10^decimals / quote`, rescaled to `PRICE_SCALE`.
fn reference_price(env: &Env, config: &Config, fiat: &Symbol) -> Option<i128> {
    let oracle = OracleClient::new(env, config.oracle.as_ref()?);
    let quote = oracle.lastprice(&Asset::Other(fiat.clone()))?;
    if quote.price <= 0 || env.ledger().timestamp() > quote.timestamp + MAX_QUOTE_AGE {
        return None;
    }
    let one = 10i128.checked_pow(oracle.decimals())?;
    one.checked_mul(PRICE_SCALE)?.checked_div(quote.price)
}

fn pay_buyer(env: &Env, order: &mut Order, by_arbitrator: bool) {
    let config = config(env);
    let buyer = order.buyer.clone().unwrap();
    let fee = order.amount * config.fee_bps as i128 / BPS;
    let net = order.amount - fee;
    let token = token::TokenClient::new(env, &config.token);
    let me = env.current_contract_address();
    token.transfer(&me, &buyer, &net);
    if fee > 0 {
        token.transfer(&me, &config.admin, &fee);
    }
    order.status = Status::Released;
    save(env, order);
    OrderReleased {
        id: order.id,
        buyer,
        amount: net,
        fee,
        by_arbitrator,
    }
    .publish(env);
}

fn refund_seller(env: &Env, order: &mut Order, by_arbitrator: bool) {
    let config = config(env);
    token::TokenClient::new(env, &config.token).transfer(
        &env.current_contract_address(),
        &order.seller,
        &order.amount,
    );
    order.status = Status::Cancelled;
    save(env, order);
    OrderCancelled {
        id: order.id,
        refunded: order.amount,
        by_arbitrator,
    }
    .publish(env);
}

fn reopen(env: &Env, order: &mut Order) {
    order.buyer = None;
    order.deadline = 0;
    order.status = Status::Open;
    save(env, order);
    OrderReopened { id: order.id }.publish(env);
}

#[cfg(test)]
mod test;
