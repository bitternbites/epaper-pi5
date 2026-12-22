//! Pure 250×128 renderer for `remote-upload`.

use embedded_graphics::image::Image;
use embedded_graphics::mono_font::ascii::{FONT_6X10, FONT_6X13_BOLD};
use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{PrimitiveStyle, Rectangle};
use embedded_graphics::text::{Alignment, Baseline, Text, TextStyleBuilder};
use embedded_iconoir::prelude::*;

use crate::frame::{Frame, FRAME_HEIGHT, FRAME_WIDTH};
use crate::grid::{Grid, Rect};
use crate::screens::remote_upload::hook::HookStatus;
use crate::screens::remote_upload::model::{ConnState, Model, OnlineState, VehicleState};
use crate::vehicle::SN_LEN;

const REMOTE_UPLOAD_GRID: Grid<5> = Grid::parse(
    ["aaabbb", "aaabbb", "aaabbb", "ccddee"],
    FRAME_WIDTH,
    FRAME_HEIGHT,
);
const ROWS_PER_COL: usize = 4;
const ROW_PITCH: u16 = 20;

// 13x10 4-bar signal icons (bit 12 = leftmost pixel).
const SIGNAL_ONLINE: [u16; 10] = [
    0x0006, 0x0006, 0x0006, 0x0036, 0x0036, 0x01B6, 0x01B6, 0x0DB6, 0x0DB6, 0x0DB6,
];
const SIGNAL_OFFLINE: [u16; 10] = [0x0880, 0x0500, 0x0200, 0x0500, 0x0880, 0, 0, 0, 0, 0x0DB6];
const SIGNAL_PROBING: [u16; 10] = [0, 0, 0, 0, 0, 0x0180, 0x0180, 0x0D80, 0x0DB6, 0x0DB6];

pub fn view(model: &Model) -> Frame {
    let mut frame = Frame::empty();
    let (left, right) = (REMOTE_UPLOAD_GRID.rect(b'a'), REMOTE_UPLOAD_GRID.rect(b'b'));
    let (kpi_on, kpi_up, kpi_mq) = (
        REMOTE_UPLOAD_GRID.rect(b'c'),
        REMOTE_UPLOAD_GRID.rect(b'd'),
        REMOTE_UPLOAD_GRID.rect(b'e'),
    );

    if model.conn == ConnState::AuthError {
        let banner = Rect {
            x: left.x,
            y: left.y,
            width: left.width + right.width,
            height: left.height,
        };
        draw_auth_error_placeholder(&mut frame, banner);
        frame.draw_kpi(kpi_on, "ONLINE", "--", false);
        frame.draw_kpi(kpi_up, "UPLOAD", "--", false);
        frame.draw_kpi(kpi_mq, "MQTT", "AUTH ERR", true);
        return frame;
    }

    let ordered: Vec<&VehicleState> = model
        .vehicle_order
        .iter()
        .filter_map(|sn| model.vehicles.get(sn))
        .collect();
    let total = ordered.len();
    let max_slots = ROWS_PER_COL * 2;
    let shown = if total > max_slots {
        max_slots - 1
    } else {
        total
    };
    let grid_rows = if total <= ROWS_PER_COL {
        total.max(1)
    } else {
        ROWS_PER_COL
    };
    let block_h = ((grid_rows - 1) as u16) * ROW_PITCH + 10;
    let start_y = left.y + left.height.saturating_sub(block_h) / 2;

    for (idx, v) in ordered.iter().take(shown).enumerate() {
        let (x0, row) = if idx < ROWS_PER_COL {
            (17u16, idx)
        } else {
            (135u16, idx - ROWS_PER_COL)
        };
        draw_vehicle_row(&mut frame, x0, start_y + (row as u16) * ROW_PITCH, v);
    }
    if total <= ROWS_PER_COL {
        let center = Point::new(184, i32::from(right.y + right.height / 2));
        let car = icons::size18px::transport::Car::new(BinaryColor::On);
        let _ = Image::with_center(&car, center).draw(&mut frame);
    } else if total > max_slots {
        let style = MonoTextStyle::new(&FONT_6X10, BinaryColor::On);
        let _ = Text::with_baseline(
            &format!("MORE +{}", total - shown),
            Point::new(
                141,
                i32::from(start_y + ((ROWS_PER_COL - 1) as u16) * ROW_PITCH),
            ),
            style,
            Baseline::Top,
        )
        .draw(&mut frame);
    }

    let online = ordered
        .iter()
        .filter(|v| v.online == OnlineState::Online)
        .count();
    let auth = ordered
        .iter()
        .filter(|v| v.authorized_hook.is_some())
        .count();
    let upload_str = if auth == 0 {
        "--".to_owned()
    } else {
        let done = ordered
            .iter()
            .filter(|v| {
                v.authorized_hook.is_some()
                    && v.upload
                        .as_ref()
                        .is_some_and(|u| u.status == HookStatus::Completed)
            })
            .count();
        format!("{done}/{auth}")
    };
    let mqtt_str = match model.conn {
        ConnState::Active => "ACTIVE",
        ConnState::Connecting => "CONNECT",
        ConnState::AuthError => "AUTH ERR",
    };
    frame.draw_kpi(kpi_on, "ONLINE", &format!("{online}/{total}"), false);
    frame.draw_kpi(kpi_up, "UPLOAD", &upload_str, false);
    frame.draw_kpi(kpi_mq, "MQTT", mqtt_str, false);
    frame
}

