//! `quantforge monitor status`, the reconciliation section of its report:
//! where the journal of the reported live run and its exchange differ now,
//! which is what a start of the run would mend or halt for, and what the
//! last comparison the run itself made came to (`docs/reconciliation.md`).

use crate::cli::context::AppContext;
use quantforge::{
    AccountEvent, AccountRecord, AccountView, BotRunState, Drift, ExecutionMode, Reconciler,
    RunIdentity, SignedConnectors, SymbolRules, ms_to_rfc3339,
};

/// How a run's journal and its exchange stand to each other.
pub(super) enum Standing {
    /// The run is a dry one, whose orders no exchange has.
    Simulated,
    /// The run could not be compared, and why: this command's store or key
    /// is not the run's, or the exchange did not say what became of an
    /// order.
    Unknown(String),
    /// Where the two differ: nowhere, where there is none.
    Compared(Vec<Drift>),
}

/// How many of the account's latest trades a report reads that shows
/// `shown` of them: a live run that holds a position is compared by more.
pub(super) fn trades_to_read(run: Option<&BotRunState>, shown: usize) -> usize {
    match run {
        Some(run) if run.execution_mode == ExecutionMode::Live && run.position.is_open() => {
            shown.max(Reconciler::TRADES)
        }
        _ => shown,
    }
}

/// Compares `run`, recorded under `identity`, with what was read of the
/// account, `seen`. A run this command's store and key would not resume is
/// not compared: the account may be another. A comparison that fails is
/// told of as one, and costs the operator none of the rest of the report.
pub(super) async fn standing(
    ctx: &AppContext,
    signed: SignedConnectors<'_>,
    run: &BotRunState,
    identity: Option<&RunIdentity>,
    rules: &SymbolRules,
    seen: AccountView<'_>,
) -> Standing {
    if run.execution_mode != ExecutionMode::Live {
        return Standing::Simulated;
    }
    let Some(identity) = identity else {
        return Standing::Unknown("the run has no identity record".to_string());
    };
    if let Err(error) = identity.matches(&ctx.run_identity(ExecutionMode::Live)) {
        return Standing::Unknown(error.to_string());
    }
    let reconciler = Reconciler::new(signed, &ctx.store);
    match reconciler.inspect(run, identity, rules, seen).await {
        Ok(drifts) => Standing::Compared(drifts),
        Err(error) => Standing::Unknown(error.to_string()),
    }
}

impl Standing {
    /// Prints where the two differ, each with what an operator can do.
    pub(super) fn print(&self) {
        let drifts = match self {
            Self::Simulated => return println!("reconciliation: none"),
            Self::Unknown(reason) => {
                return println!("reconciliation: unknown reason={reason:?}");
            }
            Self::Compared(drifts) if drifts.is_empty() => {
                return println!("reconciliation: in_step");
            }
            Self::Compared(drifts) => drifts,
        };
        println!("reconciliation: {}", count(drifts));
        for drift in drifts {
            print_drift(drift);
            if let Some(remedy) = &drift.remedy {
                println!("    remedy: {remedy}");
            }
        }
    }
}

/// Prints what the newest comparison among `rows`, the run's account log's,
/// came to: what it mended is in the journal since, and what it halted for
/// may have been settled.
pub(super) fn print_last(rows: &[AccountRecord]) {
    let last = rows.iter().find_map(|row| match &row.event {
        AccountEvent::Reconciliation(made) => Some((made, ms_to_rfc3339(row.recorded_at_ms))),
        _ => None,
    });
    let Some((made, at)) = last else {
        return println!("last_reconciliation: none");
    };
    println!(
        "last_reconciliation: {} at={at} {}",
        made.trigger,
        count(&made.drifts)
    );
    made.drifts.iter().for_each(print_drift);
}

fn count(drifts: &[Drift]) -> String {
    let halts = drifts.iter().filter(|drift| drift.halts()).count();
    format!("drifts={} halts={halts}", drifts.len())
}

fn print_drift(drift: &Drift) {
    println!("  {} {}: {}", drift.class, drift.action, drift.detail);
}
