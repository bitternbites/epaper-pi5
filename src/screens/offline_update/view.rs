//! Pure 250×128 grid-template renderer for `offline-update`.

use embedded_graphics::geometry::Point;
use embedded_graphics::image::Image;
use embedded_graphics::mono_font::ascii::{FONT_10X20, FONT_6X10};
use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::text::{Alignment, Baseline, Text, TextStyleBuilder};
use embedded_graphics::Drawable;
use embedded_iconoir::prelude::*;

use crate::frame::{Frame, FRAME_HEIGHT, FRAME_WIDTH};
use crate::grid::{Grid, Rect};
use crate::screens::offline_update::model::{FailureEntry, Model, ReportSummary};

const OFFLINE_UPDATE_GRID: Grid<5> =
    Grid::parse(["aab", "aab", "aab", "cde"], FRAME_WIDTH, FRAME_HEIGHT);

pub fn view(model: &Model) -> Frame {
    let mut frame = Frame::empty();
    draw_failures(
        &mut frame,
        OFFLINE_UPDATE_GRID.rect(b'a'),
        model.report.as_ref(),
    );

    let ratio_rect = OFFLINE_UPDATE_GRID.rect(b'b');
    let ratio_text = match model.report.as_ref() {
        Some(s) if s.total > 0 => format!("{}/{}", s.failed, s.total),
        _ => "--".to_owned(),
    };
    let ratio_center = Point::new(
        i32::from(ratio_rect.x + ratio_rect.width / 2),
        i32::from(ratio_rect.y + ratio_rect.height / 2),
    );
    let _ = Text::with_text_style(
        &ratio_text,
        ratio_center,
        MonoTextStyle::new(&FONT_10X20, BinaryColor::On),
        TextStyleBuilder::new()
            .alignment(Alignment::Center)
            .baseline(Baseline::Middle)
            .build(),
    )
    .draw(&mut frame);

    let avg = model
        .report
        .as_ref()
        .and_then(|r| r.avg_secs)
        .map(|secs| {
            let (mins, rem) = (secs / 60, secs % 60);
            if mins == 0 {
                format!("{rem}s")
            } else {
                format!("{mins}m{rem:02}s")
            }
        })
        .unwrap_or_else(|| "--".to_owned());
    let eth = if !model.link_up {
        "DOWN"
    } else if model.arp_reachable {
        "REACHABLE"
    } else {
        "UNREACH"
    };
    frame.draw_kpi(OFFLINE_UPDATE_GRID.rect(b'c'), "AVERAGE", &avg, false);
    frame.draw_kpi(
        OFFLINE_UPDATE_GRID.rect(b'd'),
        "SERVICE",
        model.service.label(),
        false,
    );
    frame.draw_kpi(OFFLINE_UPDATE_GRID.rect(b'e'), "ETHERNET", eth, false);
    frame
}

fn draw_failures(frame: &mut Frame, rect: Rect, report: Option<&ReportSummary>) {
    if let Some(s) = report {
        if s.recent_failures.is_empty() {
            let center = Point::new(
                i32::from(rect.x + rect.width / 2),
                i32::from(rect.y + rect.height / 2),
            );
            let icon = icons::size24px::actions::CheckCircle::new(BinaryColor::On);
            let _ = Image::with_center(&icon, center).draw(frame);
            return;
        }
    }

    let style = MonoTextStyle::new(&FONT_6X10, BinaryColor::On);
    let (pad_x, pad_y, line_h) = (8u16, 8u16, 12u16);
    let max_lines = usize::from(rect.height.saturating_sub(pad_y * 2) / line_h);
    let max_chars = usize::from(rect.width.saturating_sub(pad_x + 4) / 6);

    let lines = match report {
        None => vec!["NO REPORT".to_owned()],
        Some(s) => wrap_failures(&s.recent_failures, max_chars, max_lines),
    };
    for (idx, line) in lines.iter().enumerate() {
        let y = rect.y + pad_y + (idx as u16) * line_h;
        let _ = Text::with_baseline(
            line,
            Point::new(i32::from(rect.x + pad_x), i32::from(y)),
            style,
            Baseline::Top,
        )
        .draw(frame);
    }
}

fn wrap_failures(failures: &[FailureEntry], max_chars: usize, max_lines: usize) -> Vec<String> {
    if max_chars < 6 || max_lines == 0 {
        return Vec::new();
    }
    let (mut out, mut truncated) = (Vec::new(), false);
    for entry in failures {
        let prefix = format!("#{:02} ", entry.run_index);
        let indent = " ".repeat(prefix.len());
        let width = max_chars.saturating_sub(prefix.len()).max(1);
        for (i, seg) in wrap_words(&entry.reason, width).into_iter().enumerate() {
            if out.len() >= max_lines {
                truncated = true;
                break;
            }
            out.push(format!("{}{seg}", if i == 0 { &prefix } else { &indent }));
        }
        if truncated {
            break;
        }
    }
    if truncated {
        if let Some(last) = out.last_mut() {
            *last = last.chars().take(max_chars.saturating_sub(3)).collect();
            while last.ends_with(' ') {
                last.pop();
            }
            last.push_str(" ..");
        }
    }
    out
}

fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let (mut lines, mut current, mut cur_len) = (Vec::new(), String::new(), 0usize);
    for word in text.split_whitespace() {
        let clipped: String = word.chars().take(width).collect();
        let clip_len = clipped.chars().count();
        if current.is_empty() {
            current = clipped;
            cur_len = clip_len;
        } else if cur_len + 1 + clip_len <= width {
            current.push(' ');
            current.push_str(&clipped);
            cur_len += 1 + clip_len;
        } else {
            lines.push(std::mem::replace(&mut current, clipped));
            cur_len = clip_len;
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push("unknown".to_owned());
    }
    lines
}
