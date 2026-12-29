//! What Binance booked against an instrument of the account: its income
//! records, the ledger of ADR 0002 §12. Signed, and reads alone.
//!
//! - **A window is read by its times.** `GET …/income` takes a symbol, a
//!   start and an end, both included, and a limit of 1,000. It has had no
//!   `page` since 2026-10-16, on either line: what lies past one answer is
//!   reached by its times alone. No page of Binance's says which records an
//!   answer gives where a span holds more than its limit, nor in which
//!   order they come. So a window is read as a window of trades is
//!   ([`super::lookup`]): a week at a time, and a span whose answer comes
//!   full read again as two halves, until every span's answer has room
//!   left. The records come out oldest first.
//! - **A record is known by its type and its transaction ID.** Binance says
//!   a `tranId` "is unique in the same incomeType for a user", so one
//!   number can name a funding payment and a transfer. The shared contract
//!   tells an entry by its product line, its kind and its ID
//!   ([`LedgerEntry::key`]), and each kind here is one of Binance's types
//!   alone: a type the contract has no kind for keeps its own name, and is
//!   never put under another's. A record Binance lists twice is one, and
//!   two that differ under one type and ID are an answer that cannot be
//!   read.
//! - **An amount is a cash flow in its own asset.** `income` is signed:
//!   what the account was paid is positive, and what it paid, a commission
//!   or funding, negative. It is kept digit for digit in the asset the row
//!   names, which need not be the instrument's settlement asset: a
//!   commission may be taken in BNB.
//! - **USDⓈ-M writes a transaction ID as a number and COIN-M as text.**
//!   Either is read, as the text of a whole number or the text given. A
//!   trade's ID is text where a record has one, and empty where it has
//!   none.
//! - **A record names its trade, never its order.** A commission and a
//!   trade's realized PnL carry the ID of their trade, by which they are
//!   the same money as that trade's row among the account's trades: what
//!   reads both counts it once.
//!
//! Income is asked for one symbol, and every row is held to it and to its
//! span: Binance's hosts answer for both lines' symbols since the
//! integration. A record without a symbol, a transfer above all, is
//! therefore not read here: it is none of any position's.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;

use super::client::BinanceFuturesClient;
use super::lookup::Listed;
use super::wire::{self, Exact, unreadable};
use crate::ExchangeError;
use crate::model::futures::{LedgerEntry, LedgerKind, LedgerRecord, TimeWindow};
use crate::model::{InstrumentId, TimestampMs, VenueTradeId};

/// How long after a trade, or a funding time, its income records are
/// taken to be written. No page of Binance's says: a minute is relied on,
/// and a cycle's accounting is final only on a read later than that.
pub(super) const LEDGER_SETTLE_MS: i64 = 60_000;

/// The income type of a funding payment.
const FUNDING_FEE: &str = "FUNDING_FEE";

/// The income type of a trade's commission.
const COMMISSION: &str = "COMMISSION";

/// The income type of what a trade realized.
const REALIZED_PNL: &str = "REALIZED_PNL";

/// The income type of money moved into or out of the futures wallet.
const TRANSFER: &str = "TRANSFER";

/// A row of `GET …/income`.
#[derive(Debug, Deserialize)]
struct IncomeRow {
    symbol: String,
    #[serde(rename = "incomeType")]
    income_type: String,
    income: Exact,
    asset: String,
    time: TimestampMs,
    /// A whole number on USDⓈ-M, and text on COIN-M.
    #[serde(rename = "tranId")]
    tran_id: Value,
    /// Empty where the record is of no trade.
    #[serde(rename = "tradeId")]
    trade_id: Option<Value>,
}

/// The kind of the shared contract that Binance's income type `word` is:
/// each of the four it has a kind for, and any other under its own name.
pub(super) fn kind(word: &str) -> LedgerKind {
    match word {
        FUNDING_FEE => LedgerKind::Funding,
        COMMISSION => LedgerKind::Fee,
        REALIZED_PNL => LedgerKind::RealizedPnl,
        TRANSFER => LedgerKind::Transfer,
        other => LedgerKind::Other(other.to_string()),
    }
}

/// An ID as Binance writes one: a whole number, or text. `None` where it
/// states none: nothing, an empty text, or what is neither.
fn id_text(stated: Option<&Value>) -> Option<String> {
    match stated? {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Number(number) if number.is_u64() || number.is_i64() => Some(number.to_string()),
        _ => None,
    }
}

