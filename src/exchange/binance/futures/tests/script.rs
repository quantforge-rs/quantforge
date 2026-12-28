//! A venue as a case scripts it: the requests it is to be sent, in order,
//! each with the answer it gives, on servers of this machine that play the
//! line's host and the wallet API's. Whatever it is sent that the case does
//! not have next is kept as a fault, and so is a request that is signed
//! where it is to go without a key, or goes without one where it is to be
//! signed. Its clock reads a case's time, and its tick more for every answer
//! the venue has given, so that a time a call stamps says after which answer
//! it was read. The cases of both models are replayed against it (`cases`,
//! `orders`).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use serde_json::{Value, json};

use super::super::client::lines;
use super::super::endpoints::endpoints;
use super::line_of;
use crate::exchange::Lane;
use crate::exchange::binance::signing;
use crate::exchange::futures::tests::{API_KEY, Answer, SECRET, StandIn, Taken, credentials};
use crate::exchange::futures::{ByLine, FuturesEndpoints, LinePorts};
use crate::model::{Environment, TimestampMs, VenueAccountId};
use crate::ports::Clock;

/// One request a case's venue is to be sent, and what it answers.
#[derive(Clone, Deserialize)]
pub(super) struct Asked {
    host: String,
    pub(super) method: String,
    pub(super) path: String,
    pub(super) query: String,
    signed: bool,
    status: u16,
    pub(super) answer: Value,
}

/// What a case's venue is still to be sent, how many answers it has given,
/// and what it was sent that the case does not have.
pub(super) struct Script {
    left: Mutex<VecDeque<Asked>>,
    answered: AtomicI64,
    wrong: Mutex<Vec<String>>,
}

impl Script {
    /// A venue that is to be sent `asked`, in that order, and nothing else.
    pub(super) fn of(asked: VecDeque<Asked>) -> Arc<Self> {
        Arc::new(Self {
            left: Mutex::new(asked),
            answered: AtomicI64::new(0),
            wrong: Mutex::default(),
        })
    }

    /// What it was sent that it was not to be, and how many of the requests
    /// it was to be sent never came.
    pub(super) fn faults(&self) -> (Vec<String>, usize) {
        let wrong = self.wrong.lock().expect("the mismatches").clone();
        (wrong, self.left.lock().expect("the script").len())
    }

    /// A server of this machine that plays the host `host` of this venue.
    pub(super) async fn host(self: &Arc<Self>, host: &'static str) -> StandIn {
        let script = self.clone();
        StandIn::answering(move |taken| script.answer(host, taken)).await
    }

    /// A clock that reads `now_ms`, and `tick_ms` more for every answer the
    /// venue has given.
    pub(super) fn clock(self: &Arc<Self>, now_ms: TimestampMs, tick_ms: i64) -> Arc<dyn Clock> {
        Arc::new(Ticking {
            script: self.clone(),
            now_ms,
            tick_ms,
        })
    }

    /// What the host `host` answers `taken` with: the next answer of the
    /// case, where the request is the next the case expects.
    fn answer(&self, host: &str, taken: &Taken) -> Answer {
        if taken.path.ends_with("/time") {
            return (
                200,
                Vec::new(),
                json!({ "serverTime": 1_800_000_020_000_i64 }),
            );
        }
        let mut wrong = self.wrong.lock().expect("the mismatches");
        let Some(next) = self.left.lock().expect("the script").pop_front() else {
            wrong.push(format!("an unexpected {} {}", taken.method, taken.path));
            return (500, Vec::new(), json!({}));
        };
        let signature = "&signature=";
        let signed_part = taken.query.find("recvWindow=");
        let params = match signed_part {
            Some(0) => "",
            Some(at) => &taken.query[..at - 1],
            None => taken.query.as_str(),
        };
        let sent = (host, taken.method.as_str(), taken.path.as_str(), params);
        let expected = (
            next.host.as_str(),
            next.method.as_str(),
            next.path.as_str(),
            next.query.as_str(),
        );
        if sent != expected {
            wrong.push(format!("{sent:?} was sent where {expected:?} was due"));
        }
        let signed = match taken.query.rsplit_once(signature) {
            Some((payload, signature)) => {
                taken.api_key == API_KEY
                    && signing::sign(SECRET, payload).is_ok_and(|signed| signed == signature)
            }
            None => false,
        };
        let bare = taken.api_key.is_empty() && signed_part.is_none();
        if next.signed != signed || next.signed == bare {
            wrong.push(format!(
                "{} {} is to be {}",
                next.method,
                next.path,
                if next.signed {
                    "signed with the key"
                } else {
                    "sent without a key"
                }
            ));
        }
        self.answered.fetch_add(1, Ordering::SeqCst);
        (next.status, Vec::new(), next.answer)
    }
}

/// A clock that reads a case's time, and its tick more for every answer the
/// case's venue has given.
struct Ticking {
    script: Arc<Script>,
    now_ms: TimestampMs,
    tick_ms: i64,
}

impl Clock for Ticking {
    fn now_ms(&self) -> TimestampMs {
        self.now_ms + self.tick_ms * self.script.answered.load(Ordering::SeqCst)
    }
}

/// One line of an environment, played on this machine for one account, in
/// one lane.
pub(super) struct Played<'a> {
    pub(super) environment: Environment,
    pub(super) line: &'a str,
    pub(super) account: &'a str,
    pub(super) lane: Lane,
}

impl Played<'_> {
    /// The line's ports, signed with the test key, confirmed for the account
    /// and timed by `clock`, with the line at `rest` and the wallet API,
    /// where the environment has one, at `wallet`.
    pub(super) fn ports(
        &self,
        rest: &StandIn,
        wallet: &StandIn,
        clock: Arc<dyn Clock>,
    ) -> LinePorts {
        let Self {
            environment,
            line,
            account,
            lane,
        } = *self;
        played(environment, line, account, lane, rest, wallet, clock)
    }
}

fn played(
    environment: Environment,
    line: &str,
    account: &str,
    lane: Lane,
    rest: &StandIn,
    wallet: &StandIn,
    clock: Arc<dyn Clock>,
) -> LinePorts {
    let documented = endpoints(environment).expect("the endpoints");
    let at = |documented: &FuturesEndpoints| FuturesEndpoints {
        rest: rest.url.clone(),
        public_stream: rest.url.clone(),
        market_stream: rest.url.clone(),
        private_stream: rest.url.clone(),
        order_api: rest.url.clone(),
        account_info: documented.account_info.as_ref().map(|_| wallet.url.clone()),
    };
    let played = lines(
        environment,
        ByLine {
            linear: at(&documented.linear),
            inverse: at(&documented.inverse),
        },
    );
    let account = VenueAccountId::issued(account).expect("an account");
    line_of(&played, line)
        .signing_with(credentials(API_KEY))
        .confirmed(&account)
        .timed_by(clock)
        .on(lane)
}
