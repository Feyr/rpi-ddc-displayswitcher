use crate::controller::{Controller, Input, Status};
use crate::debug::{self, Page};
use embedded_graphics::{
    mono_font::{ascii::FONT_6X10, MonoTextStyle},
    pixelcolor::{IntoStorage, Rgb565},
    prelude::*,
    primitives::{PrimitiveStyle, Rectangle},
    text::{Baseline, Text},
};
use std::convert::Infallible;

pub const WIDTH: usize = 128;
pub const HEIGHT: usize = 128;

pub struct Frame {
    pub pixels: Vec<u16>,
}

impl Frame {
    pub fn new() -> Self {
        Self {
            pixels: vec![0; WIDTH * HEIGHT],
        }
    }

    pub fn render(&mut self, state: &Controller) {
        self.pixels.fill(0);
        match state.page {
            Page::Status => self.render_status(state),
            Page::Command => {
                self.text("DDC COMMAND", 1, 0, Rgb565::WHITE);
                self.lines(&debug::command_lines(state), Rgb565::WHITE);
                self.text("UP/DOWN: PAGES", 1, 116, Rgb565::WHITE);
            }
            Page::Error => {
                let color = if state.last_error.is_some() {
                    Rgb565::RED
                } else {
                    Rgb565::WHITE
                };
                self.text("LAST DDC ERROR", 1, 0, color);
                self.lines(&debug::visible_error_lines(state), color);
                self.text(
                    &format!(
                        "{}/{} UP/DOWN",
                        state.error_page + 1,
                        debug::error_page_count(state)
                    ),
                    1,
                    116,
                    Rgb565::WHITE,
                );
            }
        }
    }

    fn lines(&mut self, lines: &[String], color: Rgb565) {
        for (row, line) in lines.iter().take(debug::TEXT_ROWS).enumerate() {
            self.text(line, 1, 14 + row as i32 * 11, color);
        }
    }

    fn render_status(&mut self, state: &Controller) {
        let pending_input = state.requested_input();
        let color = if state.error.is_some() {
            Rgb565::RED
        } else if pending_input.is_some() {
            Rgb565::YELLOW
        } else {
            Rgb565::GREEN
        };
        self.text("DISPLAYPORT", 31, 0, Rgb565::WHITE);
        match pending_input.or(state.input) {
            Some(input) => self.digit(input, color),
            None => self.text("?", 61, 42, Rgb565::WHITE),
        }
        let input = state.input.map_or("?", Input::label);
        self.text(&format!("CURRENT {input}"), 37, 76, Rgb565::WHITE);
        let brightness = state
            .brightness
            .map_or("?".into(), |value| format!("{value}%"));
        let brightness = match state
            .desired_brightness
            .filter(|value| Some(*value) != state.brightness)
        {
            Some(value) => format!("BRT {brightness} -> {value}%"),
            None => format!("BRIGHTNESS {brightness}"),
        };
        self.text(&brightness, 4, 90, Rgb565::WHITE);
        let status = match state.status {
            Status::Starting => "STARTING",
            Status::Working
                if matches!(
                    state.active_request(),
                    Some(crate::controller::Request::SetInput(_))
                ) =>
            {
                "VERIFYING INPUT"
            }
            Status::Working => "WORKING...",
            Status::Ready => "READY",
            Status::Error => "DDC ERROR",
        };
        self.text(status, 4, 104, color);
        if state.error.is_some() {
            self.text("ERROR: UP/DOWN", 4, 116, Rgb565::RED);
        } else if pending_input.is_some() {
            self.text("REQUESTED INPUT", 4, 116, Rgb565::YELLOW);
        } else {
            self.text("UP/DOWN: DEBUG", 4, 116, Rgb565::WHITE);
        }
    }

    fn text(&mut self, text: &str, x: i32, y: i32, color: Rgb565) {
        let result = Text::with_baseline(
            text,
            Point::new(x, y),
            MonoTextStyle::new(&FONT_6X10, color),
            Baseline::Top,
        )
        .draw(self);
        match result {
            Ok(_) => {}
            Err(error) => match error {},
        }
    }

