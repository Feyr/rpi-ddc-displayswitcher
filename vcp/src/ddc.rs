use crate::controller::{Input, Request};
use std::fmt;
use std::io::Read;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub const SWITCH_VALIDATION_DURATION: Duration = Duration::from_secs(45);

#[derive(Debug, PartialEq, Eq)]
pub enum CommandError {
    Failed(String),
    Superseded,
}

impl fmt::Display for CommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failed(error) => formatter.write_str(error),
            Self::Superseded => formatter.write_str("input request superseded"),
        }
    }
}

pub struct Ddc {
    pub executable: String,
    pub bus: Option<u8>,
    pub timeout: Duration,
}

impl Ddc {
    pub fn execute(
        &self,
        request: Request,
        canceled: impl Fn() -> bool,
    ) -> Result<u16, CommandError> {
        if let Request::SetInput(input) = request {
            return switch_input_with(
                input,
                Instant::now() + SWITCH_VALIDATION_DURATION,
                |request, deadline| self.execute_until(request, deadline, &canceled),
                Instant::now,
                &canceled,
            );
        }
        self.execute_until(request, Instant::now() + self.timeout, &|| false)
    }

    fn execute_until(
        &self,
        request: Request,
        deadline: Instant,
        canceled: &impl Fn() -> bool,
    ) -> Result<u16, CommandError> {
        let mut command = Command::new(&self.executable);
        if let Some(bus) = self.bus {
            command.args(["--bus", &bus.to_string()]);
        }
        command.arg("--terse");
        match request {
            Request::ReadBrightness => {
                command.args(["getvcp", "10"]);
            }
            Request::ReadInput => {
                command.args(["getvcp", "60"]);
            }
            Request::SetBrightness(value) => {
                command.args(["setvcp", "10", &value.to_string()]);
            }
            Request::SetInput(input) => {
                command.args(["setvcp", "60", &format!("0x{:02x}", input.value())]);
            }
        }
        let output = run_command_until(
            &mut command,
            deadline.min(Instant::now() + self.timeout),
            canceled,
        )?;
        match request {
            Request::ReadBrightness => {
                let (current, maximum) =
                    parse_vcp(&output, "10", "C").map_err(CommandError::Failed)?;
                if maximum != Some(100) || current > 100 {
                    return Err(CommandError::Failed(format!(
                        "unsupported brightness range: {output}"
                    )));
                }
                Ok(current)
            }
            Request::ReadInput => parse_vcp(&output, "60", "SNC")
                .map(|(current, _)| current)
                .map_err(CommandError::Failed),
            Request::SetBrightness(value) => Ok(value),
            Request::SetInput(input) => Ok(input.value()),
        }
    }
}

pub fn switch_input_with(
    input: Input,
    deadline: Instant,
    mut execute: impl FnMut(Request, Instant) -> Result<u16, CommandError>,
    now: impl Fn() -> Instant,
    canceled: impl Fn() -> bool,
) -> Result<u16, CommandError> {
    let mut last_problem = "no matching input response".to_string();
    loop {
        if canceled() {
            return Err(CommandError::Superseded);
        }
        if now() >= deadline {
            return Err(CommandError::Failed(format!(
                "input {} was not verified within 45 seconds: {last_problem}",
                input.label()
            )));
        }
        match execute(Request::SetInput(input), deadline) {
            Ok(_) => {}
            Err(CommandError::Superseded) => return Err(CommandError::Superseded),
            Err(CommandError::Failed(error)) => {
                eprintln!(
                    "Input {} write failed; validating/retrying: {error}",
                    input.label()
                );
                last_problem = error;
            }
        }
        if canceled() {
            return Err(CommandError::Superseded);
        }
        if now() >= deadline {
            continue;
        }
        match execute(Request::ReadInput, deadline) {
            Ok(value) => {
                if canceled() {
                    return Err(CommandError::Superseded);
                }
                if now() < deadline && input.matches_reported(value) {
                    println!(
                        "Input {} verified by getvcp 60 (0x{value:02x})",
                        input.label()
                    );
                    return Ok(value);
                }
                last_problem = if input.matches_reported(value) {
                    "matching input response arrived after the validation deadline".into()
                } else {
                    format!(
                        "getvcp 60 returned 0x{value:02x}; expected 0x{:02x} or 0x{:02x}",
                        input.reported_value(),
                        input.value()
                    )
                };
                eprintln!(
                    "Input {} validation: {last_problem}; retrying",
                    input.label()
                );
            }
            Err(CommandError::Superseded) => return Err(CommandError::Superseded),
            Err(CommandError::Failed(error)) => {
                eprintln!(
                    "Input {} validation failed; retrying: {error}",
                    input.label()
                );
                last_problem = error;
            }
        }
    }
}

