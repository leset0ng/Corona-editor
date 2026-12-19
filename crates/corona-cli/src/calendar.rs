//! Target-scoped editing of the existing CRPack calendar declaration.
use std::path::PathBuf;

use clap::{Args, Subcommand};
use corona_core::{crpack, project};
use serde_json::{Value, json};

use super::{
    Failure, Result,
    mapping::{self, Selection},
};

mod render;

const LAUNCHER: &str = "/resource/app/perpetual_calendar/launcher_icon.bin";
const BACKGROUND: &str = "/resource/app/perpetual_calendar/calendar_background_icon.bin";

#[derive(Subcommand)]
pub(super) enum CalendarCommand {
    /// Show the effective calendar and its source without reading firmware.
    Show(Selection),
    /// Edit one layer, keeping other layers and unspecified settings.
    Set(Set),
    /// Remove the target override, restoring the theme calendar or device defaults.
    Reset(Selection),
    /// Map a 112x112 PNG or LVGL BIN, or remove its exact mapping.
    Background(Background),
    /// Render a self-contained 112x112 SVG using local fonts.
    Preview(Preview),
}

#[derive(Args)]
pub(super) struct Set {
    #[command(flatten)]
    selection: Selection,
    #[arg(value_parser = ["month", "day", "weekday"])]
    layer: String,
    /// New layers default to text. Use none to hide a layer.
    #[arg(long = "type", value_parser = ["text", "image", "none"])]
    kind: Option<String>,
    #[arg(long, value_parser = ["top_left", "top_mid", "top_right", "center"])]
    align: Option<String>,
    /// Horizontal offset in pixels (-112 through 112).
    #[arg(long, allow_negative_numbers = true)]
    x: Option<i32>,
    /// Vertical offset in pixels (-112 through 112).
    #[arg(long, allow_negative_numbers = true)]
    y: Option<i32>,
    /// Text size in pixels (8 through 72), or 0 for native sizing.
    #[arg(long)]
    size: Option<u32>,
    /// Text color as #RRGGBB, or native to clear it.
    #[arg(long)]
    color: Option<String>,
    /// JSON file of labels or packaged BIN paths (12/31/7 entries, Monday first).
    #[arg(long, value_name = "FILE")]
    context: Option<PathBuf>,
}

#[derive(Args)]
pub(super) struct Background {
    #[command(flatten)]
    selection: Selection,
    #[arg(long, required_unless_present = "clear", conflicts_with = "clear")]
    input: Option<PathBuf>,
    /// Detach the exact background rule and retain packaged files.
    #[arg(long)]
    clear: bool,
    /// Override automatic resource selection for an unrecognized firmware.
    #[arg(long, value_parser = ["launcher", "background"])]
    resource: Option<String>,
    /// Replace an existing exact mapping with an unshared destination.
    #[arg(long, requires = "input")]
    force: bool,
}

#[derive(Args)]
pub(super) struct Preview {
    #[command(flatten)]
    selection: Selection,
    #[arg(long, value_name = "YYYY-MM-DD")]
    date: String,
    #[arg(long, value_name = "FILE.svg")]
    output: PathBuf,
    #[arg(long)]
    force: bool,
}

impl CalendarCommand {
    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::Show(_) => "calendar show",
            Self::Set(_) => "calendar set",
            Self::Reset(_) => "calendar reset",
            Self::Background(_) => "calendar background",
            Self::Preview(_) => "calendar preview",
        }
    }
}

pub(super) fn run(command: CalendarCommand) -> Result<Value> {
    match command {
        CalendarCommand::Show(selection) => {
            let theme = project::load_theme(&selection.theme)?;
            let target = project::load_target(&theme, &selection.target)?;
            Ok(summary(&selection, &theme, &target))
        }
        CalendarCommand::Set(args) => edit(&args.selection, Some(&args)),
        CalendarCommand::Reset(selection) => edit(&selection, None),
        CalendarCommand::Background(args) => background(args),
        CalendarCommand::Preview(args) => render::preview(args),
    }
}

fn summary(
    selection: &Selection,
    theme: &project::ThemeProject,
    target: &project::Target,
) -> Value {
    let origin = if target.calendar.is_some() {
        "target"
    } else if theme.theme.calendar.is_some() {
        "theme"
    } else {
        "device"
    };
    let rules: Vec<_> = target
        .runtime_mappings
        .iter()
        .filter(|rule| {
            [LAUNCHER, BACKGROUND].iter().any(|source| {
                rule.source == *source
                    || (rule.source.ends_with('/') && source.starts_with(&rule.source))
            })
        })
        .collect();
    json!({"target": selection.target, "origin": origin,
        "calendar": target.calendar.as_ref().or(theme.theme.calendar.as_ref()),
        "backgroundMappings": rules})
}

