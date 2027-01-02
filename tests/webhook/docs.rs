//! `docs/webhook-admission.md` held to the code, and the reference edge's
//! configuration held to what the route expects of an edge: the page's
//! copy of the configuration, the header and the organization, the size
//! of a body, the path, the timeouts, a log that names no URL, the token's
//! rule, the limits, the counts, and the open points about TradingView.
//! The lists sit between `<!-- begin: name -->` and `<!-- end: name -->`.

use std::time::Duration;

use quantforge::model::futures::ProfileId;
use quantforge::ports::WebhookRoutes;
use quantforge::protocol::signal::MAX_SIGNAL_BYTES;
use quantforge::server::{
    DEFAULT_DELIVERY_BUDGET, DEFAULT_MAX_DELIVERIES_PER_MIN, DeliveryCounts, EdgeRule, HOOKS_PATH,
    WebhookLimits,
};

use crate::cases::read;

const PAGE: &str = "docs/webhook-admission.md";
const EDGE: &str = "deploy/edge/haproxy.cfg";

/// The lines of the page between a list's markers.
fn section(name: &str) -> Vec<String> {
    let page = read(PAGE);
    let lines: Vec<&str> = page.lines().collect();
    let at = |edge: &str| {
        let marker = format!("<!-- {edge}: {name} -->");
        lines
            .iter()
            .position(|line| line.trim() == marker)
            .unwrap_or_else(|| panic!("{PAGE} has no {marker}"))
    };
    lines[at("begin") + 1..at("end")]
        .iter()
        .map(|line| (*line).to_string())
        .collect()
}

/// The items of a list: what each names, and what it says of it.
fn items(name: &str) -> Vec<(String, String)> {
    let mut items: Vec<(String, String)> = Vec::new();
    for line in section(name) {
        if let Some(item) = line.strip_prefix("- ") {
            let (id, statement) = item.split_once(": ").unwrap_or((item, ""));
            items.push((id.trim_matches('`').to_string(), statement.to_string()));
        } else if let Some((_, statement)) = items.last_mut() {
            statement.push(' ');
            statement.push_str(line.trim());
        }
    }
    items
}

/// The value of one item, its backticks dropped.
fn item(name: &str, id: &str) -> String {
    let found = items(name).into_iter().find(|(found, _)| found == id);
    let (_, statement) = found.unwrap_or_else(|| panic!("{name} has no {id}"));
    statement.trim_matches('`').to_string()
}

/// The edge's configuration without its comments.
fn directives() -> Vec<String> {
    read(EDGE)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_string)
        .collect()
}

/// The one directive that begins with `start`.
fn directive(start: &str) -> String {
    let found: Vec<String> = directives()
        .into_iter()
        .filter(|line| line.starts_with(start))
        .collect();
    assert_eq!(found.len(), 1, "{EDGE}: one line begins with `{start}`");
    found[0].clone()
}

#[test]
fn the_page_shows_the_edges_configuration_as_it_is_shipped() {
    let shown = section("edge configuration");
    assert_eq!(shown.first().map(String::as_str), Some("```haproxy"));
    assert_eq!(shown.last().map(String::as_str), Some("```"));
    let shown = shown[1..shown.len() - 1].join("\n");
    assert_eq!(shown.trim_end(), read(EDGE).trim_end());
}

#[test]
fn the_edge_forwards_what_the_route_takes_and_nothing_of_a_senders() {
    let rule = EdgeRule::tradingview();
    assert_eq!(item("edge rule", "the header"), rule.header());
    assert_eq!(
        item("edge rule", "the organization"),
        EdgeRule::TRADINGVIEW_ORGANIZATION
    );
    // The header is removed as it came and set from the certificate, by the
    // name the route reads, as an RFC 2253 name.
    let removed = directive("http-request del-header ");
    let set = directive("http-request set-header ");
    let name = |line: &str| line.split_whitespace().nth(2).map(str::to_ascii_lowercase);
    assert_eq!(name(&removed).as_deref(), Some(rule.header()));
    assert_eq!(name(&set).as_deref(), Some(rule.header()));
    assert!(set.ends_with("%[ssl_c_s_dn(,0,rfc2253)]"), "{set}");
    let lines = directives();
    let at = |line: &String| lines.iter().position(|found| found == line);
    assert!(at(&removed) < at(&set), "the sender's header goes first");
    // A certificate is required and verified, and held to the organization.
    let bind = directive("bind ");
    assert!(bind.contains(" verify required "), "{bind}");
    assert!(
        bind.ends_with("crt-ignore-err 26 ca-ignore-err 26"),
        "{bind}"
    );
    let identity = format!(
        "unless {{ ssl_c_used }} {{ ssl_c_s_dn(O) -m str \"{}\" }}",
        EdgeRule::TRADINGVIEW_ORGANIZATION
    );
    let held = lines.iter().find(|line| line.ends_with(&identity));
    assert!(held.is_some_and(|line| at(line) < at(&set)), "{lines:?}");
}