fn parse_number(value: &str) -> Result<u16, String> {
    if let Some(hex) = value.strip_prefix("0x").or_else(|| value.strip_prefix('x')) {
        u16::from_str_radix(hex, 16)
    } else {
        value.parse()
    }
    .map_err(|error| format!("invalid VCP value {value:?}: {error}"))
}

fn parse_vcp(output: &str, code: &str, kind: &str) -> Result<(u16, Option<u16>), String> {
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() >= 4 && fields[0] == "VCP" && fields[1] == code && fields[2] == kind {
            let current = parse_number(fields[3])?;
            let maximum = if kind == "C" {
                Some(parse_number(
                    fields
                        .get(4)
                        .ok_or_else(|| format!("missing maximum: {line}"))?,
                )?)
            } else {
                None
            };
            return Ok((current, maximum));
        }
    }
    Err(format!("unexpected getvcp {code} output: {output:?}"))
}

fn read_pipe(mut pipe: impl Read) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    pipe.read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    Ok(bytes)
}

#[cfg(test)]
fn run_command(command: &mut Command, timeout: Duration) -> Result<String, String> {
    run_command_until(command, Instant::now() + timeout, &|| false)
        .map_err(|error| error.to_string())
}

fn run_command_until(
    command: &mut Command,
    deadline: Instant,
    canceled: &impl Fn() -> bool,
) -> Result<String, CommandError> {
    if canceled() {
        return Err(CommandError::Superseded);
    }
    if Instant::now() >= deadline {
        return Err(CommandError::Failed("DDC command deadline expired".into()));
    }
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| CommandError::Failed(format!("cannot start {command:?}: {error}")))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| CommandError::Failed("missing child stdout".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| CommandError::Failed("missing child stderr".into()))?;
    let stdout_reader = thread::spawn(move || read_pipe(stdout));
    let stderr_reader = thread::spawn(move || read_pipe(stderr));
    let status = loop {
        if canceled() {
            let kill = child.kill();
            let wait = child.wait();
            if kill.is_err() || wait.is_err() {
                eprintln!("Superseded DDC command cleanup: kill={kill:?}, wait={wait:?}");
            }
            break Err(CommandError::Superseded);
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() < deadline => {
                thread::sleep(
                    Duration::from_millis(20)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
            }
            Ok(None) => {
                let kill = child.kill();
                let wait = child.wait();
                break Err(CommandError::Failed(format!(
                    "DDC command timed out at its deadline (kill: {kill:?}, wait: {wait:?})"
                )));
            }
            Err(error) => {
                let kill = child.kill();
                let wait = child.wait();
                break Err(CommandError::Failed(format!(
                    "cannot wait for DDC command: {error} (kill: {kill:?}, wait: {wait:?})"
                )));
            }
        }
    };
    let stdout = stdout_reader
        .join()
        .map_err(|_| CommandError::Failed("stdout reader panicked".into()))?
        .map_err(CommandError::Failed)?;
    let stderr = stderr_reader
        .join()
        .map_err(|_| CommandError::Failed("stderr reader panicked".into()))?
        .map_err(CommandError::Failed)?;
    let status = status?;
    if !status.success() {
        return Err(CommandError::Failed(format!(
            "{command:?} exited {status}: stderr={}; stdout={}",
            String::from_utf8_lossy(&stderr).trim(),
            String::from_utf8_lossy(&stdout).trim()
        )));
    }
    if !stderr.is_empty() {
        eprintln!(
            "DDC diagnostic: {}",
            String::from_utf8_lossy(&stderr).trim()
        );
    }
    String::from_utf8(stdout)
        .map_err(|error| CommandError::Failed(format!("invalid DDC output: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_terse_brightness_and_hex_input() {
        assert_eq!(
            parse_vcp("VCP 10 C 50 100\n", "10", "C"),
            Ok((50, Some(100)))
        );
        assert_eq!(parse_vcp("VCP 60 SNC x0f\n", "60", "SNC"), Ok((15, None)));
        assert_eq!(parse_vcp("VCP 60 SNC 0x10\n", "60", "SNC"), Ok((16, None)));
    }

    #[test]
    fn rejects_missing_malformed_or_wrong_vcp_output() {
        for output in [
            "",
            "VCP 10 ERR",
            "VCP 10 C 50",
            "VCP 10 C nope 100",
            "VCP 60 SNC xgg",
        ] {
            assert!(parse_vcp(output, "10", "C").is_err());
        }
    }

    fn shell(script: &str) -> Command {
        #[cfg(windows)]
        let mut command = Command::new("powershell.exe");
        #[cfg(windows)]
        command.args(["-NoProfile", "-Command", script]);
        #[cfg(not(windows))]
        let mut command = Command::new("sh");
        #[cfg(not(windows))]
        command.args(["-c", script]);
        command
    }

    #[test]
    fn captures_failure_and_missing_executable() {
        #[cfg(windows)]
        let script = "[Console]::Error.WriteLine('monitor asleep'); exit 7";
        #[cfg(not(windows))]
        let script = "echo 'monitor asleep' >&2; exit 7";
        let error = run_command(&mut shell(script), Duration::from_secs(5)).unwrap_err();
        assert!(error.contains("monitor asleep"), "{error}");
        assert!(run_command(
            &mut Command::new("nonexistent-vcp-test-program"),
            Duration::from_secs(1)
        )
        .is_err());
    }

    #[test]
    fn kills_and_reaps_timed_out_command() {
        #[cfg(windows)]
        let script = "Start-Sleep -Seconds 10";
        #[cfg(not(windows))]
        let script = "exec sleep 10";
        let started = Instant::now();
        let error = run_command(&mut shell(script), Duration::from_millis(100)).unwrap_err();
        assert!(error.contains("timed out"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn validates_after_writing_and_stops_at_first_matching_read() {
        use std::collections::VecDeque;
        let now = Instant::now();
        let mut responses = VecDeque::from([Ok(15), Ok(16), Ok(15), Ok(15)]);
        let mut requests = Vec::new();
        let result = switch_input_with(
            Input::One,
            now + SWITCH_VALIDATION_DURATION,
            |request, deadline| {
                assert_eq!(deadline, now + SWITCH_VALIDATION_DURATION);
                requests.push(request);
                responses.pop_front().unwrap()
            },
            || now,
            || false,
        );
        assert_eq!(result, Ok(15));
        assert_eq!(
            requests,
            [
                Request::SetInput(Input::One),
                Request::ReadInput,
                Request::SetInput(Input::One),
                Request::ReadInput,
            ]
        );
        assert!(responses.is_empty());
    }

    #[test]
    fn retries_write_and_read_errors_but_can_confirm_after_a_failed_write() {
        use std::collections::VecDeque;
        let now = Instant::now();
        for responses in [
            vec![Err(CommandError::Failed("write failed".into())), Ok(16)],
            vec![
                Err(CommandError::Failed("write failed".into())),
                Err(CommandError::Failed("read failed".into())),
                Ok(16),
                Ok(16),
            ],
        ] {
            let mut responses = VecDeque::from(responses);
            assert_eq!(
                switch_input_with(
                    Input::Two,
                    now + SWITCH_VALIDATION_DURATION,
                    |_, _| responses.pop_front().unwrap(),
                    || now,
                    || false,
                ),
                Ok(16)
            );
            assert!(responses.is_empty());
        }
    }

    #[test]
    fn retries_use_one_45_second_budget_and_do_not_start_commands_at_expiry() {
        use std::cell::Cell;
        let start = Instant::now();
        let clock = Cell::new(start);
        let mut requests = Vec::new();
        let mut budgets = Vec::new();
        let result = switch_input_with(
            Input::Two,
            start + SWITCH_VALIDATION_DURATION,
            |request, deadline| {
                requests.push(request);
                budgets.push(deadline.duration_since(clock.get()));
                clock.set((clock.get() + Duration::from_secs(10)).min(deadline));
                Ok(15)
            },
            || clock.get(),
            || false,
        );
        let Err(CommandError::Failed(error)) = result else {
            panic!("expected validation timeout");
        };
        assert!(error.contains("45 seconds"), "{error}");
        assert_eq!(requests.len(), 5);
        assert_eq!(budgets, [45, 35, 25, 15, 5].map(Duration::from_secs));
        assert_eq!(clock.get(), start + SWITCH_VALIDATION_DURATION);
    }

    #[test]
    fn expired_window_starts_no_commands_and_late_matching_response_is_not_success() {
        use std::cell::Cell;
        let now = Instant::now();
        assert!(matches!(
            switch_input_with(
                Input::One,
                now,
                |_, _| panic!("command started after expiry"),
                || now,
                || false,
            ),
            Err(CommandError::Failed(_))
        ));

        let clock = Cell::new(now);
        let result = switch_input_with(
            Input::One,
            now + SWITCH_VALIDATION_DURATION,
            |request, deadline| {
                if request == Request::ReadInput {
                    clock.set(deadline);
                }
                Ok(15)
            },
            || clock.get(),
            || false,
        );
        assert!(matches!(result, Err(CommandError::Failed(_))));
    }

    #[test]
    fn superseded_switch_stops_before_reading_or_accepting_an_old_result() {
        use std::cell::Cell;
        let now = Instant::now();
        for cancel_on in [Request::SetInput(Input::One), Request::ReadInput] {
            let canceled = Cell::new(false);
            let mut requests = Vec::new();
            let result = switch_input_with(
                Input::One,
                now + SWITCH_VALIDATION_DURATION,
                |request, _| {
                    requests.push(request);
                    canceled.set(request == cancel_on);
                    Ok(15)
                },
                || now,
                || canceled.get(),
            );
            assert_eq!(result, Err(CommandError::Superseded));
            assert_eq!(requests.last(), Some(&cancel_on));
        }
    }

    #[test]
    fn cancels_and_reaps_running_command_without_waiting_for_its_timeout() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        #[cfg(windows)]
        let script = "Start-Sleep -Seconds 10";
        #[cfg(not(windows))]
        let script = "exec sleep 10";
        let canceled = Arc::new(AtomicBool::new(false));
        let signal = canceled.clone();
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(500));
            signal.store(true, Ordering::SeqCst);
        });
        let started = Instant::now();
        let result = run_command_until(
            &mut shell(script),
            started + Duration::from_secs(5),
            &|| canceled.load(Ordering::SeqCst),
        );
        canceller.join().unwrap();
        assert_eq!(result, Err(CommandError::Superseded));
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn g9_readback_stops_each_switch_after_one_write_and_one_read() {
        let now = Instant::now();
        for input in [Input::One, Input::Two] {
            let mut requests = Vec::new();
            let result = switch_input_with(
                input,
                now + SWITCH_VALIDATION_DURATION,
                |request, _| {
                    requests.push(request);
                    match requests.len() {
                        1 => {
                            assert_eq!(request, Request::SetInput(input));
                            Ok(input.value())
                        }
                        2 => {
                            assert_eq!(request, Request::ReadInput);
                            Ok(input.reported_value())
                        }
                        _ => panic!("retried after the G9 reported the requested input"),
                    }
                },
                || now,
                || false,
            );
            assert_eq!(result, Ok(input.reported_value()));
            assert_eq!(requests.len(), 2);
        }
    }

    #[test]
    fn g9_transition_errors_and_old_input_readback_are_not_false_success() {
        use std::collections::VecDeque;
        let now = Instant::now();
        let mut responses = VecDeque::from([
            Ok(0x0f),
            Ok(0x04),
            Err(CommandError::Failed("Display not found".into())),
            Err(CommandError::Failed(
                "unexpected getvcp 60 output: VCP 60 ERR".into(),
            )),
            Ok(0x0f),
            Ok(0x03),
        ]);
        let mut requests = Vec::new();
        let result = switch_input_with(
            Input::One,
            now + SWITCH_VALIDATION_DURATION,
            |request, _| {
                requests.push(request);
                responses.pop_front().unwrap()
            },
            || now,
            || false,
        );
        assert_eq!(result, Ok(0x03));
        assert_eq!(requests.len(), 6);
        assert!(responses.is_empty());

        let mut responses = VecDeque::from([Ok(0x10), Ok(0x03), Ok(0x10), Ok(0x04)]);
        assert_eq!(
            switch_input_with(
                Input::Two,
                now + SWITCH_VALIDATION_DURATION,
                |_, _| responses.pop_front().unwrap(),
                || now,
                || false,
            ),
            Ok(0x04)
        );
        assert!(responses.is_empty());
    }
}
