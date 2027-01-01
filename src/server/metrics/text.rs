//! Prometheus' text format, version 0.0.4, which a scrape is answered in:
//! for each metric a `# HELP` line, a `# TYPE` line and its samples, one a
//! line, each a name, its labels and a number. A histogram is its buckets,
//! each the times no longer than its `le` bound, then `_sum` and `_count`.
//!
//! Every number is written from an integer: a count as it is, and a time
//! in seconds from its microseconds, so nothing is rounded on its way out.

use std::fmt::Write;
use std::time::Duration;

/// The `Content-Type` of an answer in this format.
pub(super) const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// What kind of metric a family is, as its `# TYPE` line names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// A count that only rises while the server runs.
    Counter,
    /// A number as it stands now.
    Gauge,
    /// Times counted in buckets.
    Histogram,
}

impl Kind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Counter => "counter",
            Self::Gauge => "gauge",
            Self::Histogram => "histogram",
        }
    }
}

/// An answer being written, a family after another.
#[derive(Debug, Default)]
pub(super) struct Exposition {
    text: String,
}

impl Exposition {
    /// Starts the family `name`: every sample up to the next family is one
    /// of its own.
    pub(super) fn family(&mut self, name: &str, kind: Kind, help: &str) {
        // Writing into a String never fails.
        let _ = writeln!(self.text, "# HELP {name} {}", escaped(help, false));
        let _ = writeln!(self.text, "# TYPE {name} {}", kind.as_str());
    }

    /// One sample of a counter or a gauge.
    pub(super) fn sample(&mut self, name: &str, labels: &[(&str, &str)], value: u64) {
        self.line(name, labels, None, &value.to_string());
    }

    /// One sample whose value is a time, written in seconds.
    pub(super) fn seconds(&mut self, name: &str, labels: &[(&str, &str)], value: Duration) {
        self.line(name, labels, None, &seconds(value));
    }

    /// One histogram of the family `name`: its buckets as `buckets` gives
    /// them, each with the times no longer than its bound and the last
    /// with them all, then their `sum` and their `count`.
    pub(super) fn histogram(
        &mut self,
        name: &str,
        labels: &[(&str, &str)],
        buckets: impl Iterator<Item = (Option<Duration>, u64)>,
        (sum, count): (Duration, u64),
    ) {
        let bucket = format!("{name}_bucket");
        for (bound, no_longer) in buckets {
            let le = bound.map_or_else(|| "+Inf".to_string(), seconds);
            self.line(&bucket, labels, Some(&le), &no_longer.to_string());
        }
        self.line(&format!("{name}_sum"), labels, None, &seconds(sum));
        self.line(&format!("{name}_count"), labels, None, &count.to_string());
    }

    /// The answer's text.
    pub(super) fn finish(self) -> String {
        self.text
    }

    fn line(&mut self, name: &str, labels: &[(&str, &str)], le: Option<&str>, value: &str) {
        self.text.push_str(name);
        let le = le.map(|bound| ("le", bound));
        let mut labels = labels.iter().copied().chain(le).peekable();
        if labels.peek().is_some() {
            self.text.push('{');
            for (at, (label, text)) in labels.enumerate() {
                if at > 0 {
                    self.text.push(',');
                }
                let _ = write!(self.text, "{label}=\"{}\"", escaped(text, true));
            }
            self.text.push('}');
        }
        self.text.push(' ');
        self.text.push_str(value);
        self.text.push('\n');
    }
}

/// `text` as a help line carries it, or as a label's value does, which
/// escapes a quote as well.
fn escaped(text: &str, quoted: bool) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '"' if quoted => escaped.push_str("\\\""),
            other => escaped.push(other),
        }
    }
    escaped
}

/// A time in seconds, to the microsecond and no further than it needs:
/// `0.0001`, `2.5`, `1800`.
fn seconds(time: Duration) -> String {
    let micros = time.as_micros();
    let (whole, part) = (micros / 1_000_000, micros % 1_000_000);
    if part == 0 {
        return whole.to_string();
    }
    let part = format!("{part:06}");
    format!("{whole}.{}", part.trim_end_matches('0'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_is_written_in_seconds_to_the_microsecond_and_no_further() {
        for (micros, text) in [
            (0, "0"),
            (1, "0.000001"),
            (100, "0.0001"),
            (2_500_000, "2.5"),
            (1_800_000_000, "1800"),
            (1_792_454_400_123_000, "1792454400.123"),
        ] {
            assert_eq!(seconds(Duration::from_micros(micros)), text);
        }
        // What is finer than a microsecond is left out, never rounded up.
        assert_eq!(seconds(Duration::from_nanos(1_999)), "0.000001");
    }

    #[test]
    fn a_family_is_its_help_its_type_and_a_line_for_each_sample() {
        let mut exposition = Exposition::default();
        exposition.family("quantforge_jobs", Kind::Gauge, "Jobs by state.");
        exposition.sample("quantforge_jobs", &[("state", "queued")], 3);
        exposition.sample("quantforge_jobs", &[("state", "running")], 1);
        exposition.family("quantforge_up", Kind::Counter, "No labels.");
        exposition.sample("quantforge_up", &[], 1);
        exposition.seconds("quantforge_up", &[], Duration::from_millis(1_500));
        assert_eq!(
            exposition.finish(),
            "# HELP quantforge_jobs Jobs by state.\n\
             # TYPE quantforge_jobs gauge\n\
             quantforge_jobs{state=\"queued\"} 3\n\
             quantforge_jobs{state=\"running\"} 1\n\
             # HELP quantforge_up No labels.\n\
             # TYPE quantforge_up counter\n\
             quantforge_up 1\n\
             quantforge_up 1.5\n"
        );
    }

    #[test]
    fn a_histogram_is_its_buckets_then_its_sum_and_its_count() {
        let mut exposition = Exposition::default();
        exposition.family("took_seconds", Kind::Histogram, "How long.");
        let buckets = [
            (Some(Duration::from_millis(5)), 2),
            (Some(Duration::from_secs(1)), 3),
            (None, 4),
        ];
        exposition.histogram(
            "took_seconds",
            &[("route", "/v1/candles")],
            buckets.into_iter(),
            (Duration::from_micros(7_250_000), 4),
        );
        assert_eq!(
            exposition.finish(),
            "# HELP took_seconds How long.\n\
             # TYPE took_seconds histogram\n\
             took_seconds_bucket{route=\"/v1/candles\",le=\"0.005\"} 2\n\
             took_seconds_bucket{route=\"/v1/candles\",le=\"1\"} 3\n\
             took_seconds_bucket{route=\"/v1/candles\",le=\"+Inf\"} 4\n\
             took_seconds_sum{route=\"/v1/candles\"} 7.25\n\
             took_seconds_count{route=\"/v1/candles\"} 4\n"
        );
    }

    #[test]
    fn a_labels_value_and_a_help_line_are_escaped_as_the_format_asks() {
        let mut exposition = Exposition::default();
        exposition.family("odd", Kind::Gauge, "a \\ and a\nline, and a \" as it is");
        exposition.sample("odd", &[("route", "a\"b\\c\nd")], 1);
        assert_eq!(
            exposition.finish(),
            "# HELP odd a \\\\ and a\\nline, and a \" as it is\n\
             # TYPE odd gauge\n\
             odd{route=\"a\\\"b\\\\c\\nd\"} 1\n"
        );
    }
}
