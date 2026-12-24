//! The order journal's row of what the exchange answered a command that
//! acted: `trade close`'s sell, and what `monitor place-order`,
//! `cancel-order` and `close-position` placed, cancelled or sold. What the
//! exchange did stands whatever the journal holds of it, so a row the store
//! does not take is a warning, never a failure, and the warning names the
//! lookup that records the order. The `monitor` commands give the store
//! [`ANSWER_ROW_WAIT`] to take the row, each of its calls bounded by what is
//! left of the wait, so that a call that stalls cannot hold the command
//! past it.

use std::fmt;
use std::future::Future;
use std::time::Duration;

use quantforge::{
    AccountEventKind, AccountRecord, AnyStore, BotRunState, ClosedTrade, EngineError,
    ExchangeOrder, MarketId, OrderIdentity, OrderScope, OrderTransition, RunIdentity,
    RunJournalStore, StorageError, Symbol, TimestampMs,
};
use tokio::time::Instant;

/// How long a `monitor` command that placed, cancelled or sold an order
/// gives the store to take the order journal's row of the exchange's
/// answer, before it warns and succeeds without it.
pub(crate) const ANSWER_ROW_WAIT: Duration = Duration::from_secs(30);

/// Writes the order journal's row of what the exchange answered a command
/// that acted, `row` writing it through `window`'s store, and warns where
/// the store does not take it before the window closes.
pub(crate) async fn journal_answer<S: Bounded, T>(
    window: &AnswerWindow<'_, S>,
    row: impl Future<Output = Result<T, EngineError>>,
    symbol: &Symbol,
    client_order_id: &str,
) {
    match tokio::time::timeout_at(window.closes, row).await {
        Ok(Ok(_)) => {}
        Ok(Err(unjournaled)) => warn_unjournaled(&unjournaled, symbol, client_order_id),
        Err(_) => warn_unjournaled(
            &format!(
                "the store did not take the row within {} s",
                window.wait.as_secs()
            ),
            symbol,
            client_order_id,
        ),
    }
}

/// Warns that the order journal does not hold what the exchange answered of
/// order `client_order_id` on `symbol`, `unjournaled` saying why, and names
/// the lookup that records it. The command still succeeds, since what the
/// exchange did stands, and running it again would act again.
pub(crate) fn warn_unjournaled(
    unjournaled: &dyn fmt::Display,
    symbol: &Symbol,
    client_order_id: &str,
) {
    tracing::warn!(
        error = %unjournaled,
        "the exchange acted, but the order journal does not hold its answer: \
         `monitor order-history --symbol {symbol} --client-order-id {client_order_id}` \
         records it"
    );
}

/// A store whose calls can be bounded, as [`AnyStore::within`] bounds them.
pub(crate) trait Bounded: RunJournalStore + Sized {
    /// The same store, each call through it bounded by `budget`.
    fn within(&self, budget: Duration) -> Self;
}

impl Bounded for AnyStore {
    fn within(&self, budget: Duration) -> Self {
        AnyStore::within(self, budget)
    }
}

/// The order journal's store while a command journals the exchange's
/// answer: `store`, each call through it bounded by what is left of the
/// wait since the window opened.
pub(crate) struct AnswerWindow<'a, S> {
    store: &'a S,
    wait: Duration,
    closes: Instant,
}

impl<S> fmt::Debug for AnswerWindow<'_, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnswerWindow")
            .field("wait", &self.wait)
            .finish_non_exhaustive()
    }
}

impl<'a, S: Bounded> AnswerWindow<'a, S> {
    /// Opens the window on `store` now, for [`ANSWER_ROW_WAIT`].
    pub(crate) fn open(store: &'a S) -> Self {
        Self::lasting(store, ANSWER_ROW_WAIT)
    }

    fn lasting(store: &'a S, wait: Duration) -> Self {
        Self {
            store,
            wait,
            closes: Instant::now() + wait,
        }
    }

    /// The store, bounded by what is left of the window: none once it has
    /// closed, so that no call starts after it.
    fn left(&self) -> Result<S, StorageError> {
        let left = self.closes.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(StorageError::Unavailable(format!(
                "the {} s wait for the order journal's row has run out",
                self.wait.as_secs()
            )));
        }
        Ok(self.store.within(left))
    }
}

