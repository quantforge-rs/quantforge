//! The reference TLS edge, `deploy/edge/haproxy.cfg` as it is shipped, in
//! front of the receiver: HAProxy ends TLS, verifies the sender's
//! certificate and forwards its subject, and the route behind it records
//! the delivery. It runs where `QUANTFORGE_TEST_HAPROXY` names an
//! `haproxy` (2.2 or later) and `openssl` is on the path, and is skipped
//! elsewhere.
//!
//! The certificates are look-alikes made for each run: an authority of the
//! test's own, under it an intermediate and a certificate with the subject
//! and the one extended key usage TradingView's documentation gives its
//! own, email protection, and beside them what an edge must refuse.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use quantforge::model::execution::SignalState;
use reqwest::{Certificate, Client, Identity};
use serde_json::Value;

use crate::receiver::{Receiver, said, token};
use crate::support::Sqlite;

/// The variable that names the `haproxy` to run.
const VARIABLE: &str = "QUANTFORGE_TEST_HAPROXY";

const ENTRY: &str = "trend:entry:long:SOLUSDT.P:2026-10-20T00:00:00Z";

const TRADINGVIEW: &str = "/C=US/ST=Ohio/L=Westerville/O=TradingView, Inc./CN=TradingView Webhooks";

/// The extensions the certificates are issued with.
const EXTENSIONS: &str = "\
[authority]
basicConstraints=critical,CA:TRUE
keyUsage=critical,keyCertSign,cRLSign
[email_authority]
basicConstraints=critical,CA:TRUE,pathlen:0
keyUsage=critical,keyCertSign,cRLSign
extendedKeyUsage=emailProtection
[email]
basicConstraints=CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=emailProtection
subjectAltName=email:webhook-server@tradingview.com
[site]
basicConstraints=CA:FALSE
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost
";

/// What `openssl ca` is told of the authority it signs as.
const AUTHORITY: &str = "\
[ca]
default_ca = issuer
[issuer]
database = issued.txt
serial = next-serial
new_certs_dir = .
default_md = sha256
unique_subject = no
policy = as_asked
[as_asked]
countryName = optional
stateOrProvinceName = optional
localityName = optional
organizationName = optional
commonName = supplied
";

/// The certificates of one run, as files in a directory of its own.
struct Issued {
    dir: tempfile::TempDir,
}

