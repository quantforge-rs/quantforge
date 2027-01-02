//! What a server counts, read as a scrape reads it: an answer in
//! Prometheus' text format that declares every family before its samples,
//! each request counted by the route the server declares, its method and
//! its status, with the bytes it was answered, and a listener that answers
//! a scrape and nothing else. The jobs' counts are in `jobs`, the
//! sessions' in `live::counted`. And `docs/server-operations.md` is held to
//! what a scrape declares: its table of metrics, and every metric its
//! ranges and its panels name.

mod jobs;

use reqwest::Method;
use reqwest::header::AUTHORIZATION;

use super::access::{TOKEN, token_only};
use super::segments::{get_segment, packed};
use super::*;

/// A server whose counts are read: where it answers, where a scrape asks,
/// and the counts themselves.
pub(super) struct Counted {
    pub(super) address: SocketAddr,
    pub(super) scrape: SocketAddr,
    pub(super) metrics: Metrics,
}

/// Serves `history`, `jobs` and a live plane of their store to the callers
/// `access` lets in, and the server's counts on a listener of their own,
/// both on free loopback ports for the rest of the test.
pub(super) async fn counted(
    history: History,
    jobs: Jobs,
    access: Arc<dyn AccessPolicy>,
) -> Counted {
    let live = LiveBars::new(history.store().clone(), LiveLimits::default());
    let metrics = Metrics::new(&jobs, &live);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
    let address = listener.local_addr().expect("its address");
    let pending = std::future::pending();
    tokio::spawn(serve(
        listener,
        history,
        jobs,
        live,
        metrics.clone(),
        access,
        pending,
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
    let scrape = listener.local_addr().expect("its address");
    let pending = std::future::pending();
    tokio::spawn(serve_metrics(listener, metrics.clone(), pending));
    Counted {
        address,
        scrape,
        metrics,
    }
}

/// The value of the sample that `series` names, its name and its labels
/// as they are written, or `None` where the answer has no such sample.
pub(super) fn sample(text: &str, series: &str) -> Option<u64> {
    text.lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.rsplit_once(' '))
        .find(|(named, _)| *named == series)
        .map(|(_, value)| value.parse().unwrap_or_else(|_| panic!("{series} {value}")))
}

/// Every family an answer declares, with its type, in the order they come,
/// after checking that each is declared once and that every sample is one
/// of the family declared last before it, a number after its name.
fn families(text: &str) -> Vec<(String, String)> {
    let mut declared: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        if line.starts_with("# HELP ") {
            continue;
        }
        if let Some(family) = line.strip_prefix("# TYPE ") {
            let (name, kind) = family.split_once(' ').expect("a name and a type");
            assert!(!declared.iter().any(|(known, _)| known == name), "{name}");
            declared.push((name.to_string(), kind.to_string()));
            continue;
        }
        let (series, value) = line.rsplit_once(' ').expect("a sample and its value");
        assert!(
            value
                .chars()
                .all(|digit| digit.is_ascii_digit() || digit == '.'),
            "{line}"
        );
        let name = series.split('{').next().expect("a name");
        let (family, kind) = declared.last().expect("a family before its samples");
        let own = match kind.as_str() {
            "histogram" => ["_bucket", "_sum", "_count"]
                .iter()
                .any(|part| name.strip_suffix(part) == Some(family.as_str())),
            _ => name == family,
        };
        assert!(own, "{line} under {family}");
    }
    declared
}

async fn ask(method: Method, address: SocketAddr, path: &str) -> reqwest::Response {
    client()
        .request(method, format!("http://{address}{path}"))
        .send()
        .await
        .expect("a response")
}

