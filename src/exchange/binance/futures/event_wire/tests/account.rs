//! A wallet and a position as an event says they moved, and a setting
//! that changed.

use super::*;

#[test]
fn a_wallet_and_a_position_are_updates_and_a_position_of_nothing_is_one_too() {
    let event = json!({
        "e": "ACCOUNT_UPDATE", "E": 1_800_000_020_130_i64, "T": 1_800_000_020_118_i64,
        "a": {
            "m": "ORDER",
            "B": [{ "a": "USDT", "wb": "14999.48703630", "cw": "14999.48703630", "bc": "0" }],
            "P": [
                { "s": "SOLUSDT", "pa": "-4.38", "ep": "234.2300", "bep": "234.1", "cr": "0",
                  "up": "-0.21900000", "mt": "isolated", "iw": "205.18", "ps": "BOTH" },
                { "s": "BTCUSDT", "pa": "0", "ep": "0.00000", "bep": "0", "cr": "200",
                  "up": "0", "mt": "cross", "iw": "0.00000000", "ps": "BOTH" }
            ]
        }
    });
    let events = events(&event);
    let [
        PrivateEventKind::Wallet(wallet),
        PrivateEventKind::Position(short),
        PrivateEventKind::Position(flat),
    ] = events.as_slice()
    else {
        panic!("a wallet and two positions: {:?}", kinds(&events));
    };
    assert_eq!(wallet.balance.to_string(), "14999.48703630 USDT");
    assert_eq!(wallet.available, None, "the event does not say");
    assert_eq!(wallet.change.as_ref().expect("bc").to_string(), "0 USDT");
    assert_eq!(wallet.cause, WalletCause::Trade);
    assert_eq!(short.side, Some(PositionSide::Short));
    assert_eq!(short.size.expect("a size").to_string(), "4.38");
    assert_eq!(short.entry_price.expect("a price").to_string(), "234.2300");
    assert_eq!(
        short.unrealized_pnl.as_ref().expect("pnl").to_string(),
        "-0.21900000 USDT"
    );
    // Stated with nothing held: an update all the same, with no side and no
    // price, and never the evidence that the position is flat.
    assert_eq!(flat.side, None);
    assert!(flat.size.expect("a size").is_zero());
    assert_eq!(flat.entry_price, None);
}

#[test]
fn funding_names_its_instrument_and_any_other_reason_keeps_binances_word() {
    let funding = |extra: Value| {
        let mut event = json!({
            "e": "ACCOUNT_UPDATE", "E": 1_800_028_800_050_i64, "T": 1_800_028_800_000_i64,
            "a": {
                "m": "FUNDING_FEE",
                "B": [{ "a": "USDT", "wb": "14999.38", "cw": "14999.38", "bc": "-0.10259274" }]
            }
        });
        for (key, value) in extra.as_object().expect("fields") {
            event["a"][key] = value.clone();
        }
        event
    };
    // Crossed: the wallet alone, and since 2026-08-07 the symbol.
    let events = events(&funding(json!({ "S": "SOLUSDT" })));
    let [PrivateEventKind::Wallet(wallet)] = events.as_slice() else {
        panic!("a wallet: {:?}", kinds(&events));
    };
    let sol = instrument(ExchangeId::BinanceLinear, "SOLUSDT", "USDT");
    assert_eq!(wallet.cause, WalletCause::Funding(Some(sol)));
    assert_eq!(
        wallet.change.as_ref().expect("bc").to_string(),
        "-0.10259274 USDT"
    );
    let unnamed = events_of(&funding(json!({})));
    assert_eq!(unnamed, vec![WalletCause::Funding(None)]);

    let mut transfer = funding(json!({}));
    transfer["a"]["m"] = json!("MARGIN_TRANSFER");
    assert_eq!(
        events_of(&transfer),
        vec![WalletCause::Other("MARGIN_TRANSFER".to_string())]
    );
}

fn events_of(frame: &Value) -> Vec<WalletCause> {
    events(frame)
        .into_iter()
        .filter_map(|event| match event {
            PrivateEventKind::Wallet(wallet) => Some(wallet.cause),
            _ => None,
        })
        .collect()
}

#[test]
fn a_changed_margin_type_a_leverage_and_the_multi_assets_mode_are_settings() {
    let margin = json!({
        "e": "ACCOUNT_UPDATE", "E": 5, "T": 4,
        "a": { "m": "MARGIN_TYPE_CHANGE", "B": [], "P": [
            { "s": "SOLUSDT", "pa": "0", "ep": "0", "up": "0", "mt": "cross", "ps": "BOTH" }
        ] }
    });
    let events = events(&margin);
    let [
        PrivateEventKind::Config(setting),
        PrivateEventKind::Position(_),
    ] = events.as_slice()
    else {
        panic!("a setting, then the position: {:?}", kinds(&events));
    };
    assert_eq!(setting.margin_mode, Some(MarginMode::Cross));
    assert_eq!(setting.leverage, None);

    let leverage = json!({
        "e": "ACCOUNT_CONFIG_UPDATE", "E": 1_611_646_737_479_i64, "T": 1_611_646_737_476_i64,
        "ac": { "s": "BTCUSDT", "l": 25 }
    });
    let events = self::events(&leverage);
    let [PrivateEventKind::Config(setting)] = events.as_slice() else {
        panic!("a setting: {:?}", kinds(&events));
    };
    let named = setting.instrument.as_ref().expect("its instrument");
    assert_eq!(named.symbol.as_str(), "BTCUSDT");
    assert_eq!(setting.leverage.expect("a leverage").to_string(), "25");
    assert_eq!(setting.multi_asset_margin, None);

    let mode = json!({ "e": "ACCOUNT_CONFIG_UPDATE", "E": 6, "T": 5, "ai": { "j": true } });
    let events = self::events(&mode);
    let [PrivateEventKind::Config(setting)] = events.as_slice() else {
        panic!("a setting: {:?}", kinds(&events));
    };
    assert_eq!(setting.instrument, None, "the account's, of no instrument");
    assert_eq!(setting.multi_asset_margin, Some(true));
    // A leverage is a whole number, never one with a fraction.
    let mut float = leverage;
    float["ac"]["l"] = json!(2.5);
    assert!(read(&float.to_string(), &LINEAR, &listing(), None).is_err());
}
