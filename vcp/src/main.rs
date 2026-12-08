mod controller;
mod ddc;
mod debug;
#[cfg(any(target_os = "linux", test))]
mod display;
#[cfg(target_os = "linux")]
mod hardware;

use clap::Parser;
use controller::{Button, Controller, Request};
use ddc::{CommandError, Ddc};
use std::error::Error;
use std::io;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Parser, Debug)]
#[command(
    author,
    version,
    about = "Two-button DDC controller with Waveshare LCD feedback"
)]
struct Args {
    /// Legacy background mode. Prefer the supplied systemd service.
    #[arg(short, long)]
    daemonize: bool,
    /// Run without GPIO, LCD, or a real monitor (1/2 selects input, +/- adjusts brightness).
    #[arg(long)]
    simulate: bool,
    /// Use backlight feedback only, without initializing SPI or the LCD.
    #[arg(long)]
    no_lcd: bool,
    #[arg(long, default_value = "ddcutil")]
    ddcutil: String,
    /// Select the HDMI DDC I2C bus explicitly.
    #[arg(long)]
    bus: Option<u8>,
    #[arg(long, default_value = "5", value_parser = clap::value_parser!(u64).range(1..=60))]
    timeout_secs: u64,
}

enum Event {
    Button(Button),
    Complete(Request, Result<u16, String>),
    Superseded(Request),
    Quit,
}

struct Work {
    request: Request,
    generation: usize,
}

trait Feedback {
    fn update(&mut self, state: &Controller) -> Result<(), Box<dyn Error>>;
    fn backlight(&mut self, on: bool);
}

struct Console;

impl Feedback for Console {
    fn update(&mut self, state: &Controller) -> Result<(), Box<dyn Error>> {
        println!(
            "page={:?} input={:?} requested={:?} brightness={:?} requested={:?} status={:?} error={:?}",
            state.page,
            state.input.map(controller::Input::label),
            state.requested_input().map(controller::Input::label),
            state.brightness,
            state.desired_brightness,
            state.status,
            state.error
        );
        match state.page {
            debug::Page::Status => {}
            debug::Page::Command => {
                println!("DDC COMMAND\n{}", debug::command_lines(state).join("\n"));
            }
            debug::Page::Error => {
                println!(
                    "LAST DDC ERROR {}/{}\n{}",
                    state.error_page + 1,
                    debug::error_page_count(state),
                    debug::visible_error_lines(state).join("\n")
                );
            }
        }
        Ok(())
    }

    fn backlight(&mut self, on: bool) {
        println!("Backlight: {}", if on { "on" } else { "off" });
    }
}

fn worker(
    requests: Receiver<Work>,
    events: SyncSender<Event>,
    args: &Args,
    switch_generation: Arc<AtomicUsize>,
) -> thread::JoinHandle<()> {
    let ddc = Ddc {
        executable: args.ddcutil.clone(),
        bus: args.bus,
        timeout: Duration::from_secs(args.timeout_secs),
    };
    let simulate = args.simulate;
    thread::spawn(move || {
        let mut brightness = 50;
        let mut input = controller::Input::One.reported_value();
        for work in requests {
            let request = work.request;
            let canceled = || switch_generation.load(Ordering::SeqCst) != work.generation;
            let result = if simulate {
                let mut execute = |request, deadline: Instant| {
                    thread::sleep(
                        Duration::from_millis(250)
                            .min(deadline.saturating_duration_since(Instant::now())),
                    );
                    if Instant::now() >= deadline {
                        return Err(CommandError::Failed(
                            "simulated command deadline expired".into(),
                        ));
                    }
                    Ok(match request {
                        Request::ReadBrightness => brightness,
                        Request::ReadInput => input,
                        Request::SetBrightness(value) => {
                            brightness = value;
                            value
                        }
                        Request::SetInput(value) => {
                            input = value.reported_value();
                            value.value()
                        }
                    })
                };
                if let Request::SetInput(input) = request {
                    ddc::switch_input_with(
                        input,
                        Instant::now() + ddc::SWITCH_VALIDATION_DURATION,
                        execute,
                        Instant::now,
                        canceled,
                    )
                } else {
                    execute(request, Instant::now() + ddc.timeout)
                }
            } else {
                ddc.execute(request, canceled)
            };
            let event = match result {
                Ok(value) => Event::Complete(request, Ok(value)),
                Err(CommandError::Failed(error)) => Event::Complete(request, Err(error)),
                Err(CommandError::Superseded) => Event::Superseded(request),
            };
            if events.send(event).is_err() {
                break;
            }
        }
    })
}

