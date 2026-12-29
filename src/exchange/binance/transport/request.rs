//! What a request is: the [`Product`] it goes to, which names what differs
//! between Binance's REST products; how that product signs; the [`Effect`]
//! the request has at the exchange; and the [`Lane`] it goes in. A [`Turn`]
//! is what those decide together: what may hold the request back, and what
//! may send it again.

use reqwest::{Method, StatusCode};

use crate::ExchangeErrorKind;
use crate::exchange::Lane;

/// What tells one Binance REST product from another, as the transport sees
/// it.
#[derive(Debug)]
pub(in crate::exchange::binance) struct Product {
    /// The product's name in the transport's logs, such as `spot`.
    pub(in crate::exchange::binance) name: &'static str,
    /// The unsigned endpoint that answers `{"serverTime": …}`.
    pub(in crate::exchange::binance) time_path: &'static str,
    /// The header that reports the request weight the IP used in the
    /// current minute.
    pub(in crate::exchange::binance) used_weight_header: &'static str,
    /// The IP's request weight per minute.
    pub(in crate::exchange::binance) weight_per_minute: u32,
    /// How the product signs a request.
    pub(in crate::exchange::binance) signing: Signing,
    /// What a refusal means, by the product's own documentation.
    pub(in crate::exchange::binance) classify: Classify,
    /// Its REST hosts, each beside the host that serves its WebSocket API
    /// ([`super::ws_api`]); empty where that API is not called.
    pub(in crate::exchange::binance) ws_api_hosts: &'static [(&'static str, &'static str)],
    /// What a futures product adds, and `None` for Spot.
    pub(in crate::exchange::binance) futures: Option<FuturesRules>,
}

/// The kind of a refusal of `status`, with Binance's error code and message
/// where its body carried them, and the raw body as the message otherwise.
pub(in crate::exchange::binance) type Classify =
    fn(StatusCode, Option<i64>, &str) -> ExchangeErrorKind;

/// How a product signs a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::exchange::binance) enum Signing {
    /// The parameters percent-encoded into the query, `recvWindow` and
    /// `timestamp` last, then `signature`, the HMAC-SHA256 of exactly that
    /// query: Spot's sequence since 2026-01-15 ([`super::super::signing`]).
    PercentEncodedQuery,
}

/// What holds for a futures product and not for Spot. Its orders, cancels
/// and setting changes never wait ([`Turn::may_wait`]), its account's new
/// orders are counted, and it sends nothing but reads before the account
/// behind the credentials is confirmed ([`super::Transport::confirm`]).
#[derive(Debug)]
pub(in crate::exchange::binance) struct FuturesRules {
    /// The windows Binance counts an account's new orders in.
    pub(in crate::exchange::binance) order_windows: &'static [OrderWindow],
}

/// One window an account's new orders are counted in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::exchange::binance) struct OrderWindow {
    pub(in crate::exchange::binance) length_ms: i64,
    /// The most new orders Binance takes from an account in one window.
    pub(in crate::exchange::binance) limit: u32,
    /// The header that reports how many the account has placed in the
    /// current one.
    pub(in crate::exchange::binance) count_header: &'static str,
}

/// What a request does at the exchange, which decides what may hold it back
/// and what may send it again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::exchange::binance) enum Effect {
    /// Reads and changes nothing, sent with GET.
    Read,
    /// Places an order, sent with POST.
    Order,
    /// Cancels an order, sent with DELETE.
    Cancel,
    /// Changes a setting of the account, such as an instrument's leverage,
    /// sent with POST. It is no order: nothing counts it as one, and it
    /// opens no exposure.
    Setting,
    /// Asks for the key an account's stream of events is opened by, sent
    /// with POST. Binance answers with the key the account already has
    /// where it has one, so asked again it answers the same.
    StreamKey,
    /// Keeps that key for another hour, sent with PUT.
    StreamKeyRenewal,
}

impl Effect {
    pub(super) fn method(self) -> Method {
        match self {
            Self::Read => Method::GET,
            Self::Order | Self::Setting | Self::StreamKey => Method::POST,
            Self::Cancel => Method::DELETE,
            Self::StreamKeyRenewal => Method::PUT,
        }
    }

    /// Whether a second send changes nothing the first did not: a read,
    /// and what asks for a stream's key or keeps it. Such a request waits
    /// its turn and goes again as a read does.
    pub(super) fn repeats(self) -> bool {
        matches!(self, Self::Read | Self::StreamKey | Self::StreamKeyRenewal)
    }
}

/// What decides whether a request waits, is refused, or goes again: what it
/// does, the lane it goes in, and whether it goes to a futures product.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Turn {
    pub(super) effect: Effect,
    pub(super) lane: Lane,
    pub(super) futures: bool,
}

