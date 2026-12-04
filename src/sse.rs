use std::io::{self, BufRead};

/// One server-sent event, as the Unmissed stream sends them.
#[derive(Debug, Default, PartialEq)]
pub struct Event {
    pub name: String,
    pub data: String,
}

/// Reads server-sent events one at a time, skipping keep-alive comments.
pub struct Events<R> {
    reader: R,
}

impl<R: BufRead> Events<R> {
    pub fn new(reader: R) -> Self {
        Self { reader }
    }
}

impl<R: BufRead> Iterator for Events<R> {
    type Item = io::Result<Event>;

    fn next(&mut self) -> Option<Self::Item> {
        let mut event = Event::default();
        let mut started = false;
        let mut line = String::new();

        loop {
            line.clear();
            match self.reader.read_line(&mut line) {
                Ok(0) => return None,
                Ok(_) => {}
                Err(error) => return Some(Err(error)),
            }

            let line = line.trim_end_matches(['\r', '\n']);

            if line.is_empty() {
                if started {
                    return Some(Ok(event));
                }
                continue;
            }

            if line.starts_with(':') {
                continue;
            }

            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            started = true;

            match field {
                "event" => event.name = value.to_owned(),
                "data" => {
                    if !event.data.is_empty() {
                        event.data.push('\n');
                    }
                    event.data.push_str(value);
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(stream: &str) -> Vec<Event> {
        Events::new(stream.as_bytes()).map(Result::unwrap).collect()
    }

    #[test]
    fn reads_named_events_and_skips_comments() {
        let stream = ": keep-alive\n\nevent: ready\ndata: 7\n\nid: 8\nevent: webhook\ndata: {\"id\":8}\n\n";

        assert_eq!(
            events(stream),
            [
                Event {
                    name: "ready".into(),
                    data: "7".into()
                },
                Event {
                    name: "webhook".into(),
                    data: "{\"id\":8}".into()
                },
            ]
        );
    }

    #[test]
    fn joins_multi_line_data_and_handles_crlf() {
        let stream = "event: webhook\r\ndata: one\r\ndata: two\r\n\r\n";

        assert_eq!(
            events(stream),
            [Event {
                name: "webhook".into(),
                data: "one\ntwo".into()
            }]
        );
    }

    #[test]
    fn a_cut_off_event_is_dropped() {
        assert_eq!(events("event: webhook\ndata: {\"id\""), []);
    }
}