fn status_label(v: &VehicleState) -> &'static str {
    match (&v.authorized_hook, &v.upload) {
        (Some(_), Some(r)) => match r.status {
            HookStatus::Pending => "PEND",
            HookStatus::Accepted => "RUN",
            HookStatus::Completed => "DONE",
            HookStatus::Failed => "FAIL",
            HookStatus::Waiting => "WAIT",
        },
        (Some(_), None) => "--",
        (None, _) => "IDLE",
    }
}

fn draw_signal_icon(frame: &mut Frame, x: u16, y: u16, online: OnlineState) {
    let icon = match online {
        OnlineState::Online => &SIGNAL_ONLINE,
        OnlineState::Offline => &SIGNAL_OFFLINE,
        OnlineState::Unknown => &SIGNAL_PROBING,
    };
    for (r, &bits) in icon.iter().enumerate() {
        for c in 0..13u16 {
            if (bits & (1u16 << (12 - c))) != 0 {
                frame.set_pixel(x + c, y + (r as u16), true);
            }
        }
    }
}

fn draw_vehicle_row(frame: &mut Frame, x0: u16, y: u16, v: &VehicleState) {
    if v.authorized_hook.is_some() {
        let _ = Rectangle::new(Point::new(i32::from(x0), i32::from(y + 3)), Size::new(3, 3))
            .into_styled(PrimitiveStyle::with_fill(BinaryColor::On))
            .draw(frame);
    }
    let style = MonoTextStyle::new(&FONT_6X10, BinaryColor::On);
    let _ = Text::with_baseline(
        &v.sn.as_str()[SN_LEN - 8..],
        Point::new(i32::from(x0 + 6), i32::from(y)),
        style,
        Baseline::Top,
    )
    .draw(frame);
    draw_signal_icon(frame, x0 + 57, y, v.online);
    let _ = Text::with_baseline(
        status_label(v),
        Point::new(i32::from(x0 + 74), i32::from(y)),
        style,
        Baseline::Top,
    )
    .draw(frame);
}

fn draw_auth_error_placeholder(frame: &mut Frame, rect: Rect) {
    let (cx, icon_y) = (rect.x + rect.width / 2, rect.y + 14);
    let icon = icons::size24px::cloud::CloudError::new(BinaryColor::On);
    let _ = Image::new(
        &icon,
        Point::new(i32::from(cx.saturating_sub(12)), i32::from(icon_y)),
    )
    .draw(frame);
    let centered = TextStyleBuilder::new()
        .alignment(Alignment::Center)
        .baseline(Baseline::Top)
        .build();
    let _ = Text::with_text_style(
        "AWS AUTH FAILED",
        Point::new(i32::from(cx), i32::from(icon_y + 30)),
        MonoTextStyle::new(&FONT_6X13_BOLD, BinaryColor::On),
        centered,
    )
    .draw(frame);
    let _ = Text::with_text_style(
        "REFRESH CREDENTIALS",
        Point::new(i32::from(cx), i32::from(icon_y + 48)),
        MonoTextStyle::new(&FONT_6X10, BinaryColor::On),
        centered,
    )
    .draw(frame);
}