impl Issued {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn read(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.path(name)).unwrap_or_else(|error| panic!("{name}: {error}"))
    }

    fn openssl(&self, arguments: &[&str]) {
        let ran = Command::new("openssl")
            .args(arguments)
            .current_dir(self.dir.path())
            .output()
            .expect("openssl on the path");
        assert!(
            ran.status.success(),
            "openssl {arguments:?}: {}",
            String::from_utf8_lossy(&ran.stderr)
        );
    }

    /// A key and a request for `subject`, as `<name>.key` and `<name>.csr`.
    fn request(&self, name: &str, subject: &str) {
        let (key, csr) = (format!("{name}.key"), format!("{name}.csr"));
        self.openssl(&[
            "req", "-new", "-newkey", "rsa:2048", "-nodes", "-keyout", &key, "-out", &csr, "-subj",
            subject,
        ]);
    }

    /// A self-signed authority, as `<name>.key` and `<name>.pem`.
    fn authority(&self, name: &str, subject: &str) {
        let (key, pem) = (format!("{name}.key"), format!("{name}.pem"));
        self.openssl(&[
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            &key,
            "-out",
            &pem,
            "-days",
            "2",
            "-subj",
            subject,
            "-addext",
            "basicConstraints=critical,CA:TRUE",
        ]);
    }

    /// `<name>.pem`, the request `<name>.csr` signed by `issuer` with the
    /// extensions of `section`, valid for `dates`.
    fn sign(&self, name: &str, issuer: &str, section: &str, dates: &[&str]) {
        let (csr, pem) = (format!("{name}.csr"), format!("{name}.pem"));
        let (authority, key) = (format!("{issuer}.pem"), format!("{issuer}.key"));
        let mut arguments = vec![
            "x509",
            "-req",
            "-in",
            &csr,
            "-CA",
            &authority,
            "-CAkey",
            &key,
            "-CAcreateserial",
            "-out",
            &pem,
            "-extfile",
            "extensions.cnf",
            "-extensions",
            section,
        ];
        arguments.extend_from_slice(dates);
        self.openssl(&arguments);
    }

    /// `<name>.pem`, the request `<name>.csr` signed by `issuer` with the
    /// extensions of `section`, valid from `start` to `end`: by `openssl
    /// ca`, which takes two dates in every release, where `openssl x509`
    /// takes them from OpenSSL 3.4 on.
    fn sign_for(&self, name: &str, issuer: &str, section: &str, start: &str, end: &str) {
        std::fs::write(self.path("authority.cnf"), AUTHORITY).expect("the authority");
        std::fs::write(self.path("issued.txt"), "").expect("the list of what was issued");
        std::fs::write(self.path("next-serial"), "1000\n").expect("the next serial number");
        let (csr, pem) = (format!("{name}.csr"), format!("{name}.pem"));
        let (authority, key) = (format!("{issuer}.pem"), format!("{issuer}.key"));
        self.openssl(&[
            "ca",
            "-batch",
            "-notext",
            "-config",
            "authority.cnf",
            "-cert",
            &authority,
            "-keyfile",
            &key,
            "-in",
            &csr,
            "-out",
            &pem,
            "-startdate",
            start,
            "-enddate",
            end,
            "-extfile",
            "extensions.cnf",
            "-extensions",
            section,
        ]);
    }

    /// `<name>-identity.pem`: what a sender presents, its key and its
    /// certificate with the intermediate over it.
    fn identity(&self, name: &str, chain: &[&str]) -> Identity {
        let mut pem = self.read(&format!("{name}.key"));
        for part in chain {
            pem.extend(self.read(&format!("{part}.pem")));
        }
        Identity::from_pem(&pem).expect("an identity")
    }

    fn all() -> Self {
        let issued = Self {
            dir: tempfile::tempdir().expect("a directory"),
        };
        std::fs::write(issued.path("extensions.cnf"), EXTENSIONS).expect("the extensions");
        let two_days = ["-days", "2"];
        // The authority TradingView's certificate is trusted under, and the
        // intermediate that issues certificates for email alone.
        issued.authority("root", "/C=US/O=Look-alike/CN=Look-alike Assured ID Root");
        issued.request("intermediate", "/C=US/O=Look-alike/CN=Look-alike SMIME CA");
        issued.sign("intermediate", "root", "email_authority", &two_days);
        issued.request("tradingview", TRADINGVIEW);
        issued.sign("tradingview", "intermediate", "email", &two_days);
        // Another customer of the same authority.
        issued.request("other", "/C=US/O=Someone Else/CN=TradingView Webhooks");
        issued.sign("other", "intermediate", "email", &two_days);
        // TradingView's subject under an authority nobody trusts, and signed
        // by itself.
        issued.authority("rogue-root", "/C=US/O=Rogue/CN=Rogue Root");
        issued.request("rogue", TRADINGVIEW);
        issued.sign("rogue", "rogue-root", "email", &two_days);
        issued.authority("self-signed", TRADINGVIEW);
        // TradingView's certificate, a year after it ran out.
        issued.request("expired", TRADINGVIEW);
        issued.sign_for(
            "expired",
            "intermediate",
            "email",
            "20250101000000Z",
            "20250201000000Z",
        );
        // The edge's own certificate, and what the edge trusts.
        issued.authority("site-root", "/CN=The test's own authority");
        issued.request("site", "/CN=localhost");
        issued.sign("site", "site-root", "site", &two_days);
        let mut site = issued.read("site.pem");
        site.extend(issued.read("site.key"));
        std::fs::write(issued.path("site-bundle.pem"), site).expect("the site's bundle");
        let mut trusted = issued.read("root.pem");
        trusted.extend(issued.read("intermediate.pem"));
        std::fs::write(issued.path("trusted.pem"), trusted).expect("the trusted authorities");
        issued
    }
}