impl<S: Bounded> RunJournalStore for AnswerWindow<'_, S> {
    fn init(&self) -> Result<(), StorageError> {
        RunJournalStore::init(&self.left()?)
    }

    fn create_run(&self, state: &BotRunState, identity: &RunIdentity) -> Result<(), StorageError> {
        self.left()?.create_run(state, identity)
    }

    fn save_run_state(&self, state: &BotRunState) -> Result<(), StorageError> {
        self.left()?.save_run_state(state)
    }

    fn load_run_state(&self, run_id: &str) -> Result<Option<BotRunState>, StorageError> {
        self.left()?.load_run_state(run_id)
    }

    fn run_identity(&self, run_id: &str) -> Result<Option<RunIdentity>, StorageError> {
        self.left()?.run_identity(run_id)
    }

    fn latest_run_for_market(
        &self,
        market: &MarketId,
        strategy_name: &str,
    ) -> Result<Option<BotRunState>, StorageError> {
        self.left()?.latest_run_for_market(market, strategy_name)
    }

    fn append_order_event(&self, run_id: &str, order: &ExchangeOrder) -> Result<(), StorageError> {
        self.left()?.append_order_event(run_id, order)
    }

    fn append_closed_trade(&self, run_id: &str, trade: &ClosedTrade) -> Result<(), StorageError> {
        self.left()?.append_closed_trade(run_id, trade)
    }

    fn list_order_events(
        &self,
        run_id: &str,
        limit: usize,
    ) -> Result<Vec<ExchangeOrder>, StorageError> {
        self.left()?.list_order_events(run_id, limit)
    }

    fn list_closed_trades(
        &self,
        run_id: &str,
        limit: usize,
    ) -> Result<Vec<ClosedTrade>, StorageError> {
        self.left()?.list_closed_trades(run_id, limit)
    }

    fn append_order_transition(&self, transition: &OrderTransition) -> Result<bool, StorageError> {
        self.left()?.append_order_transition(transition)
    }

    fn list_order_transitions(
        &self,
        order: &OrderIdentity,
    ) -> Result<Vec<OrderTransition>, StorageError> {
        self.left()?.list_order_transitions(order)
    }

    fn unsettled_orders(&self, scope: &OrderScope) -> Result<Vec<OrderTransition>, StorageError> {
        self.left()?.unsettled_orders(scope)
    }

    fn list_order_transitions_since(
        &self,
        scope: &OrderScope,
        since_ms: TimestampMs,
    ) -> Result<Vec<OrderTransition>, StorageError> {
        self.left()?.list_order_transitions_since(scope, since_ms)
    }

    fn append_account_event(&self, record: &AccountRecord) -> Result<bool, StorageError> {
        self.left()?.append_account_event(record)
    }

    fn list_account_events(
        &self,
        run_id: &str,
        kind: AccountEventKind,
        limit: usize,
    ) -> Result<Vec<AccountRecord>, StorageError> {
        self.left()?.list_account_events(run_id, kind, limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quantforge::{
        ExchangeId, OrderJournal, OrderLifecycle, OrderStatus, OrderSubject, Side,
        TransitionSource, VenueOrderId,
    };
    use rust_decimal::Decimal;

    /// How long an order journal append of [`Stalled`] blocks its caller
    /// where it was given no budget.
    const STALL: Duration = Duration::from_secs(10);

    /// A store whose order journal appends stall, as a stalled server's
    /// calls do: each blocks its caller for its budget, or for [`STALL`]
    /// where it has none, and then fails as unavailable.
    struct Stalled {
        budget: Option<Duration>,
    }

    impl Bounded for Stalled {
        fn within(&self, budget: Duration) -> Self {
            Self {
                budget: Some(budget),
            }
        }
    }

    impl RunJournalStore for Stalled {
        fn append_order_transition(&self, _: &OrderTransition) -> Result<bool, StorageError> {
            std::thread::sleep(self.budget.map_or(STALL, |budget| budget.min(STALL)));
            Err(StorageError::Unavailable("the server stalled".to_string()))
        }

        fn init(&self) -> Result<(), StorageError> {
            unreachable!("only the answer's row is written")
        }

        fn create_run(&self, _: &BotRunState, _: &RunIdentity) -> Result<(), StorageError> {
            unreachable!("only the answer's row is written")
        }

        fn save_run_state(&self, _: &BotRunState) -> Result<(), StorageError> {
            unreachable!("only the answer's row is written")
        }

        fn load_run_state(&self, _: &str) -> Result<Option<BotRunState>, StorageError> {
            unreachable!("only the answer's row is written")
        }

        fn run_identity(&self, _: &str) -> Result<Option<RunIdentity>, StorageError> {
            unreachable!("only the answer's row is written")
        }

        fn latest_run_for_market(
            &self,
            _: &MarketId,
            _: &str,
        ) -> Result<Option<BotRunState>, StorageError> {
            unreachable!("only the answer's row is written")
        }

        fn append_order_event(&self, _: &str, _: &ExchangeOrder) -> Result<(), StorageError> {
            unreachable!("only the answer's row is written")
        }

        fn append_closed_trade(&self, _: &str, _: &ClosedTrade) -> Result<(), StorageError> {
            unreachable!("only the answer's row is written")
        }

        fn list_order_events(&self, _: &str, _: usize) -> Result<Vec<ExchangeOrder>, StorageError> {
            unreachable!("only the answer's row is written")
        }

        fn list_closed_trades(&self, _: &str, _: usize) -> Result<Vec<ClosedTrade>, StorageError> {
            unreachable!("only the answer's row is written")
        }

        fn list_order_transitions(
            &self,
            _: &OrderIdentity,
        ) -> Result<Vec<OrderTransition>, StorageError> {
            unreachable!("only the answer's row is written")
        }

        fn unsettled_orders(&self, _: &OrderScope) -> Result<Vec<OrderTransition>, StorageError> {
            unreachable!("only the answer's row is written")
        }

        fn list_order_transitions_since(
            &self,
            _: &OrderScope,
            _: TimestampMs,
        ) -> Result<Vec<OrderTransition>, StorageError> {
            unreachable!("only the answer's row is written")
        }

        fn append_account_event(&self, _: &AccountRecord) -> Result<bool, StorageError> {
            unreachable!("only the answer's row is written")
        }

        fn list_account_events(
            &self,
            _: &str,
            _: AccountEventKind,
            _: usize,
        ) -> Result<Vec<AccountRecord>, StorageError> {
            unreachable!("only the answer's row is written")
        }
    }

    fn symbol() -> Symbol {
        Symbol::new("BTCUSDT").expect("symbol")
    }

    /// An operator's limit buy, as the exchange answered it: filled.
    fn filled() -> ExchangeOrder {
        ExchangeOrder {
            symbol: symbol(),
            side: Side::Buy,
            order_type: "LIMIT".to_string(),
            status: OrderStatus::Filled,
            order_id: Some(VenueOrderId::new("7").expect("order id")),
            client_order_id: Some("stalled-order".to_string()),
            requested_qty: Some(Decimal::ONE),
            requested_quote_qty: None,
            executed_qty: Some(Decimal::ONE),
            cumulative_quote_qty: Some(Decimal::TEN),
            avg_price: None,
            transact_time_ms: None,
            fills: None,
            raw: serde_json::json!({}),
        }
    }

    // A store that never takes the row of the exchange's answer: the
    // command gives it up once the wait has run, rather than hang after
    // its order stands.
    #[tokio::test(start_paused = true)]
    async fn an_answer_row_the_store_never_takes_is_given_up_after_thirty_seconds() {
        let store = Stalled { budget: None };
        let window = AnswerWindow::open(&store);
        let started = Instant::now();
        let given_up = tokio::time::timeout(
            Duration::from_secs(60),
            journal_answer(
                &window,
                std::future::pending::<Result<(), EngineError>>(),
                &symbol(),
                "never-taken",
            ),
        )
        .await;
        assert!(given_up.is_ok(), "the command still waits on the row");
        assert_eq!(started.elapsed(), Duration::from_secs(30));
    }

    // A store whose calls stall: each is bounded by what is left of the
    // wait, so the command gives the row up as the wait ends, and not a
    // stalled call after it.
    #[tokio::test]
    async fn an_answer_row_whose_store_stalls_is_given_up_as_its_wait_ends() {
        let wait = Duration::from_millis(300);
        let store = Stalled { budget: None };
        let started = std::time::Instant::now();
        let window = AnswerWindow::lasting(&store, wait);
        let orders = OrderJournal::new(&window);
        let subject = OrderSubject {
            exchange: ExchangeId::BinanceSpot,
            environment: None,
            account: None,
            run_id: None,
            symbol: symbol(),
            side: Side::Buy,
            order_type: "LIMIT".to_string(),
            client_order_id: "stalled-order".to_string(),
        };
        let (mut lifecycle, _) = OrderLifecycle::requested(subject, 0);
        let order = filled();
        journal_answer(
            &window,
            orders.report(&mut lifecycle, &order, TransitionSource::Answer),
            &symbol(),
            "stalled-order",
        )
        .await;
        let took = started.elapsed();
        assert!(
            took >= wait && took < Duration::from_secs(3),
            "given up after {took:?}"
        );
    }
}
