#![cfg(test)]
extern crate std;

use super::*;
use soroban_sdk::{
    contract, contractimpl, symbol_short,
    testutils::{Address as _, Ledger},
    token::{StellarAssetClient, TokenClient},
    Address, BytesN, Env, String, Symbol,
};

// A stand-in for the Reflector fiat oracle: USD per unit of fiat, 14 decimals.
#[contract]
pub struct MockOracle;

#[contractimpl]
impl MockOracle {
    pub fn set(env: Env, fiat: Symbol, price: i128, timestamp: u64) {
        env.storage().instance().set(&fiat, &PriceData { price, timestamp });
    }
    pub fn decimals(_env: Env) -> u32 {
        14
    }
    pub fn lastprice(env: Env, asset: Asset) -> Option<PriceData> {
        match asset {
            Asset::Other(fiat) => env.storage().instance().get(&fiat),
            Asset::Stellar(_) => None,
        }
    }
}

const NOW: u64 = 1_800_000_000;
const WINDOW: u64 = 1_800;
const USDC: i128 = 10_000_000; // 1 token, 7 decimals

struct Setup {
    env: Env,
    escrow: P2pEscrowClient<'static>,
    token: TokenClient<'static>,
    oracle: MockOracleClient<'static>,
    admin: Address,
    seller: Address,
    buyer: Address,
}

fn setup(fee_bps: u32) -> Setup {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(NOW);

    let admin = Address::generate(&env);
    let arbitrator = Address::generate(&env);
    let seller = Address::generate(&env);
    let buyer = Address::generate(&env);

    let issuer = Address::generate(&env);
    let token_addr = env.register_stellar_asset_contract_v2(issuer).address();
    StellarAssetClient::new(&env, &token_addr).mint(&seller, &(1_000 * USDC));

    let oracle_addr = env.register(MockOracle, ());
    let oracle = MockOracleClient::new(&env, &oracle_addr);
    // 1 COP = 0.00025 USD  ->  4,000 COP per USD
    oracle.set(&symbol_short!("COP"), &25_000_000_000, &NOW);

    let escrow_addr = env.register(
        P2pEscrow,
        (
            admin.clone(),
            token_addr.clone(),
            arbitrator,
            Some(oracle_addr),
            1_500u32,
            WINDOW,
            fee_bps,
        ),
    );
    Setup {
        escrow: P2pEscrowClient::new(&env, &escrow_addr),
        token: TokenClient::new(&env, &token_addr),
        oracle,
        admin,
        seller,
        buyer,
        env,
    }
}

fn cop() -> Symbol {
    symbol_short!("COP")
}

fn method(env: &Env) -> String {
    String::from_str(env, "Nequi")
}

fn proof(env: &Env) -> BytesN<32> {
    BytesN::from_array(env, &[7u8; 32])
}

fn open_order(s: &Setup, amount: i128) -> u64 {
    s.escrow
        .create_order(&s.seller, &amount, &cop(), &(4_100 * PRICE_SCALE), &method(&s.env))
}

#[test]
fn happy_path_moves_tokens_to_buyer_minus_fee() {
    let s = setup(50); // 0.5 %
    let id = open_order(&s, 100 * USDC);
    assert_eq!(s.token.balance(&s.escrow.address), 100 * USDC);
    assert_eq!(s.token.balance(&s.seller), 900 * USDC);

    s.escrow.take_order(&s.buyer, &id);
    s.escrow.mark_paid(&s.buyer, &id, &proof(&s.env));
    s.escrow.release(&s.seller, &id);

    assert_eq!(s.token.balance(&s.buyer), 995_000_000);
    assert_eq!(s.token.balance(&s.admin), 5_000_000);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    let order = s.escrow.get_order(&id);
    assert_eq!(order.status, Status::Released);
    assert_eq!(order.payment_proof, Some(proof(&s.env)));
    assert_eq!(order.ref_price, Some(4_000 * PRICE_SCALE));
    assert_eq!(s.escrow.order_count(), 1);
}

#[test]
fn market_price_comes_from_the_oracle() {
    let s = setup(0);
    assert_eq!(s.escrow.market_price(&cop()), Some(4_000 * PRICE_SCALE));
    assert_eq!(s.escrow.market_price(&symbol_short!("VES")), None);
}

#[test]
fn price_far_from_market_is_rejected() {
    let s = setup(0);
    // 6,000 COP per token is 50 % above the 4,000 market rate; the band is 15 %.
    let res = s.escrow.try_create_order(
        &s.seller,
        &(10 * USDC),
        &cop(),
        &(6_000 * PRICE_SCALE),
        &method(&s.env),
    );
    assert_eq!(res, Err(Ok(Error::PriceOutOfBand)));
    assert_eq!(s.token.balance(&s.seller), 1_000 * USDC);
}

#[test]
fn stale_or_missing_quote_skips_the_band_check() {
    let s = setup(0);
    // No VES quote: any price is accepted and no reference is stored.
    let id = s.escrow.create_order(
        &s.seller,
        &USDC,
        &symbol_short!("VES"),
        &(9_999 * PRICE_SCALE),
        &method(&s.env),
    );
    assert_eq!(s.escrow.get_order(&id).ref_price, None);

    // A two-hour-old COP quote is ignored too.
    s.oracle.set(&cop(), &25_000_000_000, &(NOW - 7_200));
    let id = s.escrow.create_order(
        &s.seller,
        &USDC,
        &cop(),
        &(9_999 * PRICE_SCALE),
        &method(&s.env),
    );
    assert_eq!(s.escrow.get_order(&id).ref_price, None);
}

