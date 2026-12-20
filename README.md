# Corona CRPack Builder

An AstroBox NG API Level 4 Rust/WASM editor and native `corona` CLI for creating Canopus Resource Pack (`.crpack`) v1 files from watch firmware. Both use the same `corona-core` library.

## What it does

- Opens a firmware `.bin` OTA ZIP/JAR containing `vela_resource.bin` or `app.bin`, or a raw ROMFS image. Band 11+ ships one `vela_resource.bin` mounted at `/resource`; Split ZIP packages on Band 9 and 10 mount `app.bin` at `/resource/app`.
- Opens Band 9 Pro (N67) full ZZ firmware directly. Tested with the Chinese `3.1.190` release. Browse `system/image/launcher/` or search for `alarm.rle`. Exported mappings point to `/system/image/`. The importer indexes loose images and EGMI entries with unambiguous names found in the firmware. Entries with only a numeric ID or a dynamically generated name are omitted. It retains the indexed bytes in memory and releases the OTA after import.
- Browses the ROMFS resource tree without changing the source firmware.
- Previews files recognized as LVGL images (v9 I8/A8/ARGB8888/I4/A4 uncompressed or RLE, v8 RGB565 and plain or RLE I8), PNG, and JPEG.
- Extracts the selected resource in its current state; recognized image resources can also be converted and extracted as PNG.
- Replaces a selected resource with a PNG converted against its original BIN template (with bidirectional conversion across supported formats), or with arbitrary file bytes.
- Edits third-party application icons separately from the firmware tree: Canopus uses its exact runtime-path mapping, while QuickApps use package-based `quickappIcons` declarations.
- Adds custom runtime file rules without requiring the source to exist in firmware. PNGs default to lossless LVGL v9 ARGB8888 at their own dimensions; original BIN templates are optional. Imported rules, aliases, directory mappings and unmapped files are retained.
- Exports only replaced files plus a root `corona.json` manifest as a `.crpack` ZIP. Imports also accept the legacy root `canora.json`, but reject packs containing both names. Re-export always uses `corona.json`.

PNG conversion keeps the original dimensions and stride. Inputs with the same aspect ratio are automatically scaled up or down to the original dimensions using nearest-neighbor sampling, preserving palette colors and transparent pixels; different aspect ratios are rejected without padding, cropping, or stretching. Same-size inputs are not resampled. PNG inputs are limited to 64 MiB and 16 * 1024 * 1024 pixels. PNGs with more than 256 RGBA colors require opting into lossy quantization. Unsupported BIN formats remain extractable and replaceable as ordinary files, but are not previewed or converted. When a resource has a pending replacement, extraction uses that current replacement; otherwise it extracts the firmware original.

CRPack export follows `../Canopus-Module-Resource-Hook/docs/interconnect_proto.md`. Import and export do not impose a file-count limit; export validates safe paths, `themeId`, mapping count and generated `mappings.tsv` size, manifest size and the 64 MiB uncompressed package limit. It does not install a pack or send it to the watch. Packs with more than 128 files require an updated device Manager; Interconnect's four-digit hexadecimal file index still limits a single transfer to 65,536 files, including `corona.json`.

The initial target is Xiaomi Band 11 firmware `4.100.155`; `targets` is inferred from the selected firmware filename when possible and remains editable. The importer streams the ROMFS tree into metadata and reads original file bytes lazily; it does not keep a full expanded ROMFS in memory. AstroBox's file-picker still passes the complete compressed archive to the WASM plugin. For deflated ROMFS entries, loading a selected file may need to inflate the stream up to that file's offset, trading latency for lower memory use. Actual imports remain subject to available host memory.

## Native CLI: one icon theme, multiple firmwares

The CLI separates shared source assets in `theme.json` from per-firmware resource bindings in `targets/*.json`. Each target pins the SHA-256 of its complete firmware (no per-resource hashes) and uses that firmware's original image templates. Builds produce one `.crpack` per target; no model service or AstroBox host is required.

```bash
cargo install --path crates/corona-cli --locked
corona init my-icons --theme-id dark --name "Dark Icons" \
  --firmware /path/to/firmware-A.bin --target band11-A
corona target add band11-B --theme my-icons --firmware /path/to/firmware-B.bin
corona ls --theme my-icons --target band11-A --images --json
# Add source images and declare logical icon roles and target bindings.
corona check --theme my-icons --all-targets --json
corona build --theme my-icons --all-targets --output ./packs
```

For installation from crates.io, use `cargo install corona-cli --locked`. The crate package is `corona-cli`; the installed executable is `corona`. The shared library is published separately as `corona-core`.

Existing packs can be imported with `corona import pack.crpack --into ./theme --firmware firmware.bin --target p67-3.101.043`. Import defaults to preserving original archive paths, ordered rules, application declarations and all file bytes, even when sources are absent from firmware. Use `--normalize-firmware` to opt into the older editable firmware-role workflow. `corona plan --theme ./theme --from p67-3.101.043 --target q66-4.100.155` proposes bindings without changing them; `corona preview --theme ./theme --target q66-4.100.155 --verify` previews actual encoded resources and verifies conversion. Explicit target exclusions let one firmware retain icons another firmware cannot use. Native batch operations traverse compressed resources once instead of restarting decompression for every icon.

