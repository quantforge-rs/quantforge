//! What a strategy's worker says, as a command prints it while the worker
//! runs: a backtest's job, on a server or in a worker of the command's own,
//! and the session a dry run drives. Each line is printed as `log:`, with
//! its level before the text unless it is `info`, and a job's progress at
//! most once a tenth of its bars. What a strategy says, its lines and why
//! it failed, is its bundle's to word, and is printed with every control
//! character written out, so that no strategy redraws the lines around its
//! own.

use quantforge::net::client::LogEvent;
use quantforge::protocol::jobs::LogLevel;

/// `text` as a terminal may be shown it: a job's words with each control
/// character but a tab written as Rust writes it, `\u{1b}` for the one that
/// starts an escape sequence, `\r` and `\n` for the ones that end a line. A
/// job that says them would otherwise clear the screen, or write a line of
/// its own in this command's voice.
pub(crate) fn plain(text: &str) -> std::borrow::Cow<'_, str> {
    let drawn = |character: char| character.is_control() && character != '\t';
    if !text.contains(drawn) {
        return text.into();
    }
    let mut written = String::with_capacity(text.len());
    for character in text.chars() {
        if drawn(character) {
            written.extend(character.escape_default());
        } else {
            written.push(character);
        }
    }
    written.into()
}

/// One line a strategy wrote, as it is printed: `log:`, its level unless
/// it is `info`, its text with the control characters written out, and how
/// much of it its worker cut away, where it cut any.
pub(crate) fn worded(level: LogLevel, message: &str, dropped_bytes: Option<u64>) -> String {
    let level = match level {
        LogLevel::Info => "",
        LogLevel::Debug => "debug: ",
        LogLevel::Warning => "warning: ",
        LogLevel::Error => "error: ",
        _ => "unknown level: ",
    };
    let cut = dropped_bytes
        .map(|bytes| format!(" [{bytes} more bytes left out]"))
        .unwrap_or_default();
    format!("log: {level}{}{cut}", plain(message))
}

/// How much of a followed log has been printed: progress in tenths, so a
/// job of any length prints at most eleven progress lines.
#[derive(Default)]
pub(crate) struct Shown {
    tenths: Option<u64>,
}

impl Shown {
    /// Prints what a followed log said next.
    pub(crate) fn event(&mut self, event: LogEvent) {
        if let Some(line) = self.line(event) {
            println!("{line}");
        }
    }

    /// The line that what a followed log said next is printed as, where it
    /// is printed at all: a run that has to know that its output can no
    /// longer be written writes the line itself.
    pub(crate) fn line(&mut self, event: LogEvent) -> Option<String> {
        match event {
            LogEvent::Line(line) => Some(worded(line.level, &line.message, line.dropped_bytes)),
            LogEvent::Dropped(count) => Some(format!(
                "log: [{count} earlier lines no longer held by the server]"
            )),
            LogEvent::Progress(progress) => {
                let tenths = progress
                    .bars_done
                    .saturating_mul(10)
                    .checked_div(progress.bars_total)
                    .unwrap_or(10);
                if self.tenths.is_some_and(|shown| tenths <= shown) {
                    return None;
                }
                self.tenths = Some(tenths);
                Some(format!(
                    "progress: {} of {} bars",
                    progress.bars_done, progress.bars_total
                ))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use quantforge::protocol::jobs::{JobProgress, LogLine};

    use super::*;

    #[test]
    fn a_followed_logs_events_are_worded_a_line_each_and_progress_once_a_tenth() {
        let line = |level, message: &str, dropped_bytes| {
            LogEvent::Line(LogLine {
                seq: 1,
                at_ms: 0,
                level,
                message: message.to_string(),
                dropped_bytes,
            })
        };
        let progress = |bars_done| {
            LogEvent::Progress(JobProgress {
                bars_done,
                bars_total: 100,
            })
        };
        let mut shown = Shown::default();
        for (event, worded) in [
            (line(LogLevel::Info, "bar 12", None), Some("log: bar 12")),
            (
                line(LogLevel::Warning, "careful\r", None),
                Some("log: warning: careful\\r"),
            ),
            (
                line(LogLevel::Error, "cut", Some(7)),
                Some("log: error: cut [7 more bytes left out]"),
            ),
            (
                LogEvent::Dropped(3),
                Some("log: [3 earlier lines no longer held by the server]"),
            ),
            // Progress shows when it reaches another tenth of the bars.
            (progress(0), Some("progress: 0 of 100 bars")),
            (progress(9), None),
            (progress(10), Some("progress: 10 of 100 bars")),
            (progress(10), None),
            (progress(100), Some("progress: 100 of 100 bars")),
        ] {
            assert_eq!(shown.line(event).as_deref(), worded);
        }
    }

    #[test]
    fn a_jobs_words_are_shown_with_their_control_characters_written_out() {
        // Text is shown as it is, a tab and letters of any alphabet with it.
        for text in ["bar 12 closed at 81940.01\tup", "币安人生 é", ""] {
            assert!(matches!(plain(text), std::borrow::Cow::Borrowed(shown) if shown == text));
        }
        for (said, shown) in [
            // Clears the screen and homes the cursor.
            ("\u{1b}[2J\u{1b}[Hcleared", "\\u{1b}[2J\\u{1b}[Hcleared"),
            // Writes over the line it is on, and starts one of its own.
            ("done\rstate: succeeded", "done\\rstate: succeeded"),
            ("one\nstate: succeeded", "one\\nstate: succeeded"),
            (
                "bell\u{7}, nul\0, del\u{7f}, c1\u{9b}31m",
                "bell\\u{7}, nul\\u{0}, del\\u{7f}, c1\\u{9b}31m",
            ),
        ] {
            assert_eq!(plain(said), shown);
        }
    }
}
