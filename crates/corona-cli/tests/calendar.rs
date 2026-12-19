use std::{fs, path::Path, process::Command};

use image::{Rgba, RgbaImage};
use serde_json::{Value, json};

fn run(root: &Path, args: &[&str], ok: bool) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_corona"))
        .current_dir(root)
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    let value: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("{args:?}: {}", String::from_utf8_lossy(&output.stderr)));
    assert_eq!(output.status.success(), ok, "{args:?}: {value}");
    assert_eq!(value["ok"], ok);
    value
}

fn calendar(root: &Path, args: &[&str], ok: bool) -> Value {
    let mut command = vec!["calendar"];
    command.extend_from_slice(args);
    command.extend(["--theme", "theme", "--target", "A"]);
    run(root, &command, ok)
}

fn fixture(name: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    RgbaImage::from_pixel(112, 112, Rgba([1u8, 2, 3, 255]))
        .save(root.join("bg.png"))
        .unwrap();
    let image = corona_core::lvgl::encode_png_argb8888(&fs::read(root.join("bg.png")).unwrap())
        .unwrap()
        .bytes;
    let length = 160 + image.len();
    let mut firmware = vec![0; length];
    firmware[..8].copy_from_slice(b"-rom1fs-");
    firmware[8..12].copy_from_slice(&(length as u32).to_be_bytes());
    firmware[16..24].copy_from_slice(b"resource");
    for (offset, next, part) in [
        (32, 64u32, "app"),
        (64, 112, "perpetual_calendar"),
        (112, 0, name),
    ] {
        firmware[offset + 3] = if next == 0 { 2 } else { 1 };
        firmware[offset + 4..offset + 8].copy_from_slice(&next.to_be_bytes());
        firmware[offset + 16..offset + 16 + part.len()].copy_from_slice(part.as_bytes());
    }
    firmware[120..124].copy_from_slice(&(image.len() as u32).to_be_bytes());
    firmware[160..].copy_from_slice(&image);
    fs::write(root.join("firmware.bin"), firmware).unwrap();
    run(
        root,
        &[
            "init",
            "theme",
            "--firmware",
            "firmware.bin",
            "--target",
            "A",
        ],
        true,
    );
    dir
}

#[test]
fn inherited_layers_survive_edits_build_and_reset() {
    let dir = fixture("launcher_icon.bin");
    let root = dir.path();
    let theme = root.join("theme/theme.json");
    let mut value: Value = serde_json::from_slice(&fs::read(&theme).unwrap()).unwrap();
    value["calendar"] = json!({"month":{"type":"none"},"day":{"type":"text","y":32,"size":44}});
    fs::write(&theme, value.to_string()).unwrap();
    assert_eq!(calendar(root, &["show"], true)["origin"], "theme");
    let set = calendar(
        root,
        &[
            "set", "weekday", "--type", "text", "--align", "center", "--x", "-8", "--y", "-30",
            "--color", "#ffaa00",
        ],
        true,
    );
    assert_eq!(set["origin"], "target");
    let edited = calendar(root, &["set", "weekday", "--size", "16"], true);
    let cal = &edited["calendar"];
    assert_eq!(
        cal["weekday"],
        json!({"type":"text","align":"center","x":-8,"y":-30,"size":16,"color":"#FFAA00"})
    );
    assert_eq!(cal["day"]["size"], 44);
    assert_eq!(cal["month"]["type"], "none");
    let built = run(root, &["build", "--theme", "theme", "--target", "A"], true);
    let inspected = run(
        root,
        &["inspect", built["outputs"][0].as_str().unwrap()],
        true,
    );
    assert_eq!(inspected["calendar"], *cal);
    assert_eq!(calendar(root, &["reset"], true)["origin"], "theme");
    assert!(calendar(root, &["show"], true)["calendar"]["weekday"].is_null());
    assert_eq!(fs::read_to_string(theme).unwrap(), value.to_string());
}

