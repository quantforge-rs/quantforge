//! A monitor's readings: one position read back under its lease, a closed
//! cycle's ledger read until its accounting is final, and the pass that
//! reads whatever is asked for.

use tracing::warn;

use super::due::Taken;
use super::view::PositionView;
use super::{Monitor, MonitorError, Seen, Standing, tell};
use crate::automation::ledger::{
    Accounted, Difference, ExecutionLedger, PositionReaders, Reconciled,
};
use crate::model::execution::{Fence, LeaseAnswer, LeaseRequest};
use crate::model::futures::{AccountingGap, PositionCycleId, PositionKey, ProfileId};
use crate::model::{InstrumentId, ModelError};

/// How long a monitor asks a position's lease for, to read it back: a
/// reading that takes longer leaves the position to whoever asks next.
pub const READ_LEASE_MS: i64 = 30_000;

/// What one pass came to.
#[derive(Debug, Default)]
pub struct Pass {
    /// Whether the whole account was read, and not only what events
    /// asked for.
    pub whole: bool,
    /// Each position read, with what its reading came to.
    pub read: Vec<(InstrumentId, Reconciled)>,
    /// Each closed cycle whose ledger was read once more.
    pub settled: Vec<(PositionCycleId, Accounted)>,
    /// What could not be read, and why. Each stays to be read, and the
    /// entries of a position among it wait until a reading of it
    /// succeeds.
    pub unread: Vec<(String, String)>,
}

fn invalid(reason: String) -> MonitorError {
    MonitorError::Model(ModelError::InvalidRecord {
        record: "monitor",
        reason,
    })
}

/// Whether a reading found something that holds entries back and is none
/// of an executor's own: an order on its way is its executor's to settle,
/// and says nothing of the account and the store being out of step.
fn out_of_step(read: &Reconciled) -> bool {
    read.differences
        .iter()
        .any(|difference| difference.holds_entries() && *difference != Difference::UnsettledIntent)
}