fn console_buttons(events: SyncSender<Event>) {
    thread::spawn(move || {
        println!("Enter 1, 2, +, -, u (page up), d (page down), or q, then Return.");
        for line in io::stdin().lines() {
            let line = match line {
                Ok(line) => line,
                Err(error) => {
                    eprintln!("Cannot read console: {error}");
                    break;
                }
            };
            for character in line.chars() {
                let event = match character {
                    '1' => Event::Button(Button::InputOne),
                    '2' => Event::Button(Button::InputTwo),
                    '+' => Event::Button(Button::Brighter),
                    '-' => Event::Button(Button::Dimmer),
                    'u' => Event::Button(Button::PageUp),
                    'd' => Event::Button(Button::PageDown),
                    'q' => Event::Quit,
                    _ => continue,
                };
                if events.send(event).is_err() {
                    return;
                }
            }
        }
        if let Err(error) = events.send(Event::Quit) {
            eprintln!("Console event receiver closed: {error}");
        }
    });
}

fn run(
    mut feedback: Box<dyn Feedback>,
    events: Receiver<Event>,
    requests: SyncSender<Work>,
    switch_generation: Arc<AtomicUsize>,
) -> Result<(), Box<dyn Error>> {
    let mut state = Controller::new(Instant::now());
    feedback.update(&state)?;
    feedback.backlight(true);
    loop {
        if let Some(request) = state.next_request() {
            requests.send(Work {
                request,
                generation: switch_generation.load(Ordering::SeqCst),
            })?;
            feedback.update(&state)?;
        }
        let event = if let Some(deadline) = state.next_deadline() {
            match events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(event) => Some(event),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return Err("event channel closed".into()),
            }
        } else {
            Some(events.recv()?)
        };
        let now = Instant::now();
        let was_on = state.backlight_until.is_some();
        let received_event = event.is_some();
        let timer_changed = state.process_timers(now);
        match event {
            Some(Event::Button(button)) => {
                if matches!(button, Button::InputOne | Button::InputTwo) {
                    switch_generation.fetch_add(1, Ordering::SeqCst);
                }
                state.press(button, now);
            }
            Some(Event::Complete(request, result)) => state.complete(request, result, now),
            Some(Event::Superseded(request)) => state.supersede(request),
            Some(Event::Quit) => {
                feedback.backlight(false);
                switch_generation.fetch_add(1, Ordering::SeqCst);
                return Ok(());
            }
            None => {}
        }
        let is_on = state.backlight_until.is_some();
        if received_event || timer_changed {
            feedback.update(&state)?;
        }
        if was_on != is_on {
            feedback.backlight(is_on);
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let args = Args::parse();
    if args.daemonize {
        #[cfg(target_os = "linux")]
        daemonize::Daemonize::new()
            .stdout(std::fs::File::create("vcp.log")?)
            .stderr(std::fs::File::create("vcp.err")?)
            .start()?;
        #[cfg(not(target_os = "linux"))]
        return Err("--daemonize is only supported on Linux".into());
    }
    let (events_tx, events_rx) = mpsc::sync_channel(32);
    let (requests_tx, requests_rx) = mpsc::sync_channel(1);
    let feedback: Box<dyn Feedback> = if args.simulate {
        console_buttons(events_tx.clone());
        Box::new(Console)
    } else {
        #[cfg(target_os = "linux")]
        {
            Box::new(hardware::Hardware::new(events_tx.clone(), !args.no_lcd)?)
        }
        #[cfg(not(target_os = "linux"))]
        return Err("GPIO hardware requires Linux; use --simulate on this host".into());
    };
    let switch_generation = Arc::new(AtomicUsize::new(0));
    let worker_handle = worker(requests_rx, events_tx, &args, switch_generation.clone());
    let result = run(feedback, events_rx, requests_tx, switch_generation.clone());
    switch_generation.fetch_add(1, Ordering::SeqCst);
    worker_handle.join().map_err(|_| "DDC worker panicked")?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use controller::Input;

    #[derive(Debug, PartialEq, Eq)]
    struct Snapshot {
        input: Option<Input>,
        requested_input: Option<Input>,
        brightness: Option<u16>,
        desired_brightness: Option<u16>,
    }

    struct RecordingFeedback(mpsc::Sender<Snapshot>);

    impl Feedback for RecordingFeedback {
        fn update(&mut self, state: &Controller) -> Result<(), Box<dyn Error>> {
            self.0.send(Snapshot {
                input: state.input,
                requested_input: state.requested_input(),
                brightness: state.brightness,
                desired_brightness: state.desired_brightness,
            })?;
            Ok(())
        }

        fn backlight(&mut self, _on: bool) {}
    }

    #[test]
    fn event_loop_processes_buttons_while_ddc_request_is_pending() {
        let (events_tx, events_rx) = mpsc::sync_channel(32);
        let (requests_tx, requests_rx) = mpsc::sync_channel(1);
        let (snapshots_tx, snapshots_rx) = mpsc::channel();
        let event_loop = thread::spawn(move || {
            run(
                Box::new(RecordingFeedback(snapshots_tx)),
                events_rx,
                requests_tx,
                Arc::new(AtomicUsize::new(0)),
            )
            .unwrap();
        });
        let timeout = Duration::from_secs(3);
        assert_eq!(
            requests_rx.recv_timeout(timeout).unwrap().request,
            Request::ReadBrightness
        );
        events_tx
            .send(Event::Complete(Request::ReadBrightness, Ok(50)))
            .unwrap();
        assert_eq!(
            requests_rx.recv_timeout(timeout).unwrap().request,
            Request::ReadInput
        );
        events_tx
            .send(Event::Complete(Request::ReadInput, Ok(0x0f)))
            .unwrap();
        events_tx.send(Event::Button(Button::InputTwo)).unwrap();
        let request = requests_rx.recv_timeout(timeout).unwrap().request;
        assert_eq!(request, Request::SetInput(Input::Two));
        events_tx.send(Event::Button(Button::Brighter)).unwrap();
        loop {
            let snapshot = snapshots_rx.recv_timeout(timeout).unwrap();
            if snapshot.desired_brightness == Some(55) {
                assert_eq!(snapshot.input, Some(Input::One));
                assert_eq!(snapshot.brightness, Some(50));
                break;
            }
        }
        assert!(requests_rx.try_recv().is_err());
        events_tx.send(Event::Complete(request, Ok(0x10))).unwrap();
        let request = requests_rx.recv_timeout(timeout).unwrap().request;
        assert_eq!(request, Request::SetBrightness(55));
        events_tx.send(Event::Complete(request, Ok(55))).unwrap();
        events_tx.send(Event::Quit).unwrap();
        event_loop.join().unwrap();
    }

    #[test]
    fn new_input_press_cancels_old_generation_and_dispatches_latest_selection() {
        for (button, target) in [
            (Button::InputOne, Input::One),
            (Button::InputTwo, Input::Two),
        ] {
            let (events_tx, events_rx) = mpsc::sync_channel(32);
            let (requests_tx, requests_rx) = mpsc::sync_channel(1);
            let (snapshots_tx, snapshots_rx) = mpsc::channel();
            let generation = Arc::new(AtomicUsize::new(0));
            let signal = generation.clone();
            let event_loop = thread::spawn(move || {
                run(
                    Box::new(RecordingFeedback(snapshots_tx)),
                    events_rx,
                    requests_tx,
                    signal,
                )
                .unwrap();
            });
            let timeout = Duration::from_secs(3);
            let startup = requests_rx.recv_timeout(timeout).unwrap();
            assert_eq!(startup.request, Request::ReadBrightness);
            events_tx
                .send(Event::Complete(startup.request, Ok(50)))
                .unwrap();
            let startup = requests_rx.recv_timeout(timeout).unwrap();
            assert_eq!(startup.request, Request::ReadInput);
            events_tx
                .send(Event::Complete(startup.request, Ok(15)))
                .unwrap();
            events_tx.send(Event::Button(Button::InputTwo)).unwrap();
            let old = requests_rx.recv_timeout(timeout).unwrap();
            assert_eq!(old.request, Request::SetInput(Input::Two));
            assert_eq!(old.generation, 1);
            events_tx.send(Event::Button(button)).unwrap();
            loop {
                let snapshot = snapshots_rx.recv_timeout(timeout).unwrap();
                if generation.load(Ordering::SeqCst) == 2
                    && snapshot.requested_input == Some(target)
                {
                    break;
                }
            }
            events_tx.send(Event::Superseded(old.request)).unwrap();
            let latest = requests_rx.recv_timeout(timeout).unwrap();
            assert_eq!(latest.request, Request::SetInput(target));
            assert_eq!(latest.generation, 2);
            events_tx
                .send(Event::Complete(latest.request, Ok(target.value())))
                .unwrap();
            events_tx.send(Event::Quit).unwrap();
            event_loop.join().unwrap();
        }
    }
}