impl Turn {
    /// Whether the request may be held until it can go. A futures order or
    /// cancel never is: what it was decided on grows stale, and a
    /// protective one has seconds to act (ADR 0002 §8), so it goes at once
    /// or fails, and its caller decides anew. Nor is a futures setting
    /// change, which is decided on a position read to be flat.
    pub(super) fn may_wait(self) -> bool {
        self.effect.repeats() || !self.futures
    }

    /// Whether it is a futures order that may open exposure, as every one
    /// outside the protective lane is.
    pub(super) fn is_entry(self) -> bool {
        self.futures && self.effect == Effect::Order && self.lane != Lane::Protective
    }

    /// The share of the minute's request weight, in percent, past which the
    /// request waits for the next minute; `None` where the weight never
    /// holds it back.
    pub(super) fn weight_share(self) -> Option<u64> {
        if !self.effect.repeats() {
            return None;
        }
        match self.lane {
            Lane::Monitoring => Some(MONITORING_SHARE_PERCENT),
            Lane::Ordinary => Some(READ_SHARE_PERCENT),
            Lane::Protective => None,
        }
    }
}

/// The share of a minute's request weight that monitoring may see used
/// before it waits, in percent.
pub(in crate::exchange::binance) const MONITORING_SHARE_PERCENT: u64 = 50;

/// The share of a minute's request weight that an ordinary read may see
/// used before it waits, in percent.
pub(in crate::exchange::binance) const READ_SHARE_PERCENT: u64 = 90;

/// One request: what it does, its path under the base URL, its parameters
/// in the order they are sent, whether it is signed, or carries the API key
/// alone, the lane it goes in, whether a failed send may go again where
/// [`super::retry`] allows, whether a refusal that carries `data` is its
/// answer, and whether it is answered for its caller alone.
#[derive(Debug)]
pub(in crate::exchange::binance) struct Request<'a> {
    pub(super) effect: Effect,
    pub(super) path: &'a str,
    pub(super) params: Vec<(&'a str, String)>,
    pub(super) signed: bool,
    /// Whether it carries the API key without a signature, as Binance asks
    /// of what makes and keeps a stream's key.
    pub(super) keyed: bool,
    pub(super) lane: Lane,
    pub(super) resend: bool,
    pub(super) data_answers: bool,
    pub(super) alone: bool,
}

impl<'a> Request<'a> {
    /// An unsigned read of `path`.
    pub(in crate::exchange::binance) fn public(
        path: &'a str,
        params: Vec<(&'a str, String)>,
    ) -> Self {
        Self {
            effect: Effect::Read,
            path,
            params,
            signed: false,
            keyed: false,
            lane: Lane::default(),
            resend: true,
            data_answers: false,
            alone: false,
        }
    }

    /// A signed request that does `effect` at `path`.
    pub(in crate::exchange::binance) fn signed(
        effect: Effect,
        path: &'a str,
        params: Vec<(&'a str, String)>,
    ) -> Self {
        Self {
            effect,
            path,
            params,
            signed: true,
            keyed: false,
            lane: Lane::default(),
            resend: true,
            data_answers: false,
            alone: false,
        }
    }

    /// A request that does `effect` at `path` with the API key and no
    /// signature: what Binance's futures call a `USER_STREAM` request, which
    /// takes no parameter, no timestamp among them.
    pub(in crate::exchange::binance) fn keyed(effect: Effect, path: &'a str) -> Self {
        Self {
            effect,
            path,
            params: Vec::new(),
            signed: false,
            keyed: true,
            lane: Lane::default(),
            resend: true,
            data_answers: false,
            alone: false,
        }
    }

    /// The same request, in `lane`.
    pub(in crate::exchange::binance) fn on(self, lane: Lane) -> Self {
        Self { lane, ..self }
    }

    /// The same request, sent once: its first failure is final, whatever
    /// Binance proves of it.
    pub(in crate::exchange::binance) fn once(self) -> Self {
        Self {
            resend: false,
            ..self
        }
    }

    /// The same request, answered for its caller alone, whatever its lane:
    /// never with the answer another read like it was given
    /// ([`super::reads`]). A page of candles is asked for to learn what the
    /// exchange holds now, and a sync that asks twice for one window means
    /// to.
    pub(in crate::exchange::binance) fn alone(self) -> Self {
        Self {
            alone: true,
            ..self
        }
    }

    /// The same request, answered by the body of a 400 or a 409 that
    /// carries `data`, as a cancel-replace's is: the halves it answers for
    /// each, one of which may have taken effect. Such an answer is never
    /// sent again.
    pub(in crate::exchange::binance) fn answered_by_data(self) -> Self {
        Self {
            data_answers: true,
            ..self
        }
    }
}
