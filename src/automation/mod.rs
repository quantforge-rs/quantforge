//! Automation on external signals (ADR 0002 §1): what turns an alert into
//! a risk-sized, protected position. It uses [`crate::model`] and
//! [`crate::ports`], as the engines do, and never a candle strategy.
//!
//! Six parts are here:
//! - [`policy`], the service an operator's commands keep a profile's policy
//!   through, which also gives an entry on a known instrument the policy it
//!   is admitted under;
//! - [`signal`], the service that resolves an alert's signal for the
//!   profile its webhook URL selected: whose it is, how old, what its
//!   ticker names, and, for an entry, that policy;
//! - [`ledger`], what admission and an executor keep a signal's progress
//!   through: a delivery recorded with what became of it, an order's
//!   identity recorded before it is sent, the venue's evidence that
//!   settles it, and the query that resumes an intent after a restart; and
//!   a Spot replacement an operator asks for, recorded as one operation of
//!   the same ledger, with no signal and no position; and a position read
//!   back from its venue, with what a cycle made;
//! - [`readiness`], what an account's private stream asks to be read back,
//!   and whether a position's entries may go;
//! - [`monitor`], what follows one profile's account through the ports of
//!   its own route, none of which sends: it hears the stream, reads back
//!   what each event asks for and the whole account on a timer, shows what
//!   it read, and tells the outbox what it found;
//! - [`inbox`], what a webhook route hands its deliveries to
//!   ([`crate::ports::SignalInbox`]): each recorded before it is answered,
//!   by the store alone and within the delivery's deadline, and judged
//!   right after through the signal service and the ledger.
//!
//! The executor arrives with its own story, and so does the command that
//! hosts these with the route ([`crate::server::serve_webhooks`]).

pub mod inbox;
pub mod ledger;
pub mod monitor;
pub mod policy;
pub mod readiness;
pub mod signal;

pub use inbox::{
    InboxService, JUDGE_BATCH, Judged, PROFILES_AT_ONCE, READ_AHEAD, SignalVenues, VENUE_WAIT,
};
pub use ledger::{
    Accounted, Accounting, Admission, Coverage, Difference, Evidence, ExecutionLedger,
    HISTORY_OVERLAP_MS, LedgerError, PositionReaders, Reconciled, Recorded, Replaced, Resumed,
    SpotReplacement,
};
pub use monitor::{
    AccountView, Monitor, MonitorError, MonitorPorts, MonitorVenues, Monitors, Ownership, Pass,
    PositionView, READ_EVERY, READ_LEASE_MS, RETRY_AFTER, Unrealized,
};
pub use policy::{AssetSettings, PolicyCheck, PolicyError, PolicyOutcome, PolicyService};
pub use readiness::{Hold, Prompt, Readiness, prompt_of};
pub use signal::{SignalError, SignalService};
