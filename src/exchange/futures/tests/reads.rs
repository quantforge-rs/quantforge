//! What a gateway reads of a line without credentials, and what a profile's
//! route reads of its own account, each on its own line and dated by the
//! gateway's clock. The venue is the one the tests above this file name.

use std::sync::Arc;

use serde_json::json;

use super::{API_KEY, LINES, StandIn, credentials, demo_at, issued, on_demo};
use crate::exchange::Lane;
use crate::model::futures::{AccountKind, PoolScope};
use crate::model::{Category, Environment, TimestampMs};
use crate::ports::Clock;

/// A clock that stands still.
struct Standing(TimestampMs);

impl Clock for Standing {
    fn now_ms(&self) -> TimestampMs {
        self.0
    }
}

/// One perpetual as either line lists one: BTC against USD, margined in BTC.
fn listing() -> serde_json::Value {
    json!({ "symbols": [{
        "symbol": "BTCUSD_PERP", "contractType": "PERPETUAL", "deliveryDate": 4_133_404_800_000_i64,
        "status": "TRADING", "contractStatus": "TRADING", "baseAsset": "BTC", "quoteAsset": "USD",
        "marginAsset": "BTC", "contractSize": 100,
        "filters": [
            { "filterType": "PRICE_FILTER", "tickSize": "0.1" },
            { "filterType": "LOT_SIZE", "stepSize": "1", "minQty": "1" },
            { "filterType": "MARKET_LOT_SIZE", "stepSize": "1", "minQty": "1", "maxQty": "60000" }
        ]
    }] })
}

// Instruments and prices are public: no key is needed for them, and none is
// sent with them.
#[tokio::test]
async fn a_gateway_reads_a_lines_instruments_without_credentials_and_by_its_own_clock() {
    let stand_in = StandIn::answering(|_| (200, Vec::new(), listing())).await;
    let gateway = demo_at(&stand_in).timed_by(Arc::new(Standing(1_234)));
    for (category, line) in LINES {
        let connector = gateway
            .instruments(category, Lane::Monitoring)
            .expect("a connector");
        assert_eq!(connector.exchange_id(), line);
        assert_eq!(connector.environment(), Environment::Demo);
        let listed = connector.instruments().await.expect("the instruments");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id().exchange, line);
        assert_eq!(listed[0].spec().observed_at_ms, 1_234);
    }
    assert_eq!(
        stand_in.paths(),
        ["GET /fapi/v1/exchangeInfo", "GET /dapi/v1/exchangeInfo"]
    );
    for request in stand_in.taken() {
        assert!(request.api_key.is_empty() && request.query.is_empty());
    }
    let error = gateway
        .instruments(Category::Spot, Lane::Ordinary)
        .map(|_| ())
        .expect_err("no spot line");
    assert_eq!(
        error.to_string(),
        format!(
            "invalid request: {} spot is not a futures line",
            gateway.venue()
        )
    );
}

#[tokio::test]
async fn a_route_reads_its_own_account_on_its_own_line_and_carries_every_port_of_it() {
    // What each line reads of its account, and whether it has a mode that
    // pools its collateral.
    let reads = [
        (
            Some(false),
            vec!["GET /fapi/v3/balance", "GET /fapi/v1/accountConfig"],
        ),
        (None, vec!["GET /dapi/v1/balance"]),
    ];
    for ((category, line), (pooled, asked)) in LINES.into_iter().zip(reads) {
        let stand_in = StandIn::answering(|request| {
            let body = match request.path.as_str() {
                path if path.ends_with("/time") => json!({ "serverTime": 1_800_000_020_000_i64 }),
                path if path.ends_with("/balance") => json!([{
                    "accountAlias": "SgsR", "asset": "BTC", "balance": "0.50000000",
                    "availableBalance": "0.25000000"
                }]),
                "/fapi/v1/accountConfig" => {
                    json!({ "dualSidePosition": false, "multiAssetsMargin": false })
                }
                _ => {
                    return (
                        404,
                        Vec::new(),
                        json!({ "code": -5000, "msg": "no such path" }),
                    );
                }
            };
            (200, Vec::new(), body)
        })
        .await;
        let gateway = demo_at(&stand_in).timed_by(Arc::new(Standing(77)));
        let profile = on_demo(issued("SgsR"), category);
        let route = gateway
            .open(&profile, credentials(API_KEY))
            .await
            .expect("a route");
        let opened = stand_in.taken().len();
        let lane = Lane::Ordinary;
        assert_eq!(route.instruments(lane).exchange_id(), line);
        assert_eq!(route.leverage(lane).exchange_id(), line);
        let connector = route.account(lane);
        assert_eq!(connector.exchange_id(), line);
        let account = connector.account().await.expect("the account");
        assert_eq!(&account.account, profile.account_ref());
        // The demo has no way to say an account's kind, and no other kind.
        assert_eq!(account.kind, AccountKind::Standard);
        assert_eq!(account.multi_asset_margin, pooled);
        assert_eq!(account.observed_at_ms, 77);
        assert_eq!(account.pools.len(), 1);
        assert!(
            matches!(&account.pools[0].scope, PoolScope::Asset(asset) if asset.as_str() == "BTC")
        );
        assert_eq!(account.pools[0].available.to_string(), "0.25000000 BTC");
        assert_eq!(stand_in.paths()[opened..], asked, "{category}");
    }
}

// A history is read by the thousand pages, so no caller chooses the lane a
// line's candles go in: it is the monitoring one, which stops soonest. Two
// readers of one gateway that look a contract up within a second are
// answered by one read of its listing, as monitors are and no other lane is.
#[tokio::test]
async fn a_lines_candles_are_read_in_the_monitoring_lane_which_no_caller_chooses() {
    let stand_in = StandIn::answering(|_| (200, Vec::new(), listing())).await;
    let gateway = demo_at(&stand_in);
    let perpetual = crate::model::Symbol::new("BTCUSD_PERP").expect("a symbol");
    for (category, _) in LINES {
        for _ in 0..2 {
            let candles = gateway.market_data(category).expect("the line's candles");
            // The coin-margined contract is the inverse line's alone: the
            // linear line reads its listing as well, and refuses it.
            let listed = candles.instrument(&perpetual).await.is_ok();
            assert_eq!(listed, category == Category::Inverse, "{category}");
        }
    }
    assert_eq!(
        stand_in.paths(),
        ["GET /fapi/v1/exchangeInfo", "GET /dapi/v1/exchangeInfo"]
    );
    // An ordinary reader of the same listing asks the venue itself.
    let ordinary = gateway
        .instruments(Category::Linear, Lane::Ordinary)
        .expect("a connector");
    ordinary.instruments().await.expect("the instruments");
    assert_eq!(stand_in.paths().len(), 3);
}

// A stream's URL is what a log shows of a connection.
#[tokio::test]
async fn a_stand_ins_stream_endpoints_leave_a_user_name_and_a_password_behind() {
    let gateway = demo_at(&StandIn::of(&[]).await);
    let named = url::Url::parse("http://someone:hidden@127.0.0.1:8080/").expect("a url");
    for (category, _) in LINES {
        let documented = gateway.endpoints(category).expect("the endpoints");
        let played = documented.played_by(&named);
        for stream in [
            &played.public_stream,
            &played.market_stream,
            &played.private_stream,
            &played.order_api,
        ] {
            assert_eq!(stream.scheme(), "ws");
            assert_eq!(
                (stream.username(), stream.password()),
                ("", None),
                "{stream}"
            );
            assert_eq!(stream.host_str(), Some("127.0.0.1"));
        }
    }
}
