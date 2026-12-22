//! Compile-time CSS grid-template-areas layout slicer for 250x128 screens.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grid<const N: usize> {
    entries: [(u8, Rect); N],
}

impl<const N: usize> Grid<N> {
    pub const fn parse<const ROWS: usize>(template: [&str; ROWS], width: u16, height: u16) -> Self {
        assert!(ROWS > 0 && ROWS <= height as usize, "invalid grid rows");
        let cols = template[0].len();
        assert!(cols > 0 && cols <= width as usize, "invalid grid cols");

        let mut keys = [0u8; N];
        let mut bounds = [(usize::MAX, 0usize, usize::MAX, 0usize, 0usize); N]; // min_r, max_r, min_c, max_c, count
        let mut unique = 0usize;

        let mut r = 0;
        while r < ROWS {
            let row = template[r].as_bytes();
            assert!(row.len() == cols, "every row must have equal length");
            let mut c = 0;
            while c < cols {
                let ch = row[c];
                assert!(ch >= 0x21 && ch <= 0x7E, "cells must be printable ASCII");
                let mut idx = 0;
                while idx < unique && keys[idx] != ch {
                    idx += 1;
                }
                if idx == unique {
                    assert!(unique < N, "more unique areas than N");
                    keys[unique] = ch;
                    unique += 1;
                }
                let b = &mut bounds[idx];
                if r < b.0 {
                    b.0 = r;
                }
                if r > b.1 {
                    b.1 = r;
                }
                if c < b.2 {
                    b.2 = c;
                }
                if c > b.3 {
                    b.3 = c;
                }
                b.4 += 1;
                c += 1;
            }
            r += 1;
        }
        assert!(unique == N, "unique area count must equal N");

        let mut entries = [(
            0u8,
            Rect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            },
        ); N];
        let mut i = 0;
        while i < N {
            let (min_r, max_r, min_c, max_c, count) = bounds[i];
            assert!(
                (max_r - min_r + 1) * (max_c - min_c + 1) == count,
                "area must be a contiguous rectangle"
            );
            let x0 = (min_c * width as usize) / cols;
            let x1 = ((max_c + 1) * width as usize) / cols;
            let y0 = (min_r * height as usize) / ROWS;
            let y1 = ((max_r + 1) * height as usize) / ROWS;
            assert!(x1 > x0 && y1 > y0, "area must have non-zero size");
            entries[i] = (
                keys[i],
                Rect {
                    x: x0 as u16,
                    y: y0 as u16,
                    width: (x1 - x0) as u16,
                    height: (y1 - y0) as u16,
                },
            );
            i += 1;
        }
        Self { entries }
    }

    pub const fn rect(&self, key: u8) -> Rect {
        let mut i = 0;
        while i < N {
            if self.entries[i].0 == key {
                return self.entries[i].1;
            }
            i += 1;
        }
        panic!("requested grid area key must exist in template");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{FRAME_HEIGHT, FRAME_WIDTH};

    #[test]
    fn grid_slices_both_screen_layouts_cleanly() {
        const OTA: Grid<5> = Grid::parse(["aab", "aab", "aab", "cde"], FRAME_WIDTH, FRAME_HEIGHT);
        assert_eq!(OTA.rect(b'a').width + OTA.rect(b'b').width, 250);
        assert_eq!(
            OTA.rect(b'c').width + OTA.rect(b'd').width + OTA.rect(b'e').width,
            250
        );

        const FLEET: Grid<5> = Grid::parse(
            ["aaabbb", "aaabbb", "aaabbb", "ccddee"],
            FRAME_WIDTH,
            FRAME_HEIGHT,
        );
        assert_eq!(
            FLEET.rect(b'a'),
            Rect {
                x: 0,
                y: 0,
                width: 125,
                height: 96
            }
        );
        assert_eq!(
            FLEET.rect(b'b'),
            Rect {
                x: 125,
                y: 0,
                width: 125,
                height: 96
            }
        );
        assert_eq!(
            FLEET.rect(b'c').width + FLEET.rect(b'd').width + FLEET.rect(b'e').width,
            250
        );
    }

    #[test]
    #[should_panic(expected = "contiguous rectangle")]
    fn grid_rejects_non_rectangular_area() {
        let _ = Grid::<2>::parse(["aa", "ab"], 250, 128);
    }

    #[test]
    #[should_panic(expected = "equal length")]
    fn grid_rejects_ragged_rows() {
        let _ = Grid::<2>::parse(["aa", "b"], 250, 128);
    }

    #[test]
    #[should_panic(expected = "must exist")]
    fn grid_panics_on_unknown_key() {
        const GRID: Grid<1> = Grid::parse(["a"], 250, 128);
        let _ = GRID.rect(b'z');
    }
}