#[test]
fn seller_cannot_buy_own_order() {
    let s = setup(0);
    let id = open_order(&s, USDC);
    assert_eq!(
        s.escrow.try_take_order(&s.seller, &id),
        Err(Ok(Error::SelfTrade))
    );
}

#[test]
fn only_the_buyer_marks_paid_and_only_in_time() {
    let s = setup(0);
    let id = open_order(&s, USDC);
    s.escrow.take_order(&s.buyer, &id);
    let stranger = Address::generate(&s.env);
    assert_eq!(
        s.escrow.try_mark_paid(&stranger, &id, &proof(&s.env)),
        Err(Ok(Error::NotBuyer))
    );
    s.env.ledger().set_timestamp(NOW + WINDOW + 1);
    assert_eq!(
        s.escrow.try_mark_paid(&s.buyer, &id, &proof(&s.env)),
        Err(Ok(Error::PaymentWindowClosed))
    );
}

#[test]
fn only_the_seller_releases() {
    let s = setup(0);
    let id = open_order(&s, USDC);
    s.escrow.take_order(&s.buyer, &id);
    s.escrow.mark_paid(&s.buyer, &id, &proof(&s.env));
    assert_eq!(
        s.escrow.try_release(&s.buyer, &id),
        Err(Ok(Error::NotSeller))
    );
}

#[test]
fn seller_cancels_open_order_and_gets_tokens_back() {
    let s = setup(0);
    let id = open_order(&s, 50 * USDC);
    s.escrow.cancel(&s.seller, &id);
    assert_eq!(s.token.balance(&s.seller), 1_000 * USDC);
    assert_eq!(s.escrow.get_order(&id).status, Status::Cancelled);
    assert_eq!(
        s.escrow.try_take_order(&s.buyer, &id),
        Err(Ok(Error::WrongStatus))
    );
}

#[test]
fn seller_cancels_only_after_payment_window_expires() {
    let s = setup(0);
    let id = open_order(&s, USDC);
    s.escrow.take_order(&s.buyer, &id);
    assert_eq!(
        s.escrow.try_cancel(&s.seller, &id),
        Err(Ok(Error::PaymentWindowOpen))
    );
    s.env.ledger().set_timestamp(NOW + WINDOW + 1);
    s.escrow.cancel(&s.seller, &id);
    assert_eq!(s.token.balance(&s.seller), 1_000 * USDC);
}

#[test]
fn seller_cannot_cancel_after_buyer_paid() {
    let s = setup(0);
    let id = open_order(&s, USDC);
    s.escrow.take_order(&s.buyer, &id);
    s.escrow.mark_paid(&s.buyer, &id, &proof(&s.env));
    s.env.ledger().set_timestamp(NOW + WINDOW + 1);
    assert_eq!(
        s.escrow.try_cancel(&s.seller, &id),
        Err(Ok(Error::WrongStatus))
    );
}

#[test]
fn buyer_abandons_and_order_reopens() {
    let s = setup(0);
    let id = open_order(&s, USDC);
    s.escrow.take_order(&s.buyer, &id);
    s.escrow.abandon(&s.buyer, &id);
    let order = s.escrow.get_order(&id);
    assert_eq!(order.status, Status::Open);
    assert_eq!(order.buyer, None);
    let other = Address::generate(&s.env);
    s.escrow.take_order(&other, &id);
}

#[test]
fn arbitrator_resolves_dispute_for_buyer() {
    let s = setup(100);
    let id = open_order(&s, 10 * USDC);
    s.escrow.take_order(&s.buyer, &id);
    s.escrow.mark_paid(&s.buyer, &id, &proof(&s.env));
    s.escrow.dispute(&s.buyer, &id);
    assert_eq!(
        s.escrow.try_release(&s.seller, &id),
        Err(Ok(Error::WrongStatus))
    );
    s.escrow.resolve(&id, &true);
    assert_eq!(s.token.balance(&s.buyer), 99_000_000);
    assert_eq!(s.escrow.get_order(&id).status, Status::Released);
}

#[test]
fn arbitrator_resolves_dispute_for_seller() {
    let s = setup(100);
    let id = open_order(&s, 10 * USDC);
    s.escrow.take_order(&s.buyer, &id);
    s.escrow.mark_paid(&s.buyer, &id, &proof(&s.env));
    s.escrow.dispute(&s.seller, &id);
    s.escrow.resolve(&id, &false);
    assert_eq!(s.token.balance(&s.seller), 1_000 * USDC);
    assert_eq!(s.token.balance(&s.buyer), 0);
}

#[test]
fn outsiders_cannot_dispute() {
    let s = setup(0);
    let id = open_order(&s, USDC);
    s.escrow.take_order(&s.buyer, &id);
    s.escrow.mark_paid(&s.buyer, &id, &proof(&s.env));
    let stranger = Address::generate(&s.env);
    assert_eq!(
        s.escrow.try_dispute(&stranger, &id),
        Err(Ok(Error::NotParty))
    );
}

#[test]
fn invalid_inputs_are_rejected() {
    let s = setup(0);
    assert_eq!(
        s.escrow
            .try_create_order(&s.seller, &0, &cop(), &PRICE_SCALE, &method(&s.env)),
        Err(Ok(Error::InvalidAmount))
    );
    assert_eq!(
        s.escrow
            .try_create_order(&s.seller, &USDC, &cop(), &0, &method(&s.env)),
        Err(Ok(Error::InvalidPrice))
    );
    assert_eq!(
        s.escrow.try_get_order(&99),
        Err(Ok(Error::OrderNotFound))
    );
}