    fn digit(&mut self, input: Input, color: Rgb565) {
        let segments = match input {
            Input::One => [false, true, true, false, false, false, false],
            Input::Two => [true, true, false, true, true, false, true],
        };
        let bars = [
            (44, 18, 40, 7),
            (77, 18, 7, 29),
            (77, 43, 7, 29),
            (44, 65, 40, 7),
            (44, 43, 7, 29),
            (44, 18, 7, 29),
            (44, 41, 40, 7),
        ];
        for (enabled, (x, y, width, height)) in segments.into_iter().zip(bars) {
            if enabled {
                let result = Rectangle::new(Point::new(x, y), Size::new(width, height))
                    .into_styled(PrimitiveStyle::with_fill(color))
                    .draw(self);
                match result {
                    Ok(()) => {}
                    Err(error) => match error {},
                }
            }
        }
    }
}

impl OriginDimensions for Frame {
    fn size(&self) -> Size {
        Size::new(WIDTH as u32, HEIGHT as u32)
    }
}

impl DrawTarget for Frame {
    type Color = Rgb565;
    type Error = Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(point, color) in pixels {
            if (0..WIDTH as i32).contains(&point.x) && (0..HEIGHT as i32).contains(&point.y) {
                self.pixels[point.y as usize * WIDTH + point.x as usize] = color.into_storage();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::Button;
    use std::time::Instant;

    #[test]
    fn frame_has_exact_lcd_dimensions_and_distinct_input_digits() {
        let now = Instant::now();
        let mut state = Controller::new(now);
        let mut frame = Frame::new();
        state.press(Button::InputOne, now);
        frame.render(&state);
        assert_eq!(frame.pixels.len(), WIDTH * HEIGHT);
        let one = frame.pixels.clone();
        assert_eq!(one[18 * WIDTH + 44], 0);
        assert_eq!(one[18 * WIDTH + 77], Rgb565::YELLOW.into_storage());
        state.press(Button::InputTwo, now);
        frame.render(&state);
        assert_ne!(one, frame.pixels);
        assert_eq!(frame.pixels[18 * WIDTH + 44], Rgb565::YELLOW.into_storage());
    }

    #[test]
    fn errors_are_red_and_failed_selection_does_not_look_confirmed() {
        let now = Instant::now();
        let mut state = Controller::new(now);
        state.input = Some(Input::One);
        state.press(Button::InputTwo, now);
        let request = state.next_request().unwrap();
        state.complete(request, Err("monitor asleep".into()), now);
        let mut frame = Frame::new();
        frame.render(&state);
        assert_eq!(frame.pixels[18 * WIDTH + 44], 0);
        assert_eq!(frame.pixels[18 * WIDTH + 77], Rgb565::RED.into_storage());
        assert!(frame.pixels[116 * WIDTH..].contains(&Rgb565::RED.into_storage()));
    }

    #[test]
    fn debug_pages_render_distinct_frames_and_the_long_error_tail() {
        let now = Instant::now();
        let mut state = Controller::new(now);
        let request = state.next_request().unwrap();
        state.complete(request, Err("x".repeat(250)), now);
        let mut frame = Frame::new();
        frame.render(&state);
        let status = frame.pixels.clone();
        state.press(Button::PageDown, now);
        frame.render(&state);
        let command = frame.pixels.clone();
        assert_ne!(status, command);
        state.press(Button::PageDown, now);
        frame.render(&state);
        let error = frame.pixels.clone();
        assert_ne!(command, error);
        assert!(error[14 * WIDTH..114 * WIDTH].contains(&Rgb565::RED.into_storage()));
        state.press(Button::PageDown, now);
        frame.render(&state);
        assert_eq!(state.page, Page::Error);
        assert_eq!(state.error_page, 1);
        assert_ne!(error, frame.pixels);
        assert!(frame.pixels[14 * WIDTH..114 * WIDTH].contains(&Rgb565::RED.into_storage()));
        assert_eq!(frame.pixels.len(), WIDTH * HEIGHT);
    }

    #[test]
    fn resending_current_input_stays_yellow_until_command_completes() {
        let now = Instant::now();
        let mut state = Controller::new(now);
        state.input = Some(Input::One);
        state.press(Button::InputOne, now);
        let request = state.next_request().unwrap();
        let mut frame = Frame::new();
        frame.render(&state);
        assert_eq!(frame.pixels[18 * WIDTH + 77], Rgb565::YELLOW.into_storage());
        state.complete(request, Ok(0x0f), now);
        frame.render(&state);
        assert_eq!(frame.pixels[18 * WIDTH + 77], Rgb565::GREEN.into_storage());
    }
}
