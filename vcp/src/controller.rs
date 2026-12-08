use crate::debug::{self, CommandRecord, Page};
use std::time::{Duration, Instant};

pub const FLASH_DURATION: Duration = Duration::from_secs(1);
pub const ERROR_DURATION: Duration = Duration::from_secs(5);
pub const KEY_DISPLAY_DURATION: Duration = Duration::from_secs(60);
pub const DOUBLE_CLICK_DURATION: Duration = Duration::from_millis(300);
#[cfg(any(target_os = "linux", test))]
pub const DEBOUNCE_DURATION: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    One,
    Two,
}

impl Input {
    pub fn value(self) -> u16 {
        match self {
            Self::One => 0x0f,
            Self::Two => 0x10,
        }
    }

    pub fn reported_value(self) -> u16 {
        // The G9's read-back codes differ from its working input-selection write codes.
        match self {
            Self::One => 0x03,
            Self::Two => 0x04,
        }
    }

    pub fn matches_reported(self, value: u16) -> bool {
        value == self.reported_value() || value == self.value()
    }

    pub fn from_reported(value: u16) -> Option<Self> {
        [Self::One, Self::Two]
            .into_iter()
            .find(|input| input.matches_reported(value))
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::One => "1",
            Self::Two => "2",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    InputOne,
    InputTwo,
    Dimmer,
    Brighter,
    PageUp,
    PageDown,
}

#[cfg(any(target_os = "linux", test))]
impl Button {
    fn index(self) -> usize {
        match self {
            Self::InputOne => 0,
            Self::InputTwo => 1,
            Self::Dimmer => 2,
            Self::Brighter => 3,
            Self::PageUp => 4,
            Self::PageDown => 5,
        }
    }
}

#[derive(Default)]
#[cfg(any(target_os = "linux", test))]
pub struct Debouncer {
    last_press: [Option<Instant>; 6],
}

#[cfg(any(target_os = "linux", test))]
impl Debouncer {
    pub fn accept(&mut self, button: Button, now: Instant) -> bool {
        let last = &mut self.last_press[button.index()];
        if last.is_some_and(|previous| now.duration_since(previous) < DEBOUNCE_DURATION) {
            return false;
        }
        *last = Some(now);
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    ReadBrightness,
    ReadInput,
    SetBrightness(u16),
    SetInput(Input),
}

impl Request {
    pub fn feature(self) -> &'static str {
        match self {
            Self::ReadBrightness | Self::SetBrightness(_) => "10",
            Self::ReadInput | Self::SetInput(_) => "60",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Starting,
    Working,
    Ready,
    Error,
}

struct BrightnessAdjustment {
    delta: i16,
    minimum: i16,
    maximum: i16,
}

impl BrightnessAdjustment {
    fn new() -> Self {
        Self {
            delta: 0,
            minimum: 0,
            maximum: 100,
        }
    }

    fn press(&mut self, delta: i16) {
        // Compose clamped steps without retaining an unbounded queue of presses.
        self.delta = (self.delta + delta).clamp(-100, 100);
        self.minimum = (self.minimum + delta).clamp(0, 100);
        self.maximum = (self.maximum + delta).clamp(0, 100);
    }

    fn apply(&self, brightness: u16) -> u16 {
        (brightness as i16 + self.delta).clamp(self.minimum, self.maximum) as u16
    }
}

#[derive(Clone, Copy)]
struct BrightnessClick {
    button: Button,
    deadline: Instant,
}

pub struct Controller {
    pub input: Option<Input>,
    pub brightness: Option<u16>,
    pub desired_input: Option<Input>,
    pub desired_brightness: Option<u16>,
    pub status: Status,
    pub error: Option<String>,
    pub backlight_until: Option<Instant>,
    pub page: Page,
    pub error_page: usize,
    pub last_command: Option<CommandRecord>,
    pub last_error: Option<String>,
    in_flight: Option<Request>,
    read_brightness: bool,
    read_input: bool,
    brightness_adjustment: Option<BrightnessAdjustment>,
    error_feature: Option<&'static str>,
    brightness_click: Option<BrightnessClick>,
}

impl Controller {
    pub fn new(now: Instant) -> Self {
        Self {
            input: None,
            brightness: None,
            desired_input: None,
            desired_brightness: None,
            status: Status::Starting,
            error: None,
            backlight_until: Some(now + FLASH_DURATION),
            page: Page::Status,
            error_page: 0,
            last_command: None,
            last_error: None,
            in_flight: None,
            read_brightness: true,
            read_input: true,
            brightness_adjustment: None,
            error_feature: None,
            brightness_click: None,
        }
    }

