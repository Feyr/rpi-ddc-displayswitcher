use crate::controller::{Controller, Request};

pub const TEXT_COLUMNS: usize = 21;
pub const TEXT_ROWS: usize = 9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Status,
    Command,
    Error,
}

#[derive(Debug)]
pub struct CommandRecord {
    pub request: Request,
    pub result: Result<u16, String>,
}

pub fn request_label(request: Request) -> String {
    match request {
        Request::ReadBrightness => "GET VCP 10".into(),
        Request::ReadInput => "GET VCP 60".into(),
        Request::SetBrightness(value) => format!("SET VCP 10 {value}"),
        Request::SetInput(input) => format!("SET VCP 60 0x{:02x}", input.value()),
    }
}

pub fn command_lines(state: &Controller) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(request) = state.active_request() {
        lines.push("IN PROGRESS".into());
        lines.push(request_label(request));
        if matches!(request, Request::SetInput(_)) {
            lines.push("VERIFYING (45S MAX)".into());
        }
        lines.push(String::new());
    }
    if let Some(record) = &state.last_command {
        lines.push("LAST COMPLETED".into());
        lines.push(request_label(record.request));
        match &record.result {
            Ok(value) => lines.push(format!("OK: {value} (0x{value:02x})")),
            Err(_) => {
                lines.push("FAILED".into());
                lines.push("DETAILS: DOWN".into());
            }
        }
    } else {
        lines.push("NO COMPLETIONS YET".into());
    }
    lines
}

pub fn wrap_text(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    for line in text.lines() {
        let chars: Vec<_> = line
            .chars()
            .map(|character| {
                if character.is_ascii_graphic() || character == ' ' {
                    character
                } else if character.is_whitespace() {
                    ' '
                } else {
                    '?'
                }
            })
            .collect();
        if chars.is_empty() {
            lines.push(String::new());
        } else {
            lines.extend(
                chars
                    .chunks(TEXT_COLUMNS)
                    .map(|chunk| chunk.iter().collect()),
            );
        }
    }
    lines
}

pub fn error_lines(state: &Controller) -> Vec<String> {
    state
        .last_error
        .as_deref()
        .map_or_else(|| vec!["NO ERRORS YET".into()], wrap_text)
}

pub fn error_page_count(state: &Controller) -> usize {
    error_lines(state).len().div_ceil(TEXT_ROWS).max(1)
}

pub fn visible_error_lines(state: &Controller) -> Vec<String> {
    error_lines(state)
        .into_iter()
        .skip(state.error_page * TEXT_ROWS)
        .take(TEXT_ROWS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn wraps_long_words_and_newlines_without_losing_ascii_error_details() {
        let text = "x".repeat(TEXT_COLUMNS * TEXT_ROWS + 17);
        let lines = wrap_text(&text);
        assert_eq!(lines.concat(), text);
        assert!(lines.iter().all(|line| line.len() <= TEXT_COLUMNS));
        assert_eq!(
            wrap_text("first\n\nsecond\tline"),
            ["first", "", "second line"]
        );
        assert_eq!(wrap_text("bad \u{1f600}"), ["bad ?"]);
    }

    #[test]
    fn long_error_tail_is_available_on_next_page() {
        let mut state = Controller::new(Instant::now());
        state.last_error = Some(format!("{}TAIL", "x".repeat(TEXT_COLUMNS * TEXT_ROWS)));
        assert_eq!(error_page_count(&state), 2);
        assert_eq!(
            visible_error_lines(&state).concat(),
            "x".repeat(TEXT_COLUMNS * TEXT_ROWS)
        );
        state.error_page = 1;
        assert_eq!(visible_error_lines(&state), ["TAIL"]);
    }

    #[test]
    fn command_page_fits_even_with_active_and_failed_requests() {
        let mut state = Controller::new(Instant::now());
        state.last_command = Some(CommandRecord {
            request: Request::SetBrightness(100),
            result: Err("monitor asleep".into()),
        });
        state.next_request();
        let lines = command_lines(&state);
        assert!(lines.len() <= TEXT_ROWS);
        assert!(lines.iter().all(|line| line.len() <= TEXT_COLUMNS));
        assert!(lines.contains(&"GET VCP 10".into()));
        assert!(lines.contains(&"SET VCP 10 100".into()));
        assert!(lines.contains(&"FAILED".into()));
    }
}