#[tokio::test]
async fn a_scrape_is_prometheus_text_that_declares_every_family_once_before_its_samples() {
    // Kept to the end: the scrape asks its store for the queue.
    let bed = Bed::new();
    let history = bed.history();
    let served = counted(history.clone(), idle(&history), Arc::new(AllowAll)).await;
    let response = ask(Method::GET, served.scrape, METRICS_PATH).await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        header(&response, CONTENT_TYPE),
        Some("text/plain; version=0.0.4; charset=utf-8")
    );
    assert_eq!(header(&response, CACHE_CONTROL), Some("no-cache"));
    let text = response.text().await.expect("a body");
    let declared = families(&text);
    let declared: Vec<(&str, &str)> = declared
        .iter()
        .map(|(name, kind)| (name.as_str(), kind.as_str()))
        .collect();
    // A worker that keeps no pool shows no workers.
    assert_eq!(
        declared,
        [
            ("quantforge_build_info", "gauge"),
            ("quantforge_start_time_seconds", "gauge"),
            ("quantforge_store_up", "gauge"),
            ("quantforge_jobs", "gauge"),
            ("quantforge_jobs_queued_limit", "gauge"),
            ("quantforge_job_slots", "gauge"),
            ("quantforge_jobs_ended_total", "counter"),
            ("quantforge_job_wait_seconds", "histogram"),
            ("quantforge_job_run_seconds", "histogram"),
            ("quantforge_log_streams", "gauge"),
            ("quantforge_stream_sessions", "gauge"),
            ("quantforge_stream_subscriptions", "gauge"),
            ("quantforge_stream_sessions_opened_total", "counter"),
            ("quantforge_stream_sessions_ended_total", "counter"),
            ("quantforge_ingest_to_publish_seconds", "histogram"),
            ("quantforge_commit_to_publish_seconds", "histogram"),
            ("quantforge_http_requests_total", "counter"),
            ("quantforge_http_response_bytes_total", "counter"),
            ("quantforge_http_request_seconds", "histogram"),
        ]
    );
    let version = format!(
        r#"quantforge_build_info{{version="{}"}}"#,
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(sample(&text, &version), Some(1));
    assert_eq!(sample(&text, "quantforge_store_up"), Some(1));
    assert_eq!(sample(&text, "quantforge_jobs_queued_limit"), Some(1_000));
    assert_eq!(sample(&text, "quantforge_job_slots"), Some(1));
    // The same text, whoever reads it: the listener's, and the handle's.
    assert_eq!(families(&served.metrics.render().await), families(&text));
}