/// An `haproxy` that runs the shipped configuration, stopped when dropped.
struct Edge {
    process: Child,
    port: u16,
}

impl Edge {
    fn start(haproxy: &str, issued: &Issued, upstream: std::net::SocketAddr) -> Self {
        // A port that was free a moment ago.
        let port = TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("a free port")
            .port();
        let configuration = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("deploy")
            .join("edge")
            .join("haproxy.cfg");
        let process = Command::new(haproxy)
            .arg("-f")
            .arg(configuration)
            .env("QF_EDGE_BIND", format!("127.0.0.1:{port}"))
            .env("QF_EDGE_CERT", issued.path("site-bundle.pem"))
            .env("QF_EDGE_CLIENT_CA", issued.path("trusted.pem"))
            .env("QF_EDGE_UPSTREAM", upstream.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|error| panic!("{VARIABLE} names no haproxy to run: {error}"));
        Self { process, port }
    }

    /// Stops the edge, and answers everything it logged.
    fn stop(mut self) -> String {
        self.process.kill().expect("stopped");
        let mut logged = String::new();
        for pipe in [
            self.process
                .stdout
                .take()
                .map(|pipe| Box::new(pipe) as Box<dyn Read>),
            self.process
                .stderr
                .take()
                .map(|pipe| Box::new(pipe) as Box<dyn Read>),
        ] {
            let mut text = Vec::new();
            pipe.expect("a pipe")
                .read_to_end(&mut text)
                .expect("its log");
            logged.push_str(&String::from_utf8_lossy(&text));
        }
        self.process.wait().expect("ended");
        logged
    }
}