    pub fn press(&mut self, button: Button, now: Instant) {
        self.process_brightness_timer(now);
        self.flash(now, KEY_DISPLAY_DURATION);
        match button {
            Button::InputOne => self.desired_input = Some(Input::One),
            Button::InputTwo => self.desired_input = Some(Input::Two),
            Button::PageUp => self.navigate(false),
            Button::PageDown => self.navigate(true),
            Button::Dimmer | Button::Brighter => {
                if let Some(click) = self.brightness_click.take() {
                    if click.button == button {
                        self.adjust_brightness(button, 50);
                        return;
                    }
                    self.adjust_brightness(click.button, 5);
                }
                self.brightness_click = Some(BrightnessClick {
                    button,
                    deadline: now + DOUBLE_CLICK_DURATION,
                });
            }
        }
    }

    fn navigate(&mut self, forward: bool) {
        let pages = debug::error_page_count(self);
        match (self.page, forward) {
            (Page::Status, true) => self.page = Page::Command,
            (Page::Error, false) if self.error_page == 0 => {
                self.page = Page::Command;
            }
            (Page::Command, true) => {
                self.page = Page::Error;
                self.error_page = 0;
            }
            (Page::Error, true) if self.error_page + 1 < pages => self.error_page += 1,
            (Page::Error, true) | (Page::Command, false) => {
                self.page = Page::Status;
                self.error_page = 0;
            }
            (Page::Status, false) => {
                self.page = Page::Error;
                self.error_page = pages - 1;
            }
            (Page::Error, false) => self.error_page -= 1,
        }
    }

    pub fn active_request(&self) -> Option<Request> {
        self.in_flight
    }

    pub fn requested_input(&self) -> Option<Input> {
        self.desired_input.or(match self.in_flight {
            Some(Request::SetInput(input)) => Some(input),
            _ => None,
        })
    }

    fn adjust_brightness(&mut self, button: Button, step: i16) {
        let delta = if button == Button::Brighter {
            step
        } else {
            -step
        };
        if let Some(value) = self.desired_brightness.or(self.brightness) {
            self.desired_brightness = Some((value as i16 + delta).clamp(0, 100) as u16);
        } else {
            self.brightness_adjustment
                .get_or_insert_with(BrightnessAdjustment::new)
                .press(delta);
            self.read_brightness = true;
        }
    }

    fn process_brightness_timer(&mut self, now: Instant) -> bool {
        match self.brightness_click {
            Some(click) if now >= click.deadline => {
                self.brightness_click = None;
                self.adjust_brightness(click.button, 5);
                true
            }
            _ => false,
        }
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        self.backlight_until
            .into_iter()
            .chain(self.brightness_click.as_ref().map(|click| click.deadline))
            .min()
    }

    pub fn process_timers(&mut self, now: Instant) -> bool {
        let brightness_changed = self.process_brightness_timer(now);
        let was_on = self.backlight_until.is_some();
        self.expire_backlight(now);
        brightness_changed || was_on != self.backlight_until.is_some()
    }

    pub fn next_request(&mut self) -> Option<Request> {
        if self.in_flight.is_some() {
            return None;
        }
        self.desired_brightness = self
            .desired_brightness
            .filter(|value| Some(*value) != self.brightness);
        let request = if let Some(input) = self.desired_input.take() {
            Some(Request::SetInput(input))
        } else if let Some(value) = self.desired_brightness {
            Some(Request::SetBrightness(value))
        } else if self.read_brightness {
            self.read_brightness = false;
            Some(Request::ReadBrightness)
        } else if self.read_input {
            self.read_input = false;
            Some(Request::ReadInput)
        } else {
            None
        };
        if request.is_some() {
            self.in_flight = request;
            self.status = Status::Working;
        }
        request
    }

