use crate::controller::Request;
use std::io::Read;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub struct Ddc {
    pub executable: String,
    pub bus: Option<u8>,
    pub timeout: Duration,
}

impl Ddc {
    pub fn execute(&self, request: Request) -> Result<u16, String> {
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
        let output = run_command(&mut command, self.timeout)?;
        match request {
            Request::ReadBrightness => {
                let (current, maximum) = parse_vcp(&output, "10", "C")?;
                if maximum != Some(100) || current > 100 {
                    return Err(format!("unsupported brightness range: {output}"));
                }
                Ok(current)
            }
            Request::ReadInput => parse_vcp(&output, "60", "SNC").map(|(current, _)| current),
            Request::SetBrightness(value) => Ok(value),
            Request::SetInput(input) => Ok(input.value()),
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

fn run_command(command: &mut Command, timeout: Duration) -> Result<String, String> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot start {command:?}: {error}"))?;
    let stdout = child.stdout.take().ok_or("missing child stdout")?;
    let stderr = child.stderr.take().ok_or("missing child stderr")?;
    let stdout_reader = thread::spawn(move || read_pipe(stdout));
    let stderr_reader = thread::spawn(move || read_pipe(stderr));
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if started.elapsed() < timeout => thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let kill = child.kill();
                let wait = child.wait();
                break Err(format!(
                    "DDC command timed out after {timeout:?} (kill: {kill:?}, wait: {wait:?})"
                ));
            }
            Err(error) => {
                let kill = child.kill();
                let wait = child.wait();
                break Err(format!(
                    "cannot wait for DDC command: {error} (kill: {kill:?}, wait: {wait:?})"
                ));
            }
        }
    };
    let stdout = stdout_reader
        .join()
        .map_err(|_| "stdout reader panicked")??;
    let stderr = stderr_reader
        .join()
        .map_err(|_| "stderr reader panicked")??;
    let status = status?;
    if !status.success() {
        return Err(format!(
            "{command:?} exited {status}: stderr={}; stdout={}",
            String::from_utf8_lossy(&stderr).trim(),
            String::from_utf8_lossy(&stdout).trim()
        ));
    }
    if !stderr.is_empty() {
        eprintln!(
            "DDC diagnostic: {}",
            String::from_utf8_lossy(&stderr).trim()
        );
    }
    String::from_utf8(stdout).map_err(|error| format!("invalid DDC output: {error}"))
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
}