fn patch(args: &Set, theme_id: &str, slot: &mut Option<crpack::CalendarItem>) -> Result<()> {
    let mut item = json!(slot);
    let old = item["type"].as_str().unwrap_or("none");
    let kind = args
        .kind
        .as_deref()
        .unwrap_or(if old == "image" { "image" } else { "text" });
    if kind != old || item.is_null() {
        item = json!({"type": kind});
    }
    if let Some(align) = &args.align {
        item["align"] = json!(align);
    }
    if let Some(x) = args.x {
        item["x"] = json!(x);
    }
    if let Some(y) = args.y {
        item["y"] = json!(y);
    }
    if let Some(path) = &args.context {
        item["context"] = super::read_json(path)?;
    }
    if kind == "none" && item.as_object().unwrap().len() != 1 {
        return Err(Failure::new(
            "calendar",
            "hidden layers accept only --type none",
        ));
    }
    if kind != "text" && (args.size.is_some() || args.color.is_some()) {
        return Err(Failure::new(
            "calendar",
            "--size and --color require a text layer",
        ));
    }
    if let Some(size) = args.size {
        item["size"] = json!(size);
    }
    if let Some(color) = &args.color {
        if color == "native" {
            item.as_object_mut().unwrap().remove("color");
        } else {
            item["color"] = json!(color);
        }
    }
    *slot = Some(
        crpack::parse_calendar_item(&args.layer, &item, theme_id)
            .map_err(|e| Failure::new("calendar", e))?,
    );
    Ok(())
}

fn edit(selection: &Selection, args: Option<&Set>) -> Result<Value> {
    let (theme, mut target, config, mut protected) = mapping::load(selection)?;
    let mut value = super::read_json(&config)?;
    if let Some(args) = args {
        if let Some(path) = &args.context {
            protected.push(path.clone());
        }
        // A target overrides the entire declaration. Copy inherited siblings on first edit.
        let calendar = target
            .calendar
            .get_or_insert_with(|| theme.theme.calendar.clone().unwrap_or_default());
        let slot = match args.layer.as_str() {
            "month" => &mut calendar.month,
            "day" => &mut calendar.day,
            _ => &mut calendar.weekday,
        };
        patch(args, &theme.theme.theme_id, slot)?;
        value["calendar"] = json!(calendar);
        prepare(&theme, &selection.target, &target)?;
    } else {
        // Removing the last declaration may legitimately leave an empty project.
        target.calendar = None;
        value.as_object_mut().unwrap().remove("calendar");
    }
    let bytes = super::json_bytes(&value)?;
    if bytes.len() > 1024 * 1024 {
        return Err(Failure::new(
            "config_size",
            "updated target config exceeds the 1 MiB limit",
        ));
    }
    let staged = super::stage(&config, &bytes)?;
    super::icon::config_preflight(&config, &protected)?;
    super::commit(staged, &config, true)?;
    Ok(summary(selection, &theme, &target))
}

fn prepare(theme: &project::ThemeProject, id: &str, target: &project::Target) -> Result<Vec<u8>> {
    let prepared = project::prepare_target_config(theme, id, target);
    prepared.pack.ok_or_else(|| Failure {
        code: "validation",
        message: "calendar target failed validation; project is unchanged".into(),
        details: json!({"targets": [prepared.report]}),
    })
}

fn firmware(
    theme: &project::ThemeProject,
    id: &str,
    target: &project::Target,
) -> Result<project::LoadedFirmware> {
    let path = project::target_firmware_path(theme, id, target);
    Ok(project::load_firmware(
        &path,
        Some(&target.firmware_sha256),
    )?)
}

fn stock_source(firmware: &project::LoadedFirmware) -> Option<&'static str> {
    [LAUNCHER, BACKGROUND]
        .into_iter()
        .find(|source| firmware.index.file(&source["/resource/".len()..]).is_some())
}

fn background(args: Background) -> Result<Value> {
    let theme = project::load_theme(&args.selection.theme)?;
    let target = project::load_target(&theme, &args.selection.target)?;
    let source = match args.resource.as_deref() {
        Some("launcher") => LAUNCHER,
        Some("background") => BACKGROUND,
        _ => match [LAUNCHER, BACKGROUND].into_iter().find(|source| {
            target
                .runtime_mappings
                .iter()
                .any(|rule| rule.source == *source)
        }) {
            Some(source) => source,
            None => stock_source(&firmware(&theme, &args.selection.target, &target)?).ok_or_else(
                || {
                    Failure::new(
                        "calendar_background",
                        "no known calendar resource; specify --resource launcher or background",
                    )
                },
            )?,
        },
    };
    if target
        .runtime_mappings
        .iter()
        .any(|rule| rule.source.ends_with('/') && source.starts_with(&rule.source))
    {
        return Err(Failure::new(
            "calendar_background",
            "a directory mapping covers this resource; edit that mapping directly",
        ));
    }
    // Clearing a rule intentionally retains its files. Allocate a fresh destination
    // on re-add so a previous background still used by a frame remains intact.
    let destination = if args.input.is_some()
        && !target
            .runtime_mappings
            .iter()
            .any(|rule| rule.source == source)
    {
        (0..=target.runtime_files.len())
            .map(|n| format!("calendar/background-{n}.bin"))
            .find(|path| !target.runtime_files.contains_key(path))
    } else {
        None
    };
    mapping::calendar_background(
        args.selection,
        source.into(),
        args.input,
        destination,
        args.force,
    )
}
