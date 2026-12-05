use std::io::{self, BufRead, IsTerminal, Write};

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::Value;

/// Asks a yes-or-no question, or gives `None` when there's nobody to ask.
type Ask = Box<dyn FnMut(&str) -> Option<bool>>;

/// Where a command writes: text for people, or the server's JSON for scripts and agents.
pub struct Output {
    pub json: bool,
    out: Box<dyn Write>,
    ask: Ask,
    zone: Option<TimeZone>,
}

impl Output {
    pub fn terminal(json: bool) -> Self {
        Self {
            json,
            out: Box::new(io::stdout()),
            ask: Box::new(ask_on_terminal),
            // Without tz data, times fall back to UTC rather than stopping the CLI.
            zone: TimeZone::try_system().ok(),
        }
    }

    pub fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.out, "{}", text.as_ref());
    }

    pub fn print_json(&mut self, value: &Value) {
        let text = serde_json::to_string_pretty(value).unwrap_or_default();
        self.line(text);
    }

    /// Asks before something that can't be undone. `yes` answers for the person, and without a
    /// terminal to ask on, or with `--json`, where a script reads the answer, the command stops and
    /// says how to go ahead.
    pub fn confirm(&mut self, question: &str, yes: bool) -> Result<bool, String> {
        if yes {
            return Ok(true);
        }
        if self.json {
            return Err("Add --yes to go ahead without being asked.".to_owned());
        }

        (self.ask)(question).ok_or_else(|| "Add --yes to go ahead without being asked.".to_owned())
    }

    /// A time from the server, in the local zone, like `2026-12-05 12:00:03`.
    pub fn time(&self, at: &str) -> String {
        let Ok(at) = at.parse::<Timestamp>() else {
            return clean(at);
        };

        match &self.zone {
            Some(zone) => at
                .to_zoned_datetime(zone.clone())
                .strftime("%Y-%m-%d %H:%M:%S")
                .to_string(),
            None => format!("{} UTC", at.strftime("%Y-%m-%d %H:%M:%S")),
        }
    }
}

fn ask_on_terminal(question: &str) -> Option<bool> {
    let stdin = io::stdin();
    if !stdin.is_terminal() {
        return None;
    }

    eprint!("{question} [y/N] ");
    let _ = io::stderr().flush();
    let mut answer = String::new();
    stdin.lock().read_line(&mut answer).ok()?;

    Some(matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

/// "1 webhook", "2 webhooks", "1,204 webhooks".
pub fn count(n: u64, noun: &str) -> String {
    let plural = if n == 1 { noun.to_owned() } else { format!("{noun}s") };

    format!("{} {plural}", thousands(n))
}

pub fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }

    grouped
}

/// A size in bytes, as people read it.
pub fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => count(bytes, "byte"),
        1024..1_048_576 => format!("{:.1} KB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
    }
}

/// Text from a webhook or an app, safe to print: control characters, like the escape codes
/// that could rewrite a terminal, are shown as `\u{1b}` rather than run. Line breaks and tabs stay.
pub fn clean(text: &str) -> String {
    text.chars()
        .map(|char| match char {
            '\n' | '\t' => char.to_string(),
            char if char.is_control() => char.escape_unicode().to_string(),
            char => char.to_string(),
        })
        .collect()
}

/// A field that may be missing, as `-`.
pub fn or_dash(value: &Value) -> String {
    match value {
        Value::Null => "-".to_owned(),
        Value::String(text) => clean(text),
        other => other.to_string(),
    }
}

/// Columns padded to line up, with a header row.
pub fn table(header: &[&str], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = header.iter().map(|title| title.chars().count()).collect();
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(cell.chars().count());
        }
    }

    let line = |cells: Vec<&str>| {
        let last = cells.len() - 1;
        cells
            .iter()
            .enumerate()
            .map(|(index, cell)| {
                if index == last {
                    (*cell).to_owned()
                } else {
                    format!("{cell:<width$}", width = widths[index])
                }
            })
            .collect::<Vec<_>>()
            .join("  ")
            .trim_end()
            .to_owned()
    };

    std::iter::once(line(header.to_vec()))
        .chain(rows.iter().map(|row| line(row.iter().map(String::as_str).collect())))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
pub mod testing {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    pub type Printed = Rc<RefCell<Vec<u8>>>;
    pub type Asked = Rc<RefCell<Vec<String>>>;

    /// Collects what a command prints, and answers its questions with `answer`.
    pub fn captured(json: bool, answer: Option<bool>) -> (Output, Printed, Asked) {
        let printed = Rc::new(RefCell::new(Vec::new()));
        let asked = Rc::new(RefCell::new(Vec::new()));
        let questions = asked.clone();

        let output = Output {
            json,
            out: Box::new(Shared(printed.clone())),
            ask: Box::new(move |question| {
                questions.borrow_mut().push(question.to_owned());
                answer
            }),
            zone: Some(TimeZone::UTC),
        };

        (output, printed, asked)
    }

    pub fn text(printed: &Printed) -> String {
        String::from_utf8(printed.borrow().clone()).unwrap()
    }

    struct Shared(Rc<RefCell<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_agree_with_nouns() {
        assert_eq!(count(1, "webhook"), "1 webhook");
        assert_eq!(count(0, "webhook"), "0 webhooks");
        assert_eq!(count(1204, "webhook"), "1,204 webhooks");
        assert_eq!(thousands(1_000_000), "1,000,000");
        assert_eq!(size(1), "1 byte");
        assert_eq!(size(2048), "2.0 KB");
    }

    #[test]
    fn control_characters_are_shown_not_run() {
        assert_eq!(clean("a\u{1b}[2Jb\n\tc"), "a\\u{1b}[2Jb\n\tc");
    }

    #[test]
    fn a_script_reading_json_is_never_asked() {
        let (mut out, _, asked) = testing::captured(true, Some(true));

        assert_eq!(
            out.confirm("Delete it?", false).unwrap_err(),
            "Add --yes to go ahead without being asked."
        );
        assert!(out.confirm("Delete it?", true).unwrap());
        assert!(asked.borrow().is_empty());
    }

    #[test]
    fn tables_line_up() {
        let table = table(
            &["ID", "NAME", "URL"],
            &[
                vec!["1".into(), "Stripe".into(), "https://a".into()],
                vec!["22".into(), "GitHub".into(), "-".into()],
            ],
        );

        assert_eq!(table, "ID  NAME    URL\n1   Stripe  https://a\n22  GitHub  -");
    }
}