impl Drop for Edge {
    fn drop(&mut self) {
        // A test that failed leaves no edge behind it.
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// The `haproxy` the variable names, where `openssl` runs too: what the
/// test needs. Without either it is skipped, and says which it lacks. A
/// variable that names something that is no program is neither: the test
/// was asked for, and fails as it starts its edge.
fn prerequisites() -> Option<String> {
    let named = std::env::var(VARIABLE).ok();
    let Some(haproxy) = named.filter(|path| !path.trim().is_empty()) else {
        eprintln!("skipping: {VARIABLE} is unset, or names nothing");
        return None;
    };
    let openssl = Command::new("openssl").arg("version").output();
    if !openssl.is_ok_and(|ran| ran.status.success()) {
        eprintln!("skipping: {VARIABLE} is set, and no openssl is on the path");
        return None;
    }
    Some(haproxy)
}

/// What a sender whose body stops halfway is answered through the edge,
/// and after how long: TradingView's certificate presented by `openssl
/// s_client`, a delivery's head, and half of the body it says it brings.
fn answered_half_a_body(issued: &Issued, port: u16, path: &str) -> (String, Duration) {
    let mut sender = Command::new("openssl")
        .args(["s_client", "-quiet", "-servername", "localhost"])
        .args(["-connect", &format!("localhost:{port}")])
        .args(["-CAfile", "site-root.pem", "-verify_return_error"])
        .args(["-cert", "tradingview.pem", "-key", "tradingview.key"])
        .current_dir(issued.dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("openssl on the path");
    let head = format!(
        "POST {path} HTTP/1.1\r\nhost: localhost\r\ncontent-type: application/json\r\n\
         content-length: 400\r\n\r\n{{\"version\": 1, "
    );
    let mut input = sender.stdin.take().expect("its input");
    let mut output = sender.stdout.take().expect("its output");
    let asked = std::time::Instant::now();
    input.write_all(head.as_bytes()).expect("sent");
    input.flush().expect("sent");
    // The answer is read on a thread of its own, so that the wait for it
    // is bounded whatever the edge does.
    let (answer, read) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut first = vec![0; 256];
        let bytes = output.read(&mut first).unwrap_or(0);
        let _ = answer.send(String::from_utf8_lossy(&first[..bytes]).into_owned());
    });
    let answer = read.recv_timeout(Duration::from_secs(10));
    let took = asked.elapsed();
    let _ = sender.kill();
    let _ = sender.wait();
    drop(input);
    (answer.expect("an answer within ten seconds"), took)
}

/// A sender that trusts the edge's own authority, and presents `identity`.
fn sender(issued: &Issued, identity: Option<Identity>) -> Client {
    let trusted = Certificate::from_pem(&issued.read("site-root.pem")).expect("a certificate");
    let builder = Client::builder()
        .no_proxy()
        .use_rustls_tls()
        .tls_built_in_root_certs(false)
        .add_root_certificate(trusted)
        .timeout(Duration::from_secs(10));
    match identity {
        Some(identity) => builder.identity(identity),
        None => builder,
    }
    .build()
    .expect("a TLS client")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_reference_edge_forwards_tradingviews_deliveries_and_no_one_elses() {
    let Some(haproxy) = prerequisites() else {
        return;
    };
    let issued = Issued::all();
    let backend = Sqlite::new();
    let receiver = Receiver::start(&backend).await;
    let edge = Edge::start(&haproxy, &issued, receiver.address);
    let url = format!(
        "https://localhost:{}/hooks/{}",
        edge.port,
        token("bn-linear")
    );
    let entry = receiver.fixture.payload("bn-linear-long-entry").bytes();
    let deliver = |client: &Client, body: Vec<u8>| {
        client
            .post(&url)
            .header("content-type", "application/json")
            .body(body)
    };

    // TradingView's certificate, with the intermediate it is issued under:
    // verified by the edge, though its one purpose is email protection, and
    // recorded by the route behind it. The edge takes a moment to listen.
    let tradingview = sender(
        &issued,
        Some(issued.identity("tradingview", &["tradingview", "intermediate"])),
    );
    let mut answer = None;
    for _ in 0..100 {
        match deliver(&tradingview, entry.clone()).send().await {
            Ok(response) if response.status() != 503 => {
                answer = Some(response);
                break;
            }
            _ => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
    let answer = answer.expect("the edge answers within ten seconds");
    assert_eq!(answer.status(), 200);
    let receipt: Value = answer.json().await.expect("a receipt");
    assert_eq!(said(&receipt), ("received", None));
    let record = receiver.recorded("bn-linear", ENTRY).expect("recorded");
    assert_eq!(record.state(), SignalState::Received);

    // A header of the sender's own, in three spellings, never reaches the
    // route: the delivery is the duplicate it is, and not refused as one
    // whose subject was forwarded twice.
    let forged = deliver(&tradingview, entry.clone())
        .header("X-Client-Cert-Subject", "CN=Mallory,O=Mallory")
        .header("x-client-cert-subject", "O=Someone Else")
        .header("X-CLIENT-CERT-SUBJECT", "O=A Third");
    let forged = forged.send().await.expect("an answer");
    assert_eq!(forged.status(), 200);
    let receipt: Value = forged.json().await.expect("a receipt");
    assert_eq!(said(&receipt), ("duplicate", None));
    assert_eq!(receiver.webhooks.counts().unverified, 0);

    // A store that cannot answer is a 503 through the edge, for TradingView
    // to deliver again, and never a 504.
    receiver.faults.down(true);
    let exit = receiver.fixture.payload("bn-linear-long-exit").bytes();
    let down = deliver(&tradingview, exit).send().await.expect("an answer");
    assert_eq!(down.status(), 503);
    receiver.faults.down(false);

    // Another customer of the same authority is verified, and is not
    // TradingView: refused by the edge, with TradingView's subject in a
    // header of its own or without.
    let other = sender(
        &issued,
        Some(issued.identity("other", &["other", "intermediate"])),
    );
    let short = receiver.fixture.payload("bn-linear-short-entry").bytes();
    let refused =
        deliver(&other, short.clone()).header("X-Client-Cert-Subject", crate::receiver::SUBJECT);
    assert_eq!(refused.send().await.expect("an answer").status(), 403);

    // No certificate, TradingView's subject under an authority the edge
    // does not trust or signed by itself, and a certificate that ran out:
    // each ends at the handshake, with no answer at all.
    let strangers = [
        ("no certificate", None),
        (
            "an untrusted authority",
            Some(issued.identity("rogue", &["rogue", "rogue-root"])),
        ),
        (
            "signed by itself",
            Some(issued.identity("self-signed", &["self-signed"])),
        ),
        (
            "expired",
            Some(issued.identity("expired", &["expired", "intermediate"])),
        ),
    ];
    for (name, identity) in strangers {
        let stranger = sender(&issued, identity);
        let sent = deliver(&stranger, short.clone()).send().await;
        assert!(
            sent.is_err(),
            "{name}: {:?}",
            sent.map(|response| response.status())
        );
    }

    // An edge whose listener takes no connection answers 503 at once, for
    // TradingView to deliver again: well inside the 3 seconds it waits.
    let nowhere = TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("a port nothing listens on");
    let alone = Edge::start(&haproxy, &issued, nowhere);
    let url_alone = format!(
        "https://localhost:{}/hooks/{}",
        alone.port,
        token("bn-linear")
    );
    let mut refused = None;
    for _ in 0..100 {
        let asked = std::time::Instant::now();
        match tradingview
            .post(&url_alone)
            .body(entry.clone())
            .send()
            .await
        {
            Ok(response) => {
                refused = Some((response.status().as_u16(), asked.elapsed()));
                break;
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
    let (status, took) = refused.expect("the edge answers within ten seconds");
    assert_eq!(status, 503);
    assert!(
        took < Duration::from_millis(1_500),
        "answered after {took:?}"
    );
    drop(alone);

    // A body that stops halfway is not waited for at the edge, which would
    // answer 408: it goes on as it arrives, and the listener answers 503 at
    // the delivery's deadline, 2 seconds on, for TradingView to deliver
    // again, inside the 3 seconds it waits.
    let path = format!("/hooks/{}", token("bn-linear"));
    let (answer, took) = answered_half_a_body(&issued, edge.port, &path);
    assert!(answer.starts_with("HTTP/1.1 503 "), "an answer of 503");
    assert!(
        took >= Duration::from_millis(1_800),
        "answered after {took:?}"
    );
    assert!(
        took < Duration::from_millis(2_900),
        "answered after {took:?}"
    );

    // What is no delivery does not go on either.
    let get = tradingview.get(&url).send().await.expect("an answer");
    assert_eq!(get.status(), 405);
    let elsewhere = format!("https://localhost:{}/healthz", edge.port);
    let elsewhere = tradingview.post(elsewhere).send().await.expect("an answer");
    assert_eq!(elsewhere.status(), 404);
    let large = deliver(&tradingview, vec![b' '; 5_000])
        .send()
        .await
        .expect("an answer");
    assert_eq!(large.status(), 413);

    // Of everything sent, the route took four deliveries, one of them a
    // body that never came whole, and the store holds one signal.
    let short = receiver.fixture.signal("bn-linear-short-entry").id;
    assert!(receiver.recorded("bn-linear", short.as_str()).is_none());
    let counts = receiver.webhooks.counts();
    assert_eq!(
        (counts.recorded, counts.duplicate, counts.not_recorded),
        (1, 1, 2)
    );
    assert_eq!(counts.unverified + counts.unknown_route + counts.invalid, 0);

    // And the edge logged each of them without a URL or a token.
    let logged = edge.stop();
    assert!(
        logged.contains("organization=\"TradingView, Inc.\""),
        "{logged}"
    );
    assert!(logged.contains("organization=\"Someone Else\""), "{logged}");
    assert!(!logged.contains("/hooks/"), "a delivery's path is logged");
    let address = token("bn-linear");
    assert!(
        !logged.contains(&address),
        "the profile's address is logged"
    );
}
