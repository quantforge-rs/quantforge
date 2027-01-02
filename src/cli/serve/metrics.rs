//! `serve run`'s `--metrics-listen`: the address of a listener of its own
//! that answers `GET /metrics`, what the server counts, in Prometheus' text
//! format, and nothing else. Without it the counts are kept and served
//! nowhere. The listener asks no token, so whoever scrapes a server holds
//! none of its clients' rights; bind it where only the scraper reaches it.
//! It answers from before the server says where it listens until the
//! server has stopped, the wait for the requests in progress and for the
//! jobs among it.

use std::net::SocketAddr;

use anyhow::{Context, Result, bail};
use clap::Args;
use quantforge::server::{self, METRICS_PATH, Metrics};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// Help section for what the server shows of itself.
const METRICS_HEADING: &str = "Metrics";

/// `--metrics-listen`.
#[derive(Args, Debug)]
pub(crate) struct MetricsArgs {
    /// IP address and port that answer GET /metrics, what the server counts in Prometheus' text format, to whoever reaches them and with no token; port 0 picks a free port. Omitted, the counts are served nowhere
    #[arg(
        long,
        env = "QF_METRICS_LISTEN",
        help_heading = METRICS_HEADING,
        value_name = "ADDR"
    )]
    metrics_listen: Option<SocketAddr>,
}

impl MetricsArgs {
    /// Refuses, before anything is opened, the address the server's own
    /// listener has: the metrics have a listener of their own, which no
    /// client of the server reaches.
    pub(crate) fn check(&self, listen: SocketAddr) -> Result<()> {
        match self.metrics_listen {
            Some(address) if address == listen && address.port() != 0 => bail!(
                "--metrics-listen names {address}, the address --listen has: the metrics are \
                 answered on a listener of their own; give it another port"
            ),
            _ => Ok(()),
        }
    }

    /// Binds the address, where one is given, and answers the listener.
    pub(crate) async fn bind(&self) -> Result<Option<Bound>> {
        let Some(asked) = self.metrics_listen else {
            return Ok(None);
        };
        let listener = TcpListener::bind(asked)
            .await
            .with_context(|| format!("failed to listen on {asked} for the metrics"))?;
        let address = listener
            .local_addr()
            .context("failed to read the address the metrics listen on")?;
        Ok(Some(Bound { listener, address }))
    }
}

/// The metrics' listener, bound and not yet answered.
pub(crate) struct Bound {
    listener: TcpListener,
    address: SocketAddr,
}

impl Bound {
    /// Prints the `metrics:` line and answers scrapes from `metrics` until
    /// [`Scraped::stop`].
    pub(crate) fn start(self, metrics: Metrics) -> Scraped {
        println!("metrics: http://{}{METRICS_PATH}", self.address);
        let (stop, stopped) = oneshot::channel::<()>();
        let serving = server::serve_metrics(self.listener, metrics, async move {
            // A dropped sender stops the listener as well.
            let _ = stopped.await;
        });
        Scraped {
            stop,
            serving: tokio::spawn(serving),
        }
    }
}

/// The metrics' listener of a running server.
pub(crate) struct Scraped {
    stop: oneshot::Sender<()>,
    serving: JoinHandle<std::io::Result<()>>,
}

impl Scraped {
    /// Stops the listener, once the scrape in progress is answered.
    pub(crate) async fn stop(self) -> Result<()> {
        // The receiver lives in the listener until it stops.
        let _ = self.stop.send(());
        self.serving
            .await
            .context("the metrics listener failed")?
            .context("the metrics listener failed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn given(metrics_listen: Option<&str>) -> MetricsArgs {
        MetricsArgs {
            metrics_listen: metrics_listen.map(|address| address.parse().expect("an address")),
        }
    }

    fn listen() -> SocketAddr {
        "127.0.0.1:9600".parse().expect("an address")
    }

    #[test]
    fn the_metrics_are_refused_the_address_the_server_listens_on() {
        let refused = given(Some("127.0.0.1:9600"))
            .check(listen())
            .expect_err("one address for both");
        assert_eq!(
            refused.to_string(),
            "--metrics-listen names 127.0.0.1:9600, the address --listen has: the metrics are \
             answered on a listener of their own; give it another port"
        );
    }

    #[test]
    fn another_port_no_address_and_two_free_ports_pass() {
        for metrics_listen in [None, Some("127.0.0.1:9601"), Some("[::1]:9600")] {
            given(metrics_listen)
                .check(listen())
                .expect("a listener of its own");
        }
        // Port 0 is a free port for each, never the same one.
        let free: SocketAddr = "127.0.0.1:0".parse().expect("an address");
        given(Some("127.0.0.1:0")).check(free).expect("two ports");
    }

    #[tokio::test]
    async fn a_server_without_the_flag_binds_nothing() {
        assert!(given(None).bind().await.expect("nothing to bind").is_none());
        let bound = given(Some("127.0.0.1:0"))
            .bind()
            .await
            .expect("a free port")
            .expect("a listener");
        assert_ne!(bound.address.port(), 0);
    }
}