    pub fn complete(&mut self, request: Request, result: Result<u16, String>, now: Instant) {
        assert_eq!(self.in_flight, Some(request));
        self.in_flight = None;
        self.last_command = Some(CommandRecord {
            request,
            result: result.clone(),
        });
        match result {
            Ok(value) => {
                println!("DDC {request:?}: {value}");
                match request {
                    Request::ReadBrightness => {
                        self.brightness = Some(value);
                        if let Some(adjustment) = self.brightness_adjustment.take() {
                            self.desired_brightness = Some(adjustment.apply(value));
                        }
                        // A press during the read is satisfied by this result.
                        self.read_brightness = false;
                    }
                    Request::SetBrightness(target) => {
                        self.brightness = Some(value);
                        if self.desired_brightness == Some(target) {
                            self.desired_brightness = None;
                        }
                    }
                    Request::ReadInput | Request::SetInput(_) => {
                        self.input = Input::from_reported(value);
                    }
                }
                if self.error_feature == Some(request.feature()) {
                    self.error = None;
                    self.error_feature = None;
                }
                self.status = if self.error.is_some() {
                    Status::Error
                } else {
                    Status::Ready
                };
                self.flash(now, FLASH_DURATION);
            }
            Err(error) => {
                eprintln!("DDC {request:?}: {error}");
                self.last_error = Some(format!("{}: {error}", debug::request_label(request)));
                self.error_page = 0;
                match request {
                    Request::SetBrightness(value) if self.desired_brightness == Some(value) => {
                        self.desired_brightness = None;
                    }
                    Request::ReadBrightness => {
                        self.brightness_adjustment = None;
                        self.read_brightness = false;
                    }
                    _ => {}
                }
                self.error = Some(error);
                self.error_feature = Some(request.feature());
                self.status = Status::Error;
                self.flash(now, ERROR_DURATION);
            }
        }
    }

    pub fn supersede(&mut self, request: Request) {
        assert_eq!(self.in_flight, Some(request));
        self.in_flight = None;
        self.status = if self.error.is_some() {
            Status::Error
        } else {
            Status::Ready
        };
        println!("DDC {request:?}: superseded by a newer input press");
    }

    fn flash(&mut self, now: Instant, duration: Duration) {
        let deadline = now + duration;
        self.backlight_until = Some(
            self.backlight_until
                .map_or(deadline, |old| old.max(deadline)),
        );
    }