impl Monitor<'_> {
    /// Takes `key`'s lease for one reading.
    fn lease(&self, key: &PositionKey) -> Result<Fence, MonitorError> {
        let request = LeaseRequest {
            key: key.clone(),
            profile: self.identity.id().clone(),
            holder: self.holder.clone(),
            ttl_ms: READ_LEASE_MS,
            now_ms: self.clock.now_ms(),
        };
        match self.store.acquire_lease(&request)? {
            LeaseAnswer::Granted(lease) => Ok(lease.fence()),
            LeaseAnswer::Held(by) => Err(MonitorError::Leased {
                instrument: key.instrument().symbol.to_string(),
                holder: by.holder,
                until_ms: by.expires_at_ms,
            }),
        }
    }

    /// Gives a reading's lease back. One that could not be is left to run
    /// out, which holds the position's other writers up until it has.
    fn release(&self, fence: &Fence) {
        if let Err(error) = self.store.release_lease(fence) {
            warn!(
                profile = %self.identity.id(),
                symbol = %fence.key.instrument().symbol,
                error_kind = %error.kind(),
                %error,
                "a reading's lease was not given back, and runs out by itself"
            );
        }
    }

    /// A position another profile's cycle is of: its snapshot, and
    /// nothing written. It is that profile's monitor that reads it back.
    async fn look(&self, instrument: &InstrumentId) -> Result<Reconciled, MonitorError> {
        let mut read = Reconciled::nothing(self.clock.now_ms());
        let snapshot = self.venue.account.position(instrument).await?;
        read.held = snapshot
            .exposure
            .filter(|exposure| !exposure.size.is_zero());
        read.snapshot = Some(snapshot);
        read.differences.push(Difference::UnownedPosition);
        Ok(read)
    }

    /// Reads `instrument`'s position back from its venue into the store,
    /// under its lease, and takes the reading: entries there may go once
    /// it began after everything that asked for it and found the account
    /// and the store in step. **It sends and cancels nothing.**
    ///
    /// A position another writer holds the lease of is not read
    /// ([`MonitorError::Leased`]). One that an open cycle of another
    /// profile is of is looked at, and not written. A position that could
    /// not be read waits: its entries are held back until a reading of it
    /// succeeds.
    pub async fn read(&self, instrument: &InstrumentId) -> Result<Reconciled, MonitorError> {
        self.on_line(instrument)?;
        let read = self.read_once(instrument).await;
        if let Err(error) = &read {
            self.missed(instrument, error);
        }
        read
    }

    async fn read_once(&self, instrument: &InstrumentId) -> Result<Reconciled, MonitorError> {
        let key = self.scope.position_key(instrument)?;
        let other = self
            .store
            .open_cycle(&key)?
            .map(|open| open.record.cycle().profile().clone())
            .filter(|profile| profile != self.identity.id());
        let read = match other {
            Some(_) => self.look(instrument).await?,
            None => {
                let fence = self.lease(&key)?;
                let ledger = ExecutionLedger::new(self.store, self.clock);
                let venue = PositionReaders {
                    account: self.venue.account.as_ref(),
                    orders: self.venue.orders.as_ref(),
                    protection: self.venue.protection.as_ref(),
                };
                let read = ledger.read_back(&fence, &self.scope, venue).await;
                self.release(&fence);
                read?
            }
        };
        self.took(instrument, &read, other.as_ref());
        Ok(read)
    }

    /// Takes a reading: the position's readiness, what is shown of it,
    /// and what the outbox is told where readings keep finding it out of
    /// step.
    fn took(&self, instrument: &InstrumentId, read: &Reconciled, other: Option<&ProfileId>) {
        let profile = self.identity.id();
        let mut tells = Vec::new();
        {
            let mut state = self.state();
            state.readiness.reconciled(instrument, read);
            let seen = state
                .positions
                .entry(instrument.clone())
                .or_insert_with(|| Seen {
                    view: PositionView::unread(instrument.clone()),
                    differs: None,
                });
            // Readings can end out of their order, and the one that began
            // last read the account last.
            if seen
                .view
                .read_at_ms
                .is_some_and(|shown_ms| read.read_at_ms < shown_ms)
            {
                return;
            }
            seen.view = seen.view.after(read, other);
            if read.snapshot.is_none() {
                return;
            }
            match (out_of_step(read), seen.differs) {
                (true, None) => {
                    seen.differs = Some(Standing {
                        since_ms: read.read_at_ms,
                        told: false,
                    });
                }
                // The second reading in a row: no race between a snapshot
                // and the fills it was read beside.
                (true, Some(standing)) if !standing.told => {
                    let since_ms = standing.since_ms;
                    tells.push(tell::differs(
                        &self.scope,
                        profile,
                        instrument,
                        since_ms,
                        read,
                    ));
                    seen.differs = Some(Standing {
                        since_ms,
                        told: true,
                    });
                }
                (true, Some(_)) | (false, None) => {}
                (false, Some(standing)) => {
                    if standing.told {
                        tells.push(tell::in_step(
                            &self.scope,
                            profile,
                            instrument,
                            standing.since_ms,
                            read.read_at_ms,
                        ));
                    }
                    seen.differs = None;
                }
            }
        }
        for event in tells {
            self.tell(event);
        }
    }

    /// A position that could not be read says why, and its entries wait
    /// until a reading of it succeeds: whatever was read of it before,
    /// its venue could not be asked since.
    fn missed(&self, instrument: &InstrumentId, error: &MonitorError) {
        let mut state = self.state();
        let seen = state
            .positions
            .entry(instrument.clone())
            .or_insert_with(|| Seen {
                view: PositionView::unread(instrument.clone()),
                differs: None,
            });
        seen.view.unread = Some(error.to_string());
    }

    /// Reads a closed cycle's ledger once more, under its position's
    /// lease, until what it made is final
    /// ([`ExecutionLedger::account`]). **It sends nothing.**
    pub async fn settle(&self, cycle: PositionCycleId) -> Result<Accounted, MonitorError> {
        let held = self
            .store
            .cycle(cycle)?
            .ok_or_else(|| invalid(format!("the store holds no cycle {}", cycle.get())))?;
        let of = held.record.cycle();
        if of.profile() != self.identity.id() || !self.scope.covers(of.key()) {
            return Err(invalid(format!(
                "cycle {} is not of profile {} on {}",
                cycle.get(),
                self.identity.id(),
                self.scope.exchange()
            )));
        }
        let fence = self.lease(of.key())?;
        let ledger = ExecutionLedger::new(self.store, self.clock);
        let made = ledger
            .account(&fence, cycle, self.venue.orders.as_ref())
            .await;
        self.release(&fence);
        let made = made?;
        // What a venue no longer keeps, no later reading brings back.
        if made
            .accounting
            .gaps
            .contains(&AccountingGap::HistoryExpired)
        {
            self.state().given_up.insert(cycle);
        }
        Ok(made)
    }

    /// Every instrument the monitor follows: what its profile may enter,
    /// what the account holds, whoever opened it, what the store holds an
    /// open cycle of, and what it has read before.
    async fn followed(&self) -> Result<Vec<InstrumentId>, MonitorError> {
        let held = self.venue.account.positions().await?;
        let open = self.store.open_cycles()?;
        let mut all = self.watched.clone();
        let held = held
            .iter()
            .filter(|snapshot| !snapshot.is_flat())
            .map(|snapshot| &snapshot.instrument);
        let open = open
            .iter()
            .filter(|cycle| self.scope.covers(cycle.record.key()))
            .map(|cycle| cycle.record.key().instrument());
        for instrument in held.chain(open) {
            if self.scope.trades(instrument) && !all.contains(instrument) {
                all.push(instrument.clone());
            }
        }
        for known in self.state().positions.keys() {
            if !all.contains(known) {
                all.push(known.clone());
            }
        }
        Ok(all)
    }

    /// Reads the ledger of each of the profile's closed cycles whose
    /// accounting is not final once more, and says whether every one of
    /// them could be read.
    async fn settle_all(&self, pass: &mut Pass) -> bool {
        let provisional = match self.store.provisional_cycles() {
            Ok(provisional) => provisional,
            Err(error) => {
                let unread = ("the closed cycles".to_string(), error.to_string());
                pass.unread.push(unread);
                return false;
            }
        };
        let mut all = true;
        for held in provisional {
            let cycle = held.record.cycle();
            let own = cycle.profile() == self.identity.id() && self.scope.covers(cycle.key());
            if !own || self.state().given_up.contains(&cycle.id()) {
                continue;
            }
            match self.settle(cycle.id()).await {
                Ok(made) => pass.settled.push((cycle.id(), made)),
                Err(error) => {
                    all = false;
                    let what = format!("cycle {}", cycle.id().get());
                    pass.unread.push((what, error.to_string()));
                }
            }
        }
        all
    }

    /// Reads back whatever was asked for since the last pass: the
    /// positions events named, and, where the stream came up, an event
    /// named none or the timer asked, the balances, every position the
    /// monitor follows, and the closed cycles that are not final. One
    /// thing that cannot be read holds up nothing else, and stays to be
    /// read: a position by itself, and a closed cycle's ledger with the
    /// other closed cycles'. Dropped before it ends, a pass leaves whatever
    /// it had not read to be read by the next. **It sends and cancels
    /// nothing.**
    pub async fn reconcile(&self) -> Pass {
        let mut taken = Taken::by(self);
        let whole = taken.left.account;
        let mut pass = Pass {
            whole,
            ..Pass::default()
        };
        if whole || taken.left.balances {
            match self.venue.account.account().await {
                Ok(balances) => {
                    self.state().balances = Some(balances);
                    taken.left.balances = false;
                }
                Err(error) => {
                    taken.left.balances = true;
                    let unread = ("the balances".to_string(), error.to_string());
                    pass.unread.push(unread);
                }
            }
        }
        // Whether nothing of the account as a whole is left to ask for.
        let mut listed = !whole;
        if whole {
            match self.followed().await {
                Ok(followed) => {
                    for instrument in &followed {
                        taken.left.position(instrument);
                    }
                    listed = true;
                }
                Err(error) => {
                    let unread = ("the account's positions".to_string(), error.to_string());
                    pass.unread.push(unread);
                }
            }
        }
        let mut positions = taken.left.positions.clone();
        positions.sort_by(|a, b| a.symbol.as_str().cmp(b.symbol.as_str()));
        for instrument in positions {
            match self.read(&instrument).await {
                Ok(read) => {
                    taken.left.positions.retain(|left| left != &instrument);
                    pass.read.push((instrument, read));
                }
                Err(error) => pass
                    .unread
                    .push((instrument.symbol.to_string(), error.to_string())),
            }
        }
        if whole || taken.left.settle {
            // A ledger that could not be read is asked for again by
            // itself, and never the whole account for it.
            taken.left.settle = !self.settle_all(&mut pass).await;
        }
        // The account is asked for again only where its positions could
        // not be listed: a position that could not be read is asked for
        // by itself.
        if listed {
            taken.left.account = false;
        }
        pass
    }
}
