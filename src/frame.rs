//! 250x128 1-bit logical frame buffer, EPD rotation packing, PBM P4 encoding, and shared KPI drawing.

use std::convert::Infallible;

use embedded_graphics::draw_target::DrawTarget;
use embedded_graphics::geometry::{OriginDimensions, Point, Size};
use embedded_graphics::mono_font::ascii::{FONT_5X8, FONT_8X13_BOLD};
use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::primitives::{Primitive, PrimitiveStyle, Rectangle};
use embedded_graphics::text::{Alignment, Baseline, Text, TextStyleBuilder};
use embedded_graphics::{Drawable, Pixel};

use crate::grid::Rect;

pub const FRAME_WIDTH: u16 = 250;
pub const FRAME_HEIGHT: u16 = 128;
pub const PANEL_WIDTH: usize = 128;
pub const PANEL_HEIGHT: usize = 250;
pub const EPD_BUFFER_LEN: usize = (PANEL_WIDTH / 8) * PANEL_HEIGHT;
pub const PBM_ROW_BYTES: usize = (FRAME_WIDTH as usize).div_ceil(8);
pub const PBM_DATA_LEN: usize = PBM_ROW_BYTES * (FRAME_HEIGHT as usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Rotation {
    #[value(name = "90")]
    Deg90,
    #[value(name = "270")]
    Deg270,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    data: [u8; PBM_DATA_LEN],
}

impl Default for Frame {
    fn default() -> Self {
        Self::empty()
    }
}

impl Frame {
    pub fn empty() -> Self {
        Self {
            data: [0u8; PBM_DATA_LEN],
        }
    }

    pub fn set_pixel(&mut self, x: u16, y: u16, black: bool) {
        if x >= FRAME_WIDTH || y >= FRAME_HEIGHT {
            return;
        }
        let idx = (y as usize) * PBM_ROW_BYTES + (x as usize) / 8;
        let mask = 0x80u8 >> ((x as usize) % 8);
        if black {
            self.data[idx] |= mask;
        } else {
            self.data[idx] &= !mask;
        }
    }

    pub fn is_black(&self, x: u16, y: u16) -> bool {
        x < FRAME_WIDTH
            && y < FRAME_HEIGHT
            && (self.data[(y as usize) * PBM_ROW_BYTES + (x as usize) / 8]
                & (0x80u8 >> ((x as usize) % 8)))
                != 0
    }

    pub fn to_epd_bytes(&self, rotation: Rotation) -> [u8; EPD_BUFFER_LEN] {
        let mut buf = [0xFFu8; EPD_BUFFER_LEN];
        for y in 0..FRAME_HEIGHT {
            for x in 0..FRAME_WIDTH {
                if !self.is_black(x, y) {
                    continue;
                }
                let (px, py) = match rotation {
                    Rotation::Deg90 => ((FRAME_HEIGHT - 1 - y) as usize, x as usize),
                    Rotation::Deg270 => (y as usize, (FRAME_WIDTH - 1 - x) as usize),
                };
                buf[py * (PANEL_WIDTH / 8) + px / 8] &= !(0x80u8 >> (px % 8));
            }
        }
        buf
    }

    pub fn to_pbm(&self) -> Vec<u8> {
        let header = format!("P4\n{FRAME_WIDTH} {FRAME_HEIGHT}\n");
        let mut out = Vec::with_capacity(header.len() + PBM_DATA_LEN);
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(&self.data);
        out
    }

    /// Draws a centered two-row bottom KPI cell (small normal title + large bold value).
    pub fn draw_kpi(&mut self, rect: Rect, label: &str, value: &str, inverted: bool) {
        let centered = TextStyleBuilder::new()
            .alignment(Alignment::Center)
            .baseline(Baseline::Top)
            .build();
        let cx = i32::from(rect.x + rect.width / 2);
        let label_style = MonoTextStyle::new(&FONT_5X8, BinaryColor::On);
        let _ = Text::with_text_style(
            label,
            Point::new(cx, i32::from(rect.y + 3)),
            label_style,
            centered,
        )
        .draw(self);
        if inverted {
            let box_w = (value.len() as u32) * 8 + 8;
            let _ = Rectangle::new(
                Point::new(cx - (box_w as i32) / 2, i32::from(rect.y + 13)),
                Size::new(box_w, 15),
            )
            .into_styled(PrimitiveStyle::with_fill(BinaryColor::On))
            .draw(self);
            let style = MonoTextStyle::new(&FONT_8X13_BOLD, BinaryColor::Off);
            let _ = Text::with_text_style(
                value,
                Point::new(cx, i32::from(rect.y + 14)),
                style,
                centered,
            )
            .draw(self);
        } else {
            let style = MonoTextStyle::new(&FONT_8X13_BOLD, BinaryColor::On);
            let _ = Text::with_text_style(
                value,
                Point::new(cx, i32::from(rect.y + 14)),
                style,
                centered,
            )
            .draw(self);
        }
    }
}

impl OriginDimensions for Frame {
    fn size(&self) -> Size {
        Size::new(u32::from(FRAME_WIDTH), u32::from(FRAME_HEIGHT))
    }
}

impl DrawTarget for Frame {
    type Color = BinaryColor;
    type Error = Infallible;

    fn draw_iter<I: IntoIterator<Item = Pixel<BinaryColor>>>(
        &mut self,
        pixels: I,
    ) -> Result<(), Infallible> {
        for Pixel(p, c) in pixels {
            if p.x >= 0 && p.y >= 0 && p.x < i32::from(FRAME_WIDTH) && p.y < i32::from(FRAME_HEIGHT)
            {
                self.set_pixel(p.x as u16, p.y as u16, c == BinaryColor::On);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_pbm_and_rotations_match_bit_polarity() {
        let mut frame = Frame::empty();
        frame.set_pixel(0, 0, true);
        frame.set_pixel(249, 127, true);

        let pbm = frame.to_pbm();
        let body = pbm
            .strip_prefix(b"P4\n250 128\n")
            .expect("header must match");
        assert_eq!(body.len(), 4096);
        assert_eq!((body[0], body[127 * 32 + 31]), (0x80, 0x40));

        let deg90 = frame.to_epd_bytes(Rotation::Deg90);
        assert_eq!(
            (deg90.len(), deg90[15], deg90[249 * 16]),
            (4000, 0xFE, 0x7F)
        );

        let deg270 = frame.to_epd_bytes(Rotation::Deg270);
        assert_eq!((deg270[249 * 16], deg270[15]), (0x7F, 0xFE));
    }
}
