//! Hardware abstraction and Raspberry Pi 5 RP1 driver for the 128x250 1-bit e-paper panel.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use gpiocdev::line::{Direction, Value};
use gpiocdev::Request;
use spidev::{SpiModeFlags, Spidev, SpidevOptions};
use tracing::warn;

use crate::error::{Error, Result};
use crate::frame::{Frame, Rotation, EPD_BUFFER_LEN};

const SPI_DEVICE: &str = "/dev/spidev0.0";
const SPI_MAX_SPEED_HZ: u32 = 4_000_000;
const SPI_CHUNK_BYTES: usize = 1024;
const GPIO_CHIP_LABEL: &str = "pinctrl-rp1";
const PIN_RST: u32 = 17;
const PIN_DC: u32 = 25;
const PIN_BUSY: u32 = 24;

const BUSY_POLL_COOLDOWN: Duration = Duration::from_millis(10);
const BUSY_TIMEOUT: Duration = Duration::from_secs(15);
const SHUTDOWN_BUSY_TIMEOUT: Duration = Duration::from_secs(8);
const RESET_PULSE_COOLDOWN: Duration = Duration::from_millis(10);

// SSD1680 panel initialization register sequence (128x250).
const INIT_SEQ: &[(u8, &[u8])] = &[
    // Driver output control: 250 gate lines (0x00F9 + 1), normal scan order.
    (0x01, &[0xF9, 0x00, 0x00]),
    // Data entry mode: increment X and Y, advance address counter along X.
    (0x11, &[0x03]),
    // RAM X address window: byte 0..=15 (128 pixels).
    (0x44, &[0x00, 0x0F]),
    // RAM Y address window: line 0..=249 (250 pixels).
    (0x45, &[0x00, 0x00, 0xF9, 0x00]),
    // Border waveform control: follow LUT1 for a clean white border.
    (0x3C, &[0x05]),
    // Display update control 1: normal RAM content, source output S8..S167.
    (0x21, &[0x00, 0x80]),
    // Temperature sensor selection: use internal sensor.
    (0x18, &[0x80]),
    // Reset RAM X and Y address counters to origin.
    (0x4E, &[0x00]),
    (0x4F, &[0x00, 0x00]),
];

pub trait Render: Send + 'static {
    fn init(&mut self) -> Result<()>;
    fn render(&mut self, frame: &Frame, rotation: Rotation) -> Result<()>;
    fn clear_and_sleep(&mut self) -> Result<()>;
}

pub struct Rp1Display {
    spi: Spidev,
    rst: Request,
    dc: Request,
    busy: Request,
    cancel: Arc<AtomicBool>,
}

impl Rp1Display {
    pub fn open(cancel: Arc<AtomicBool>) -> Result<Self> {
        let mut spi = Spidev::open(SPI_DEVICE)?;
        spi.configure(
            &SpidevOptions::new()
                .bits_per_word(8)
                .max_speed_hz(SPI_MAX_SPEED_HZ)
                .mode(SpiModeFlags::SPI_MODE_0)
                .build(),
        )?;

        let chip = gpiocdev::chip::chips()?
            .into_iter()
            .find(|path| {
                gpiocdev::Chip::from_path(path)
                    .ok()
                    .and_then(|c| c.info().ok())
                    .is_some_and(|info| info.label == GPIO_CHIP_LABEL)
            })
            .ok_or_else(|| Error::ChipNotFound(GPIO_CHIP_LABEL.to_owned()))?;
        let rst = Request::builder()
            .on_chip(&chip)
            .with_consumer("epaper-rst")
            .with_line(PIN_RST)
            .as_output(Value::Active)
            .request()?;
        let dc = Request::builder()
            .on_chip(&chip)
            .with_consumer("epaper-dc")
            .with_line(PIN_DC)
            .as_output(Value::Inactive)
            .request()?;
        let busy = Request::builder()
            .on_chip(&chip)
            .with_consumer("epaper-busy")
            .with_line(PIN_BUSY)
            .with_direction(Direction::Input)
            .request()?;
        Ok(Self {
            spi,
            rst,
            dc,
            busy,
            cancel,
        })
    }

    fn send(&mut self, cmd: u8, data: &[u8]) -> Result<()> {
        self.dc.set_value(PIN_DC, Value::Inactive)?;
        self.spi.write_all(&[cmd])?;
        if !data.is_empty() {
            self.dc.set_value(PIN_DC, Value::Active)?;
            for chunk in data.chunks(SPI_CHUNK_BYTES) {
                self.spi.write_all(chunk)?;
            }
        }
        Ok(())
    }

    fn wait_busy(&self, timeout: Duration, respect_cancel: bool) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            if respect_cancel && self.cancel.load(Ordering::Acquire) {
                return Err(Error::Cancelled);
            }
            if self.busy.value(PIN_BUSY)? == Value::Inactive {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(Error::BusyTimeout);
            }
            thread::sleep(BUSY_POLL_COOLDOWN);
        }
    }

    fn refresh(
        &mut self,
        buf: &[u8; EPD_BUFFER_LEN],
        timeout: Duration,
        respect_cancel: bool,
    ) -> Result<()> {
        self.send(0x4E, &[0x00])?;
        self.send(0x4F, &[0x00, 0x00])?;
        self.send(0x24, buf)?;
        self.send(0x22, &[0xF7])?;
        self.send(0x20, &[])?;
        self.wait_busy(timeout, respect_cancel)
    }
}

impl Render for Rp1Display {
    fn init(&mut self) -> Result<()> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        self.rst.set_value(PIN_RST, Value::Inactive)?;
        thread::sleep(RESET_PULSE_COOLDOWN);
        self.rst.set_value(PIN_RST, Value::Active)?;
        thread::sleep(RESET_PULSE_COOLDOWN);
        self.wait_busy(BUSY_TIMEOUT, true)?;
        self.send(0x12, &[])?;
        self.wait_busy(BUSY_TIMEOUT, true)?;
        for &(cmd, data) in INIT_SEQ {
            self.send(cmd, data)?;
        }
        self.wait_busy(BUSY_TIMEOUT, true)
    }

    fn render(&mut self, frame: &Frame, rotation: Rotation) -> Result<()> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        self.refresh(&frame.to_epd_bytes(rotation), BUSY_TIMEOUT, true)
    }

    fn clear_and_sleep(&mut self) -> Result<()> {
        if let Err(error) = self.wait_busy(SHUTDOWN_BUSY_TIMEOUT, false) {
            warn!("Failed to wait for display idle before clearing due to {error}, skipped");
            return Ok(());
        }
        if let Err(error) = self.refresh(&[0xFFu8; EPD_BUFFER_LEN], SHUTDOWN_BUSY_TIMEOUT, false) {
            warn!("Failed to clear display to white during shutdown due to {error}, skipped");
            if self.busy.value(PIN_BUSY).ok() != Some(Value::Inactive) {
                return Ok(());
            }
        }
        self.send(0x10, &[0x01])
    }
}