/// An income record of `instrument` as Binance reports it in `row`, which
/// must lie from `start` to `end`.
fn entry(
    instrument: &InstrumentId,
    row: Value,
    (start, end): (TimestampMs, TimestampMs),
) -> Result<LedgerEntry, ExchangeError> {
    let row: IncomeRow = wire::decode(row, "income record")?;
    let symbol = instrument.symbol.as_str();
    if row.symbol != symbol {
        return Err(unreadable(format!(
            "binance answered with an income record of {:?}, and {symbol}'s were asked for",
            row.symbol
        )));
    }
    if row.income_type.is_empty() {
        return Err(unreadable(format!(
            "binance gave an income record of {symbol} no type"
        )));
    }
    let Some(id) = id_text(Some(&row.tran_id)) else {
        return Err(unreadable(format!(
            "binance gave an income record of {symbol}, a {}, the transaction id {}, which is \
             none",
            row.income_type, row.tran_id
        )));
    };
    let what = format!("the income record {} {id} of {symbol}", row.income_type);
    if !(start..=end).contains(&row.time) {
        return Err(unreadable(format!(
            "binance answered with {what}, booked at {}, where those from {start} to {end} were \
             asked for",
            row.time
        )));
    }
    let trade_id = match &row.trade_id {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if text.is_empty() => None,
        stated => {
            let text = id_text(stated.as_ref()).ok_or_else(|| {
                unreadable(format!(
                    "binance gave {what} the trade {}, which is no trade id",
                    stated.clone().unwrap_or_default()
                ))
            })?;
            Some(VenueTradeId::new(text)?)
        }
    };
    Ok(LedgerEntry {
        exchange: instrument.exchange,
        id,
        kind: kind(&row.income_type),
        instrument: Some(instrument.clone()),
        amount: row.income.of(&wire::asset(&row.asset)?),
        trade_id,
        order_id: None,
        time_ms: row.time,
    })
}