#[tokio::test]
async fn a_request_is_counted_by_its_route_method_and_status_with_the_bytes_it_was_answered() {
    let (bed, hash) = packed();
    let stored = bed
        .store
        .load_segment(&hash)
        .expect("a read")
        .expect("the segment");
    let history = bed.history();
    let served = counted(history.clone(), idle(&history), Arc::new(AllowAll)).await;
    let address = served.address;
    let tag = format!("\"{hash}\"");
    for tags in [&[][..], &[][..], &[tag.as_str()][..]] {
        get_segment(address, &hash.to_string(), tags).await;
    }
    ask(Method::GET, address, "/v1/markets").await;
    ask(Method::HEAD, address, "/v1/markets").await;
    ask(Method::POST, address, "/v1/markets").await;
    let brew = Method::from_bytes(b"BREW").expect("a method");
    ask(brew, address, "/v1/markets").await;
    ask(Method::GET, address, "/v1/candles?interval=none").await;
    for path in ["/nope", "/v1/jobs/made-up-by-a-caller"] {
        ask(Method::GET, address, path).await;
    }

    let text = served.metrics.render().await;
    let requests = |route: &str, method: &str, status: u16| {
        let labels = format!(r#"{{route="{route}",method="{method}",status="{status}"}}"#);
        (
            sample(&text, &format!("quantforge_http_requests_total{labels}")),
            sample(
                &text,
                &format!("quantforge_http_response_bytes_total{labels}"),
            ),
        )
    };
    let sent = u64::try_from(stored.len()).expect("a length");
    let segment = "/v1/segments/{hash}";
    assert_eq!(requests(segment, "GET", 200), (Some(2), Some(2 * sent)));
    // A segment its client already held: asked, and not sent again.
    assert_eq!(requests(segment, "GET", 304), (Some(1), Some(0)));
    let (listed, listed_bytes) = requests("/v1/markets", "GET", 200);
    assert_eq!(listed, Some(1));
    assert!(listed_bytes > Some(0), "{listed_bytes:?}");
    // A HEAD is answered no body, and a method no route takes is `other`.
    assert_eq!(requests("/v1/markets", "HEAD", 200), (Some(1), Some(0)));
    assert_eq!(requests("/v1/markets", "POST", 405).0, Some(1));
    assert_eq!(requests("/v1/markets", "other", 405).0, Some(1));
    assert_eq!(requests("/v1/candles", "GET", 400).0, Some(1));
    // Whatever a caller asks for, it is counted under no name of its own.
    assert_eq!(requests("unmatched", "GET", 404).0, Some(2));
    assert!(!text.contains("made-up-by-a-caller"), "{text}");
    assert!(!text.contains(&hash.to_string()), "{text}");
    let took = |route: &str| {
        let series = format!(r#"quantforge_http_request_seconds_count{{route="{route}"}}"#);
        sample(&text, &series)
    };
    assert_eq!(took(segment), Some(3));
    assert_eq!(took("/v1/markets"), Some(4));
    assert_eq!(took("unmatched"), Some(2));
    families(&text);
}

#[tokio::test]
async fn a_caller_the_policy_keeps_out_is_counted_as_the_refusal_it_was_answered() {
    let bed = Bed::new();
    let history = bed.history();
    let served = counted(history.clone(), idle(&history), token_only()).await;
    ask(Method::GET, served.address, "/v1/markets").await;
    ask(Method::GET, served.address, "/healthz").await;
    let let_in = client()
        .get(format!("http://{}/v1/markets", served.address))
        .header(AUTHORIZATION, format!("Bearer {TOKEN}"))
        .send()
        .await
        .expect("a response");
    assert_eq!(let_in.status(), 200);
    // The scrape carries no token, on a server that takes one.
    let scraped = ask(Method::GET, served.scrape, METRICS_PATH).await;
    assert_eq!(scraped.status(), 200);
    let text = scraped.text().await.expect("a body");
    let requests = |route: &str, status: u16| {
        let series = format!(
            r#"quantforge_http_requests_total{{route="{route}",method="GET",status="{status}"}}"#
        );
        sample(&text, &series)
    };
    assert_eq!(requests("/v1/markets", 401), Some(1));
    assert_eq!(requests("/v1/markets", 200), Some(1));
    assert_eq!(requests("/healthz", 200), Some(1));
    assert!(!text.contains(TOKEN), "{text}");
}

#[tokio::test]
async fn the_metrics_listener_answers_a_scrape_alone_and_the_servers_own_answers_none() {
    let history = Bed::new().history();
    let served = counted(history.clone(), idle(&history), Arc::new(AllowAll)).await;
    assert_eq!(
        ask(Method::HEAD, served.scrape, METRICS_PATH)
            .await
            .status(),
        200
    );
    for path in ["/healthz", "/version", "/v1/markets", "/metrics/", "/"] {
        let (status, code, message) = refusal(ask(Method::GET, served.scrape, path).await).await;
        assert_eq!((status, code.as_str()), (404, "not_found"), "{path}");
        assert_eq!(message, format!("this server answers no GET {path}"));
    }
    let refused = ask(Method::POST, served.scrape, METRICS_PATH).await;
    assert_eq!(header(&refused, ALLOW), Some("GET,HEAD"));
    let (status, code, _) = refusal(refused).await;
    assert_eq!((status, code.as_str()), (405, "method_not_allowed"));

    // The server's own listener has no such route, and a scrape is no
    // request of the server's: none of the above was counted.
    let (status, code, _) = refusal(ask(Method::GET, served.address, METRICS_PATH).await).await;
    assert_eq!((status, code.as_str()), (404, "not_found"));
    let text = served.metrics.render().await;
    let counted = r#"quantforge_http_requests_total{route="unmatched",method="GET",status="404"}"#;
    assert_eq!(sample(&text, counted), Some(1));
    assert!(!text.contains(r#"route="/metrics""#), "{text}");
}

#[tokio::test]
async fn a_store_that_cannot_answer_shows_as_down_and_the_rest_is_answered_from_memory() {
    let bed = Bed::new();
    let failure = || StorageError::Unavailable("the store is away".into());
    let store = served(Faulty::failing(
        bed.store.within(Duration::from_secs(2)),
        failure,
    ));
    let history = History::new(store, HistoryLimits::default());
    let served = counted(history.clone(), idle(&history), Arc::new(AllowAll)).await;
    let scraped = ask(Method::GET, served.scrape, METRICS_PATH).await;
    assert_eq!(scraped.status(), 200);
    let text = scraped.text().await.expect("a body");
    assert_eq!(sample(&text, "quantforge_store_up"), Some(0));
    assert_eq!(sample(&text, r#"quantforge_jobs{state="queued"}"#), None);
    assert_eq!(
        sample(&text, r#"quantforge_jobs{state="running"}"#),
        Some(0)
    );
    assert_eq!(sample(&text, "quantforge_stream_sessions"), Some(0));
    families(&text);
}

/// The operations page, and the module whose docs list the metrics too.
const PAGE: &str = include_str!("../../../docs/server-operations.md");
const MODULE: &str = include_str!("../metrics/mod.rs");

/// A worker that keeps a pool, so that a scrape shows its workers.
struct Pooled;

impl JobWorker for Pooled {
    fn runtime(&self) -> Option<crate::protocol::bundle::Runtime> {
        None
    }

    fn run(&self, input: JobInput, _cancel: &Cancel, _log: &JobLog) -> WorkerOutcome {
        panic!("job {} ran, but the queue never started", input.job_id)
    }

    fn load(&self) -> Option<WorkerLoad> {
        Some(WorkerLoad::default())
    }
}

/// The metrics a table lists, each with its type: every row whose first
/// cell is a metric's name.
fn listed(table: &str) -> Vec<(String, String)> {
    table
        .lines()
        .filter_map(|line| {
            let row = line.trim_start_matches("//!").trim().strip_prefix('|')?;
            let mut cells = row.split('|').map(str::trim);
            let name = cells.next()?.strip_prefix('`')?.strip_suffix('`')?;
            let kind = cells.next()?;
            name.starts_with("quantforge_")
                .then(|| (name.to_string(), kind.to_string()))
        })
        .collect()
}

#[tokio::test]
async fn the_operations_page_lists_the_metrics_a_scrape_declares_and_names_no_other() {
    let bed = Bed::new();
    let history = bed.history();
    let jobs = Jobs::new(history.store().clone(), Pooled, JobLimits::default());
    let served = counted(history, jobs, Arc::new(AllowAll)).await;
    let declared = families(&served.metrics.render().await);

    let (_, after) = PAGE
        .split_once("<!-- begin: metrics -->")
        .expect("the page's table of metrics");
    let (table, _) = after.split_once("<!-- end: metrics -->").expect("its end");
    assert_eq!(listed(table), declared, "docs/server-operations.md");
    assert_eq!(listed(MODULE), declared, "the docs of server::metrics");

    // Every metric the page names anywhere, in a range or a panel's query,
    // is one of them, or a histogram's series.
    let named = PAGE
        .split(|symbol: char| !(symbol.is_ascii_lowercase() || symbol == '_'))
        .filter(|word| word.starts_with("quantforge_"));
    let mut names = 0;
    for name in named {
        names += 1;
        let known = declared.iter().any(|(family, kind)| {
            name == family
                || (kind == "histogram"
                    && ["_bucket", "_sum", "_count"]
                        .iter()
                        .any(|part| name.strip_suffix(part) == Some(family.as_str())))
        });
        assert!(known, "the page names {name}, which no scrape declares");
    }
    assert!(names > declared.len(), "{names} names");
    // And none is left out of the ranges and the panels together.
    let (_, guidance) = PAGE.split_once("## What is healthy").expect("the ranges");
    for (family, _) in &declared {
        assert!(guidance.contains(family.as_str()), "{family} has no panel");
    }
}
