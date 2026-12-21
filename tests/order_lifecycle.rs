//! An order's lifecycle against the cases its independent model writes
//! (`spikes/storage-contract/order_lifecycle_cases.py`): every step of
//! every case leaves the row the model left, decimal text and key
//! included, or none, or is refused as the model refused it; and every
//! resumption finds the order the model found. The parity matrix's
//! `spot_order` machine is held to the code in `tests/parity/contract.rs`.

use std::str::FromStr;

use quantforge::model::{KeyFingerprint, OrderReport};
use quantforge::{
    Environment, ExchangeError, ExchangeErrorKind, ExchangeId, ModelError, OrderLifecycle,
    OrderRejection, OrderStatus, OrderSubject, OrderTransition, Side, Symbol, TransitionSource,
    VenueAccountId, VenueOrderId,
};
use rust_decimal::Decimal;
use serde_json::Value;

fn fixture() -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/order_lifecycle_cases.json");
    let text = std::fs::read_to_string(path).expect("the fixture");
    serde_json::from_str(&text).expect("fixture json")
}

fn text(value: &Value) -> Option<&str> {
    value.as_str()
}

fn decimal(value: &Value) -> Option<Decimal> {
    value
        .as_str()
        .map(|text| Decimal::from_str(text).expect("a decimal"))
}

fn subject(value: &Value) -> OrderSubject {
    let account = match &value["account"] {
        Value::Null => None,
        account => {
            let id = account["id"].as_str().expect("account id");
            Some(match account["kind"].as_str().expect("account kind") {
                "venue" => VenueAccountId::issued(id).expect("venue account"),
                _ => VenueAccountId::KeyFingerprint(KeyFingerprint::new(id).expect("fingerprint")),
            })
        }
    };
    OrderSubject {
        exchange: ExchangeId::from_str(value["exchange"].as_str().expect("exchange"))
            .expect("exchange id"),
        environment: text(&value["environment"]).map(|name| {
            Environment::ALL
                .into_iter()
                .find(|environment| environment.as_str() == name)
                .expect("environment")
        }),
        account,
        run_id: text(&value["run_id"]).map(str::to_string),
        symbol: Symbol::new(value["symbol"].as_str().expect("symbol")).expect("symbol"),
        side: Side::from_str(value["side"].as_str().expect("side")).expect("side"),
        order_type: value["order_type"]
            .as_str()
            .expect("order type")
            .to_string(),
        client_order_id: value["client_order_id"]
            .as_str()
            .expect("client order id")
            .to_string(),
    }
}

fn status(value: &Value) -> OrderStatus {
    OrderStatus::from_str(value.as_str().expect("status")).expect("a state")
}

fn rejection(value: &Value) -> Option<OrderRejection> {
    (!value.is_null()).then(|| OrderRejection {
        kind: value["kind"].as_str().expect("kind").to_string(),
        code: value["code"].as_i64(),
        reason: value["reason"].as_str().expect("reason").to_string(),
    })
}

fn report(value: &Value) -> OrderReport {
    OrderReport {
        status: OrderStatus::from_exchange(value["status"].as_str().expect("status")),
        venue_order_id: text(&value["venue_order_id"])
            .map(|id| VenueOrderId::new(id).expect("venue order id")),
        executed_qty: decimal(&value["executed_qty"]),
        cumulative_quote_qty: decimal(&value["cumulative_quote_qty"]),
        venue_time_ms: value["venue_time_ms"].as_i64(),
    }
}

/// A row as the model writes it.
fn row(value: &Value) -> OrderTransition {
    OrderTransition {
        subject: subject(&value["subject"]),
        venue_order_id: text(&value["venue_order_id"])
            .map(|id| VenueOrderId::new(id).expect("venue order id")),
        from: (!value["from"].is_null()).then(|| status(&value["from"])),
        to: status(&value["to"]),
        executed_qty: decimal(&value["executed_qty"]).expect("executed"),
        cumulative_quote_qty: decimal(&value["cumulative_quote_qty"]),
        average_price: decimal(&value["average_price"]),
        rejection: rejection(&value["rejection"]),
        source: TransitionSource::from_str(value["source"].as_str().expect("source"))
            .expect("source"),
        venue_time_ms: value["venue_time_ms"].as_i64(),
        recorded_at_ms: value["recorded_at_ms"].as_i64().expect("recorded at"),
    }
}

/// The decimals of a row as text, which `==` on decimals does not compare.
fn exact(row: &OrderTransition) -> [Option<String>; 3] {
    [
        Some(row.executed_qty.to_string()),
        row.cumulative_quote_qty.map(|quote| quote.to_string()),
        row.average_price.map(|price| price.to_string()),
    ]
}

fn assert_same(case: &str, step: usize, made: &OrderTransition, expected: &Value) {
    let want = row(expected);
    assert_eq!(made, &want, "{case}: step {step}");
    assert_eq!(
        exact(made),
        exact(&want),
        "{case}: step {step}: decimal text"
    );
    assert_eq!(
        made.key(),
        expected["key"].as_str().expect("key"),
        "{case}: step {step}: key"
    );
}