    pub fn expire_backlight(&mut self, now: Instant) {
        if self.backlight_until.is_some_and(|deadline| now >= deadline) {
            self.backlight_until = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debounce_is_per_button_and_accepts_boundary() {
        let now = Instant::now();
        let mut debounce = Debouncer::default();
        assert!(debounce.accept(Button::InputOne, now));
        assert!(!debounce.accept(Button::InputOne, now + Duration::from_millis(99)));
        assert!(debounce.accept(Button::InputTwo, now));
        assert!(debounce.accept(Button::InputOne, now + DEBOUNCE_DURATION));
    }

    #[test]
    fn new_press_replaces_flash_deadline() {
        let now = Instant::now();
        let mut state = Controller::new(now);
        state.press(Button::InputOne, now + Duration::from_millis(700));
        state.expire_backlight(now + Duration::from_millis(60699));
        assert!(state.backlight_until.is_some());
        state.expire_backlight(now + Duration::from_millis(60700));
        assert!(state.backlight_until.is_none());
    }

    #[test]
    fn slow_command_coalesces_latest_input_without_blocking_flash() {
        let now = Instant::now();
        let mut state = Controller::new(now);
        state.press(Button::InputOne, now);
        assert_eq!(state.next_request(), Some(Request::SetInput(Input::One)));
        state.press(Button::InputTwo, now + Duration::from_secs(2));
        assert_eq!(state.next_request(), None);
        assert_eq!(state.desired_input, Some(Input::Two));
        assert_eq!(state.backlight_until, Some(now + Duration::from_secs(62)));
        state.complete(Request::SetInput(Input::One), Ok(0x0f), now);
        assert_eq!(state.next_request(), Some(Request::SetInput(Input::Two)));
    }

    #[test]
    fn failed_write_preserves_confirmed_state_and_does_not_retry_forever() {
        let now = Instant::now();
        let mut state = Controller::new(now);
        state.input = Some(Input::One);
        state.press(Button::InputTwo, now);
        let request = state.next_request().unwrap();
        state.complete(request, Err("monitor asleep".into()), now);
        assert_eq!(state.input, Some(Input::One));
        assert_eq!(state.desired_input, None);
        assert_eq!(state.status, Status::Error);
        assert_eq!(state.backlight_until, Some(now + KEY_DISPLAY_DURATION));
        assert_eq!(state.next_request(), Some(Request::ReadBrightness));
    }

    #[test]
    fn brightness_is_clamped_and_only_confirmed_on_success() {
        let now = Instant::now();
        let mut state = Controller::new(now);
        state.brightness = Some(90);
        state.press(Button::Brighter, now);
        state.press(Button::Brighter, now);
        assert_eq!(state.desired_brightness, Some(100));
        assert_eq!(state.brightness, Some(90));
        let request = state.next_request().unwrap();
        state.complete(request, Err("write failed".into()), now);
        assert_eq!(state.brightness, Some(90));
        state.press(Button::Dimmer, now);
        state.process_timers(now + DOUBLE_CLICK_DURATION);
        assert_eq!(state.desired_brightness, Some(85));
        for _ in 0..5 {
            state.press(Button::Dimmer, now + DOUBLE_CLICK_DURATION);
        }
        assert_eq!(state.desired_brightness, Some(0));
    }

    #[test]
    fn unknown_brightness_is_read_before_relative_adjustment() {
        let now = Instant::now();
        let mut state = Controller::new(now);
        assert_eq!(state.next_request(), Some(Request::ReadBrightness));
        state.press(Button::Dimmer, now);
        state.complete(Request::ReadBrightness, Ok(60), now);
        assert_eq!(state.brightness, Some(60));
        state.process_timers(now + DOUBLE_CLICK_DURATION);
        assert_eq!(state.next_request(), Some(Request::SetBrightness(55)));
    }

    #[test]
    fn unrelated_startup_success_does_not_hide_brightness_error() {
        let now = Instant::now();
        let mut state = Controller::new(now);
        let request = state.next_request().unwrap();
        state.complete(request, Err("brightness unavailable".into()), now);
        assert_eq!(state.next_request(), Some(Request::ReadInput));
        state.complete(Request::ReadInput, Ok(0x0f), now);
        assert_eq!(state.status, Status::Error);
        assert!(state.error.is_some());
        state.press(Button::Brighter, now);
        state.process_timers(now + DOUBLE_CLICK_DURATION);
        assert_eq!(state.next_request(), Some(Request::ReadBrightness));
        state.complete(Request::ReadBrightness, Ok(50), now);
        assert!(state.error.is_none());
        assert_eq!(state.next_request(), Some(Request::SetBrightness(55)));
    }

    #[test]
    fn failed_obsolete_request_does_not_discard_newer_request() {
        let now = Instant::now();
        let mut state = Controller::new(now);
        state.press(Button::InputOne, now);
        let request = state.next_request().unwrap();
        state.press(Button::InputTwo, now);
        state.complete(request, Err("first write failed".into()), now);
        assert_eq!(state.next_request(), Some(Request::SetInput(Input::Two)));
    }

    #[test]
    fn unknown_brightness_preserves_step_clamping_at_both_limits() {
        let now = Instant::now();
        for (initial, first, second, expected) in [
            (98, Button::Brighter, Button::Dimmer, 95),
            (2, Button::Dimmer, Button::Brighter, 5),
        ] {
            let mut state = Controller::new(now);
            state.press(first, now);
            state.press(second, now);
            state.process_timers(now + DOUBLE_CLICK_DURATION);
            assert_eq!(state.next_request(), Some(Request::ReadBrightness));
            state.complete(Request::ReadBrightness, Ok(initial), now);
            assert_eq!(state.next_request(), Some(Request::SetBrightness(expected)));
        }
    }

    #[test]
    fn bounded_brightness_adjustments_match_sequential_presses() {
        for sequence in 0..4096 {
            let mut adjustment = BrightnessAdjustment::new();
            let mut expected: Vec<i16> = (0..=100).collect();
            for step in 0..6 {
                let delta = match (sequence >> (step * 2)) & 3 {
                    0 => -50,
                    1 => -5,
                    2 => 5,
                    _ => 50,
                };
                adjustment.press(delta);
                for value in &mut expected {
                    *value = (*value + delta).clamp(0, 100);
                }
            }
            for (initial, expected) in expected.into_iter().enumerate() {
                assert_eq!(adjustment.apply(initial as u16), expected as u16);
            }
        }
    }

    fn idle_controller(now: Instant, brightness: u16) -> Controller {
        let mut state = Controller::new(now);
        state.brightness = Some(brightness);
        state.read_brightness = false;
        state.read_input = false;
        state
    }

    #[test]
    fn single_click_waits_exactly_300_ms_and_changes_five_points() {
        let now = Instant::now();
        for (button, expected) in [(Button::Brighter, 55), (Button::Dimmer, 45)] {
            let mut state = idle_controller(now, 50);
            state.press(button, now);
            assert_eq!(state.next_deadline(), Some(now + DOUBLE_CLICK_DURATION));
            assert_eq!(state.next_request(), None);
            assert!(!state.process_timers(now + Duration::from_millis(299)));
            assert_eq!(state.next_request(), None);
            assert!(state.process_timers(now + DOUBLE_CLICK_DURATION));
            assert_eq!(state.next_request(), Some(Request::SetBrightness(expected)));
        }
    }

    #[test]
    fn double_click_sends_one_fifty_point_change_without_intermediate_write() {
        let now = Instant::now();
        for (button, initial, expected) in [
            (Button::Brighter, 20, 70),
            (Button::Dimmer, 80, 30),
            (Button::Brighter, 95, 100),
            (Button::Dimmer, 5, 0),
        ] {
            let mut state = idle_controller(now, initial);
            state.press(button, now);
            assert_eq!(state.next_request(), None);
            state.press(button, now + Duration::from_millis(299));
            assert_eq!(state.next_request(), Some(Request::SetBrightness(expected)));
            assert!(!state.process_timers(now + DOUBLE_CLICK_DURATION));
            assert!(state.brightness_click.is_none());
        }
    }

    #[test]
    fn click_at_window_boundary_starts_a_second_single() {
        let now = Instant::now();
        let mut state = idle_controller(now, 50);
        state.press(Button::Brighter, now);
        state.press(Button::Brighter, now + DOUBLE_CLICK_DURATION);
        assert_eq!(state.desired_brightness, Some(55));
        state.process_timers(now + DOUBLE_CLICK_DURATION * 2);
        assert_eq!(state.next_request(), Some(Request::SetBrightness(60)));
    }

    #[test]
    fn opposite_direction_finishes_single_and_triple_click_is_double_plus_single() {
        let now = Instant::now();
        let mut state = idle_controller(now, 98);
        state.press(Button::Brighter, now);
        state.press(Button::Dimmer, now + Duration::from_millis(100));
        assert_eq!(state.desired_brightness, Some(100));
        state.process_timers(now + Duration::from_millis(400));
        assert_eq!(state.desired_brightness, Some(95));

        let mut state = idle_controller(now, 20);
        state.press(Button::Brighter, now);
        state.press(Button::Brighter, now + Duration::from_millis(100));
        state.press(Button::Brighter, now + Duration::from_millis(200));
        assert_eq!(state.desired_brightness, Some(70));
        state.process_timers(now + Duration::from_millis(500));
        assert_eq!(state.desired_brightness, Some(75));
    }

    #[test]
    fn double_click_works_before_initial_brightness_is_known() {
        let now = Instant::now();
        let mut state = Controller::new(now);
        assert_eq!(state.next_request(), Some(Request::ReadBrightness));
        state.press(Button::Brighter, now);
        state.press(Button::Brighter, now + Duration::from_millis(150));
        state.complete(
            Request::ReadBrightness,
            Ok(20),
            now + Duration::from_millis(200),
        );
        assert_eq!(state.next_request(), Some(Request::SetBrightness(70)));
    }

    #[test]
    fn completion_and_error_do_not_shorten_one_minute_key_timeout() {
        let now = Instant::now();
        for result in [Ok(0x0f), Err("monitor asleep".into())] {
            let mut state = idle_controller(now, 50);
            state.press(Button::InputOne, now);
            let request = state.next_request().unwrap();
            state.complete(request, result, now + Duration::from_secs(2));
            assert_eq!(state.backlight_until, Some(now + KEY_DISPLAY_DURATION));
            state.process_timers(now + Duration::from_millis(59999));
            assert!(state.backlight_until.is_some());
            state.process_timers(now + KEY_DISPLAY_DURATION);
            assert!(state.backlight_until.is_none());
        }
    }

    #[test]
    fn page_navigation_wraps_without_ddc_requests_and_extends_backlight() {
        let now = Instant::now();
        let mut state = idle_controller(now, 50);
        for (button, page) in [
            (Button::PageDown, Page::Command),
            (Button::PageDown, Page::Error),
            (Button::PageDown, Page::Status),
            (Button::PageUp, Page::Error),
            (Button::PageUp, Page::Command),
            (Button::PageUp, Page::Status),
        ] {
            state.press(button, now + Duration::from_secs(2));
            assert_eq!(state.page, page);
            assert_eq!(state.next_request(), None);
            assert_eq!(state.brightness, Some(50));
            assert_eq!(state.backlight_until, Some(now + Duration::from_secs(62)));
        }
    }

    #[test]
    fn navigation_reaches_all_long_error_screens_in_both_directions() {
        let now = Instant::now();
        let mut state = idle_controller(now, 50);
        state.last_error = Some("x".repeat(debug::TEXT_COLUMNS * debug::TEXT_ROWS * 2 + 1));
        state.press(Button::PageDown, now);
        state.press(Button::PageDown, now);
        assert_eq!((state.page, state.error_page), (Page::Error, 0));
        state.press(Button::PageDown, now);
        assert_eq!(state.error_page, 1);
        state.press(Button::PageDown, now);
        assert_eq!(state.error_page, 2);
        state.press(Button::PageDown, now);
        assert_eq!(state.page, Page::Status);
        state.press(Button::PageUp, now);
        assert_eq!((state.page, state.error_page), (Page::Error, 2));
        state.press(Button::PageUp, now);
        assert_eq!(state.error_page, 1);
        state.press(Button::PageUp, now);
        assert_eq!(state.error_page, 0);
        state.press(Button::PageUp, now);
        assert_eq!(state.page, Page::Command);
    }

    #[test]
    fn recovery_retains_last_error_and_new_error_resets_its_page() {
        let now = Instant::now();
        let mut state = idle_controller(now, 50);
        state.press(Button::InputOne, now);
        let request = state.next_request().unwrap();
        state.complete(request, Err("monitor asleep".into()), now);
        let error = state.last_error.clone();
        state.press(Button::InputTwo, now);
        let request = state.next_request().unwrap();
        state.complete(request, Ok(0x10), now);
        assert!(state.error.is_none());
        assert_eq!(state.last_error, error);
        let record = state.last_command.as_ref().unwrap();
        assert_eq!(record.request, Request::SetInput(Input::Two));
        assert_eq!(record.result, Ok(0x10));

        state.page = Page::Error;
        state.error_page = 10;
        state.press(Button::InputOne, now);
        let request = state.next_request().unwrap();
        state.complete(request, Err("new error".into()), now);
        assert_eq!(state.error_page, 0);
        assert!(state.last_error.as_ref().unwrap().contains("new error"));
    }

    #[test]
    fn debug_buttons_have_independent_debounce_and_do_not_cancel_brightness_clicks() {
        let now = Instant::now();
        let mut debounce = Debouncer::default();
        assert!(debounce.accept(Button::PageUp, now));
        assert!(!debounce.accept(Button::PageUp, now + Duration::from_millis(50)));
        assert!(debounce.accept(Button::PageDown, now));
        assert!(debounce.accept(Button::Brighter, now));

        let mut state = idle_controller(now, 20);
        state.press(Button::Brighter, now);
        state.press(Button::PageDown, now + Duration::from_millis(100));
        state.press(Button::Brighter, now + Duration::from_millis(200));
        assert_eq!(state.page, Page::Command);
        assert_eq!(state.next_request(), Some(Request::SetBrightness(70)));
    }

    #[test]
    fn pressing_cached_input_resends_on_every_separate_press_without_auto_retries() {
        let now = Instant::now();
        for (button, input) in [
            (Button::InputOne, Input::One),
            (Button::InputTwo, Input::Two),
        ] {
            let mut state = idle_controller(now, 50);
            state.input = Some(input);
            for _ in 0..3 {
                state.press(button, now);
                let request = state.next_request().unwrap();
                assert_eq!(request, Request::SetInput(input));
                assert_eq!(state.requested_input(), Some(input));
                state.complete(request, Ok(input.value()), now);
                assert_eq!(state.requested_input(), None);
                assert_eq!(state.next_request(), None);
            }
        }
    }

    #[test]
    fn same_input_press_during_command_survives_success_or_failure() {
        let now = Instant::now();
        for result in [Ok(0x0f), Err("monitor lost sync".into())] {
            let mut state = idle_controller(now, 50);
            state.input = Some(Input::One);
            state.press(Button::InputOne, now);
            let request = state.next_request().unwrap();
            state.press(Button::InputOne, now + Duration::from_millis(200));
            assert_eq!(state.next_request(), None);
            state.complete(request, result, now + Duration::from_millis(300));
            let retry = state.next_request().unwrap();
            assert_eq!(retry, Request::SetInput(Input::One));
            state.complete(retry, Ok(0x0f), now + Duration::from_millis(400));
            assert_eq!(state.next_request(), None);
        }
    }

    #[test]
    fn pending_reassertion_of_cached_input_is_not_discarded_after_other_input_fails() {
        let now = Instant::now();
        let mut state = idle_controller(now, 50);
        state.input = Some(Input::One);
        state.press(Button::InputTwo, now);
        let request = state.next_request().unwrap();
        state.press(Button::InputOne, now + Duration::from_millis(200));
        state.complete(
            request,
            Err("switch failed".into()),
            now + Duration::from_millis(300),
        );
        assert_eq!(state.input, Some(Input::One));
        assert_eq!(state.next_request(), Some(Request::SetInput(Input::One)));
    }

    #[test]
    fn superseded_input_is_not_confirmed_or_reported_as_an_error() {
        let now = Instant::now();
        let mut state = idle_controller(now, 50);
        state.input = Some(Input::One);
        state.press(Button::InputTwo, now);
        let request = state.next_request().unwrap();
        state.press(Button::InputOne, now);
        state.supersede(request);
        assert_eq!(state.input, Some(Input::One));
        assert!(state.error.is_none());
        assert!(state.last_error.is_none());
        assert!(state.last_command.is_none());
        assert_eq!(state.next_request(), Some(Request::SetInput(Input::One)));
    }

    #[test]
    fn g9_readback_aliases_are_distinct_and_do_not_change_write_codes() {
        assert_eq!(Input::One.value(), 0x0f);
        assert_eq!(Input::Two.value(), 0x10);
        for (value, expected) in [
            (0x03, Some(Input::One)),
            (0x04, Some(Input::Two)),
            (0x0f, Some(Input::One)),
            (0x10, Some(Input::Two)),
            (0x05, None),
            (0x11, None),
        ] {
            assert_eq!(Input::from_reported(value), expected);
        }
        assert!(!Input::One.matches_reported(0x04));
        assert!(!Input::Two.matches_reported(0x03));
    }

    #[test]
    fn startup_and_completed_switch_decode_g9_reported_inputs() {
        let now = Instant::now();
        for (button, input) in [
            (Button::InputOne, Input::One),
            (Button::InputTwo, Input::Two),
        ] {
            let mut state = idle_controller(now, 50);
            state.read_input = true;
            assert_eq!(state.next_request(), Some(Request::ReadInput));
            state.complete(Request::ReadInput, Ok(input.reported_value()), now);
            assert_eq!(state.input, Some(input));
            state.press(button, now);
            let request = state.next_request().unwrap();
            assert_eq!(request, Request::SetInput(input));
            state.complete(request, Ok(input.reported_value()), now);
            assert_eq!(state.input, Some(input));
            assert_eq!(state.requested_input(), None);
            assert_eq!(state.next_request(), None);
        }
    }
}
