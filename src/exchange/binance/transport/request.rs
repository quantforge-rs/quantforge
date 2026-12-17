//! What a request is: the [`Product`] it goes to, which names what differs
//! between Binance's REST products, how that product signs, and the
//! [`Effect`] the request has at the exchange, which decides what may hold
//! it back and what may send it again.

use reqwest::Method;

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
}

/// How a product signs a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::exchange::binance) enum Signing {
    /// The parameters percent-encoded into the query, `recvWindow` and
    /// `timestamp` last, then `signature`, the HMAC-SHA256 of exactly that
    /// query: Spot's sequence since 2026-01-15 ([`super::signing`]).
    PercentEncodedQuery,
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
}

impl Effect {
    pub(super) fn method(self) -> Method {
        match self {
            Self::Read => Method::GET,
            Self::Order => Method::POST,
            Self::Cancel => Method::DELETE,
        }
    }
}

/// One request: what it does, its path under the base URL, its parameters
/// in the order they are sent, whether it is signed, whether a failed send
/// may go again where [`super::retry`] allows, and whether a refusal
/// that carries `data` is its answer.
#[derive(Debug)]
pub(in crate::exchange::binance) struct Request<'a> {
    pub(super) effect: Effect,
    pub(super) path: &'a str,
    pub(super) params: Vec<(&'a str, String)>,
    pub(super) signed: bool,
    pub(super) resend: bool,
    pub(super) data_answers: bool,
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
            resend: true,
            data_answers: false,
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
            resend: true,
            data_answers: false,
        }
    }

    /// The same request, sent once: its first failure is final, whatever
    /// Binance proves of it.
    pub(in crate::exchange::binance) fn once(self) -> Self {
        Self {
            resend: false,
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
