//! `quantforge monitor` — observe exchange state and manage orders
//! manually when needed. Every subcommand requires credentials, gated by
//! the caller before dispatch.

use crate::cli::context::AppContext;
use anyhow::Result;
use clap::Subcommand;
// The execution vocabulary is used through its module (src/lib.rs).
use quantforge::SignedConnectors;
use quantforge::model::execution::ExecutionScope;

mod cancel_order;
mod close_position;
mod order_history;
mod orders;
mod place_order;
mod replace_order;
mod status;
mod trades;
mod watch;

use cancel_order::{MonitorCancelOrderArgs, handle_monitor_cancel_order};
use close_position::{MonitorClosePositionArgs, handle_monitor_close_position};
use order_history::{MonitorOrderHistoryArgs, handle_monitor_order_history};
use orders::{MonitorOrdersArgs, handle_monitor_orders};
use place_order::{MonitorPlaceOrderArgs, handle_monitor_place_order};
use replace_order::{MonitorReplaceOrderArgs, handle_monitor_replace_order};
use status::{MonitorStatusArgs, handle_monitor_status};
use trades::{MonitorTradesArgs, handle_monitor_trades};
use watch::{MonitorWatchArgs, handle_monitor_watch};

#[derive(Subcommand, Debug)]
pub(crate) enum MonitorCommand {
    /// Print balances, a run's state, open orders, and recent trades.
    Status(MonitorStatusArgs),

    /// Poll status repeatedly.
    Watch(MonitorWatchArgs),

    /// List current open orders on the symbol.
    Orders(MonitorOrdersArgs),

    /// Look an order up, record it, and print every state the order journal holds of it.
    OrderHistory(MonitorOrderHistoryArgs),

    /// List the account's recent trades on the symbol.
    Trades(MonitorTradesArgs),

    /// Place one limit order: good till cancelled, immediate or cancel, or fill or kill.
    PlaceOrder(MonitorPlaceOrderArgs),

    /// Change a resting limit order's price or quantity, recorded in the store as one replacement.
    ReplaceOrder(MonitorReplaceOrderArgs),

    /// Cancel a specific order manually.
    CancelOrder(MonitorCancelOrderArgs),

    /// Close the current free base-asset balance for the symbol.
    ClosePosition(MonitorClosePositionArgs),
}

impl MonitorCommand {
    /// Whether the command records orders in the store, so that the store
    /// must keep its commits: the order journal's rows of each order it
    /// sends, written before the order is sent, of each it cancels, and of
    /// each it looks up; and `replace-order`'s record, which a lost answer
    /// is settled from.
    pub(crate) fn records_orders(&self) -> bool {
        matches!(
            self,
            Self::OrderHistory(_)
                | Self::PlaceOrder(_)
                | Self::ReplaceOrder(_)
                | Self::CancelOrder(_)
                | Self::ClosePosition(_)
        )
    }
}

pub(crate) async fn dispatch(
    ctx: &AppContext,
    signed: SignedConnectors<'_>,
    command: MonitorCommand,
) -> Result<()> {
    let (store, market_data) = (&ctx.store, ctx.exchange.market_data.as_ref());
    // The scope the credentials' account records its operations under, as
    // `monitor replace-order` records them: a store bound to no
    // environment holds none.
    let account =
        ctx.identity
            .environment
            .zip(ctx.venue_account())
            .map(|(environment, account)| {
                ExecutionScope::of_account(ctx.exchange_id(), environment, account)
            });
    match command {
        MonitorCommand::Status(args) => {
            handle_monitor_status(store, market_data, signed, account.as_ref(), args).await
        }
        MonitorCommand::Watch(args) => {
            handle_monitor_watch(store, market_data, signed, account.as_ref(), args).await
        }
        MonitorCommand::Orders(args) => handle_monitor_orders(signed.trading, args).await,
        MonitorCommand::OrderHistory(args) => {
            handle_monitor_order_history(ctx, signed.trading, args).await
        }
        MonitorCommand::Trades(args) => handle_monitor_trades(signed.account, args).await,
        MonitorCommand::PlaceOrder(args) => handle_monitor_place_order(ctx, signed, args).await,
        MonitorCommand::ReplaceOrder(args) => handle_monitor_replace_order(ctx, signed, args).await,
        MonitorCommand::CancelOrder(args) => {
            handle_monitor_cancel_order(ctx, signed.trading, args).await
        }
        MonitorCommand::ClosePosition(args) => {
            handle_monitor_close_position(ctx, signed, args).await
        }
    }
}

/// Warns that the order journal does not hold what the exchange answered
/// of an order the command sent or cancelled: `unjournaled` names the row
/// and the lookup that records it. What the exchange did stands, so the
/// command still succeeds, and running it again would act again.
fn journal_lacks_answer(unjournaled: &quantforge::EngineError) {
    tracing::warn!(
        error = %unjournaled,
        "the exchange acted, but the order journal does not hold its answer; the lookup the \
         error names records it"
    );
}
