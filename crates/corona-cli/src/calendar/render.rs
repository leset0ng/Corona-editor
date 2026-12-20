//! Offline approximation of device typography, with actual encoded bitmap layers.
use base64::{Engine, engine::general_purpose::STANDARD};
use corona_core::crpack::{CalendarAlign, CalendarItem, UnpackedCrpack};
use serde_json::{Value, json};

use super::{Failure, Preview, Result, SOURCES, project};
use crate::preview::{decode_bounded, png};

struct Date {
    month: usize,
    day: usize,
    weekday: usize,
}

impl Date {
    fn parse(date: &str) -> Result<Self> {
        let invalid = || {
            Failure::new(
                "calendar_date",
                "expected a valid date in YYYY-MM-DD format",
            )
        };
        if date.len() != 10
            || !date.bytes().enumerate().all(|(i, b)| match i {
                4 | 7 => b == b'-',
                _ => b.is_ascii_digit(),
            })
        {
            return Err(invalid());
        }
        let year = date[..4].parse::<usize>().map_err(|_| invalid())?;
        let month = date[5..7].parse::<usize>().map_err(|_| invalid())?;
        let day = date[8..].parse::<usize>().map_err(|_| invalid())?;
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let days = [
            31,
            28 + usize::from(leap),
            31,
            30,
            31,
            30,
            31,
            31,
            30,
            31,
            30,
            31,
        ];
        if year == 0 || !(1..=12).contains(&month) || !(1..=days[month - 1]).contains(&day) {
            return Err(invalid());
        }
        // 0001-01-01 was Monday in the proleptic Gregorian calendar.
        let y = year - 1;
        let weekday =
            (365 * y + y / 4 - y / 100 + y / 400 + days[..month - 1].iter().sum::<usize>() + day
                - 1)
                % 7;
        Ok(Self {
            month,
            day,
            weekday,
        })
    }
}

