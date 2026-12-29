//! A line played on this machine, for these tests and for those of the
//! modules beside the client; and what only the client can show of itself:
//! that it trades for the account it is confirmed for, refuses balances
//! that name another, and answers for its own instruments alone.

use super::*;
use crate::exchange::binance::futures::endpoints::endpoints;
use crate::exchange::futures::tests::{API_KEY, StandIn, credentials};

/// A line of the demo system, played at `url` with every path it has.
pub(crate) fn played(line: &'static Line, url: &url::Url) -> BinanceFuturesClient {
    let documented = endpoints(Environment::Demo).expect("the endpoints");
    let documented = match line.exchange.category() {
        Category::Inverse => documented.inverse,
        Category::Spot | Category::Linear => documented.linear,
    };
    BinanceFuturesClient {
        line,
        environment: Environment::Demo,
        endpoints: documented.played_by(url),
        lane: Lane::default(),
        transport: Transport::new(&line.product, url.clone()),
        wallet: None,
        clock: Arc::new(SystemClock),
        confirmed: None,
    }
}

/// The same, signed with the tests' key and trading for `account`.
pub(crate) fn trading(line: &'static Line, url: &url::Url, account: &str) -> BinanceFuturesClient {
    let account = VenueAccountId::issued(account).expect("an account");
    let signed = played(line, url).signed_by(credentials(API_KEY));
    signed.trading_for(&account)
}

fn demo_line(stand_in: &StandIn) -> BinanceFuturesClient {
    played(&LINEAR, &stand_in.url)
}

// No connector sends an order yet, so only from here can it be seen
// whether the line behind a profile's route may.
#[tokio::test]
async fn a_line_trades_for_the_account_it_is_confirmed_for_and_not_with_other_credentials() {
    let stand_in = StandIn::of(&[(API_KEY, "SgsR")]).await;
    let line = demo_line(&stand_in);
    let account = VenueAccountId::issued("SgsR").expect("an account");
    let signed = line.signed_by(credentials(API_KEY));
    let trading = signed.trading_for(&account);
    let order = async |line: &BinanceFuturesClient| {
        let order = Request::signed(Effect::Order, "fapi/v1/order", Vec::new());
        line.transport.send(order).await
    };
    order(&trading).await.expect("an order");
    for unproved in [signed, trading.signed_by(credentials("other-key"))] {
        order(&unproved).await.expect_err("an unproved account");
    }
    assert_eq!(
        stand_in.paths(),
        ["GET /fapi/v1/time", "POST /fapi/v1/order"]
    );
}

// A route's reads name the account again each time, so a key that has
// come to open another account is found out before anything is decided
// on its balances.
#[tokio::test]
async fn a_confirmed_line_refuses_balances_that_name_another_account() {
    let stand_in = StandIn::of(&[(API_KEY, "FzFz")]).await;
    let line = demo_line(&stand_in).signed_by(credentials(API_KEY));
    let other = VenueAccountId::issued("SgsR").expect("an account");
    let error = line
        .trading_for(&other)
        .account_ref()
        .await
        .expect_err("another account");
    assert_eq!(error.kind(), ExchangeErrorKind::Unauthorized);
    assert!(
        error.to_string().contains(
            "the credentials now open account FzFz, and this route was opened for account \
             SgsR: open the profile's route again"
        ),
        "{error}"
    );
    let same = VenueAccountId::issued("FzFz").expect("an account");
    line.trading_for(&same)
        .account_ref()
        .await
        .expect("its own");
}

#[test]
fn a_line_answers_for_its_own_instruments_alone() {
    use crate::model::{Asset, Symbol};
    let line = played(
        &LINEAR,
        &url::Url::parse("http://127.0.0.1:9/").expect("a url"),
    );
    let instrument = |exchange| {
        let symbol = Symbol::new("BTCUSD_PERP").expect("symbol");
        InstrumentId::new(exchange, symbol, Asset::new("BTC").expect("asset"))
    };
    let own = instrument(ExchangeId::BinanceLinear);
    assert_eq!(line.symbol_of(&own).expect("its own"), "BTCUSD_PERP");
    let error = line
        .symbol_of(&instrument(ExchangeId::BinanceInverse))
        .expect_err("another line's");
    assert_eq!(
        error.to_string(),
        "invalid request: binance_inverse BTCUSD_PERP is no instrument of binance's usd-m \
         futures"
    );
}
