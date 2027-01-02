//! What the server counts of its requests: for each route, how many were
//! answered, by method and status, how many bytes the answers' bodies
//! held, and how long each took. Every request is counted, whatever became
//! of it: one its caller was refused for, one no route answers, and one
//! that opens a WebSocket, which counts as the `101` that answers it.
//!
//! A count is kept under what the server chose, never under what a caller
//! sent: the route is the path as the server declares it, with `{hash}`
//! and `{job_id}` in the place of what a request named, or `unmatched`
//! where no route answers; the method is one the server's routes take, or
//! `other`; and the status is the one the server answered. So whatever is
//! asked, the counts stay as few as the routes are.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::body::HttpBody;
use axum::extract::{MatchedPath, Request, State};
use axum::http::Method;
use axum::middleware::Next;
use axum::response::Response;

use super::Metrics;
use super::histogram::{Histogram, Times};

/// The route of a request that no route answers.
const UNMATCHED: &str = "unmatched";

/// The upper bounds of the buckets a request's time is counted in, in
/// microseconds: from a millisecond, which an answer from memory takes, to
/// the thirty seconds a store's statement is given.
const BOUNDS_US: [u64; 14] = [
    1_000, 2_500, 5_000, 10_000, 25_000, 50_000, 100_000, 250_000, 500_000, 1_000_000, 2_500_000,
    5_000_000, 10_000_000, 30_000_000,
];

/// The requests of one method that one route answered with one status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::server) struct Answered {
    /// How many there were.
    pub(in crate::server) requests: u64,
    /// How many bytes their answers' bodies held.
    pub(in crate::server) bytes: u64,
}

/// One route's requests.
#[derive(Debug)]
struct Route {
    took: Histogram,
    answered: BTreeMap<(&'static str, u16), Answered>,
}

/// One route's requests, as they stood when they were read.
#[derive(Clone, Debug)]
pub(in crate::server) struct RouteCount {
    /// The path as the server declares it, or `unmatched`.
    pub(in crate::server) route: String,
    /// How long its requests took, whatever their method and status.
    pub(in crate::server) took: Times,
    /// Its requests by method and status, in that order.
    pub(in crate::server) answered: Vec<(&'static str, u16, Answered)>,
}

/// Every request the server answered, by route.
#[derive(Debug, Default)]
pub(in crate::server) struct Requests {
    routes: Mutex<BTreeMap<String, Route>>,
}

impl Requests {
    /// Counts one request of `method` that `route` answered with `status`
    /// and a body of `bytes`, after `took`.
    fn record(&self, route: &str, method: &'static str, status: u16, bytes: u64, took: Duration) {
        let mut routes = self.routes();
        if !routes.contains_key(route) {
            let counted = Route {
                took: Histogram::new(&BOUNDS_US),
                answered: BTreeMap::new(),
            };
            routes.insert(route.to_string(), counted);
        }
        let Some(counted) = routes.get_mut(route) else {
            return;
        };
        counted.took.record(took);
        let answered = counted.answered.entry((method, status)).or_default();
        answered.requests = answered.requests.saturating_add(1);
        answered.bytes = answered.bytes.saturating_add(bytes);
    }

    /// Every route that answered a request so far, by its path.
    pub(in crate::server) fn read(&self) -> Vec<RouteCount> {
        self.routes()
            .iter()
            .map(|(route, counted)| RouteCount {
                route: route.clone(),
                took: counted.took.read(),
                answered: counted
                    .answered
                    .iter()
                    .map(|(&(method, status), &answered)| (method, status, answered))
                    .collect(),
            })
            .collect()
    }

    fn routes(&self) -> MutexGuard<'_, BTreeMap<String, Route>> {
        self.routes.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A request's method as a count names it: one the server's routes take,
/// or `other`, so that no caller makes up a count of its own.
fn method_label(method: &Method) -> &'static str {
    match *method {
        Method::GET => "GET",
        Method::HEAD => "HEAD",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::DELETE => "DELETE",
        Method::OPTIONS => "OPTIONS",
        Method::PATCH => "PATCH",
        _ => "other",
    }
}

/// Counts the request once it is answered, around everything else the
/// server does with it: the policy's refusal is an answer like any other.
pub(in crate::server) async fn count(
    State(metrics): State<Metrics>,
    request: Request,
    next: Next,
) -> Response {
    let started = Instant::now();
    let route = request.extensions().get::<MatchedPath>().cloned();
    let method = method_label(request.method());
    let response = next.run(request).await;
    // A HEAD's answer is sent without the body its GET would have.
    let bytes = match method {
        "HEAD" => 0,
        _ => response.body().size_hint().exact().unwrap_or(0),
    };
    let route = route.as_ref().map_or(UNMATCHED, MatchedPath::as_str);
    metrics.requests().record(
        route,
        method,
        response.status().as_u16(),
        bytes,
        started.elapsed(),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_counted_by_route_method_and_status_with_their_bytes() {
        let requests = Requests::default();
        let took = Duration::from_millis(3);
        requests.record("/v1/segments/{hash}", "GET", 200, 700, took);
        requests.record("/v1/segments/{hash}", "GET", 200, 300, took);
        requests.record("/v1/segments/{hash}", "GET", 304, 0, took);
        requests.record("/v1/candles", "GET", 429, 120, Duration::from_secs(60));
        let read = requests.read();
        let routes: Vec<&str> = read.iter().map(|count| count.route.as_str()).collect();
        assert_eq!(routes, ["/v1/candles", "/v1/segments/{hash}"]);
        assert_eq!(
            read[1].answered,
            [
                (
                    "GET",
                    200,
                    Answered {
                        requests: 2,
                        bytes: 1_000
                    }
                ),
                (
                    "GET",
                    304,
                    Answered {
                        requests: 1,
                        bytes: 0
                    }
                ),
            ]
        );
        assert_eq!(read[1].took.count(), 3);
        assert_eq!(read[1].took.sum(), Duration::from_millis(9));
        // A minute is longer than any bound, and is counted all the same.
        assert_eq!(read[0].took.count(), 1);
    }

    #[test]
    fn a_method_no_route_takes_is_counted_as_other() {
        let made_up = Method::from_bytes(b"BREW").expect("a method");
        assert_eq!(method_label(&made_up), "other");
        assert_eq!(method_label(&Method::GET), "GET");
        assert_eq!(method_label(&Method::CONNECT), "other");
    }
}