#[test]
fn the_edge_passes_deliveries_alone_within_the_routes_own_deadline() {
    let lines = directives();
    let path = format!("unless {{ path -m beg {HOOKS_PATH} }}");
    assert!(lines.iter().any(|line| line.ends_with(&path)), "{lines:?}");
    let size = format!("if {{ req.hdr_val(content-length) gt {MAX_SIGNAL_BYTES} }}");
    assert!(lines.iter().any(|line| line.ends_with(&size)), "{lines:?}");
    // It waits for no body, which would make a slow one its own 408: the
    // body is the listener's, and its deadline's.
    let buffers = lines
        .iter()
        .any(|line| line.contains("http-buffer-request"));
    assert!(!buffers, "{lines:?}");
    assert!(lines.iter().any(|line| line.ends_with("unless METH_POST")));
    assert!(lines.contains(&"option httpchk GET /healthz".to_string()));
    // A listener that takes no connection is a 503 at once, and not a
    // connection tried again past what TradingView waits.
    assert!(lines.contains(&"retries 0".to_string()), "{lines:?}");
    // The edge waits for the route longer than the route takes to answer,
    // and less than TradingView waits for the edge.
    let waits = directive("timeout server ");
    let millis = waits
        .trim_start_matches("timeout server ")
        .trim_end_matches("ms");
    let waits = Duration::from_millis(millis.parse().expect("milliseconds"));
    let handover = Duration::from_millis(100);
    assert!(waits > DEFAULT_DELIVERY_BUDGET + handover);
    assert!(waits < Duration::from_secs(3));
    // A request's head, at its slowest, and the listener's answer, at its
    // latest, are together inside the three seconds TradingView waits.
    let head = directive("timeout http-request ");
    let millis = head
        .trim_start_matches("timeout http-request ")
        .trim_end_matches("ms");
    let head = Duration::from_millis(millis.parse().expect("milliseconds"));
    assert!(head + DEFAULT_DELIVERY_BUDGET + handover < Duration::from_secs(3));
    // Its log names no request line, no path and no header of a delivery.
    let format = directive("log-format ");
    for names_a_url in [
        "%r",
        "%HU",
        "%HP",
        "%HQ",
        "%hr",
        "%[path",
        "%[url",
        "%[capture",
    ] {
        assert!(!format.contains(names_a_url), "{format}");
    }
    assert!(
        !lines.iter().any(|line| line.contains("httplog")),
        "{lines:?}"
    );
}

#[test]
fn the_page_states_the_limits_the_token_and_the_counts_as_the_code_has_them() {
    let limits = WebhookLimits::default();
    assert_eq!(limits.budget, DEFAULT_DELIVERY_BUDGET);
    assert_eq!(
        limits.max_deliveries_per_min,
        DEFAULT_MAX_DELIVERIES_PER_MIN
    );
    let stated = items("webhook limits");
    let expected = [
        ("budget", format!("{} s", limits.budget.as_secs())),
        ("concurrency", limits.concurrency.to_string()),
        (
            "max_deliveries_per_min",
            limits.max_deliveries_per_min.to_string(),
        ),
    ];
    let expected: Vec<(String, String)> = expected
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect();
    assert_eq!(stated, expected);

    assert_eq!(
        item("token rule", "length"),
        format!(
            "{} to {} characters",
            WebhookRoutes::MIN_TOKEN_CHARS,
            WebhookRoutes::MAX_TOKEN_CHARS
        )
    );
    // The page's own recipe makes a token the routes take.
    let main = ProfileId::new("main").expect("a profile id");
    let made = "q".repeat(43);
    assert!(WebhookRoutes::new().with(main, &made).is_ok());

    // Every count the listener keeps, by its field's name and in its order.
    let counts = format!("{:?}", DeliveryCounts::default());
    let fields: Vec<&str> = counts
        .trim_start_matches("DeliveryCounts { ")
        .trim_end_matches(" }")
        .split(", ")
        .filter_map(|field| field.split_once(": ").map(|(name, _)| name))
        .collect();
    let stated: Vec<String> = items("delivery counts")
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(stated, fields);

    let states: Vec<String> = items("receipt states")
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(states, ["received", "rejected", "duplicate"]);
}

#[test]
fn every_open_point_about_tradingviews_certificate_is_an_unverified_item_with_its_owner() {
    let venues = read("docs/futures-venues.md");
    let open = items("unverified items");
    assert_eq!(open.len(), 3);
    for (number, _) in open {
        // One row has the number, and no other: an item is named by it.
        let rows: Vec<&str> = venues
            .lines()
            .filter(|row| row.starts_with(&format!("| {number} | ")))
            .collect();
        assert_eq!(rows.len(), 1, "unverified item {number}");
        let row = rows[0];
        // The deployment story owns it, and it says what holds meanwhile.
        let cells: Vec<&str> = row.split(" | ").collect();
        assert_eq!(cells.len(), 4, "{row}");
        assert!(cells[3].contains("ALG-754"), "{row}");
        assert!(cells[2].len() > 40, "{row}");
    }
    // The venues page states the certificate as the edge holds it.
    assert!(
        venues.contains(EdgeRule::TRADINGVIEW_ORGANIZATION),
        "the organization"
    );
}

#[test]
fn the_page_points_at_files_that_exist() {
    let page = read(PAGE);
    let mut found = 0;
    for (at, _) in page.match_indices("](") {
        let target = &page[at + 2..];
        let target = &target[..target.find(')').expect("a closed link")];
        if target.starts_with('#') || target.starts_with("http") {
            continue;
        }
        let file = target.split('#').next().expect("a path");
        let path = match file.strip_prefix("../") {
            Some(above) => above.to_string(),
            None => format!("docs/{file}"),
        };
        assert!(!read(&path).is_empty(), "{target}");
        found += 1;
    }
    assert!(found >= 10, "{found}");
}