#[test]
fn stock_preview_is_read_only_and_invalid_project_layers_fail_check() {
    let dir = fixture("launcher_icon.bin");
    let root = dir.path();
    let config = root.join("theme/targets/A.json");
    let original = fs::read(&config).unwrap();
    let result = calendar(
        root,
        &["preview", "--date", "2026-12-19", "--output", "stock.svg"],
        true,
    );
    assert_eq!(result["background"], "firmware");
    assert!(
        fs::read_to_string(root.join("stock.svg"))
            .unwrap()
            .contains(">周六</text>")
    );
    assert_eq!(fs::read(&config).unwrap(), original);
    let mut target: Value = serde_json::from_slice(&original).unwrap();
    target["calendar"] = json!({"day":{"type":"text","size":73}});
    fs::write(config, target.to_string()).unwrap();
    let check = run(root, &["check", "--theme", "theme", "--target", "A"], false);
    assert!(check.to_string().contains("calendar.day.size"));
}

#[test]
fn invalid_edits_and_previews_leave_inputs_untouched() {
    let dir = fixture("launcher_icon.bin");
    let root = dir.path();
    let config = root.join("theme/targets/A.json");
    let original = fs::read(&config).unwrap();
    fs::write(root.join("labels.json"), r#"["Mon"]"#).unwrap();
    RgbaImage::new(111, 112)
        .save(root.join("small.png"))
        .unwrap();
    for args in [
        &["set", "day", "--x", "113"][..],
        &["set", "weekday", "--size", "7"],
        &["set", "month", "--type", "none", "--align", "center"],
        &["set", "weekday", "--color", "red"],
        &["set", "weekday", "--context", "labels.json"],
        &["set", "day", "--type", "image"],
        &["background", "--input", "small.png"],
        &["preview", "--date", "1900-02-29", "--output", "bad.svg"],
    ] {
        calendar(root, args, false);
    }
    assert_eq!(fs::read(config).unwrap(), original);
    assert!(!root.join("bad.svg").exists());
    assert!(!root.join("theme/assets/runtime-files").exists());
}

#[test]
fn preview_uses_the_date_and_actual_background_and_escapes_text() {
    for name in ["launcher_icon.bin", "calendar_background_icon.bin"] {
        let dir = fixture(name);
        let root = dir.path();
        fs::write(
            root.join("labels.json"),
            json!(["Mon", "Tue", "Wed", "<Thu>&", "Fri", "Sat", "Sun"]).to_string(),
        )
        .unwrap();
        calendar(root, &["set", "weekday", "--context", "labels.json"], true);
        let preview = ["preview", "--date", "2024-02-29", "--output", "out.svg"];
        assert_eq!(calendar(root, &preview, true)["background"], "firmware");
        let bg = calendar(root, &["background", "--input", "bg.png"], true);
        assert_eq!(
            bg["source"],
            format!("/resource/app/perpetual_calendar/{name}")
        );
        fs::remove_file(root.join("bg.png")).unwrap();
        calendar(root, &preview, false);
        let mut force = preview.to_vec();
        force.push("--force");
        assert_eq!(calendar(root, &force, true)["background"], "pack");
        let svg = fs::read_to_string(root.join("out.svg")).unwrap();
        assert!(svg.contains("data:image/png;base64,"));
        assert!(svg.contains(">29</text>"));
        assert!(svg.contains("&lt;Thu&gt;&amp;"));
        let paths = vec![bg["destination"].clone(); 7];
        fs::write(root.join("frames.json"), json!(paths).to_string()).unwrap();
        calendar(
            root,
            &[
                "set",
                "weekday",
                "--type",
                "image",
                "--context",
                "frames.json",
            ],
            true,
        );
        calendar(root, &force, true);
        assert_eq!(
            fs::read_to_string(root.join("out.svg"))
                .unwrap()
                .matches("<image ")
                .count(),
            2
        );
        let copied = root
            .join("theme")
            .join(bg["asset"]["input"].as_str().unwrap());
        fs::copy(copied, root.join("bg.png")).unwrap();
        calendar(root, &["background", "--input", "bg.png", "--force"], false);
        calendar(root, &["background", "--clear"], true);
        assert_eq!(calendar(root, &force, true)["background"], "firmware");
        let fresh = calendar(root, &["background", "--input", "bg.png"], true);
        assert_ne!(fresh["destination"], bg["destination"]);
    }
}