fn bitmap(
    svg: &mut String,
    side: i32,
    bytes: &[u8],
    align: CalendarAlign,
    x: i32,
    y: i32,
) -> Result<()> {
    let (_, image) = decode_bounded(bytes)?;
    let (w, h) = (image.width() as i32, image.height() as i32);
    let left = x + match align {
        CalendarAlign::TopLeft => 0,
        CalendarAlign::TopRight => side - w,
        _ => (side - w) / 2,
    };
    let top = y + if align == CalendarAlign::Center {
        (side - h) / 2
    } else {
        0
    };
    // Clip before embedding so even a very large frame produces a small SVG.
    let width = (left + w).min(side) - left.max(0);
    let height = (top + h).min(side) - top.max(0);
    if width > 0 && height > 0 {
        let cropped = image::imageops::crop_imm(
            &image,
            (-left).max(0) as u32,
            (-top).max(0) as u32,
            width as u32,
            height as u32,
        )
        .to_image();
        let data = STANDARD.encode(png(&cropped)?);
        svg.push_str(&format!(r#"<image x="{}" y="{}" width="{width}" height="{height}" href="data:image/png;base64,{data}"/>"#, left.max(0), top.max(0)));
    }
    Ok(())
}

fn mapped_background(pack: &UnpackedCrpack) -> Option<(&'static str, &[u8])> {
    for source in SOURCES {
        // Exact exceptions win over directory rules regardless of declaration order.
        let best = pack
            .mappings
            .iter()
            .filter(|rule| {
                rule.source == source
                    || (rule.source.ends_with('/') && source.starts_with(&rule.source))
            })
            .max_by_key(|rule| rule.source.len());
        if let Some(rule) = best {
            let path = format!("{}{}", rule.destination, &source[rule.source.len()..]);
            if let Some(data) = pack.replacements.get(&path) {
                return Some((source, data));
            }
        }
    }
    None
}

fn draw_layers(svg: &mut String, side: i32, pack: &UnpackedCrpack, date: Date) -> Result<()> {
    let calendar = pack.calendar.clone().unwrap_or_default();
    let weekday = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"][date.weekday];
    for (item, index, label, native_size, native_color, default_y) in [
        (
            calendar.month,
            date.month - 1,
            date.month.to_string(),
            20,
            "#000000",
            None,
        ),
        (
            calendar.day,
            date.day - 1,
            date.day.to_string(),
            48,
            "#000000",
            Some(34),
        ),
        (
            calendar.weekday,
            date.weekday,
            weekday.to_string(),
            20,
            "#3482FF",
            Some(17),
        ),
    ] {
        let default = default_y.map(|y| CalendarItem::Text {
            x: 0,
            y,
            align: CalendarAlign::TopMid,
            size: 0,
            color: None,
            context: Vec::new(),
        });
        match item.or(default) {
            None | Some(CalendarItem::None) => (),
            Some(CalendarItem::Image {
                x,
                y,
                align,
                context,
                ..
            }) => {
                // The manifest parser checks frame counts and packaged paths.
                bitmap(svg, side, &pack.replacements[&context[index]], align, x, y)?;
            }
            Some(CalendarItem::Text {
                x,
                y,
                align,
                size,
                color,
                context,
            }) => {
                let label = context.get(index).unwrap_or(&label);
                if label.is_empty() {
                    continue;
                }
                let escaped = label
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;");
                let (left, anchor) = match align {
                    CalendarAlign::TopLeft => (x, "start"),
                    CalendarAlign::TopRight => (side + x, "end"),
                    _ => (side / 2 + x, "middle"),
                };
                let (top, baseline) = if align == CalendarAlign::Center {
                    (side / 2 + y, "central")
                } else {
                    (y, "text-before-edge")
                };
                let size = if size == 0 { native_size } else { size };
                let color = color.as_deref().unwrap_or(native_color);
                svg.push_str(&format!(r#"<text x="{left}" y="{top}" text-anchor="{anchor}" dominant-baseline="{baseline}" font-size="{size}" fill="{color}" xml:space="preserve">{escaped}</text>"#));
            }
        }
    }
    Ok(())
}

pub(super) fn preview(args: Preview) -> Result<Value> {
    let date = Date::parse(&args.date)?;
    let selection = args.selection;
    let theme = project::load_theme(&selection.theme)?;
    let mut target = project::load_target(&theme, &selection.target)?;
    // A fresh project has no exportable files. Make the native hidden month
    // explicit in memory so it can preview the original icon before any edits.
    if target
        .calendar
        .as_ref()
        .or(theme.theme.calendar.as_ref())
        .is_none_or(|cal| cal.is_empty())
    {
        target.calendar = Some(corona_core::crpack::CalendarDeclaration {
            month: Some(CalendarItem::None),
            ..Default::default()
        });
    }
    let mut protected = crate::project_inputs(&theme, None)?;
    protected.push(crate::theme_input(&selection.theme, &theme));
    let output = &args.output;
    crate::path_text(output)?;
    if !output
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
    {
        return Err(Failure::new(
            "calendar_output",
            "calendar preview requires an .svg output",
        ));
    }
    crate::preflight(output, args.force, &protected)?;
    let pack =
        corona_core::crpack::validate_crpack(&super::prepare(&theme, &selection.target, &target)?)?;
    let stock;
    let (background, source, image) = if let Some((source, bytes)) = mapped_background(&pack) {
        ("pack", source, Some(bytes))
    } else {
        let firmware = super::firmware(&theme, &selection.target, &target)?;
        if let Some(path) = super::stock_path(&firmware, &SOURCES) {
            let file = firmware
                .index
                .file(path)
                .expect("indexed calendar resource");
            crate::validate_extract_resource(
                file.size,
                file.image.is_some(),
                crate::ExtractFormat::Png,
            )?;
            stock = firmware
                .index
                .file_bytes(path)?
                .expect("indexed calendar resource");
            ("firmware", path, Some(stock.as_slice()))
        } else {
            ("transparent", "", None)
        }
    };
    let side = if source.trim_start_matches('/') == super::N67_LAUNCHER.trim_start_matches('/') {
        96
    } else {
        112
    };
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{side}" height="{side}" viewBox="0 0 {side} {side}" overflow="hidden" font-family="sans-serif">"#
    );
    if let Some(bytes) = image {
        bitmap(&mut svg, side, bytes, CalendarAlign::TopLeft, 0, 0)?;
    }
    draw_layers(&mut svg, side, &pack, date)?;
    svg.push_str("</svg>\n");
    if let Some(parent) = output.parent() {
        crate::make_dir(parent)?;
    }
    crate::commit(crate::stage(output, svg.as_bytes())?, output, args.force)?;
    Ok(
        json!({"target": selection.target, "date": args.date, "output": output, "background": background,
        "width": side, "height": side, "approximate": true}),
    )
}
