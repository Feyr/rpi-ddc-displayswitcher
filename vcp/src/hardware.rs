use crate::controller::{Button, Controller, Debouncer};
use crate::display::Frame;
use crate::{Event, Feedback};
use rppal::{
    gpio::{Gpio, InputPin, OutputPin, Trigger},
    hal::Delay,
    spi::{Bus, Mode, SlaveSelect, Spi},
};
use st7735_lcd::{Orientation, ST7735};
use std::error::Error;
use std::io;
use std::sync::{mpsc::SyncSender, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

type Lcd = ST7735<Spi, OutputPin, OutputPin>;

pub struct Hardware {
    _buttons: Vec<InputPin>,
    backlight: OutputPin,
    lcd: Option<Lcd>,
    frame: Frame,
}

impl Hardware {
    pub fn new(events: SyncSender<Event>, with_lcd: bool) -> Result<Self, Box<dyn Error>> {
        let gpio = Gpio::new()?;
        let backlight = gpio.get(24)?.into_output_low();
        let lcd = if with_lcd {
            let spi = Spi::new(Bus::Spi0, SlaveSelect::Ss0, 16_000_000, Mode::Mode0)?;
            let dc = gpio.get(25)?.into_output();
            let reset = gpio.get(27)?.into_output();
            let mut lcd = ST7735::new(spi, dc, reset, false, false, 128, 128);
            lcd.init(&mut Delay::new())
                .map_err(|_| io::Error::other("LCD initialization failed"))?;
            // Waveshare's U2D_R2L scan mode uses BGR and column/row offsets 1/2.
            lcd.set_orientation(&Orientation::Landscape)
                .map_err(|_| io::Error::other("LCD orientation failed"))?;
            lcd.set_offset(1, 2);
            Some(lcd)
        } else {
            None
        };
        let mappings = [
            (21, Button::InputOne),
            (16, Button::InputTwo),
            (5, Button::Dimmer),
            (26, Button::Brighter),
            (6, Button::PageUp),
            (19, Button::PageDown),
        ];
        let mut buttons = Vec::new();
        for (pin, button) in mappings {
            buttons.push((gpio.get(pin)?.into_input_pullup(), button));
        }
        thread::sleep(Duration::from_millis(50));
        let debounce = Arc::new(Mutex::new(Debouncer::default()));
        let mut retained_buttons = Vec::new();
        for (mut pin, button) in buttons {
            let events = events.clone();
            let debounce = debounce.clone();
            pin.set_async_interrupt(Trigger::FallingEdge, move |_| {
                let accepted = match debounce.lock() {
                    Ok(mut debounce) => debounce.accept(button, Instant::now()),
                    Err(error) => {
                        eprintln!("Button debounce lock failed: {error}");
                        return;
                    }
                };
                if accepted {
                    if let Err(error) = events.try_send(Event::Button(button)) {
                        eprintln!("Cannot enqueue {button:?}: {error}");
                    }
                }
            })?;
            retained_buttons.push(pin);
        }
        Ok(Self {
            _buttons: retained_buttons,
            backlight,
            lcd,
            frame: Frame::new(),
        })
    }
}

impl Feedback for Hardware {
    fn update(&mut self, state: &Controller) -> Result<(), Box<dyn Error>> {
        if let Some(lcd) = &mut self.lcd {
            self.frame.render(state);
            lcd.set_pixels_buffered(0, 0, 127, 127, self.frame.pixels.iter().copied())
                .map_err(|_| io::Error::other("LCD frame transfer failed"))?;
        }
        Ok(())
    }

    fn backlight(&mut self, on: bool) {
        if on {
            self.backlight.set_high();
        } else {
            self.backlight.set_low();
        }
    }
}

impl Drop for Hardware {
    fn drop(&mut self) {
        self.backlight.set_low();
    }
}