#[test]
fn every_case_leaves_the_rows_its_model_left_decimal_text_and_keys_included() {
    let fixture = fixture();
    assert_eq!(
        fixture["generated_by"],
        "spikes/storage-contract/order_lifecycle_cases.py"
    );
    assert_eq!(
        fixture["average_price_places"].as_u64(),
        Some(u64::from(quantforge::model::AVERAGE_PRICE_PLACES))
    );
    let cases = fixture["cases"].as_array().expect("cases");
    assert!(cases.len() >= 10, "the fixture holds its cases");
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let subject = subject(&case["subject"]);
        let mut lifecycle: Option<OrderLifecycle> = None;
        let mut rows = Vec::new();
        for (index, step) in case["steps"].as_array().expect("steps").iter().enumerate() {
            let at = step["recorded_at_ms"].as_i64().unwrap_or_default();
            let made: Result<Option<OrderTransition>, ModelError> =
                match step["do"].as_str().expect("do") {
                    "request" => {
                        let (started, row) = OrderLifecycle::requested(subject.clone(), at);
                        lifecycle = Some(started);
                        Ok(Some(row))
                    }
                    "sighted" => {
                        lifecycle = Some(OrderLifecycle::sighted(subject.clone()));
                        continue;
                    }
                    "report" => {
                        let source =
                            TransitionSource::from_str(step["source"].as_str().expect("source"))
                                .expect("source");
                        lifecycle.as_mut().expect("an order").apply(
                            &report(&step["report"]),
                            source,
                            at,
                        )
                    }
                    "rejection" => lifecycle
                        .as_mut()
                        .expect("an order")
                        .rejected(rejection(&step["rejection"]).expect("a rejection"), at),
                    other => panic!("{name}: unknown step {other}"),
                };
            match (&step["refused"], made) {
                (Value::String(reason), Err(error)) => {
                    let said = error.to_string();
                    assert!(
                        said.contains(reason.as_str()),
                        "{name}: step {index} refused as {said:?}, not for {reason:?}"
                    );
                    assert!(said.contains(&subject.client_order_id), "{said}");
                }
                (Value::String(reason), Ok(made)) => {
                    panic!("{name}: step {index} gave {made:?}; it is refused for {reason:?}")
                }
                (_, Err(error)) => panic!("{name}: step {index} refused: {error}"),
                (_, Ok(None)) => assert!(step["row"].is_null(), "{name}: step {index} left none"),
                (_, Ok(Some(made))) => {
                    assert_same(name, index, &made, &step["row"]);
                    rows.push(made);
                }
            }
        }
        let expected = case["rows"].as_array().expect("rows");
        assert_eq!(rows.len(), expected.len(), "{name}: rows");
        let lifecycle = lifecycle.expect("an order");
        let last = &case["final"];
        assert_eq!(
            lifecycle.status().map(OrderStatus::as_str),
            text(&last["status"]),
            "{name}: final state"
        );
        assert_eq!(
            lifecycle.executed_qty().map(|qty| qty.to_string()),
            text(&last["executed_qty"]).map(str::to_string),
            "{name}: executed"
        );
        assert_eq!(
            lifecycle.venue_order_id().map(VenueOrderId::as_str),
            text(&last["venue_order_id"]),
            "{name}: venue order id"
        );
    }
}

#[test]
fn every_resumption_finds_the_order_its_model_found() {
    let fixture = fixture();
    for case in fixture["resumptions"].as_array().expect("resumptions") {
        let name = case["name"].as_str().expect("name");
        let rows: Vec<OrderTransition> = case["rows"]
            .as_array()
            .expect("rows")
            .iter()
            .map(row)
            .collect();
        let venue_order_id =
            VenueOrderId::new(case["venue_order_id"].as_str().expect("id")).expect("id");
        let found = OrderLifecycle::resumed(&rows, Some(&venue_order_id));
        let expected = &case["resumed"];
        let Some((lifecycle, held)) = found else {
            assert!(expected.is_null(), "{name}: found nothing");
            continue;
        };
        assert!(!expected.is_null(), "{name}: found an order");
        assert_eq!(
            lifecycle.status().map(OrderStatus::as_str),
            text(&expected["status"]),
            "{name}"
        );
        assert_eq!(
            lifecycle.executed_qty().map(|qty| qty.to_string()),
            text(&expected["executed_qty"]).map(str::to_string),
            "{name}"
        );
        assert_eq!(
            lifecycle.venue_order_id().map(VenueOrderId::as_str),
            text(&expected["venue_order_id"]),
            "{name}"
        );
        let indices: Vec<usize> = expected["rows"]
            .as_array()
            .expect("indices")
            .iter()
            .map(|index| index.as_u64().expect("index") as usize)
            .collect();
        let wanted: Vec<&OrderTransition> = indices.iter().map(|&index| &rows[index]).collect();
        assert_eq!(held.iter().collect::<Vec<_>>(), wanted, "{name}");
    }
}

