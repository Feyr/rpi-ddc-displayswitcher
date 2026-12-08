# rpi-ddc-displayswitcher

A Raspberry Pi Zero W connected to the Samsung Odyssey G9's HDMI port controls
DisplayPort input selection and brightness through `ddcutil`. This works around
the monitor's limited DisplayPort DDC support and lack of automatic input switching.

## Controls and feedback

Uses the **Waveshare 1.44-inch LCD HAT** (128x128, ST7735S):

| Control | BCM pin | Action |
|---|---|---|
| KEY1 | 21 | DisplayPort 1 (VCP 60 = 0x0f) |
| KEY3 | 16 | DisplayPort 2 (VCP 60 = 0x10) |
| Joystick left | 5 | Brightness -5 points; double-click -50 points |
| Joystick right | 26 | Brightness +5 points; double-click +50 points |
| Joystick up | 6 | Previous status/debug page |
| Joystick down | 19 | Next status/debug page |

A single left/right click waits 300 ms before applying its 5-point change.
A second click in the same direction within that window applies one 50-point
change instead, with no intermediate 5-point write. The changes are percentage
points (for example, 20% to 25% for a single right click), clamped to 0-100%.
Changing direction finishes the previous click as a single and starts a new
window; three consecutive clicks form a double-click plus a single.
Up/down cycle between the normal status screen, DDC command details, and the last
DDC error. Long errors wrap across additional screens; keep pressing down to read
the rest or up to go back. Navigation wraps around and does not issue DDC commands.
The command page shows the active request and the last completed request/result.
The last error remains available after recovery, until replaced by another error.

The G9 uses different values for input writes and read-back:
DP1 is selected with `0x0f` but reported as `0x03`; DP2 is selected with `0x10`
but reported as `0x04`. Validation and the current-input display recognize these
read-back values, as well as the standard `0x0f`/`0x10` responses. The write
commands remain unchanged. `VCP 60 ERR`, timeouts, and "Display not found" during
a transition are not treated as successful validation.

Input buttons resend the DDC command even if the requested input matches the
cached current input. This lets another press recover from a missed switch or
lost monitor sync. A press during an active command retains one pending input
request (the latest selection), including a retry of the same input. Completion
or failure of the active command does not discard that pending press.
Each switch writes VCP 60 and then reads it back. If the monitor reports another
input, or a write/read fails, the worker immediately repeats the write/read pair
with no additional delay, for up to **45 seconds total**. It stops as soon as a
read reports the requested input. Each command's timeout is capped by the
remaining 45-second budget; the normal `ddcutil` protocol delays still apply.
A newer input press supersedes the active attempt (including an in-progress DDC
process) and starts a fresh 45-second window for the latest selection.

The LCD shows a large **1** or **2**, the current input, brightness, and command
status. A requested input is yellow until its read-back validation succeeds; failures are
red and retain the last successfully read/written state. `?` means the input is
unknown or is neither of the two DisplayPort inputs.

The backlight comes on immediately and remains on for **one minute after the
latest assigned key press**, including brightness clicks while waiting for their
300 ms window. Startup and command completion light it for one second, and errors
for five seconds, without shortening an existing one-minute timeout.
Overlapping feedback extends a single deadline rather than scheduling conflicting
off events. Full error details and successful command values go to the log.

Each control is independently debounced for 100 ms. DDC commands run sequentially
on a worker thread, with a configurable timeout. While a command is running,
subsequent input requests coalesce to the latest selection and brightness presses
update one bounded target (0-100%). Buttons and display timers remain responsive.
Brightness is read before applying an adjustment if its current value is unknown;
a failed read is reported and can be retried by pressing a brightness control.
Only input selection retries automatically. Brightness commands and startup
queries do not retry. A switch that cannot be verified within 45 seconds reports
an error on the LCD and in the log instead of updating the cached input.
Brightness commands remain queued while the serialized worker validates a switch;
buttons, debug navigation, and LCD timers stay responsive.

## Raspberry Pi setup

Install `ddcutil`, enable SPI using `sudo raspi-config`, and reboot if necessary.
The HAT uses SPI0/CE0, DC=25, RST=27, and BL=24. Do not run another framebuffer
or display driver that owns the same SPI device/pins.

The service account must have access to `/dev/gpiomem`, `/dev/spidev0.0`, and the
monitor's `/dev/i2c-*` device. On Raspberry Pi OS this normally means membership
in the `gpio`, `spi`, and `i2c` groups. Use `ddcutil detect` to confirm that the
monitor is reachable over the HDMI connection; enable I2C/load `i2c-dev` if needed.

```sh
vcp
vcp --bus 1 --timeout-secs 5
vcp --no-lcd
```

Choose the actual bus reported by `ddcutil detect`, not necessarily bus 1.
`--no-lcd` keeps backlight feedback but does not initialize SPI or the screen.
The legacy `--daemonize` option is retained for Linux; systemd is preferred.

## Build and deploy

The original Zero W uses ARMv6. Use **arm-unknown-linux-musleabihf**, not an
`armv7` or `aarch64` target. A Rust toolchain compatible with ARMv6 is required.

With [cross](https://github.com/cross-rs/cross) and a running container engine:

```sh
cd vcp
cross build --release --target arm-unknown-linux-musleabihf
```

`vcp/build.bat` runs this build on Windows. `deploy.sh` builds and uploads the
binary to `pi@raspberrypi:/home/pi/vcp`; override `TARGET_HOST` and `TARGET_PATH`
as needed. Uploading does not install or restart a service.

For a direct cross-build, install the Rust target and an ARM Linux GCC toolchain.
The Cargo config uses `arm-linux-musleabihf-gcc`; override
`CARGO_TARGET_ARM_UNKNOWN_LINUX_MUSLEABIHF_LINKER` for a differently named linker.
The musl build is statically linked. GNU hard-float toolchains often include
ARMv7 startup/runtime code even when Rust targets ARMv6; do not use such a binary
on the original Zero W. The cross musl image builds its toolchain for ARMv6/VFP.

To install the service, copy `vcp.service` to the Pi and run there:

```sh
sudo install -m 755 /home/pi/vcp /usr/local/bin/vcp
sudo install -m 644 vcp.service /etc/systemd/system/vcp.service
sudo systemctl daemon-reload
sudo systemctl enable --now vcp.service
journalctl -u vcp.service -f
```

Edit `User=pi` and the groups if using a different account. To select a DDC bus
or change the timeout, edit `ExecStart` or use a systemd override.

## Development

Run without a Pi or monitor:

```sh
cd vcp
cargo run -- --simulate
```

Enter `1`, `2`, `+`, `-`, `u` (page up), `d` (page down), or `q`, followed by Return.
The simulated worker has a
250 ms delay, and the console reports state changes and backlight transitions.
Enter `++` or `--` together to simulate a brightness double-click.
Simulation uses the G9's `0x03`/`0x04` read-back values and the standard write values.
Simulation does not access GPIO, SPI, or `ddcutil`.

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo check --target arm-unknown-linux-musleabihf
```

Tests cover debug navigation and error pagination, single/double-click timing,
the one-minute LCD timeout, debounce, coalescing, brightness
limits, error recovery, LCD frame contents, terse DDC parsing, and subprocess
failure/timeout handling. Input-switch tests cover write/read retries, the exact
45-second budget, immediate stop on a matching read, and cancellation by newer
input presses. Real LCD orientation, color, and monitor behavior still
need a check on the actual Pi/HAT.
