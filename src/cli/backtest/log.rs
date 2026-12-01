//! A job's log as a backtest prints it while the job runs, on a server or
//! in a worker of the command's own: each line as `log:`, with its level
//! before the text unless it is `info`, and the job's progress at most once
//! a tenth of its bars. What a job says, its log's lines and why it failed,
//! is its bundle's to word, and is printed with every control character
//! written out, so that no job redraws the lines around its own.

use quantforge::net::client::LogEvent;
use quantforge::protocol::jobs::LogLevel;

/// `text` as a terminal may be shown it: a job's words with each control
/// character but a tab written as Rust writes it, `\u{1b}` for the one that
/// starts an escape sequence, `\r` and `\n` for the ones that end a line. A
/// job that says them would otherwise clear the screen, or write a line of
/// its own in this command's voice.
pub(super) fn plain(text: &str) -> std::borrow::Cow<'_, str> {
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

/// How much of a followed log has been printed: progress in tenths, so a
/// job of any length prints at most eleven progress lines.
#[derive(Default)]
pub(super) struct Shown {
    tenths: Option<u64>,
}

impl Shown {
    /// Prints what a followed log said next.
    pub(super) fn event(&mut self, event: LogEvent) {
        match event {
            LogEvent::Line(line) => {
                let level = match line.level {
                    LogLevel::Info => String::new(),
                    LogLevel::Debug => "debug: ".to_string(),
                    LogLevel::Warning => "warning: ".to_string(),
                    LogLevel::Error => "error: ".to_string(),
                    _ => "unknown level: ".to_string(),
                };
                let cut = line
                    .dropped_bytes
                    .map(|bytes| format!(" [{bytes} more bytes left out]"))
                    .unwrap_or_default();
                println!("log: {level}{}{cut}", plain(&line.message));
            }
            LogEvent::Dropped(count) => {
                println!("log: [{count} earlier lines no longer held by the server]");
            }
            LogEvent::Progress(progress) => {
                let tenths = progress
                    .bars_done
                    .saturating_mul(10)
                    .checked_div(progress.bars_total)
                    .unwrap_or(10);
                if self.tenths.is_none_or(|shown| tenths > shown) {
                    self.tenths = Some(tenths);
                    println!(
                        "progress: {} of {} bars",
                        progress.bars_done, progress.bars_total
                    );
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