#[test]
fn a_rejection_prints_its_kind_its_code_and_the_exchanges_reason_verbatim() {
    let with_code = OrderRejection {
        kind: "insufficient_balance".to_string(),
        code: Some(-2010),
        reason: "Account has insufficient balance for requested action.".to_string(),
    };
    assert_eq!(
        with_code.to_string(),
        "insufficient_balance (code -2010): Account has insufficient balance for requested \
         action."
    );
    let without = OrderRejection {
        kind: "invalid_request".to_string(),
        code: None,
        reason: "no such order type".to_string(),
    };
    assert_eq!(without.to_string(), "invalid_request: no such order type");
}

#[test]
fn an_order_state_parses_from_its_column_form_alone() {
    for status in OrderStatus::ALL {
        assert_eq!(
            OrderStatus::from_str(status.as_str()).expect("a state"),
            status
        );
    }
    for refused in ["UNKNOWN", "new", " NEW", "EXPIRED_IN_MATCH"] {
        let error = OrderStatus::from_str(refused).expect_err("refused");
        assert!(error.to_string().contains("invalid order state"), "{error}");
    }
    for source in TransitionSource::ALL {
        assert_eq!(
            TransitionSource::from_str(source.as_str()).expect("a source"),
            source
        );
    }
}

#[test]
fn a_status_no_mapping_knows_is_refused_naming_the_order() {
    let subject = OrderSubject {
        exchange: ExchangeId::BinanceSpot,
        environment: Some(Environment::Testnet),
        account: None,
        run_id: None,
        symbol: Symbol::new("BTCUSDT").expect("symbol"),
        side: Side::Buy,
        order_type: "LIMIT".to_string(),
        client_order_id: "qf-place-x-1".to_string(),
    };
    let (mut lifecycle, _) = OrderLifecycle::requested(subject, 1);
    let error = lifecycle
        .apply(
            &OrderReport {
                status: OrderStatus::from_exchange("PENDING_CANCEL"),
                venue_order_id: None,
                executed_qty: Some(Decimal::ZERO),
                cumulative_quote_qty: None,
                venue_time_ms: None,
            },
            TransitionSource::Query,
            2,
        )
        .expect_err("refused");
    assert_eq!(
        error.to_string(),
        "order qf-place-x-1 cannot take the exchange's report: the exchange reported a status \
         that is none of an order's states"
    );
    assert_eq!(lifecycle.status(), Some(OrderStatus::PendingNew));
}

// An exchange's answer that refused an order is its rejection, in the
// error vocabulary, with the exchange's code and its reason word for word.
// An error after which the order may have been placed is none: the order
// stays `PENDING_NEW` until a lookup finds what became of it.
#[test]
fn an_exchange_error_is_an_orders_rejection_only_where_nothing_was_placed() {
    let refusals = [
        (
            ExchangeErrorKind::InsufficientBalance,
            Some(-2010),
            "Account has insufficient balance for requested action.",
        ),
        (
            ExchangeErrorKind::RuleViolation,
            Some(-1013),
            "Filter failure: NOTIONAL",
        ),
        (
            ExchangeErrorKind::Unauthorized,
            Some(-1022),
            "Signature for this request is not valid.",
        ),
        (ExchangeErrorKind::RateLimited, None, "Too many requests"),
        (
            ExchangeErrorKind::Rejected,
            Some(-2010),
            "Order would immediately match and take.",
        ),
    ];
    for (kind, code, reason) in refusals {
        assert_eq!(
            ExchangeError::api(kind, code, reason).order_rejection(),
            Some(OrderRejection {
                kind: kind.as_str().to_string(),
                code,
                reason: reason.to_string(),
            }),
            "{kind}"
        );
    }
    assert_eq!(
        ExchangeError::InvalidRequest {
            message: "quantity must be positive".to_string(),
        }
        .order_rejection(),
        Some(OrderRejection {
            kind: "invalid_request".to_string(),
            code: None,
            reason: "quantity must be positive".to_string(),
        })
    );
    assert_eq!(
        ExchangeError::MissingCredentials.order_rejection(),
        Some(OrderRejection {
            kind: "missing_credentials".to_string(),
            code: None,
            reason: "missing credentials".to_string(),
        })
    );
    for unknown in [
        ExchangeError::api(
            ExchangeErrorKind::OutcomeUnknown,
            None,
            "the request timed out",
        ),
        ExchangeError::api(ExchangeErrorKind::Other, Some(-1), "unclassified"),
        ExchangeError::InvalidResponse {
            message: "not json".to_string(),
        },
        ExchangeError::transport(std::io::Error::other("connection reset")),
    ] {
        assert_eq!(unknown.order_rejection(), None, "{unknown}");
    }
}