### Dynamic calendar icons

Edit a target's calendar layers and preview a date using the same CRPack declaration as the plugin's calendar workshop.

```bash
corona calendar show --theme my-icons --target band11-A --json
corona calendar set weekday --theme my-icons --target band11-A \
  --align top_mid --x 0 --y 15 --size 17 --color '#E94640'
corona calendar preview --theme my-icons --target band11-A \
  --date 2026-12-19 --output saturday.svg
```

Use `corona calendar background --theme my-icons --target band11-A --input bg.png` to supply a background (96×96 on Band 9 Pro, 112×112 on other supported targets). The SVG uses local fonts. See the [CLI guide](crates/corona-cli/README.md#dynamic-calendar-icons) for image layers, device defaults and reset behavior.

### Custom runtime rules

```bash
# PNGs default to source-dimension LVGL v9 ARGB8888; no template is required.
corona mapping add --theme ./my-icons --target band11-A \
  --source /data/custom/icon.bin --input ./icon.png
corona mapping list --theme ./my-icons --target band11-A --json
corona mapping remove --theme ./my-icons --target band11-A \
  --source /data/custom/icon.bin
```

The package destination is generated automatically; advanced callers may supply `--destination` or an original BIN `--template`. Non-PNG inputs, or inputs explicitly marked `--raw`, are copied unchanged without image validation. Multiple source paths may share a destination. Directory mappings remain supported by import/configuration, while the convenience command focuses on exact files. CLI targets still require pinned firmware, but custom sources are never looked up in its inventory. The editor can author these rules without firmware and retains them when firmware changes. Successful encoding does not establish device compatibility or whether a runtime read actually occurs.

### Third-party application icons

```bash
# Canopus uses the known 117x117 LVGL v9 ARGB8888 layout by default.
corona icon set --canopus ./canopus.png --theme ./my-icons
# QuickApp PNGs need no template: retain their dimensions and alpha as LVGL v9 ARGB8888.
corona icon set --package ng.lst.corona ./corona.png \
  --theme ./my-icons
corona icon ls --theme ./my-icons --json
corona icon remove --package ng.lst.corona --theme ./my-icons
```

QuickApp PNGs without `--template` are encoded losslessly at their own dimensions as uncompressed LVGL v9 ARGB8888, retaining alpha. An optional original LVGL BIN template preserves the existing proportional-resize/layout behavior. Use `--raw` for an already encoded, supported LVGL BIN. Commands copy assets into the project and update declarations; existing `check`, `preview --verify`, and `build` include these icons without ordinary firmware bindings. Targets can override application assets/templates in their configs. CLI builds still use explicit fingerprinted firmware targets. The plugin's **Third-party application icons** section can import, preview, replace, and export these icons without loading firmware.

Canopus exports an exact mapping from `/data/canopus/manager_icon.bin`; QuickApps export optional `quickappIcons` entries with `package` and a safe archive-relative `.bin` `destination`. Both share the existing CRPack path, rule-count, manifest, TSV, and total-byte limits. Import/re-export preserves these declarations, including normalized `@quickapp-icon/<package>` rules. Package identifiers are opaque exact strings (even empty, Unicode or containing spaces/slashes), never trimmed or treated as paths. Only the 255-byte UTF-8 source budget and forbidden TSV bytes 0–31/127 apply. New QuickApp destinations use `quickapp-icons/<16-hex-hash>.bin`; imported safe destinations may be shared by multiple icons.

QuickApp icon application requires an updated device Manager/module and an approved exact device target; the current sibling contract supports Band 11 `.139/.155`, not `.043` or PNG/in-memory source icons. Old receivers may ignore this optional field. The Canopus preset is a layout-only template, not the original artwork, and is not a compatibility claim for other devices; supply an explicit template for another layout. Creating a pack neither installs applications nor writes device files, and successful encoding does not prove Launcher refresh on a watch.

See [the CLI guide](crates/corona-cli/README.md) for import preservation/limitations, schemas, extraction, exclusions, planning, previews, machine-readable diagnostics and safety rules.

## AstroBox plugin build

Requires an AstroBox NG host with API Level 4 support.

API Level 4 uses async WIT exports, while the Rust guest standard library must target WASI P2:

```bash
rustup target add wasm32-wasip2
python3 scripts/build_dist.py --release --package
```

The `.abp` output is the installable AstroBox plugin. A `.crpack` is generated from either the plugin UI or the native CLI.

The root package remains the plugin; `crates/corona-core` and `crates/corona-cli` are workspace members. Default Cargo commands build/test the native core and CLI. The plugin script selects its package and `wasm32-wasip2` target explicitly.

## Tests

```bash
cargo test --locked
cargo test -p corona-crpack-builder
CORONA_TEST_FIRMWARE="/path/to/miwear.watch.q66tc_v4.100.155_full_f1c824fe.bin" \
  cargo test -p corona-core parses_real_firmware_when_requested -- --nocapture
fw="/path/to/miwear.watch.n67cn_v3.1.190_full_77174e6a.bin"
CORONA_TEST_FIRMWARE="$fw" cargo test --locked --workspace
```