impl BinanceFuturesClient {
    /// Every income record of `instrument` within `window`, oldest first,
    /// each once.
    pub(super) async fn income(
        &self,
        instrument: &InstrumentId,
        window: TimeWindow,
    ) -> Result<Vec<LedgerRecord>, ExchangeError> {
        let symbol = self.symbol_of(instrument)?;
        let mut entries: Vec<LedgerEntry> = Vec::new();
        // Where each record read so far stands, by its type and its ID.
        let mut seen: HashMap<(String, String), usize> = HashMap::new();
        for (start, end, rows) in self.read_whole(Listed::Income, symbol, window).await? {
            for row in rows {
                let entry = entry(instrument, row, (start, end))?;
                let key = (entry.kind.as_str().to_string(), entry.id.clone());
                match seen.get(&key) {
                    None => {
                        seen.insert(key, entries.len());
                        entries.push(entry);
                    }
                    // Listed twice: one record.
                    Some(held) if entries[*held] == entry => {}
                    Some(_) => {
                        return Err(unreadable(format!(
                            "binance lists two income records of {symbol} as {} {} that differ, \
                             and one transaction id names one record of its type",
                            key.0, key.1
                        )));
                    }
                }
            }
        }
        // A whole number, as Binance writes a transaction ID, counts as one.
        entries.sort_by(|a, b| {
            let by = |entry: &LedgerEntry| {
                (
                    entry.time_ms,
                    entry.kind.as_str().to_string(),
                    entry.id.len(),
                    entry.id.clone(),
                )
            };
            by(a).cmp(&by(b))
        });
        Ok(entries.into_iter().map(LedgerRecord::Entry).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Asset, ExchangeId, Symbol};
    use serde_json::json;

    fn instrument(exchange: ExchangeId, symbol: &str, settle: &str) -> InstrumentId {
        let symbol = Symbol::new(symbol).expect("a symbol");
        InstrumentId::new(exchange, symbol, Asset::new(settle).expect("an asset"))
    }

    fn solusdt() -> InstrumentId {
        instrument(ExchangeId::BinanceLinear, "SOLUSDT", "USDT")
    }

    const SPAN: (TimestampMs, TimestampMs) = (1_799_000_000_000, 1_800_000_000_000);

    fn funding(tran_id: Value) -> Value {
        json!({
            "symbol": "SOLUSDT", "incomeType": "FUNDING_FEE", "income": "-0.10259274",
            "asset": "USDT", "info": "FUNDING_FEE", "time": 1_799_971_200_000_i64,
            "tranId": tran_id, "tradeId": "",
        })
    }

    #[test]
    fn each_of_binances_types_is_a_kind_of_its_own() {
        assert_eq!(kind("FUNDING_FEE"), LedgerKind::Funding);
        assert_eq!(kind("COMMISSION"), LedgerKind::Fee);
        assert_eq!(kind("REALIZED_PNL"), LedgerKind::RealizedPnl);
        assert_eq!(kind("TRANSFER"), LedgerKind::Transfer);
        // One transaction id names one record of its type alone, so a type
        // the contract has no kind for is never put under another's.
        for other in [
            "INSURANCE_CLEAR",
            "SPECIAL_FUNDING_FEE",
            "INTERNAL_TRANSFER",
            "COMMISSION_REBATE",
        ] {
            assert_eq!(kind(other), LedgerKind::Other(other.to_string()));
        }
    }

    #[test]
    fn a_record_keeps_its_amount_its_sign_and_its_own_asset() {
        let paid = entry(&solusdt(), funding(json!(9_689_322_392_i64)), SPAN).expect("a record");
        assert_eq!(paid.kind, LedgerKind::Funding);
        assert_eq!(paid.id, "9689322392");
        assert_eq!(paid.amount.to_string(), "-0.10259274 USDT");
        assert_eq!(paid.trade_id, None);
        assert_eq!(paid.order_id, None);
        assert_eq!(paid.time_ms, 1_799_971_200_000);
        assert_eq!(
            paid.key(),
            (ExchangeId::BinanceLinear, "funding", "9689322392")
        );

        // A commission taken in BNB is one in BNB, of the trade it names.
        let mut fee = funding(json!(71));
        fee["incomeType"] = json!("COMMISSION");
        fee["income"] = json!("-0.00004100");
        fee["asset"] = json!("BNB");
        fee["tradeId"] = json!("2059192");
        let fee = entry(&solusdt(), fee, SPAN).expect("a record");
        assert_eq!(fee.kind, LedgerKind::Fee);
        assert_eq!(fee.amount.to_string(), "-0.00004100 BNB");
        assert_eq!(fee.trade_id.expect("a trade").to_string(), "2059192");
    }

    #[test]
    fn a_transaction_id_is_a_whole_number_on_one_line_and_text_on_the_other() {
        let coin = instrument(ExchangeId::BinanceInverse, "BTCUSD_PERP", "BTC");
        let mut row = funding(json!("9689322392"));
        row["symbol"] = json!("BTCUSD_PERP");
        row["asset"] = json!("BTC");
        let text = entry(&coin, row, SPAN).expect("a record");
        let number = entry(&solusdt(), funding(json!(9_689_322_392_i64)), SPAN).expect("a record");
        assert_eq!(text.id, number.id);
        assert_ne!(text.key(), number.key(), "each line's records are its own");
        for none in [json!(""), json!(null), json!(1.5), json!(true), json!([])] {
            let error = entry(&solusdt(), funding(none.clone()), SPAN).expect_err("no id");
            assert!(
                error.to_string().contains("which is none"),
                "{none}: {error}"
            );
        }
    }

    #[test]
    fn a_record_of_another_symbol_or_outside_its_span_is_refused() {
        let mut other = funding(json!(1));
        other["symbol"] = json!("BTCUSDT");
        let error = entry(&solusdt(), other, SPAN).expect_err("another symbol's");
        assert!(
            error
                .to_string()
                .contains("an income record of \"BTCUSDT\", and SOLUSDT's were asked for"),
            "{error}"
        );
        // A transfer names no symbol, and is none of this instrument's.
        let mut transfer = funding(json!(2));
        transfer["symbol"] = json!("");
        transfer["incomeType"] = json!("TRANSFER");
        assert!(entry(&solusdt(), transfer, SPAN).is_err());

        let late = (SPAN.0, 1_799_971_199_999);
        let error = entry(&solusdt(), funding(json!(3)), late).expect_err("outside the span");
        assert!(
            error
                .to_string()
                .contains("the income record FUNDING_FEE 3 of SOLUSDT, booked at 1799971200000"),
            "{error}"
        );
    }

    #[test]
    fn an_amount_that_is_a_number_or_a_trade_that_is_none_cannot_be_read() {
        let mut float = funding(json!(4));
        float["income"] = json!(-0.1);
        assert!(entry(&solusdt(), float, SPAN).is_err());
        let mut trade = funding(json!(5));
        trade["tradeId"] = json!({ "id": 1 });
        let error = entry(&solusdt(), trade, SPAN).expect_err("no trade id");
        assert!(
            error.to_string().contains("which is no trade id"),
            "{error}"
        );
        let mut untyped = funding(json!(6));
        untyped["incomeType"] = json!("");
        assert!(entry(&solusdt(), untyped, SPAN).is_err());
    }
}
