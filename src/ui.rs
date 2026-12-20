use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, OnceLock};

use astrobox_ng_wit::astrobox::psys_host_v4::{self as psys_host, ui};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;

use crate::crpack::{self, Mapping, PackOptions, QuickappIcon};
use crate::firmware::{BrowserEntry, FirmwareIndex, resource_path, resource_source};
use crate::lvgl;
use corona_core::{app_icons, runtime};

const MAX_VISIBLE_ENTRIES: usize = 300;
const MAX_SEARCH_RESULTS: usize = 200;
const FILE_THUMBNAIL_SIZE: u32 = 28;
const SAVE_CHUNK_BYTES: usize = 256 * 1024;
const MAX_ICON_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ResourceFilter {
    All,
    Images,
    Replaced,
}

#[derive(Clone)]
struct IconAsset {
    bytes: Arc<Vec<u8>>,
    preview_uri: Option<String>,
}

impl IconAsset {
    fn new(bytes: Vec<u8>) -> Self {
        Self::shared(Arc::new(bytes))
    }

    fn shared(bytes: Arc<Vec<u8>>) -> Self {
        let preview_uri = preview_from_bytes(bytes.as_slice()).0;
        Self { bytes, preview_uri }
    }
}

#[derive(Clone)]
struct QuickappEntry {
    declaration: QuickappIcon,
    template: Option<Arc<Vec<u8>>>,
    asset: Option<IconAsset>,
}

#[derive(Clone)]
struct IconSnapshot {
    name: String,
    destination: String,
    template_info: Option<lvgl::I8Info>,
    size: Option<usize>,
    preview_uri: Option<String>,
}

#[derive(Clone, Default)]
struct CustomDraft {
    source: String,
    destination: String,
    asset_path: String,
    editing: Option<usize>,
    advanced: bool,
    bytes: Option<Arc<Vec<u8>>>,
    template: Option<Arc<Vec<u8>>>,
    template_disabled: bool,
    upload_name: String,
    preview_uri: Option<String>,
    displayed_size: Option<usize>,
    displayed_image: Option<lvgl::I8Info>,
    feedback: Option<String>,
}

/// A cheap, complete picture of the editable project.
///
/// `replacements` holds `Arc<Vec<u8>>` so snapshots share byte buffers with the
/// live state instead of copying them; `firmware` is a read-only index that
/// edits never touch, so it is intentionally not captured.
#[derive(Clone, Default)]
struct ProjectSnapshot {
    firmware_name: String,
    replacements: BTreeMap<String, Arc<Vec<u8>>>,
    mappings: Vec<Mapping>,
    imported_paths: BTreeSet<String>,
    authored_paths: BTreeSet<String>,
    custom_templates: BTreeMap<String, Arc<Vec<u8>>>,
    canopus_destination: String,
    canopus: Option<IconAsset>,
    quickapps: Vec<QuickappEntry>,
    backgrounds: BackgroundsDraft,
    calendar: CalendarDraft,
    theme_id: String,
    pack_name: String,
    version: String,
    version_code: String,
    author: String,
    description: String,
    target: String,
    allow_quantize: bool,
    resize_filter: lvgl::ResizeFilter,
}

const UNDO_LIMIT: usize = 20;

struct RuleUndo {
    mappings: Vec<Mapping>,
    assets: BTreeMap<String, Option<Vec<u8>>>,
    replacement_paths: BTreeSet<String>,
    templates: BTreeMap<String, Arc<Vec<u8>>>,
    authored_paths: BTreeSet<String>,
}

#[derive(Clone)]
struct RuleSnapshot {
    index: usize,
    source: String,
    destination: String,
    size: usize,
    members: Vec<(String, usize)>,
    verification: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WorkbenchTab {
    Resources,
    Backgrounds,
    Calendar,
    Metadata,
}

impl Default for WorkbenchTab {
    fn default() -> Self {
        Self::Resources
    }
}

impl WorkbenchTab {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Resources => "图标与资源",
            Self::Backgrounds => "系统背景",
            Self::Calendar => "动态日历工坊",
            Self::Metadata => "主题属性与清单",
        }
    }

    pub fn key(&self) -> &'static str {
        match self {
            Self::Resources => "resources",
            Self::Backgrounds => "backgrounds",
            Self::Calendar => "calendar",
            Self::Metadata => "metadata",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BgSurface {
    Launcher,
    ControlCenter,
    Notifications,
    Widgets,
}

impl BgSurface {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Launcher => "桌面 (Launcher)",
            Self::ControlCenter => "控制中心 (Control Center)",
            Self::Notifications => "通知中心 (Notifications)",
            Self::Widgets => "负一屏小部件 (Widgets)",
        }
    }

    pub fn key(&self) -> &'static str {
        match self {
            Self::Launcher => "launcher",
            Self::ControlCenter => "controlCenter",
            Self::Notifications => "notifications",
            Self::Widgets => "widgets",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "launcher" => Some(Self::Launcher),
            "controlCenter" => Some(Self::ControlCenter),
            "notifications" => Some(Self::Notifications),
            "widgets" => Some(Self::Widgets),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BgModeDraft {
    System,
    Blur,
    Image {
        image_path: String,
        bytes: Option<Arc<Vec<u8>>>,
        preview_uri: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub struct BackgroundsDraft {
    pub active_surface: BgSurface,
    pub launcher: BgModeDraft,
    pub control_center: BgModeDraft,
    pub notifications: BgModeDraft,
    pub widgets: BgModeDraft,
}

impl Default for BackgroundsDraft {
    fn default() -> Self {
        Self {
            active_surface: BgSurface::Launcher,
            launcher: BgModeDraft::System,
            control_center: BgModeDraft::System,
            notifications: BgModeDraft::System,
            widgets: BgModeDraft::System,
        }
    }
}

impl BackgroundsDraft {
    pub fn get(&self, surface: BgSurface) -> &BgModeDraft {
        match surface {
            BgSurface::Launcher => &self.launcher,
            BgSurface::ControlCenter => &self.control_center,
            BgSurface::Notifications => &self.notifications,
            BgSurface::Widgets => &self.widgets,
        }
    }

    pub fn get_mut(&mut self, surface: BgSurface) -> &mut BgModeDraft {
        match surface {
            BgSurface::Launcher => &mut self.launcher,
            BgSurface::ControlCenter => &mut self.control_center,
            BgSurface::Notifications => &mut self.notifications,
            BgSurface::Widgets => &mut self.widgets,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CalendarActiveTab {
    Day,
    Month,
    Weekday,
}

impl CalendarActiveTab {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Day => "日期 (Day)",
            Self::Month => "月份 (Month)",
            Self::Weekday => "星期 (Weekday)",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CalendarItemDraft {
    None,
    Text {
        x: i32,
        y: i32,
        align: crpack::CalendarAlign,
        size: u32,
        color: String,
    },
    Image {
        x: i32,
        y: i32,
        align: crpack::CalendarAlign,
        context: Vec<String>,
    },
}

#[derive(Clone, Debug)]
pub struct CalendarDraft {
    pub enabled: bool,
    pub active_tab: CalendarActiveTab,
    pub month: CalendarItemDraft,
    pub day: CalendarItemDraft,
    pub weekday: CalendarItemDraft,
    pub show_guides: bool,
    pub test_year: i32,
    pub test_month: u32,
    pub test_day: u32,
    pub test_weekday: u32,
}

impl Default for CalendarDraft {
    fn default() -> Self {
        Self {
            enabled: false,
            active_tab: CalendarActiveTab::Day,
            month: CalendarItemDraft::None,
            day: CalendarItemDraft::Text {
                x: 0,
                y: 34,
                align: crpack::CalendarAlign::TopMid,
                size: 32,
                color: "#FFFFFF".into(),
            },
            weekday: CalendarItemDraft::Text {
                x: 0,
                y: 14,
                align: crpack::CalendarAlign::TopMid,
                size: 16,
                color: "#FFCC00".into(),
            },
            show_guides: true,
            test_year: 2026,
            test_month: 10,
            test_day: 9,
            test_weekday: 4,
        }
    }
}

impl CalendarDraft {
    pub fn current_item(&self) -> &CalendarItemDraft {
        match self.active_tab {
            CalendarActiveTab::Day => &self.day,
            CalendarActiveTab::Month => &self.month,
            CalendarActiveTab::Weekday => &self.weekday,
        }
    }

    pub fn current_item_mut(&mut self) -> &mut CalendarItemDraft {
        match self.active_tab {
            CalendarActiveTab::Day => &mut self.day,
            CalendarActiveTab::Month => &mut self.month,
            CalendarActiveTab::Weekday => &mut self.weekday,
        }
    }
}

struct UiState {
    root_element_id: Option<String>,
    firmware_name: String,
    firmware: Option<FirmwareIndex>,
    current_dir: String,
    search_query: String,
    filter_mode: ResourceFilter,
    selected_path: Option<String>,
    preview_uri: Option<String>,
    thumbnail_cache: BTreeMap<String, Option<String>>,
    replacements: BTreeMap<String, Vec<u8>>,
    mappings: Vec<Mapping>,
    imported_paths: BTreeSet<String>,
    authored_paths: BTreeSet<String>,
    custom_templates: BTreeMap<String, Arc<Vec<u8>>>,
    custom_draft: CustomDraft,
    custom_search_query: String,
    rule_undo: Option<RuleUndo>,
    /// Full-project undo history. `firmware` is a read-only index and is never
    /// mutated by edits, so it is deliberately excluded from every snapshot.
    undo_stack: Vec<ProjectSnapshot>,
    redo_stack: Vec<ProjectSnapshot>,
    canopus_destination: String,
    canopus: Option<IconAsset>,
    quickapps: Vec<QuickappEntry>,
    quickapp_package: String,
    workbench_tab: WorkbenchTab,
    custom_expanded: bool,
    apps_expanded: bool,
    backgrounds: BackgroundsDraft,
    calendar: CalendarDraft,
    theme_id: String,
    pack_name: String,
    version: String,
    version_code: String,
    author: String,
    description: String,
    target: String,
    allow_quantize: bool,
    resize_filter: lvgl::ResizeFilter,
    busy: Option<BusyKind>,
    status: String,
    error: Option<String>,
    /// Inline validation messages keyed by the field's change event id.
    field_errors: BTreeMap<String, String>,
}

static UI_STATE: OnceLock<Mutex<UiState>> = OnceLock::new();

/// Cached host environment: viewport size and light/dark appearance.
///
/// Both are host calls that only change on resize or theme switch, so they are
/// read once per render rather than on every element build.
#[derive(Clone, Copy, Default)]
struct HostEnv {
    width: u32,
    height: u32,
    dark: bool,
}

static HOST_ENV: OnceLock<Mutex<HostEnv>> = OnceLock::new();

fn host_env() -> &'static Mutex<HostEnv> {
    HOST_ENV.get_or_init(|| Mutex::new(HostEnv::default()))
}

fn current_env() -> HostEnv {
    *host_env()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Refresh the cached viewport and appearance from the host.
pub async fn refresh_host_env() {
    let size = psys_host::ui::get_render_size().await;
    let appearance = psys_host::os::appearance().await;
    let mut env = host_env()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    env.width = size.width;
    env.height = size.height;
    // Treat anything that is not explicitly light as dark, matching the default
    // palette the rest of the UI assumes.
    env.dark = !appearance.eq_ignore_ascii_case("light");
}

/// Height for an image preview frame, clamped so it never exceeds the viewport.
fn preview_height(preferred: u32) -> u32 {
    let env = current_env();
    if env.height == 0 {
        return preferred;
    }
    preferred.min(env.height * 2 / 5).max(120)
}

/// Vertical space available for scrolling lists inside the plugin viewport.
///
/// Falls back to a conservative fixed height when the host cannot report a size,
/// rather than collapsing the list to zero.
fn list_height(fraction: f32) -> u32 {
    let env = current_env();
    if env.height == 0 {
        return (440.0 * fraction) as u32;
    }
    // Reserve roughly a third of the viewport for header, tabs and status.
    let usable = env.height.saturating_mul(2) / 3;
    ((usable as f32) * fraction).max(160.0) as u32
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            root_element_id: None,
            firmware_name: String::new(),
            firmware: None,
            current_dir: String::new(),
            search_query: String::new(),
            filter_mode: ResourceFilter::All,
            selected_path: None,
            preview_uri: None,
            thumbnail_cache: BTreeMap::new(),
            replacements: BTreeMap::new(),
            mappings: Vec::new(),
            imported_paths: BTreeSet::new(),
            authored_paths: BTreeSet::new(),
            custom_templates: BTreeMap::new(),
            custom_draft: CustomDraft::default(),
            custom_search_query: String::new(),
            rule_undo: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            canopus_destination: app_icons::CANOPUS_DESTINATION.into(),
            canopus: None,
            quickapps: Vec::new(),
            quickapp_package: String::new(),
            workbench_tab: WorkbenchTab::Resources,
            custom_expanded: true,
            apps_expanded: false,
            backgrounds: BackgroundsDraft::default(),
            calendar: CalendarDraft::default(),
            theme_id: "corona".into(),
            pack_name: "Corona Resource Pack".into(),
            version: "1.0.0".into(),
            version_code: "1".into(),
            author: String::new(),
            description: String::new(),
            target: String::new(),
            allow_quantize: false,
            resize_filter: lvgl::ResizeFilter::default(),
            busy: None,
            status: "自定义规则和第三方图标无需固件；也可选择固件浏览资源。".into(),
            error: None,
            field_errors: BTreeMap::new(),
        }
    }
}

/// How much of the UI an in-flight operation locks out.
///
/// `Blocking` is reserved for operations that mutate the whole project (firmware
/// load, pack import) where a concurrent edit would be ambiguous. Everything else
/// uses `Background` so read-only navigation stays available while work runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BusyKind {
    /// Long, project-wide operation. Locks mutating actions and navigation.
    Blocking,
    /// Bounded operation (pick a file, write an export). Only mutating actions lock.
    Background,
}

impl UiState {
    fn busy(&self) -> bool {
        self.busy.is_some()
    }

    fn begin_busy(&mut self, kind: BusyKind) {
        self.busy = Some(kind);
    }

    fn clear_busy(&mut self) {
        self.busy = None;
    }
}

fn ui_state() -> &'static Mutex<UiState> {
    UI_STATE.get_or_init(|| Mutex::new(UiState::default()))
}

#[derive(Clone)]
struct UiSnapshot {
    firmware_name: String,
    custom_rules: Vec<RuleSnapshot>,
    unmapped_assets: Vec<(String, usize)>,
    custom_draft: CustomDraft,
    custom_search_query: String,
    can_undo_rule: bool,
    can_undo: bool,
    can_redo: bool,
    file_count: usize,
    image_count: usize,
    browser_root: &'static str,
    current_dir: String,
    search_query: String,
    filter_mode: ResourceFilter,
    entries: Vec<BrowserEntry>,
    thumbnail_uris: BTreeMap<String, String>,
    hidden_entries: usize,
    selected_path: Option<String>,
    selected_size: Option<usize>,
    selected_image: Option<lvgl::I8Info>,
    selected_template_image: bool,
    selected_replaced: bool,
    preview_uri: Option<String>,
    replacement_count: usize,
    firmware_replacement_count: usize,
    icon_replacement_count: usize,
    canopus: IconSnapshot,
    quickapps: Vec<IconSnapshot>,
    quickapp_package: String,
    workbench_tab: WorkbenchTab,
    custom_expanded: bool,
    apps_expanded: bool,
    backgrounds: BackgroundsDraft,
    calendar: CalendarDraft,
    calendar_bg_size: u16,
    calendar_bg_preview_uri: Option<String>,
    calendar_image_previews: BTreeMap<String, String>,
    replacement_sizes: BTreeMap<String, usize>,
    theme_id: String,
    pack_name: String,
    version: String,
    version_code: String,
    author: String,
    description: String,
    target: String,
    allow_quantize: bool,
    resize_filter: lvgl::ResizeFilter,
    busy: bool,
    busy_blocks_navigation: bool,
    field_errors: BTreeMap<String, String>,
    status: String,
    error: Option<String>,
}

fn browser_root(state: &UiState) -> &'static str {
    if state
        .firmware
        .as_ref()
        .is_some_and(|fw| fw.directory_exists("system/image"))
    {
        "/"
    } else {
        "/resource/"
    }
}

fn browsing_status(state: &UiState) -> String {
    if state.current_dir.is_empty() {
        "已返回资源根目录。".into()
    } else {
        format!("正在浏览 {}{}/", browser_root(state), state.current_dir)
    }
}

fn snapshot(state: &mut UiState) -> UiSnapshot {
    let (file_count, image_count, entries, hidden_entries) = if let Some(firmware) = &state.firmware
    {
        let total_files = firmware.file_count();
        let total_images = firmware.image_count();
        let is_images_only = state.filter_mode == ResourceFilter::Images;
        let query = state.search_query.trim();
        let query = resource_path(query).unwrap_or(query).to_lowercase();

        let (entries, hidden_entries) = match state.filter_mode {
            ResourceFilter::Replaced => {
                let mut list = Vec::new();
                for file in firmware.files() {
                    let path = &file.path;
                    let Some(bytes) = resource_replacement(state, path) else {
                        continue;
                    };
                    if !query.is_empty() && !path.to_lowercase().contains(&query) {
                        continue;
                    }
                    let image = lvgl::inspect_image(bytes).or(file.image);
                    let name = resource_file_name(path);
                    list.push(BrowserEntry {
                        name,
                        path: path.clone(),
                        is_directory: false,
                        size: bytes.len(),
                        image,
                        child_count: 0,
                        has_replacements: true,
                    });
                }
                list.sort_by(|left, right| {
                    left.path.to_lowercase().cmp(&right.path.to_lowercase())
                });
                let hidden = list.len().saturating_sub(MAX_SEARCH_RESULTS);
                (list.into_iter().take(MAX_SEARCH_RESULTS).collect(), hidden)
            }
            ResourceFilter::All | ResourceFilter::Images => {
                if state.search_query.trim().is_empty() {
                    let mut all = firmware.entries_in_dir(&state.current_dir);
                    all.retain_mut(|entry| {
                        if entry.is_directory {
                            entry.child_count = firmware.file_count_in_dir(&entry.path);
                            let prefix = format!("{}/", entry.path);
                            entry.has_replacements = firmware.files().iter().any(|file| {
                                file.path.starts_with(&prefix)
                                    && resource_replacement(state, &file.path).is_some()
                            });
                            if is_images_only {
                                firmware.dir_has_images(&entry.path)
                            } else {
                                true
                            }
                        } else {
                            entry.has_replacements =
                                resource_replacement(state, &entry.path).is_some();
                            if is_images_only {
                                entry.image.is_some()
                            } else {
                                true
                            }
                        }
                    });
                    let hidden = all.len().saturating_sub(MAX_VISIBLE_ENTRIES);
                    (all.into_iter().take(MAX_VISIBLE_ENTRIES).collect(), hidden)
                } else {
                    let all = firmware
                        .files()
                        .iter()
                        .filter(|file| {
                            if is_images_only && file.image.is_none() {
                                return false;
                            }
                            file.path.to_lowercase().contains(&query)
                        })
                        .map(|file| BrowserEntry {
                            name: resource_file_name(&file.path),
                            path: file.path.clone(),
                            is_directory: false,
                            size: file.size,
                            image: file.image,
                            child_count: 0,
                            has_replacements: resource_replacement(state, &file.path).is_some(),
                        })
                        .collect::<Vec<_>>();
                    let hidden = all.len().saturating_sub(MAX_SEARCH_RESULTS);
                    (all.into_iter().take(MAX_SEARCH_RESULTS).collect(), hidden)
                }
            }
        };

        (total_files, total_images, entries, hidden_entries)
    } else {
        (0, 0, Vec::new(), 0)
    };

    state.thumbnail_cache.retain(|path, _| {
        entries
            .iter()
            .any(|entry| entry.image.is_some() && entry.path.as_str() == path.as_str())
    });
    let missing_firmware_thumbnails = entries
        .iter()
        .filter(|entry| {
            entry.image.is_some()
                && resource_replacement(state, &entry.path).is_none()
                && !state.thumbnail_cache.contains_key(&entry.path)
        })
        .map(|entry| entry.path.clone())
        .collect::<Vec<_>>();
    let mut generated_thumbnails = state
        .firmware
        .as_ref()
        .and_then(|firmware| {
            firmware
                .file_thumbnail_pngs(&missing_firmware_thumbnails, FILE_THUMBNAIL_SIZE)
                .ok()
        })
        .unwrap_or_default();
    let mut thumbnail_uris = BTreeMap::new();
    for entry in entries.iter().filter(|entry| entry.image.is_some()) {
        if !state.thumbnail_cache.contains_key(&entry.path) {
            let thumbnail_uri = resource_replacement(state, &entry.path)
                .and_then(thumbnail_from_bytes)
                .or_else(|| {
                    generated_thumbnails
                        .remove(&entry.path)
                        .map(thumbnail_uri_from_png)
                });
            state
                .thumbnail_cache
                .insert(entry.path.clone(), thumbnail_uri);
        }
        if let Some(Some(uri)) = state.thumbnail_cache.get(&entry.path) {
            thumbnail_uris.insert(entry.path.clone(), uri.clone());
        }
    }

    let selected = state
        .selected_path
        .as_deref()
        .and_then(|path| state.firmware.as_ref()?.file(path));
    let selected_size = state.selected_path.as_ref().and_then(|path| {
        resource_replacement(state, path)
            .map(<[u8]>::len)
            .or_else(|| selected.map(|file| file.size))
    });
    let selected_replaced = state
        .selected_path
        .as_ref()
        .is_some_and(|path| resource_replacement(state, path).is_some());
    let selected_image = state.selected_path.as_ref().and_then(|path| {
        if selected_replaced {
            resource_replacement(state, path).and_then(lvgl::inspect_image)
        } else if let Some(file) = selected {
            if let Some(mut info) = file.image {
                if info.width == 0
                    && info.height == 0
                    && let Ok(Some(bytes)) = state.firmware.as_ref().unwrap().file_bytes(path)
                    && let Some(inspected) = lvgl::inspect_image(bytes.as_slice())
                {
                    info = inspected;
                }
                Some(info)
            } else {
                None
            }
        } else {
            None
        }
    });
    let selected_template_image = selected.is_some_and(|file| file.image.is_some());
    let calendar_path = calendar_background_path(state);

    UiSnapshot {
        firmware_name: state.firmware_name.clone(),
        custom_rules: state
            .mappings
            .iter()
            .enumerate()
            .filter(|(_, rule)| ordinary_mapping(rule))
            .map(|(index, rule)| RuleSnapshot {
                index,
                source: rule.source.clone(),
                destination: rule.destination.clone(),
                size: replacement_sizes_by_destination(state)
                    .iter()
                    .filter(|(path, _)| mapping_covers(rule, path))
                    .map(|(_, size)| *size)
                    .sum(),
                members: if rule.destination.ends_with('/') {
                    replacement_sizes_by_destination(state)
                        .iter()
                        .filter(|(path, _)| mapping_covers(rule, path))
                        .map(|(path, size)| ((*path).to_string(), *size))
                        .collect()
                } else {
                    Vec::new()
                },
                verification: rule_verification(state, rule),
            })
            .collect(),
        unmapped_assets: state
            .replacements
            .iter()
            .filter(|(path, _)| {
                !state.mappings.iter().any(|rule| mapping_covers(rule, path))
                    && !icon_destinations(state).contains(path.as_str())
            })
            .map(|(path, bytes)| (path.clone(), bytes.len()))
            .collect(),
        custom_draft: state.custom_draft.clone(),
        custom_search_query: state.custom_search_query.clone(),
        can_undo_rule: state.rule_undo.is_some(),
        can_undo: !state.undo_stack.is_empty(),
        can_redo: !state.redo_stack.is_empty(),
        file_count,
        image_count,
        browser_root: browser_root(state),
        current_dir: state.current_dir.clone(),
        search_query: state.search_query.clone(),
        filter_mode: state.filter_mode,
        entries,
        thumbnail_uris,
        hidden_entries,
        selected_path: state.selected_path.clone(),
        selected_size,
        selected_image,
        selected_template_image,
        selected_replaced,
        preview_uri: state.preview_uri.clone(),
        replacement_count: replacement_count(state),
        firmware_replacement_count: state.firmware.as_ref().map_or(0, |firmware| {
            firmware
                .files()
                .iter()
                .filter(|file| resource_replacement(state, &file.path).is_some())
                .count()
        }),
        icon_replacement_count: icon_replacement_count(state),
        canopus: icon_snapshot(
            "Canopus",
            &state.canopus_destination,
            Some(&app_icons::canopus_template()),
            state.canopus.as_ref(),
        ),
        quickapps: state
            .quickapps
            .iter()
            .map(|entry| {
                icon_snapshot(
                    &entry.declaration.package,
                    &entry.declaration.destination,
                    entry.template.as_ref().map(|bytes| bytes.as_slice()),
                    entry.asset.as_ref(),
                )
            })
            .collect(),
        quickapp_package: state.quickapp_package.clone(),
        workbench_tab: state.workbench_tab,
        custom_expanded: state.custom_expanded,
        apps_expanded: state.apps_expanded,
        backgrounds: state.backgrounds.clone(),
        calendar: state.calendar.clone(),
        calendar_image_previews: {
            let mut previews = BTreeMap::new();
            for item in [
                &state.calendar.day,
                &state.calendar.month,
                &state.calendar.weekday,
            ] {
                if let CalendarItemDraft::Image { context, .. } = item {
                    for path in context {
                        if let Some(bytes) = destination_bytes(state, path)
                            && let Some(uri) = preview_from_bytes(bytes).0
                        {
                            previews.insert(path.clone(), uri);
                        }
                    }
                }
            }
            previews
        },
        calendar_bg_size: calendar_background_size(calendar_path),
        calendar_bg_preview_uri: if calendar_path == CALENDAR_N67 {
            resource_replacement(state, CALENDAR_N67)
        } else {
            resource_replacement(state, CALENDAR_BACKGROUND)
                .or_else(|| resource_replacement(state, CALENDAR_LAUNCHER))
        }
        .and_then(|bytes| preview_from_bytes(bytes).0),
        replacement_sizes: state
            .firmware
            .as_ref()
            .map(|firmware| {
                firmware
                    .files()
                    .iter()
                    .filter_map(|file| {
                        resource_replacement(state, &file.path)
                            .map(|bytes| (file.path.clone(), bytes.len()))
                    })
                    .collect()
            })
            .unwrap_or_default(),
        theme_id: state.theme_id.clone(),
        pack_name: state.pack_name.clone(),
        version: state.version.clone(),
        version_code: state.version_code.clone(),
        author: state.author.clone(),
        description: state.description.clone(),
        target: state.target.clone(),
        allow_quantize: state.allow_quantize,
        resize_filter: state.resize_filter,
        busy: state.busy(),
        busy_blocks_navigation: state.busy.is_some_and(|kind| kind == BusyKind::Blocking),
        status: state.status.clone(),
        error: state.error.clone(),
        field_errors: state.field_errors.clone(),
    }
}

pub async fn ui_event_processor(event: ui::Event, event_id: &str, event_payload: &str) {
    match event {
        ui::Event::Click => process_click(event_id).await,
        ui::Event::Change => process_change(event_id, event_payload),
        ui::Event::KeyDown
            if event_id == "browser.search.key"
                && payload_field(event_payload, "key").as_deref() == Some("Enter") =>
        {
            apply_search();
        }
        ui::Event::KeyDown
            if event_id == "custom.search.key"
                && payload_field(event_payload, "key").as_deref() == Some("Enter") =>
        {
            apply_custom_search();
        }
        ui::Event::Blur => {
            if let Some(field_id) = event_id.strip_prefix("validate:") {
                validate_on_blur(field_id);
            }
        }
        _ => {}
    }
}

async fn process_click(event_id: &str) {
    if lock_state().busy() {
        return;
    }
    match event_id {
        "custom.pick.image" => begin_custom_pick(CustomPick::Image).await,
        "custom.pick.raw" => begin_custom_pick(CustomPick::Raw).await,
        "custom.pick.template" => begin_custom_pick(CustomPick::Template).await,
        "custom.save" => {
            let mut state = lock_state();
            match commit_custom_rule(&mut state) {
                Ok(()) => {
                    state.status = "规则已保存；运行时路径未验证。可撤销本次修改。".into();
                    state.error = None;
                    state.field_errors.clear();
                }
                Err(error) => {
                    state.status = "规则未保存，现有文件保持不变。".into();
                    // Mirror the failure onto the field that caused it so the
                    // message sits next to the input, not only in the status line.
                    state
                        .field_errors
                        .insert("custom.source".into(), error.clone());
                    state.error = Some(error);
                }
            }
            drop(state);
            render_current();
        }
        "custom.cancel" => {
            let mut state = lock_state();
            state.custom_draft = CustomDraft::default();
            state.error = None;
            state.status = "已取消草稿；现有规则和文件保持不变。".into();
            drop(state);
            render_current();
        }
        "custom.advanced" => {
            let mut state = lock_state();
            state.custom_draft.advanced = !state.custom_draft.advanced;
            drop(state);
            render_current();
        }
        "custom.template.clear" => {
            let mut state = lock_state();
            state.custom_draft.template = None;
            state.custom_draft.template_disabled = true;
            state.custom_draft.bytes = None;
            state.custom_draft.upload_name.clear();
            cache_custom_preview(&mut state);
            state.status =
                "模板已从草稿移除；请重新选择 PNG、BIN 或 RLE。现有文件保持不变。".into();
            drop(state);
            render_current();
        }
        "custom.undo" => {
            undo_custom_rule(&mut lock_state());
            render_current();
        }
        "project.undo" => {
            let mut state = lock_state();
            if undo_project(&mut state) {
                state.status = "已撤销上一步操作。".into();
                state.error = None;
            }
            drop(state);
            render_current();
        }
        "project.redo" => {
            let mut state = lock_state();
            if redo_project(&mut state) {
                state.status = "已重做。".into();
                state.error = None;
            }
            drop(state);
            render_current();
        }
        _ if event_id.starts_with("custom.member:") => {
            if let Some((index, path)) = event_id["custom.member:".len()..].split_once(':')
                && let Ok(index) = index.parse()
            {
                edit_custom_member(&mut lock_state(), index, path);
                render_current();
            }
        }
        _ if event_id.starts_with("custom.edit:") => {
            if let Ok(index) = event_id["custom.edit:".len()..].parse() {
                edit_custom_rule(&mut lock_state(), index);
                render_current();
            }
        }
        _ if event_id.starts_with("custom.delete:") => {
            if let Ok(index) = event_id["custom.delete:".len()..].parse() {
                delete_custom_rule(&mut lock_state(), index);
                render_current();
            }
        }
        "custom.apply-search" => apply_custom_search(),
        "custom.clear-search" => {
            {
                let mut state = lock_state();
                state.custom_search_query.clear();
                state.status = "已清空自定义规则搜索筛选。".into();
                state.error = None;
            }
            render_current();
        }
        "resources.custom.toggle" | "resources.apps.toggle" => {
            let mut state = lock_state();
            if event_id == "resources.custom.toggle" {
                state.custom_expanded = !state.custom_expanded;
            } else {
                state.apps_expanded = !state.apps_expanded;
            }
            drop(state);
            render_current();
        }
        "firmware.upload" => begin_firmware_pick().await,
        _ if event_id.starts_with("tab:") => {
            let tab_key = &event_id["tab:".len()..];
            let mut state = lock_state();
            state.workbench_tab = match tab_key {
                "backgrounds" => WorkbenchTab::Backgrounds,
                "calendar" => WorkbenchTab::Calendar,
                "metadata" => WorkbenchTab::Metadata,
                _ => WorkbenchTab::Resources,
            };
            drop(state);
            render_current();
        }
        _ if event_id.starts_with("bg.set:") => {
            let parts: Vec<&str> = event_id["bg.set:".len()..].split(':').collect();
            if parts.len() == 2
                && let Some(surface) = BgSurface::from_key(parts[0])
            {
                let mut state = lock_state();
                match parts[1] {
                    "blur" => *state.backgrounds.get_mut(surface) = BgModeDraft::Blur,
                    "image" => {
                        let cur = state.backgrounds.get(surface);
                        if !matches!(cur, BgModeDraft::Image { .. }) {
                            *state.backgrounds.get_mut(surface) = BgModeDraft::Image {
                                image_path: format!("backgrounds/{}.bin", surface.key()),
                                bytes: None,
                                preview_uri: None,
                            };
                        }
                    }
                    _ => *state.backgrounds.get_mut(surface) = BgModeDraft::System,
                }
                drop(state);
                render_current();
            }
        }
        _ if event_id.starts_with("bg.pick:") => {
            let key = &event_id["bg.pick:".len()..];
            if let Some(surface) = BgSurface::from_key(key) {
                begin_background_pick_for(surface).await;
            }
        }
        _ if event_id.starts_with("bg.clear:") => {
            let key = &event_id["bg.clear:".len()..];
            if let Some(surface) = BgSurface::from_key(key) {
                let mut state = lock_state();
                *state.backgrounds.get_mut(surface) = BgModeDraft::System;
                drop(state);
                render_current();
            }
        }
        _ if event_id.starts_with("bg.tab:") => {
            let key = &event_id["bg.tab:".len()..];
            let mut state = lock_state();
            state.backgrounds.active_surface = match key {
                "controlCenter" => BgSurface::ControlCenter,
                "notifications" => BgSurface::Notifications,
                "widgets" => BgSurface::Widgets,
                _ => BgSurface::Launcher,
            };
            drop(state);
            render_current();
        }
        _ if event_id.starts_with("bg.mode:") => {
            let mode = &event_id["bg.mode:".len()..];
            let mut state = lock_state();
            let surface = state.backgrounds.active_surface;
            match mode {
                "blur" => *state.backgrounds.get_mut(surface) = BgModeDraft::Blur,
                "image" => {
                    let cur = state.backgrounds.get(surface);
                    if !matches!(cur, BgModeDraft::Image { .. }) {
                        *state.backgrounds.get_mut(surface) = BgModeDraft::Image {
                            image_path: format!("backgrounds/{}.bin", surface.key()),
                            bytes: None,
                            preview_uri: None,
                        };
                    }
                }
                _ => *state.backgrounds.get_mut(surface) = BgModeDraft::System,
            }
            drop(state);
            render_current();
        }
        "bg.clear" => {
            let mut state = lock_state();
            let surface = state.backgrounds.active_surface;
            if let BgModeDraft::Image {
                bytes, preview_uri, ..
            } = state.backgrounds.get_mut(surface)
            {
                *bytes = None;
                *preview_uri = None;
            }
            drop(state);
            render_current();
        }
        "bg.reset_all" => {
            let mut state = lock_state();
            state.backgrounds = BackgroundsDraft::default();
            drop(state);
            render_current();
        }
        "bg.pick.image" => begin_background_pick().await,
        "calendar.guides.toggle" => {
            let mut state = lock_state();
            state.calendar.show_guides = !state.calendar.show_guides;
            drop(state);
            render_current();
        }
        "calendar.center_x" => {
            let mut state = lock_state();
            match state.calendar.current_item_mut() {
                CalendarItemDraft::Text { x, .. } | CalendarItemDraft::Image { x, .. } => {
                    *x = 0;
                }
                _ => {}
            }
            drop(state);
            render_current();
        }
        "calendar.pick.sequence" => begin_calendar_sequence_pick().await,
        _ if event_id.starts_with("calendar.pick.frame:") => {
            if let Ok(index) = event_id["calendar.pick.frame:".len()..].parse::<usize>() {
                begin_calendar_frame_pick(index).await;
            }
        }
        "calendar.pick.bg" => begin_calendar_bg_pick().await,
        "calendar.clear.bg" => {
            let mut state = lock_state();
            match clear_calendar_background(&mut state) {
                Ok(()) => state.status = "已移除日历底图规则；共享及导入素材保留。".into(),
                Err(error) => state.error = Some(error),
            }
            drop(state);
            render_current();
        }
        "calendar.preset:classic" => {
            let mut state = lock_state();
            state.calendar.day = CalendarItemDraft::Text {
                x: 0,
                y: 34,
                align: crpack::CalendarAlign::TopMid,
                size: 32,
                color: "#FFFFFF".into(),
            };
            state.calendar.weekday = CalendarItemDraft::Text {
                x: 0,
                y: 14,
                align: crpack::CalendarAlign::TopMid,
                size: 16,
                color: "#FFCC00".into(),
            };
            state.calendar.month = CalendarItemDraft::None;
            state.status = "已应用「经典居中」预设模板。".into();
            drop(state);
            render_current();
        }
        "calendar.preset:three_rows" => {
            let mut state = lock_state();
            state.calendar.weekday = CalendarItemDraft::Text {
                x: 0,
                y: 10,
                align: crpack::CalendarAlign::TopMid,
                size: 14,
                color: "#FFCC00".into(),
            };
            state.calendar.day = CalendarItemDraft::Text {
                x: 0,
                y: 28,
                align: crpack::CalendarAlign::TopMid,
                size: 30,
                color: "#FFFFFF".into(),
            };
            state.calendar.month = CalendarItemDraft::Text {
                x: 0,
                y: 62,
                align: crpack::CalendarAlign::TopMid,
                size: 14,
                color: "#00CCFF".into(),
            };
            state.status = "已应用「三行总览」预设模板。".into();
            drop(state);
            render_current();
        }
        "calendar.preset:minimal" => {
            let mut state = lock_state();
            state.calendar.day = CalendarItemDraft::Text {
                x: 0,
                y: 22,
                align: crpack::CalendarAlign::Center,
                size: 48,
                color: "#FFFFFF".into(),
            };
            state.calendar.weekday = CalendarItemDraft::None;
            state.calendar.month = CalendarItemDraft::None;
            state.status = "已应用「极简大日」预设模板。".into();
            drop(state);
            render_current();
        }
        _ if event_id.starts_with("calendar.step:") => {
            let parts: Vec<&str> = event_id["calendar.step:".len()..].split(':').collect();
            if parts.len() == 2
                && let Ok(delta) = parts[1].parse::<i32>()
            {
                let mut state = lock_state();
                match parts[0] {
                    "x" => {
                        if let CalendarItemDraft::Text { x, .. }
                        | CalendarItemDraft::Image { x, .. } = state.calendar.current_item_mut()
                        {
                            *x = (*x + delta).clamp(-112, 112);
                        }
                    }
                    "y" => {
                        if let CalendarItemDraft::Text { y, .. }
                        | CalendarItemDraft::Image { y, .. } = state.calendar.current_item_mut()
                        {
                            *y = (*y + delta).clamp(-112, 112);
                        }
                    }
                    "size" => {
                        if let CalendarItemDraft::Text { size, .. } =
                            state.calendar.current_item_mut()
                        {
                            let new_size = (*size as i32 + delta).clamp(8, 72);
                            *size = new_size as u32;
                        }
                    }
                    _ => {}
                }
                drop(state);
                render_current();
            }
        }
        "calendar.toggle" => {
            let mut state = lock_state();
            state.calendar.enabled = !state.calendar.enabled;
            drop(state);
            render_current();
        }
        "calendar.reset" => {
            let mut state = lock_state();
            state.calendar = CalendarDraft::default();
            state.calendar.enabled = true;
            drop(state);
            render_current();
        }
        _ if event_id.starts_with("calendar.tab:") => {
            let tab = &event_id["calendar.tab:".len()..];
            let mut state = lock_state();
            state.calendar.active_tab = match tab {
                "month" => CalendarActiveTab::Month,
                "weekday" => CalendarActiveTab::Weekday,
                _ => CalendarActiveTab::Day,
            };
            drop(state);
            render_current();
        }
        _ if event_id.starts_with("calendar.type:") => {
            let ty = &event_id["calendar.type:".len()..];
            let mut state = lock_state();
            match ty {
                "none" => *state.calendar.current_item_mut() = CalendarItemDraft::None,
                "text" => {
                    let cur = state.calendar.current_item();
                    if !matches!(cur, CalendarItemDraft::Text { .. }) {
                        let y = if state.calendar.active_tab == CalendarActiveTab::Day {
                            34
                        } else {
                            17
                        };
                        *state.calendar.current_item_mut() = CalendarItemDraft::Text {
                            x: 0,
                            y,
                            align: crpack::CalendarAlign::TopMid,
                            size: if state.calendar.active_tab == CalendarActiveTab::Day {
                                32
                            } else {
                                16
                            },
                            color: "#FFFFFF".into(),
                        };
                    }
                }
                "image" => {
                    let cur = state.calendar.current_item();
                    if !matches!(cur, CalendarItemDraft::Image { .. }) {
                        *state.calendar.current_item_mut() = CalendarItemDraft::Image {
                            x: 0,
                            y: 17,
                            align: crpack::CalendarAlign::TopMid,
                            context: vec![],
                        };
                    }
                }
                _ => {}
            }
            drop(state);
            render_current();
        }
        _ if event_id.starts_with("calendar.align:") => {
            let align_str = &event_id["calendar.align:".len()..];
            let align = match align_str {
                "top_left" => crpack::CalendarAlign::TopLeft,
                "top_right" => crpack::CalendarAlign::TopRight,
                "center" => crpack::CalendarAlign::Center,
                _ => crpack::CalendarAlign::TopMid,
            };
            let mut state = lock_state();
            match state.calendar.current_item_mut() {
                CalendarItemDraft::Text { align: a, .. }
                | CalendarItemDraft::Image { align: a, .. } => *a = align,
                _ => {}
            }
            drop(state);
            render_current();
        }
        _ if event_id.starts_with("calendar.x:") => {
            let delta = match &event_id["calendar.x:".len()..] {
                "dec_5" => -5,
                "dec_1" => -1,
                "inc_1" => 1,
                "inc_5" => 5,
                _ => 0,
            };
            let mut state = lock_state();
            match state.calendar.current_item_mut() {
                CalendarItemDraft::Text { x, .. } | CalendarItemDraft::Image { x, .. } => {
                    *x = (*x + delta).clamp(-112, 112);
                }
                _ => {}
            }
            drop(state);
            render_current();
        }
        _ if event_id.starts_with("calendar.y:") => {
            let delta = match &event_id["calendar.y:".len()..] {
                "dec_5" => -5,
                "dec_1" => -1,
                "inc_1" => 1,
                "inc_5" => 5,
                _ => 0,
            };
            let mut state = lock_state();
            match state.calendar.current_item_mut() {
                CalendarItemDraft::Text { y, .. } | CalendarItemDraft::Image { y, .. } => {
                    *y = (*y + delta).clamp(-112, 112);
                }
                _ => {}
            }
            drop(state);
            render_current();
        }
        _ if event_id.starts_with("calendar.size:") => {
            let mut state = lock_state();
            if let CalendarItemDraft::Text { size, .. } = state.calendar.current_item_mut() {
                match &event_id["calendar.size:".len()..] {
                    "dec_2" => *size = size.saturating_sub(2).max(8),
                    "inc_2" => *size = (*size + 2).clamp(8, 72),
                    "reset" => *size = 0,
                    _ => {}
                }
            }
            drop(state);
            render_current();
        }
        "calendar.test.prev_day" => {
            let mut state = lock_state();
            state.calendar.test_day = if state.calendar.test_day > 1 {
                state.calendar.test_day - 1
            } else {
                31
            };
            state.calendar.test_weekday = if state.calendar.test_weekday > 0 {
                state.calendar.test_weekday - 1
            } else {
                6
            };
            drop(state);
            render_current();
        }
        "calendar.test.next_day" => {
            let mut state = lock_state();
            state.calendar.test_day = if state.calendar.test_day < 31 {
                state.calendar.test_day + 1
            } else {
                1
            };
            state.calendar.test_weekday = (state.calendar.test_weekday + 1) % 7;
            drop(state);
            render_current();
        }
        "pack.import" => begin_crpack_pick().await,
        "pack.export" => begin_export().await,
        "resource.extract" => begin_resource_extract(false).await,
        "resource.extract.png" => begin_resource_extract(true).await,
        "browser.apply-search" => apply_search(),
        "browser.clear-search" => {
            {
                let mut state = lock_state();
                state.search_query.clear();
                state.status = "已清空搜索筛选。".into();
                state.error = None;
            }
            render_current();
        }
        "browser.filter:all" => {
            {
                let mut state = lock_state();
                state.filter_mode = ResourceFilter::All;
                state.status = "显示全部资源。".into();
                state.error = None;
            }
            render_current();
        }
        "browser.filter:images" => {
            {
                let mut state = lock_state();
                state.filter_mode = ResourceFilter::Images;
                state.status = "仅显示图片资源。".into();
                state.error = None;
            }
            render_current();
        }
        "browser.filter:replaced" => {
            {
                let mut state = lock_state();
                state.filter_mode = ResourceFilter::Replaced;
                state.status = "显示全部已修改资源。".into();
                state.error = None;
            }
            render_current();
        }
        "browser.parent" => {
            {
                let mut state = lock_state();
                state.search_query.clear();
                if state.filter_mode == ResourceFilter::Replaced {
                    state.filter_mode = ResourceFilter::All;
                }
                if let Some((parent, _)) = state.current_dir.rsplit_once('/') {
                    state.current_dir = parent.to_string();
                } else {
                    state.current_dir.clear();
                }
                state.status = browsing_status(&state);
                state.error = None;
            }
            render_current();
        }
        "icons.canopus.png" => begin_icon_pick(None, IconPick::Png).await,
        "icons.canopus.bin" => begin_icon_pick(None, IconPick::Binary).await,
        "icons.canopus.undo" => {
            let mut state = lock_state();
            push_undo(&mut state);
            state.canopus = None;
            state
                .mappings
                .retain(|mapping| mapping.source != app_icons::CANOPUS_SOURCE);
            state.canopus_destination = app_icons::CANOPUS_DESTINATION.into();
            state.status = "已撤销 Canopus 图标替换。".into();
            state.error = None;
            drop(state);
            render_current();
        }
        "icons.quickapp.add" => add_quickapp(),
        _ if event_id.starts_with("icons.quickapp.") => {
            if let Some((action, package)) = event_id["icons.quickapp.".len()..].split_once(':') {
                match action {
                    "png" => begin_icon_pick(Some(package), IconPick::Png).await,
                    "bin" => begin_icon_pick(Some(package), IconPick::Binary).await,
                    "template" => begin_icon_pick(Some(package), IconPick::Template).await,
                    "remove" => remove_quickapp(package).await,
                    _ => {}
                }
            }
        }
        "replace.png" => begin_png_pick().await,
        "replace.binary" => begin_binary_pick().await,
        "replace.restore" => restore_selected(),
        "resize.filter:lanczos3" => {
            {
                let mut state = lock_state();
                state.resize_filter = lvgl::ResizeFilter::Lanczos3;
                state.status = "已将缩放采样算法切换为 Lanczos3（平滑抗锯齿）。".into();
                state.error = None;
            }
            render_current();
        }
        "resize.filter:nearest" => {
            {
                let mut state = lock_state();
                state.resize_filter = lvgl::ResizeFilter::Nearest;
                state.status = "已将缩放采样算法切换为 Nearest（最近邻/像素风）。".into();
                state.error = None;
            }
            render_current();
        }
        _ if event_id.starts_with("browser.open:") => {
            let path = &event_id["browser.open:".len()..];
            {
                let mut state = lock_state();
                if path.is_empty()
                    || state
                        .firmware
                        .as_ref()
                        .is_some_and(|firmware| firmware.directory_exists(path))
                {
                    state.current_dir = path.to_string();
                    state.search_query.clear();
                    if state.filter_mode == ResourceFilter::Replaced {
                        state.filter_mode = ResourceFilter::All;
                    }
                    state.selected_path = None;
                    state.preview_uri = None;
                    state.status = browsing_status(&state);
                    state.error = None;
                }
            }
            render_current();
        }
        _ if event_id.starts_with("browser.select:") => {
            let path = &event_id["browser.select:".len()..];
            select_file(path);
        }
        _ => {}
    }
}

/// Re-validate a field once the user leaves it.
///
/// Feedback lands while the field is still visible, so a mistake is corrected in
/// place rather than surfacing as a failed submit.
fn validate_on_blur(field_id: &str) {
    let mut state = lock_state();
    let value = match field_id {
        "custom.source" => state.custom_draft.source.clone(),
        "custom.destination" => state.custom_draft.destination.clone(),
        "icons.quickapp.package" => state.quickapp_package.clone(),
        "pack.id" => state.theme_id.clone(),
        "pack.version_code" => state.version_code.clone(),
        _ => return,
    };
    match validate_field(field_id, &value) {
        Ok(()) => {
            state.field_errors.remove(field_id);
        }
        Err(error) => {
            state.field_errors.insert(field_id.to_string(), error);
        }
    }
    drop(state);
    render_current();
}

fn process_change(event_id: &str, payload: &str) {
    if lock_state().busy() {
        return;
    }
    let value = payload_field(payload, "value").unwrap_or_default();
    // Editing a field that already shows an error clears it; the message returns
    // on blur if the new value is still invalid.
    lock_state().field_errors.remove(event_id);
    let checked = payload_field(payload, "checked").as_deref() == Some("true");
    let should_render = {
        let mut state = lock_state();
        match event_id {
            "custom.source" => {
                state.custom_draft.source = value;
                false
            }
            "custom.destination" => change_custom_target(&mut state, value, false),
            "custom.asset_path" => change_custom_target(&mut state, value, true),
            "icons.quickapp.package" => {
                state.quickapp_package = value;
                false
            }
            "browser.search" => {
                state.search_query = value;
                false
            }
            "custom.search" => {
                state.custom_search_query = value;
                false
            }
            "calendar.color" => {
                if let CalendarItemDraft::Text { color, .. } = state.calendar.current_item_mut() {
                    *color = value;
                }
                true
            }
            "calendar.x" => {
                if let Ok(num) = value.trim().parse::<i32>() {
                    let clamped = num.clamp(-112, 112);
                    match state.calendar.current_item_mut() {
                        CalendarItemDraft::Text { x, .. } | CalendarItemDraft::Image { x, .. } => {
                            *x = clamped;
                        }
                        _ => {}
                    }
                    true
                } else {
                    false
                }
            }
            "calendar.y" => {
                if let Ok(num) = value.trim().parse::<i32>() {
                    let clamped = num.clamp(-112, 112);
                    match state.calendar.current_item_mut() {
                        CalendarItemDraft::Text { y, .. } | CalendarItemDraft::Image { y, .. } => {
                            *y = clamped;
                        }
                        _ => {}
                    }
                    true
                } else {
                    false
                }
            }
            "calendar.size" => {
                if let Ok(num) = value.trim().parse::<u32>() {
                    if !valid_calendar_size(num) {
                        state.error = Some("字号必须为 0（原生）或 8–72。".into());
                        drop(state);
                        render_current();
                        return;
                    }
                    let clamped = num;
                    if let CalendarItemDraft::Text { size, .. } = state.calendar.current_item_mut()
                    {
                        *size = clamped;
                    }
                    true
                } else {
                    false
                }
            }
            "pack.id" => {
                state.theme_id = value;
                false
            }
            "pack.name" => {
                state.pack_name = value;
                false
            }
            "pack.version" => {
                state.version = value;
                false
            }
            "pack.version_code" => {
                state.version_code = value;
                false
            }
            "pack.author" => {
                state.author = value;
                false
            }
            "pack.description" => {
                state.description = value;
                false
            }
            "pack.target" => {
                state.target = value;
                false
            }
            "pack.quantize" => {
                state.allow_quantize = checked;
                true
            }
            "pack.smooth_resize" => {
                state.resize_filter = if checked {
                    lvgl::ResizeFilter::Lanczos3
                } else {
                    lvgl::ResizeFilter::Nearest
                };
                true
            }
            _ => return,
        }
    };
    if should_render {
        render_current();
    }
}

fn change_custom_target(state: &mut UiState, value: String, member: bool) -> bool {
    let template = original_template(state, &value);
    let template_changed = template.as_deref() != state.custom_draft.template.as_deref();
    let invalidated = template_changed && state.custom_draft.bytes.is_some();
    if template_changed {
        state.custom_draft.bytes = None;
        state.custom_draft.upload_name.clear();
    }
    state.custom_draft.template = template;
    state.custom_draft.template_disabled = false;
    if member {
        state.custom_draft.asset_path = value;
    } else {
        state.custom_draft.destination = value;
    }
    if state.custom_draft.bytes.is_none() {
        cache_custom_preview(state);
    }
    if invalidated {
        let feedback = "模板已改变，已取消暂存文件。请重新选择 PNG 进行转换，或重新选择 BIN、RLE 或原始文件；当前已保存文件未更改。".to_string();
        state.custom_draft.feedback = Some(feedback.clone());
        state.status = feedback;
        state.error = None;
    }
    // Invalidation must render immediately; otherwise the host keeps showing the
    // obsolete staged-file badge until the next unrelated action.
    invalidated
}

fn apply_search() {
    {
        let mut state = lock_state();
        if state.busy() {
            return;
        }
        state.status = if state.search_query.trim().is_empty() {
            "显示当前目录。".into()
        } else {
            "已按资源路径筛选。".into()
        };
    }
    render_current();
}

fn apply_custom_search() {
    {
        let mut state = lock_state();
        if state.busy() {
            return;
        }
        state.status = if state.custom_search_query.trim().is_empty() {
            "显示全部自定义规则。".into()
        } else {
            "已按关键词筛选自定义规则。".into()
        };
    }
    render_current();
}

async fn begin_firmware_pick() {
    // Switching firmware rebuilds the read-only browser: directory, search and
    // selection all reset. Warn only when there is something to lose.
    let has_firmware = {
        let state = lock_state();
        if state.busy() {
            return;
        }
        !state.firmware_name.is_empty()
    };
    if has_firmware {
        // Drop the guard before awaiting: the dialog can take arbitrarily long.
        let confirmed = psys_host::dialog::show_dialog(
            psys_host::dialog::DialogType::Alert,
            psys_host::dialog::DialogStyle::System,
            psys_host::dialog::DialogInfo {
                title: "更换固件？".into(),
                content: "当前目录、搜索与选中项将被重置；已保存的规则、替换和图标会完整保留。"
                    .into(),
                buttons: vec![
                    psys_host::dialog::DialogButton {
                        id: "cancel".into(),
                        primary: false,
                        content: "取消".into(),
                    },
                    psys_host::dialog::DialogButton {
                        id: "replace".into(),
                        primary: true,
                        content: "更换固件".into(),
                    },
                ],
            },
        )
        .await;
        if confirmed.clicked_btn_id != "replace" {
            lock_state().status = "已取消；固件未更改。".into();
            render_current();
            return;
        }
    }
    {
        let mut state = lock_state();
        if state.busy() {
            return;
        }
        state.begin_busy(BusyKind::Blocking);
        state.error = None;
        state.status = "等待选择固件文件…".into();
    }
    render_current();

    let picked = match psys_host::dialog::pick_file(
        psys_host::dialog::PickConfig {
            read: true,
            copy_to: None,
        },
        psys_host::dialog::FilterConfig {
            multiple: false,
            extensions: vec!["bin".into(), "zip".into(), "jar".into()],
            default_directory: String::new(),
            default_file_name: String::new(),
        },
    )
    .await
    {
        Ok(picked) => picked,
        Err(error) => {
            {
                let mut state = lock_state();
                state.clear_busy();
                state.status = "无法打开固件选择器。".into();
                state.error = Some(format!("选择固件失败：{error}"));
            }
            render_current();
            return;
        }
    };

    if picked.data.is_empty() {
        {
            let mut state = lock_state();
            state.clear_busy();
            state.status = "没有读取到固件文件；可以重新选择。".into();
        }
        render_current();
        return;
    }

    let file_name = picked.name.clone();
    {
        let mut state = lock_state();
        state.status = format!("正在流式索引固件资源：{file_name}");
    }
    render_current();
    let result = FirmwareIndex::from_firmware(picked.data);
    match result {
        Ok(firmware) => {
            let count = firmware.file_count();
            let target = infer_target(&file_name);
            {
                let mut state = lock_state();
                state.firmware_name = file_name;
                state.firmware = Some(firmware);
                reset_firmware_resource_edits(&mut state);
                if state.target.is_empty() && !target.is_empty() {
                    state.target = target;
                }
                state.clear_busy();
                let icon_count = icon_replacement_count(&state);
                state.status = format!(
                    "固件已解包，发现 {count} 个资源文件。全部规则和替换已保留（第三方图标 {icon_count}）；旧固件编辑作为待验证规则保留。"
                );
                state.error = None;
            }
        }
        Err(error) => {
            let mut state = lock_state();
            state.clear_busy();
            state.status = "固件未能加载。".into();
            state.error = Some(format!("固件解包失败：{error}"));
        }
    }
    render_current();
}

async fn begin_crpack_pick() {
    {
        let mut state = lock_state();
        if state.busy() {
            return;
        }
        state.begin_busy(BusyKind::Blocking);
        state.error = None;
        state.status = "等待选择 CRPack 文件…".into();
    }
    render_current();

    let picked = match psys_host::dialog::pick_file(
        psys_host::dialog::PickConfig {
            read: true,
            copy_to: None,
        },
        psys_host::dialog::FilterConfig {
            multiple: false,
            extensions: vec!["crpack".into(), "zip".into()],
            default_directory: String::new(),
            default_file_name: String::new(),
        },
    )
    .await
    {
        Ok(picked) => picked,
        Err(error) => {
            {
                let mut state = lock_state();
                state.clear_busy();
                state.status = "无法打开 CRPack 选择器。".into();
                state.error = Some(format!("选择 CRPack 失败：{error}"));
            }
            render_current();
            return;
        }
    };

    if picked.data.is_empty() {
        {
            let mut state = lock_state();
            state.clear_busy();
            state.status = "没有读取到 CRPack 文件；可以重新选择。".into();
        }
        render_current();
        return;
    }

    let file_name = picked.name.clone();
    {
        let mut state = lock_state();
        state.status = format!("正在解析 CRPack：{file_name}");
    }
    render_current();

    let result = parse_ui_pack(&picked.data);
    match result {
        Ok(unpacked) => {
            let mut state = lock_state();
            state.theme_id = unpacked.theme_id;
            state.pack_name = unpacked.name;
            state.version = unpacked.version.unwrap_or_default();
            state.version_code = unpacked
                .version_code
                .map(|v| v.to_string())
                .unwrap_or_default();
            state.author = unpacked.author.unwrap_or_default();
            state.description = unpacked.description.unwrap_or_default();
            if let Some(target) = unpacked.target
                && !target.is_empty()
            {
                state.target = target;
            }

            // Import replaces the project; app assets remain outside the firmware tree.
            let replacements = unpacked.replacements;
            import_feature_assets(
                &mut state,
                unpacked.backgrounds,
                unpacked.calendar,
                &replacements,
            );
            import_assets(
                &mut state,
                replacements,
                unpacked.mappings,
                unpacked.quickapp_icons,
            );
            state.thumbnail_cache.clear();
            state.filter_mode = ResourceFilter::Replaced;
            state.search_query.clear();
            state.custom_search_query.clear();
            state.clear_busy();

            state.preview_uri = state
                .selected_path
                .as_deref()
                .and_then(|path| resource_bytes(&state, path).ok())
                .and_then(|bytes| preview_from_bytes(bytes.as_slice()).0);
            state.status = import_confirmation(&state);
            state.error = None;
        }
        Err(error) => {
            let mut state = lock_state();
            state.clear_busy();
            state.status = "CRPack 未能导入。".into();
            state.error = Some(format!("CRPack 导入失败：{error}；现有编辑保持不变。"));
        }
    }
    render_current();
}

fn parse_ui_pack(bytes: &[u8]) -> Result<crpack::UnpackedCrpack, String> {
    let unpacked = crpack::parse_crpack(bytes)?;
    // Check before touching metadata or assets: unsupported rules cannot be silently lost.
    validate_ui_mappings(&unpacked.mappings)?;
    let declarations = normalized_declarations(&unpacked.mappings, unpacked.quickapp_icons.clone());
    let mut templates = 0usize;
    for icon in &declarations {
        let size = unpacked
            .replacements
            .get(&icon.destination)
            .map_or(0, Vec::len);
        validate_icon_budget(size, templates, 0, true)?;
        templates += size;
    }
    for (path, bytes) in &unpacked.replacements {
        let app_only = (declarations.iter().any(|icon| &icon.destination == path)
            || unpacked
                .mappings
                .iter()
                .any(|rule| rule.source == app_icons::CANOPUS_SOURCE && &rule.destination == path))
            && !unpacked
                .mappings
                .iter()
                .any(|rule| ordinary_mapping(rule) && mapping_covers(rule, path));
        if !app_only && app_icons::inspect_bin(bytes).is_ok() {
            validate_icon_budget(bytes.len(), templates, 0, true)?;
            templates += bytes.len();
        }
    }
    Ok(unpacked)
}

fn validate_ui_mappings(mappings: &[Mapping]) -> Result<(), String> {
    for mapping in mappings {
        crpack::validate_relative_destination(&mapping.destination)?;
        if mapping.source == app_icons::CANOPUS_SOURCE {
            continue;
        }
        if let Some(package) = mapping
            .source
            .strip_prefix(app_icons::QUICKAPP_SOURCE_PREFIX)
        {
            app_icons::validate_package(package)?;
            continue;
        }
        crpack::validate_absolute_source(&mapping.source)?;
        if mapping.source.ends_with('/') != mapping.destination.ends_with('/') {
            return Err("目录规则的来源和目标都必须以 / 结尾。".into());
        }
    }
    Ok(())
}

fn import_confirmation(state: &UiState) -> String {
    let mut status = format!(
        "已导入「{}」，共 {} 项替换（规则/文件 {}，第三方图标 {}）。",
        state.pack_name,
        replacement_count(state),
        state.replacements.len(),
        icon_replacement_count(state),
    );
    if let Some(firmware) = &state.firmware {
        let missing = state
            .mappings
            .iter()
            .filter_map(|rule| resource_path(&rule.source))
            .filter(|path| {
                if path.ends_with('/') {
                    !firmware.directory_exists(path.trim_end_matches('/'))
                } else {
                    firmware.file(path).is_none()
                }
            })
            .count();
        if missing > 0 {
            status.push_str(&format!(
                "其中 {missing} 条来源规则未关联当前固件；运行时路径未验证，不影响导入与导出。"
            ));
        }
    }
    status
}

fn icon_snapshot(
    name: &str,
    destination: &str,
    template: Option<&[u8]>,
    asset: Option<&IconAsset>,
) -> IconSnapshot {
    IconSnapshot {
        name: name.into(),
        destination: destination.into(),
        template_info: template.and_then(lvgl::inspect_image),
        size: asset.map(|asset| asset.bytes.len()),
        preview_uri: asset.and_then(|asset| asset.preview_uri.clone()),
    }
}

fn icon_destinations(state: &UiState) -> BTreeSet<&str> {
    let mut paths = BTreeSet::new();
    if state.canopus.is_some() {
        paths.insert(state.canopus_destination.as_str());
    }
    for entry in &state.quickapps {
        if entry.asset.is_some() {
            paths.insert(entry.declaration.destination.as_str());
        }
    }
    paths
}

fn replacement_sizes_by_destination(state: &UiState) -> BTreeMap<&str, usize> {
    let mut sizes = state
        .replacements
        .iter()
        .map(|(path, bytes)| (path.as_str(), bytes.len()))
        .collect::<BTreeMap<_, _>>();
    if let Some(asset) = &state.canopus {
        sizes.insert(&state.canopus_destination, asset.bytes.len());
    }
    for entry in &state.quickapps {
        if let Some(asset) = &entry.asset {
            sizes.insert(&entry.declaration.destination, asset.bytes.len());
        }
    }
    sizes
}

fn icon_replacement_count(state: &UiState) -> usize {
    icon_destinations(state).len()
}
fn replacement_count(state: &UiState) -> usize {
    replacement_sizes_by_destination(state).len()
}
fn replacement_bytes(state: &UiState) -> usize {
    replacement_sizes_by_destination(state).values().sum()
}
fn template_bytes(state: &UiState) -> usize {
    state
        .custom_templates
        .values()
        .map(|bytes| bytes.len())
        .sum::<usize>()
        + state
            .quickapps
            .iter()
            .filter_map(|entry| entry.template.as_ref())
            .map(|bytes| bytes.len())
            .sum::<usize>()
}

fn validate_icon_budget(
    size: usize,
    total: usize,
    old_size: usize,
    template: bool,
) -> Result<(), String> {
    if size > MAX_ICON_BYTES {
        return Err("单个图标上传不能超过 64 MiB；现有编辑保持不变。".into());
    }
    if total.saturating_sub(old_size).saturating_add(size) > MAX_ICON_BYTES {
        return Err(if template {
            "原始 BIN 模板总大小不能超过 64 MiB；模板未更改。"
        } else {
            "替换资源总大小不能超过 CRPack v1 的 64 MiB 上限；图标未更改。"
        }
        .into());
    }
    Ok(())
}

// Attaching/switching firmware changes only the read-only browser. All edits remain
// pending/authoritative until the user explicitly edits or deletes a rule.
fn reset_firmware_resource_edits(state: &mut UiState) {
    state.current_dir.clear();
    state.search_query.clear();
    state.filter_mode = ResourceFilter::All;
    state.selected_path = None;
    state.preview_uri = None;
    state.thumbnail_cache.clear();
}

fn normalized_declarations(
    mappings: &[Mapping],
    mut declarations: Vec<QuickappIcon>,
) -> Vec<QuickappIcon> {
    for mapping in mappings {
        if let Some(package) = mapping
            .source
            .strip_prefix(app_icons::QUICKAPP_SOURCE_PREFIX)
            && !declarations.iter().any(|icon| icon.package == package)
        {
            declarations.push(QuickappIcon {
                package: package.into(),
                destination: mapping.destination.clone(),
            });
        }
    }
    declarations
}

fn import_feature_assets(
    state: &mut UiState,
    backgrounds: Option<crpack::BackgroundsDeclaration>,
    calendar: Option<crpack::CalendarDeclaration>,
    replacements: &BTreeMap<String, Vec<u8>>,
) {
    if let Some(bg) = backgrounds {
        let mut draft = BackgroundsDraft::default();
        let restore = |setting: Option<crpack::BackgroundSetting>| match setting {
            Some(crpack::BackgroundSetting::Blur) => BgModeDraft::Blur,
            Some(crpack::BackgroundSetting::Image { image }) => {
                let bytes = replacements.get(&image).map(|b| Arc::new(b.clone()));
                let preview_uri = bytes.as_ref().and_then(|b| thumbnail_from_bytes(b));
                BgModeDraft::Image {
                    image_path: image,
                    bytes,
                    preview_uri,
                }
            }
            _ => BgModeDraft::System,
        };
        draft.launcher = restore(bg.launcher);
        draft.control_center = restore(bg.control_center);
        draft.notifications = restore(bg.notifications);
        draft.widgets = restore(bg.widgets);
        state.backgrounds = draft;
    } else {
        state.backgrounds = BackgroundsDraft::default();
    }

    if let Some(cal) = calendar {
        let mut draft = CalendarDraft::default();
        draft.enabled = true;
        let restore_item = |item: Option<crpack::CalendarItem>, _default_y: i32| match item {
            Some(crpack::CalendarItem::None) => CalendarItemDraft::None,
            Some(crpack::CalendarItem::Text {
                x,
                y,
                align,
                size,
                color,
                ..
            }) => CalendarItemDraft::Text {
                x,
                y,
                align,
                size,
                color: color.unwrap_or_else(|| "#FFFFFF".into()),
            },
            Some(crpack::CalendarItem::Image {
                x,
                y,
                align,
                context,
                ..
            }) => CalendarItemDraft::Image {
                x,
                y,
                align,
                context,
            },
            None => CalendarItemDraft::None,
        };
        draft.month = restore_item(cal.month, 17);
        draft.day = restore_item(cal.day, 34);
        draft.weekday = restore_item(cal.weekday, 17);
        state.calendar = draft;
    } else {
        state.calendar = CalendarDraft::default();
    }
}

fn import_assets(
    state: &mut UiState,
    mut replacements: BTreeMap<String, Vec<u8>>,
    mappings: Vec<Mapping>,
    declarations: Vec<QuickappIcon>,
) {
    push_undo(state);
    state.imported_paths = replacements.keys().cloned().collect();
    state.authored_paths.clear();
    state.custom_draft = CustomDraft::default();
    state.custom_templates = replacements
        .iter()
        .filter(|(path, bytes)| {
            let app_only = (declarations.iter().any(|icon| &icon.destination == *path)
                || mappings.iter().any(|rule| {
                    rule.source == app_icons::CANOPUS_SOURCE && &rule.destination == *path
                }))
                && !mappings
                    .iter()
                    .any(|rule| ordinary_mapping(rule) && mapping_covers(rule, path));
            !app_only && app_icons::inspect_bin(bytes).is_ok()
        })
        .map(|(path, bytes)| (path.clone(), Arc::new(bytes.clone())))
        .collect();
    let declarations = normalized_declarations(&mappings, declarations);
    let canopus_destination = mappings
        .iter()
        .find(|mapping| mapping.source == app_icons::CANOPUS_SOURCE)
        .map(|mapping| mapping.destination.clone());
    let mut app_paths = declarations
        .iter()
        .map(|icon| icon.destination.clone())
        .collect::<BTreeSet<_>>();
    if let Some(destination) = &canopus_destination {
        app_paths.insert(destination.clone());
    }
    // Reference all shared assets before removing anything. Firmware-backed paths remain in
    // the firmware workspace; app-only paths live exclusively in the application state.
    let assets = app_paths
        .iter()
        .filter_map(|path| {
            replacements
                .get(path)
                .map(|bytes| (path.clone(), Arc::new(bytes.clone())))
        })
        .collect::<BTreeMap<_, _>>();
    state.quickapps = declarations
        .into_iter()
        .map(|declaration| {
            let bytes = assets.get(&declaration.destination).cloned();
            QuickappEntry {
                declaration,
                template: bytes.clone(),
                asset: bytes.map(IconAsset::shared),
            }
        })
        .collect();
    state.canopus = canopus_destination
        .as_ref()
        .and_then(|path| assets.get(path).cloned())
        .map(IconAsset::shared);
    state.canopus_destination =
        canopus_destination.unwrap_or_else(|| app_icons::CANOPUS_DESTINATION.into());
    for path in &app_paths {
        let firmware_backed = mappings
            .iter()
            .any(|mapping| ordinary_mapping(mapping) && mapping_covers(mapping, path));
        if !firmware_backed {
            replacements.remove(path);
        }
    }
    state.mappings = mappings
        .into_iter()
        .filter(|mapping| {
            !mapping
                .source
                .starts_with(app_icons::QUICKAPP_SOURCE_PREFIX)
        })
        .collect();
    state.replacements = replacements;
    state.quickapp_package.clear();
}

fn ordinary_mapping(mapping: &Mapping) -> bool {
    mapping.source.starts_with('/') && mapping.source != app_icons::CANOPUS_SOURCE
}

fn mapping_covers(mapping: &Mapping, path: &str) -> bool {
    path == mapping.destination
        || (mapping.destination.ends_with('/') && path.starts_with(&mapping.destination))
}

type ExportAssets = (BTreeMap<String, Vec<u8>>, Vec<Mapping>, Vec<QuickappIcon>);

fn export_assets(state: &UiState) -> Result<ExportAssets, String> {
    validate_ui_mappings(&state.mappings)?;
    let mut replacements = state.replacements.clone();
    let mut declarations = Vec::new();
    let mut insert = |destination: &str, asset: &IconAsset| -> Result<(), String> {
        if let Some(existing) = replacements.get(destination) {
            if existing.as_slice() != asset.bytes.as_slice() {
                return Err(format!("共享图标目标内容不一致：{destination}"));
            }
            return Ok(());
        }
        replacements.insert(destination.into(), asset.bytes.as_ref().clone());
        Ok(())
    };
    if let Some(asset) = &state.canopus {
        insert(&state.canopus_destination, asset)?;
    }
    for entry in &state.quickapps {
        let asset = entry.asset.as_ref().ok_or_else(|| {
            format!(
                "快应用 {} 尚未替换图标；请上传 PNG/BIN 或移除该项。模板不会导出。",
                entry.declaration.package,
            )
        })?;
        insert(&entry.declaration.destination, asset)?;
        declarations.push(entry.declaration.clone());
    }
    // Ordered imported/custom rules are authoritative, even when currently missing
    // files. Core export validation reports incomplete rules without discarding them.
    let mut mappings = state.mappings.clone();
    if state.canopus.is_some()
        && !mappings
            .iter()
            .any(|mapping| mapping.source == app_icons::CANOPUS_SOURCE)
    {
        mappings.push(Mapping {
            source: app_icons::CANOPUS_SOURCE.into(),
            destination: state.canopus_destination.clone(),
        });
    }
    // Never infer resource rules from archive files. Firmware edits create their
    // explicit rule when committed; unreferenced assets remain unreferenced.
    Ok((replacements, mappings, declarations))
}

fn rule_verification(state: &UiState, rule: &Mapping) -> String {
    if let Some(path) = resource_path(&rule.source)
        && let Some(firmware) = &state.firmware
        && (firmware.file(path).is_some() || firmware.directory_exists(path.trim_end_matches('/')))
    {
        return "来源在当前固件中；仍需设备验证".into();
    }
    "运行时路径未验证（无需固件）".into()
}

fn destination_bytes<'a>(state: &'a UiState, destination: &str) -> Option<&'a [u8]> {
    state
        .replacements
        .get(destination)
        .map(Vec::as_slice)
        .or_else(|| {
            state
                .canopus
                .as_ref()
                .filter(|_| state.canopus_destination == destination)
                .map(|asset| asset.bytes.as_slice())
        })
        .or_else(|| {
            state
                .quickapps
                .iter()
                .find(|entry| entry.declaration.destination == destination)
                .and_then(|entry| entry.asset.as_ref())
                .map(|asset| asset.bytes.as_slice())
        })
}

fn original_template(state: &UiState, path: &str) -> Option<Arc<Vec<u8>>> {
    state.custom_templates.get(path).cloned().or_else(|| {
        state
            .quickapps
            .iter()
            .find(|entry| entry.declaration.destination == path)
            .and_then(|entry| entry.template.clone())
    })
}

// LVGL drive prefixes are not part of the absolute source stored in CRPack.
fn mapping_source(source: &str) -> &str {
    source
        .strip_prefix("S:")
        .filter(|_| resource_path(source).is_some())
        .unwrap_or(source)
}

fn draft_destination(draft: &CustomDraft) -> String {
    if draft.destination.is_empty() {
        runtime::destination(mapping_source(&draft.source))
    } else {
        draft.destination.clone()
    }
}

fn draft_asset_path(draft: &CustomDraft, destination: &str) -> Result<String, String> {
    if destination.ends_with('/') {
        if draft.asset_path.is_empty() {
            return Err("目录上传需要填写归档文件路径，例如 custom/icons/home.bin。".into());
        }
        crpack::validate_relative_path(&draft.asset_path)?;
        if !draft.asset_path.starts_with(destination) {
            return Err("目录文件路径必须位于规则的归档目标目录内。".into());
        }
        Ok(draft.asset_path.clone())
    } else {
        Ok(destination.into())
    }
}

fn validate_draft_budget(
    state: &UiState,
    bytes: usize,
    template: usize,
    path: &str,
) -> Result<(), String> {
    let previous = replacement_sizes_by_destination(state)
        .get(path)
        .copied()
        .unwrap_or(0);
    validate_icon_budget(bytes, replacement_bytes(state), previous, false)?;
    let previous_template = state
        .custom_templates
        .get(path)
        .map_or(0, |bytes| bytes.len());
    // Count both immutable originals and staged templates, not just output bytes.
    validate_icon_budget(template, template_bytes(state), previous_template, true)
}

/// Capture the project before a mutating edit so `undo_project` can restore it.
///
/// Called immediately before any change that the user should be able to reverse.
/// Redo history is dropped here: a new edit invalidates the forward branch.
fn push_undo(state: &mut UiState) {
    let snapshot = project_snapshot(state);
    state.undo_stack.push(snapshot);
    if state.undo_stack.len() > UNDO_LIMIT {
        state.undo_stack.remove(0);
    }
    state.redo_stack.clear();
}

fn project_snapshot(state: &UiState) -> ProjectSnapshot {
    ProjectSnapshot {
        firmware_name: state.firmware_name.clone(),
        replacements: state
            .replacements
            .iter()
            .map(|(path, bytes)| (path.clone(), Arc::new(bytes.clone())))
            .collect(),
        mappings: state.mappings.clone(),
        imported_paths: state.imported_paths.clone(),
        authored_paths: state.authored_paths.clone(),
        custom_templates: state.custom_templates.clone(),
        canopus_destination: state.canopus_destination.clone(),
        canopus: state.canopus.clone(),
        quickapps: state.quickapps.clone(),
        backgrounds: state.backgrounds.clone(),
        calendar: state.calendar.clone(),
        theme_id: state.theme_id.clone(),
        pack_name: state.pack_name.clone(),
        version: state.version.clone(),
        version_code: state.version_code.clone(),
        author: state.author.clone(),
        description: state.description.clone(),
        target: state.target.clone(),
        allow_quantize: state.allow_quantize,
        resize_filter: state.resize_filter,
    }
}

/// Restore the most recent snapshot and push the current state onto redo.
fn undo_project(state: &mut UiState) -> bool {
    let Some(snapshot) = state.undo_stack.pop() else {
        return false;
    };
    let current = project_snapshot(state);
    apply_snapshot(state, snapshot);
    state.redo_stack.push(current);
    true
}

fn redo_project(state: &mut UiState) -> bool {
    let Some(snapshot) = state.redo_stack.pop() else {
        return false;
    };
    let current = project_snapshot(state);
    apply_snapshot(state, snapshot);
    state.undo_stack.push(current);
    true
}

fn apply_snapshot(state: &mut UiState, snapshot: ProjectSnapshot) {
    state.firmware_name = snapshot.firmware_name;
    // Bytes come back shared: nothing downstream mutates replacement contents.
    state.replacements = snapshot
        .replacements
        .into_iter()
        .map(|(path, bytes)| (path, bytes.as_ref().clone()))
        .collect();
    state.mappings = snapshot.mappings;
    state.imported_paths = snapshot.imported_paths;
    state.authored_paths = snapshot.authored_paths;
    state.custom_templates = snapshot.custom_templates;
    state.canopus_destination = snapshot.canopus_destination;
    state.canopus = snapshot.canopus;
    state.quickapps = snapshot.quickapps;
    state.backgrounds = snapshot.backgrounds;
    state.calendar = snapshot.calendar;
    state.theme_id = snapshot.theme_id;
    state.pack_name = snapshot.pack_name;
    state.version = snapshot.version;
    state.version_code = snapshot.version_code;
    state.author = snapshot.author;
    state.description = snapshot.description;
    state.target = snapshot.target;
    state.allow_quantize = snapshot.allow_quantize;
    state.resize_filter = snapshot.resize_filter;
    state.custom_draft = CustomDraft::default();
    state.thumbnail_cache.clear();
    state.preview_uri = None;
}

fn save_rule_undo(state: &mut UiState, paths: &BTreeSet<String>) {
    state.rule_undo = Some(RuleUndo {
        mappings: state.mappings.clone(),
        assets: paths
            .iter()
            .map(|path| {
                (
                    path.clone(),
                    destination_bytes(state, path).map(<[u8]>::to_vec),
                )
            })
            .collect(),
        replacement_paths: state.replacements.keys().cloned().collect(),
        templates: state.custom_templates.clone(),
        authored_paths: state.authored_paths.clone(),
    });
}

fn path_referenced(state: &UiState, path: &str) -> bool {
    state.mappings.iter().any(|rule| mapping_covers(rule, path))
        || icon_destinations(state).contains(path)
}

fn remove_unreferenced_authored_assets(state: &mut UiState) {
    let unused = state
        .authored_paths
        .iter()
        .filter(|path| !state.imported_paths.contains(*path) && !path_referenced(state, path))
        .cloned()
        .collect::<Vec<_>>();
    for path in unused {
        state.replacements.remove(&path);
        state.custom_templates.remove(&path);
        state.authored_paths.remove(&path);
        state.thumbnail_cache.remove(&path);
    }
}

fn commit_custom_rule(state: &mut UiState) -> Result<(), String> {
    let draft = &state.custom_draft;
    let destination = draft_destination(draft);
    let mapping = Mapping {
        source: mapping_source(&draft.source).into(),
        destination: destination.clone(),
    };
    // Generic editor never accepts application pseudo-keys; they have dedicated cards.
    if !ordinary_mapping(&mapping) {
        return Err("第三方应用图标请使用专用图标编辑区；自定义规则需要普通绝对路径。".into());
    }
    crpack::validate_absolute_source(&mapping.source)?;
    validate_ui_mappings(std::slice::from_ref(&mapping))?;
    if state
        .mappings
        .iter()
        .enumerate()
        .any(|(index, existing)| Some(index) != draft.editing && existing.source == mapping.source)
    {
        return Err(
            "此来源路径已有规则；请编辑原规则或使用其他来源。现有规则和文件保持不变。".into(),
        );
    }
    if let Some(index) = draft.editing
        && state
            .mappings
            .get(index)
            .is_none_or(|rule| !ordinary_mapping(rule))
    {
        return Err("此规则已改变；请取消草稿后重新选择。".into());
    }
    let path = if draft.bytes.is_some()
        || draft.template.is_some()
        || (destination.ends_with('/') && !draft.asset_path.is_empty())
    {
        draft_asset_path(draft, &destination)?
    } else {
        destination.clone()
    };
    if !destination.ends_with('/')
        && draft.bytes.is_none()
        && destination_bytes(state, &destination).is_none()
    {
        return Err("请先选择 PNG、BIN、RLE 或原始文件，再添加规则。".into());
    }
    let bytes_size = draft.bytes.as_ref().map_or_else(
        || destination_bytes(state, &path).map_or(0, <[u8]>::len),
        |bytes| bytes.len(),
    );
    let template_size = draft.template.as_ref().map_or(0, |bytes| bytes.len());
    validate_draft_budget(state, bytes_size, template_size, &path)?;
    let draft = state.custom_draft.clone();
    let mut affected = draft
        .editing
        .and_then(|index| state.mappings.get(index))
        .map(|rule| {
            state
                .authored_paths
                .iter()
                .filter(|path| mapping_covers(rule, path))
                .cloned()
                .collect::<BTreeSet<_>>()
        })
        .unwrap_or_default();
    affected.insert(path.clone());
    save_rule_undo(state, &affected);
    if let Some(index) = draft.editing {
        state.mappings[index] = mapping;
    } else {
        state.mappings.push(mapping);
    }
    if let Some(bytes) = draft.bytes {
        // Shared app destinations and aliases always receive the same bytes.
        set_shared_icon_asset(state, &path, bytes.as_ref().clone(), false);
        state
            .replacements
            .insert(path.clone(), bytes.as_ref().clone());
        if !state.imported_paths.contains(&path) {
            state.authored_paths.insert(path.clone());
        }
    }
    if let Some(template) = draft.template {
        state.custom_templates.insert(path.clone(), template);
    } else if draft.template_disabled || !destination.ends_with('/') {
        state.custom_templates.remove(&path);
    }
    state.thumbnail_cache.clear();
    remove_unreferenced_authored_assets(state);
    state.custom_draft = CustomDraft::default();
    Ok(())
}

// Decode only when selecting/changing a draft asset. Snapshots and renders reuse
// the URI, so unrelated metadata edits and rendering a rule list never decode images.
fn cache_custom_preview(state: &mut UiState) {
    let destination = draft_destination(&state.custom_draft);
    let path = if destination.ends_with('/') {
        state.custom_draft.asset_path.as_str()
    } else {
        destination.as_str()
    };
    let bytes = state
        .custom_draft
        .bytes
        .as_ref()
        .map(|bytes| bytes.as_slice())
        .or_else(|| destination_bytes(state, path));
    let size = bytes.map(<[u8]>::len);
    let image = bytes.and_then(lvgl::inspect_image);
    let uri = bytes
        .filter(|_| image.is_some())
        .and_then(|bytes| preview_from_bytes(bytes).0);
    state.custom_draft.preview_uri = uri;
    state.custom_draft.displayed_size = size;
    state.custom_draft.displayed_image = image;
}

fn edit_custom_rule(state: &mut UiState, index: usize) {
    if let Some(rule) = state
        .mappings
        .get(index)
        .filter(|rule| ordinary_mapping(rule))
    {
        state.custom_draft = CustomDraft {
            source: rule.source.clone(),
            destination: rule.destination.clone(),
            editing: Some(index),
            advanced: true,
            template: original_template(state, &rule.destination),
            ..CustomDraft::default()
        };
        cache_custom_preview(state);
        state.status = "正在编辑草稿；保存前不会改变规则或共享文件。".into();
        state.error = None;
    }
}

fn edit_custom_member(state: &mut UiState, index: usize, path: &str) {
    if !state.mappings.get(index).is_some_and(|rule| {
        ordinary_mapping(rule) && rule.destination.ends_with('/') && mapping_covers(rule, path)
    }) {
        return;
    }
    edit_custom_rule(state, index);
    state.custom_draft.asset_path = path.into();
    state.custom_draft.template = original_template(state, path);
    cache_custom_preview(state);
}

fn custom_upload_path(state: &UiState, name: &str, input: &[u8], mode: CustomPick) -> String {
    let draft = &state.custom_draft;
    let destination = draft_destination(draft);
    if !destination.ends_with('/') {
        return destination;
    }
    if !draft.asset_path.is_empty() {
        return draft.asset_path.clone();
    }
    let leaf = resource_file_name(name);
    let png = matches!(mode, CustomPick::Image)
        && (file_extension(&leaf).as_deref() == Some("png")
            || input.starts_with(b"\x89PNG\r\n\x1a\n"));
    if !png {
        return format!("{destination}{leaf}");
    }
    let stem = resource_stem(&leaf);
    if mapping_source(&draft.source).starts_with("/system/image/") {
        let rle = format!("{destination}{stem}.rle");
        if destination_bytes(state, &rle).is_some()
            || draft
                .template
                .as_ref()
                .and_then(|bytes| lvgl::inspect_image(bytes))
                .is_some_and(|info| info.format.is_rle())
        {
            return rle;
        }
    }
    format!("{destination}{stem}.bin")
}

fn delete_custom_rule(state: &mut UiState, index: usize) {
    if state
        .mappings
        .get(index)
        .is_none_or(|rule| !ordinary_mapping(rule))
    {
        return;
    }
    let affected = state
        .authored_paths
        .iter()
        .filter(|path| mapping_covers(&state.mappings[index], path))
        .cloned()
        .collect();
    save_rule_undo(state, &affected);
    state.mappings.remove(index);
    remove_unreferenced_authored_assets(state);
    state.custom_draft = CustomDraft::default();
    state.status = "已删除规则；仅清理无人引用的自建文件。导入文件保留，可撤销。".into();
    state.error = None;
}

fn undo_custom_rule(state: &mut UiState) {
    let Some(undo) = state.rule_undo.take() else {
        return;
    };
    state.mappings = undo.mappings;
    for (path, bytes) in undo.assets {
        if let Some(bytes) = bytes {
            set_shared_icon_asset(state, &path, bytes.clone(), false);
            if undo.replacement_paths.contains(&path) {
                state.replacements.insert(path, bytes);
            } else {
                state.replacements.remove(&path);
            }
        } else {
            state.replacements.remove(&path);
            for entry in &mut state.quickapps {
                if entry.declaration.destination == path {
                    entry.asset = None;
                }
            }
            if state.canopus_destination == path {
                state.canopus = None;
            }
        }
    }
    state.custom_templates = undo.templates;
    state.authored_paths = undo.authored_paths;
    state.custom_draft = CustomDraft::default();
    state.thumbnail_cache.clear();
    state.status = "已撤销上一次规则修改。".into();
    state.error = None;
}

#[derive(Clone, Copy)]
enum CustomPick {
    Image,
    Raw,
    Template,
}

type CustomUpload = (Arc<Vec<u8>>, Option<Arc<Vec<u8>>>);

fn prepare_custom_upload(
    state: &UiState,
    input: &[u8],
    name: &str,
    mode: CustomPick,
) -> Result<CustomUpload, String> {
    validate_icon_budget(input.len(), 0, 0, matches!(mode, CustomPick::Template))?;
    let draft = &state.custom_draft;
    // Predict directory member paths before conversion, so imported originals
    // remain the default template even when PNG selection supplies the filename.
    let path = custom_upload_path(state, name, input, mode);
    if matches!(mode, CustomPick::Template) {
        app_icons::inspect_bin(input)?;
        validate_icon_budget(
            input.len(),
            template_bytes(state),
            state
                .custom_templates
                .get(&path)
                .map_or(0, |bytes| bytes.len()),
            true,
        )?;
        return Ok((Arc::new(input.to_vec()), None));
    }
    let png =
        input.starts_with(b"\x89PNG\r\n\x1a\n") || file_extension(name).as_deref() == Some("png");
    if matches!(mode, CustomPick::Image) && !png {
        app_icons::inspect_bin(input)?;
    }
    let template = draft.template.clone().or_else(|| {
        if draft.template_disabled {
            None
        } else {
            original_template(state, &path)
        }
    });
    let encoded = runtime::encode(
        input,
        template.as_ref().map(|bytes| bytes.as_slice()),
        matches!(mode, CustomPick::Raw) || !png,
        state.allow_quantize,
        state.resize_filter,
    )?;
    let template = if template.is_some() {
        template
    } else if !draft.template_disabled
        && !png
        && !matches!(mode, CustomPick::Raw)
        && lvgl::inspect_image(input).is_some()
    {
        Some(Arc::new(input.to_vec()))
    } else {
        None
    };
    validate_draft_budget(
        state,
        encoded.bytes.len(),
        template.as_ref().map_or(0, |bytes| bytes.len()),
        &path,
    )?;
    Ok((Arc::new(encoded.bytes), template))
}

async fn begin_custom_pick(mode: CustomPick) {
    {
        let mut state = lock_state();
        state.begin_busy(BusyKind::Background);
        state.error = None;
        state.status = "等待选择文件；只更新草稿，保存后才生效。".into();
    }
    render_current();
    let picked = psys_host::dialog::pick_file(
        psys_host::dialog::PickConfig {
            read: true,
            copy_to: None,
        },
        psys_host::dialog::FilterConfig {
            multiple: false,
            extensions: match mode {
                CustomPick::Image => vec!["png".into(), "bin".into(), "rle".into()],
                CustomPick::Template => vec!["bin".into(), "rle".into()],
                CustomPick::Raw => Vec::new(),
            },
            default_directory: String::new(),
            default_file_name: String::new(),
        },
    )
    .await;
    let mut state = lock_state();
    state.clear_busy();
    match picked {
        Ok(picked) if picked.name.is_empty() => {
            state.status = "已取消文件选择；草稿及现有编辑保持不变。".into();
        }
        Ok(picked) => {
            match prepare_custom_upload(&state, &picked.data, &picked.name, mode) {
                Ok((bytes, template)) => {
                    if matches!(mode, CustomPick::Template) {
                        state.custom_draft.template = Some(bytes);
                        state.custom_draft.template_disabled = false;
                        // A staged PNG was encoded with its old template. Require re-pick
                        // rather than presenting a template that did not produce the output.
                        state.custom_draft.bytes = None;
                        state.custom_draft.upload_name.clear();
                        state.status =
                            "模板已暂存；请选择 PNG、BIN 或 RLE 后保存。模板本身不导出。".into();
                    } else {
                        state.custom_draft.bytes = Some(bytes);
                        state.custom_draft.template = template;
                        state.custom_draft.upload_name = picked.name.clone();
                        if state.custom_draft.destination.ends_with('/')
                            && state.custom_draft.asset_path.is_empty()
                        {
                            state.custom_draft.asset_path =
                                custom_upload_path(&state, &picked.name, &picked.data, mode);
                        }
                        state.status = "文件已暂存；PNG 已转换，BIN、RLE 和原始文件逐字节保留。点击添加/保存规则生效。".into();
                    }
                    cache_custom_preview(&mut state);
                    state.custom_draft.feedback = None;
                    state.error = None;
                }
                Err(error) => {
                    state.status = "文件未应用；草稿和现有文件保持不变。".into();
                    state.error = Some(error);
                }
            }
        }
        Err(error) => {
            state.status = "文件未应用；现有编辑保持不变。".into();
            state.error = Some(format!("无法选择文件：{error}"));
        }
    }
    drop(state);
    render_current();
}

async fn begin_background_pick() {
    let surface = lock_state().backgrounds.active_surface;
    begin_background_pick_for(surface).await;
}

async fn begin_background_pick_for(surface: BgSurface) {
    {
        let mut state = lock_state();
        state.begin_busy(BusyKind::Background);
        state.error = None;
        state.status = format!("等待选择 {} 壁纸图片（支持 PNG / BIN）…", surface.name());
    }
    render_current();
    let picked = psys_host::dialog::pick_file(
        psys_host::dialog::PickConfig {
            read: true,
            copy_to: None,
        },
        psys_host::dialog::FilterConfig {
            multiple: false,
            extensions: vec!["png".into(), "bin".into()],
            default_directory: String::new(),
            default_file_name: String::new(),
        },
    )
    .await;
    let mut state = lock_state();
    state.clear_busy();
    match picked {
        Ok(picked) if picked.name.is_empty() => {
            state.status = "已取消壁纸选择。".into();
        }
        Ok(picked) => {
            let name = picked.name;
            let bytes = picked.data;
            let is_png =
                name.to_lowercase().ends_with(".png") || bytes.starts_with(b"\x89PNG\r\n\x1a\n");
            let encoded_bytes = if is_png {
                match lvgl::encode_png_argb8888(&bytes) {
                    Ok(enc) => enc.bytes,
                    Err(e) => {
                        state.error = Some(format!("壁纸 PNG 转换失败：{e}"));
                        drop(state);
                        render_current();
                        return;
                    }
                }
            } else {
                bytes
            };
            let previous = match state.backgrounds.get(surface) {
                BgModeDraft::Image {
                    bytes: Some(bytes), ..
                } => bytes.len(),
                _ => 0,
            };
            let validation = validate_icon_budget(
                encoded_bytes.len(),
                workbench_asset_bytes(&state),
                previous,
                false,
            )
            .and_then(|()| app_icons::inspect_bin(&encoded_bytes).map(|_| ()));
            if let Err(error) = validation {
                state.error = Some(error);
                drop(state);
                render_current();
                return;
            }
            let preview_uri = thumbnail_from_bytes(&encoded_bytes);
            *state.backgrounds.get_mut(surface) = BgModeDraft::Image {
                image_path: format!("backgrounds/{}.bin", surface.key()),
                bytes: Some(Arc::new(encoded_bytes)),
                preview_uri,
            };
            state.status = format!("已设置 {} 壁纸：{}", surface.name(), name);
        }
        Err(e) => {
            state.error = Some(format!("选择壁纸失败：{e:?}"));
        }
    }
    drop(state);
    render_current();
}

fn calendar_sequence_import_visible(item: &CalendarItemDraft) -> bool {
    matches!(item, CalendarItemDraft::Image { .. })
}

fn calendar_sequence_count(tab: CalendarActiveTab) -> usize {
    match tab {
        CalendarActiveTab::Day => 31,
        CalendarActiveTab::Month => 12,
        CalendarActiveTab::Weekday => 7,
    }
}

fn commit_calendar_sequence(
    state: &mut UiState,
    tab: CalendarActiveTab,
    inputs: Vec<(String, Vec<u8>)>,
) -> Result<(), String> {
    if inputs.len() != calendar_sequence_count(tab) {
        return Err("图片数量不符；原序列未更改。".into());
    }
    commit_calendar_frames(state, tab, inputs.into_iter().enumerate().collect())
}

fn calendar_slot_label(tab: CalendarActiveTab, index: usize) -> String {
    match tab {
        CalendarActiveTab::Day => format!("{}日", index + 1),
        CalendarActiveTab::Month => format!("{}月", index + 1),
        CalendarActiveTab::Weekday => ["周一", "周二", "周三", "周四", "周五", "周六", "周日"]
            .get(index)
            .unwrap_or(&"?")
            .to_string(),
    }
}

fn commit_calendar_frames(
    state: &mut UiState,
    tab: CalendarActiveTab,
    inputs: Vec<(usize, (String, Vec<u8>))>,
) -> Result<(), String> {
    let item = match tab {
        CalendarActiveTab::Day => &state.calendar.day,
        CalendarActiveTab::Month => &state.calendar.month,
        CalendarActiveTab::Weekday => &state.calendar.weekday,
    };
    let CalendarItemDraft::Image { context, .. } = item else {
        return Err("请先选择图片模式。".into());
    };
    if inputs
        .iter()
        .any(|(index, _)| *index >= calendar_sequence_count(tab))
    {
        return Err("帧索引超出范围。".into());
    }
    let mut next_context = context.clone();
    next_context.resize(calendar_sequence_count(tab), String::new());
    let input_total = inputs
        .iter()
        .try_fold(0usize, |sum, (_, (_, bytes))| sum.checked_add(bytes.len()))
        .ok_or("序列过大")?;
    validate_icon_budget(input_total, 0, 0, false)?;
    // Never overwrite imported paths or shared destinations: new sequences receive a fresh namespace.
    let key = match tab {
        CalendarActiveTab::Day => "day",
        CalendarActiveTab::Month => "month",
        CalendarActiveTab::Weekday => "weekday",
    };
    let mut generation = 0usize;
    let paths = loop {
        let paths: Vec<String> = inputs
            .iter()
            .map(|(i, _)| format!("calendar/{key}-{generation}/{:02}.bin", i + 1))
            .collect();
        if paths.iter().all(|p| {
            destination_bytes(state, p).is_none()
                && !state.imported_paths.contains(p)
                && !state.mappings.iter().any(|m| m.destination == *p)
                && !context.contains(p)
        }) {
            break paths;
        }
        generation += 1;
    };
    let mut staged = Vec::new();
    let mut total = workbench_asset_bytes(state);
    for ((index, (name, bytes)), path) in inputs.into_iter().zip(&paths) {
        next_context[index] = path.clone();
        let encoded = if name.to_ascii_lowercase().ends_with(".png")
            || bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        {
            lvgl::encode_png_argb8888(&bytes)
                .map_err(|e| e.to_string())?
                .bytes
        } else {
            bytes
        };
        app_icons::inspect_bin(&encoded)?;
        validate_icon_budget(encoded.len(), total, 0, false)?;
        total += encoded.len();
        staged.push(encoded);
    }
    // All validation precedes mutation; retain old assets, aliases and declarations verbatim.
    push_undo(state);
    for (path, bytes) in paths.iter().cloned().zip(staged) {
        state.authored_paths.insert(path.clone());
        state.replacements.insert(path, bytes);
    }
    let item = match tab {
        CalendarActiveTab::Day => &mut state.calendar.day,
        CalendarActiveTab::Month => &mut state.calendar.month,
        CalendarActiveTab::Weekday => &mut state.calendar.weekday,
    };
    if let CalendarItemDraft::Image { context, .. } = item {
        *context = next_context;
    }
    Ok(())
}

fn parse_calendar_sequence_zip(
    tab: CalendarActiveTab,
    bytes: &[u8],
) -> Result<Vec<(String, Vec<u8>)>, String> {
    use std::io::{Cursor, Read};
    validate_icon_budget(bytes.len(), 0, 0, false)?;
    let mut archive =
        zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| format!("序列 ZIP 无效：{e}"))?;
    let expected = calendar_sequence_count(tab);
    let mut entries = Vec::new();
    let mut total = 0usize;
    for index in 0..archive.len() {
        let mut file = archive
            .by_index(index)
            .map_err(|e| format!("读取 ZIP 失败：{e}"))?;
        let name = file.name().to_string();
        if file.is_dir()
            || name
                .split('/')
                .any(|part| part.starts_with('.') || part == "__MACOSX")
            || file
                .unix_mode()
                .is_some_and(|mode| mode & 0o170000 == 0o120000)
        {
            continue;
        }
        let leaf = name.rsplit('/').next().unwrap_or(&name);
        let ext = leaf
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase());
        if !matches!(ext.as_deref(), Some("png" | "bin")) {
            continue;
        }
        let remaining = MAX_ICON_BYTES.saturating_sub(total);
        if file.size() > remaining as u64 {
            return Err("ZIP 解压素材总量超过 64 MiB。".into());
        }
        let mut data = Vec::new();
        // Enforce the actual decompressed budget even if ZIP metadata is dishonest.
        (&mut file)
            .take(remaining as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|e| format!("ZIP 解压失败：{e}"))?;
        if data.len() > remaining {
            return Err("ZIP 解压素材总量超过 64 MiB。".into());
        }
        total += data.len();
        entries.push((name, data));
    }
    if entries.is_empty() {
        return Err("ZIP 中没有 PNG / BIN 图片。".into());
    }
    entries.sort_by(|a, b| {
        let leaf = |name: &str| name.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
        leaf(&a.0).cmp(&leaf(&b.0)).then_with(|| a.0.cmp(&b.0))
    });
    entries.truncate(expected);
    Ok(entries)
}

async fn begin_calendar_frame_pick(index: usize) {
    let tab = {
        let mut state = lock_state();
        if state.busy()
            || !calendar_sequence_import_visible(state.calendar.current_item())
            || index >= calendar_sequence_count(state.calendar.active_tab)
        {
            return;
        }
        let tab = state.calendar.active_tab;
        state.begin_busy(BusyKind::Background);
        state.error = None;
        state.status = format!("选择 {} 的 PNG / BIN…", calendar_slot_label(tab, index));
        tab
    };
    render_current();
    let picked = psys_host::dialog::pick_file(
        psys_host::dialog::PickConfig {
            read: true,
            copy_to: None,
        },
        psys_host::dialog::FilterConfig {
            multiple: false,
            extensions: vec!["png".into(), "bin".into()],
            default_directory: String::new(),
            default_file_name: String::new(),
        },
    )
    .await;
    let mut state = lock_state();
    state.clear_busy();
    match picked {
        Ok(picked) if picked.name.is_empty() => state.status = "已取消；原帧保持不变。".into(),
        Ok(picked) => {
            match commit_calendar_frames(&mut state, tab, vec![(index, (picked.name, picked.data))])
            {
                Ok(()) => state.status = format!("已设置 {}。", calendar_slot_label(tab, index)),
                Err(e) => state.error = Some(e),
            }
        }
        Err(e) => state.error = Some(format!("选择帧失败：{e:?}")),
    }
    drop(state);
    render_current();
}

async fn begin_calendar_sequence_pick() {
    let tab = {
        let mut state = lock_state();
        if state.busy() || !calendar_sequence_import_visible(state.calendar.current_item()) {
            return;
        }
        state.begin_busy(BusyKind::Background);
        state.error = None;
        state.calendar.active_tab
    };
    lock_state().status = format!(
        "选择 {} 图片序列 ZIP（01–{:02}）；取消保留原序列。",
        tab.name(),
        calendar_sequence_count(tab)
    );
    render_current();
    let picked = psys_host::dialog::pick_file(
        psys_host::dialog::PickConfig {
            read: true,
            copy_to: None,
        },
        psys_host::dialog::FilterConfig {
            multiple: false,
            extensions: vec!["zip".into()],
            default_directory: String::new(),
            default_file_name: String::new(),
        },
    )
    .await;
    let mut state = lock_state();
    state.clear_busy();
    match picked {
        Ok(picked) if picked.name.is_empty() => {
            state.status = "已取消序列导入；原素材保持不变。".into()
        }
        Ok(picked) => match parse_calendar_sequence_zip(tab, &picked.data)
            .and_then(|inputs| commit_calendar_sequence(&mut state, tab, inputs))
        {
            Ok(()) => state.status = "已按 ZIP 图片编号导入完整序列。".into(),
            Err(e) => state.error = Some(e),
        },
        Err(e) => state.error = Some(format!("选择序列 ZIP 失败：{e:?}")),
    }
    drop(state);
    render_current();
}

async fn begin_calendar_bg_pick() {
    {
        let mut state = lock_state();
        state.begin_busy(BusyKind::Background);
        state.error = None;
        let size = calendar_background_size(calendar_background_path(&state));
        state.status = format!("等待选择 {size}×{size} 日历底图（支持 PNG / BIN）…");
    }
    render_current();
    let picked = psys_host::dialog::pick_file(
        psys_host::dialog::PickConfig {
            read: true,
            copy_to: None,
        },
        psys_host::dialog::FilterConfig {
            multiple: false,
            extensions: vec!["png".into(), "bin".into()],
            default_directory: String::new(),
            default_file_name: String::new(),
        },
    )
    .await;
    let mut state = lock_state();
    state.clear_busy();
    match picked {
        Ok(picked) if picked.name.is_empty() => {
            state.status = "已取消日历底图选择。".into();
        }
        Ok(picked) => {
            let name = picked.name;
            let bytes = picked.data;
            if let Err(error) = validate_icon_budget(bytes.len(), 0, 0, false) {
                state.error = Some(error);
                drop(state);
                render_current();
                return;
            }
            let is_png =
                name.to_lowercase().ends_with(".png") || bytes.starts_with(b"\x89PNG\r\n\x1a\n");
            let encoded_bytes = if is_png {
                match encode_calendar_png(&state, &bytes) {
                    Ok(enc) => enc.bytes,
                    Err(e) => {
                        state.error = Some(format!("底图 PNG 转换失败：{e}"));
                        drop(state);
                        render_current();
                        return;
                    }
                }
            } else {
                bytes
            };
            match commit_calendar_background(&mut state, encoded_bytes) {
                Ok(()) => state.status = format!("已设置日历底图：{name}"),
                Err(error) => state.error = Some(error),
            }
        }
        Err(e) => {
            state.error = Some(format!("选择底图失败：{e:?}"));
        }
    }
    drop(state);
    render_current();
}

const CALENDAR_BACKGROUND: &str = "app/perpetual_calendar/calendar_background_icon.bin";
const CALENDAR_LAUNCHER: &str = "app/perpetual_calendar/launcher_icon.bin";
const CALENDAR_N67: &str = "system/image/launcher/calendar_icon.bin";

fn calendar_background_path(state: &UiState) -> &'static str {
    // Prefer actual firmware inventory, then existing rules/target metadata.
    if let Some(firmware) = &state.firmware {
        for path in [CALENDAR_N67, CALENDAR_LAUNCHER, CALENDAR_BACKGROUND] {
            if firmware.file(path).is_some() {
                return path;
            }
        }
    }
    let mut paths = state
        .mappings
        .iter()
        .filter_map(|rule| resource_path(&rule.source));
    if state.target.contains("band-9-pro")
        || paths.clone().any(|path| {
            path == CALENDAR_N67 || (path.ends_with('/') && CALENDAR_N67.starts_with(path))
        })
    {
        CALENDAR_N67
    } else if state.target.contains("band-11") || paths.any(|path| path == CALENDAR_LAUNCHER) {
        CALENDAR_LAUNCHER
    } else {
        CALENDAR_BACKGROUND
    }
}

fn calendar_background_size(path: &str) -> u16 {
    if path == CALENDAR_N67 { 96 } else { 112 }
}

fn encode_calendar_png(state: &UiState, png: &[u8]) -> Result<lvgl::EncodedImage, String> {
    if calendar_background_path(state) != CALENDAR_N67 {
        return lvgl::encode_png_argb8888(png);
    }
    let original = match &state.firmware {
        Some(firmware) => firmware.file_bytes(CALENDAR_N67)?,
        None => None,
    };
    let template = original
        .as_ref()
        .map(|bytes| bytes.as_slice())
        .or_else(|| resource_replacement(state, CALENDAR_N67))
        .ok_or("请先加载手环 9 Pro 固件或导入原始日历底图 BIN。")?;
    runtime::encode(
        png,
        Some(template),
        false,
        state.allow_quantize,
        state.resize_filter,
    )
}

fn workbench_asset_bytes(state: &UiState) -> usize {
    let mut sizes = replacement_sizes_by_destination(state)
        .into_iter()
        .map(|(path, size)| (path.to_string(), size))
        .collect::<BTreeMap<_, _>>();
    for surface in [
        BgSurface::Launcher,
        BgSurface::ControlCenter,
        BgSurface::Notifications,
        BgSurface::Widgets,
    ] {
        if let BgModeDraft::Image {
            image_path,
            bytes: Some(bytes),
            ..
        } = state.backgrounds.get(surface)
        {
            sizes.insert(image_path.clone(), bytes.len());
        }
    }
    sizes.values().sum()
}

fn commit_calendar_background(state: &mut UiState, bytes: Vec<u8>) -> Result<(), String> {
    validate_icon_budget(bytes.len(), 0, 0, false)?;
    let info = app_icons::inspect_bin(&bytes)?;
    let path = calendar_background_path(state);
    let size = calendar_background_size(path);
    if info.width != size || info.height != size {
        return Err(format!("日历底图必须为 {size}×{size}。"));
    }
    if path == CALENDAR_N67 && info.format != lvgl::ImageFormatKind::Lvgl8I8 {
        return Err("手环 9 Pro 日历底图需要 LVGL v8 I8 格式的 BIN。".into());
    }
    let mapped = mapped_resource_destination(state, path);
    let destination = mapped.as_deref().unwrap_or(path);
    validate_icon_budget(
        bytes.len(),
        workbench_asset_bytes(state),
        destination_bytes(state, destination).map_or(0, <[u8]>::len),
        false,
    )?;
    let mut mappings = state.mappings.clone();
    if mapped.is_none() {
        mappings.push(Mapping {
            source: resource_source(path),
            destination: path.into(),
        });
    }
    validate_ui_mappings(&mappings)?;
    let mut combined = mappings.clone();
    for icon in &state.quickapps {
        combined.push(Mapping {
            source: app_icons::source(&icon.declaration.package),
            destination: icon.declaration.destination.clone(),
        });
    }
    let tsv_bytes: usize = combined
        .iter()
        .map(|rule| {
            rule.source.len() + rule.destination.len() + state.theme_id.len() + "themes//".len() + 2
        })
        .sum();
    if combined.len() > 256 || tsv_bytes > 32 * 1024 {
        return Err("日历底图规则超过 256 条规则 / 32 KiB 配置预算；现有编辑未更改。".into());
    }
    set_resource_replacement(state, path, bytes);
    Ok(())
}

fn clear_calendar_background(state: &mut UiState) -> Result<(), String> {
    // Detach only our exact rule. Imported assets and aliases remain authoritative;
    // a directory mapping cannot safely be cleared as one file without an exception.
    let path = calendar_background_path(state);
    let source = resource_source(path);
    if state
        .mappings
        .iter()
        .any(|rule| rule.source.ends_with('/') && source.starts_with(&rule.source))
    {
        return Err("底图由目录规则提供，请在自定义规则中编辑该目录；未删除共享素材。".into());
    }
    push_undo(state);
    state.mappings.retain(|rule| rule.source != source);
    state.thumbnail_cache.remove(path);
    remove_unreferenced_authored_assets(state);
    Ok(())
}

fn parse_version_code(raw: &str) -> Result<Option<u64>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let code: u64 = trimmed
        .parse()
        .map_err(|_| "版本号 (versionCode) 必须是非负安全整数（0–9007199254740991）".to_string())?;
    crpack::validate_version_code(code)?;
    Ok(Some(code))
}

fn build_project_pack(state: &UiState) -> Result<Vec<u8>, String> {
    let (mut replacements, mappings, declarations) = export_assets(state)?;
    let version_code = parse_version_code(&state.version_code)?;

    let mut bg_decl = crpack::BackgroundsDeclaration::default();
    let mut has_bg = false;
    for surface in [
        BgSurface::Launcher,
        BgSurface::ControlCenter,
        BgSurface::Notifications,
        BgSurface::Widgets,
    ] {
        match state.backgrounds.get(surface) {
            BgModeDraft::System => {}
            BgModeDraft::Blur => {
                let setting = Some(crpack::BackgroundSetting::Blur);
                match surface {
                    BgSurface::Launcher => bg_decl.launcher = setting,
                    BgSurface::ControlCenter => bg_decl.control_center = setting,
                    BgSurface::Notifications => bg_decl.notifications = setting,
                    BgSurface::Widgets => bg_decl.widgets = setting,
                }
                has_bg = true;
            }
            BgModeDraft::Image {
                image_path, bytes, ..
            } => {
                if let Some(b) = bytes {
                    replacements.insert(image_path.clone(), b.as_ref().clone());
                }
                let setting = Some(crpack::BackgroundSetting::Image {
                    image: image_path.clone(),
                });
                match surface {
                    BgSurface::Launcher => bg_decl.launcher = setting,
                    BgSurface::ControlCenter => bg_decl.control_center = setting,
                    BgSurface::Notifications => bg_decl.notifications = setting,
                    BgSurface::Widgets => bg_decl.widgets = setting,
                }
                has_bg = true;
            }
        }
    }
    let backgrounds = if has_bg { Some(bg_decl) } else { None };

    let calendar = if state.calendar.enabled {
        for (tab, item) in [
            (CalendarActiveTab::Day, &state.calendar.day),
            (CalendarActiveTab::Month, &state.calendar.month),
            (CalendarActiveTab::Weekday, &state.calendar.weekday),
        ] {
            if let CalendarItemDraft::Image { context, .. } = item {
                if context.len() != calendar_sequence_count(tab)
                    || context.iter().any(|path| !replacements.contains_key(path))
                {
                    return Err("日历图片序列素材不完整；请导入完整序列后导出。".into());
                }
            }
        }
        let to_item = |draft: &CalendarItemDraft| match draft {
            CalendarItemDraft::None => Some(crpack::CalendarItem::None),
            CalendarItemDraft::Text {
                x,
                y,
                align,
                size,
                color,
            } => Some(crpack::CalendarItem::Text {
                x: *x,
                y: *y,
                align: *align,
                size: *size,
                color: if color.is_empty() {
                    None
                } else {
                    Some(color.clone())
                },
                context: vec![],
            }),
            CalendarItemDraft::Image {
                x,
                y,
                align,
                context,
            } => Some(crpack::CalendarItem::Image {
                x: *x,
                y: *y,
                align: *align,
                size: 0,
                context: context.clone(),
            }),
        };
        Some(crpack::CalendarDeclaration {
            month: to_item(&state.calendar.month),
            day: to_item(&state.calendar.day),
            weekday: to_item(&state.calendar.weekday),
        })
    } else {
        None
    };

    crpack::build_crpack_with_mappings(
        &PackOptions {
            theme_id: &state.theme_id,
            name: &state.pack_name,
            version: (!state.version.is_empty()).then_some(state.version.as_str()),
            version_code,
            author: (!state.author.is_empty()).then_some(state.author.as_str()),
            description: (!state.description.is_empty()).then_some(state.description.as_str()),
            target: (!state.target.is_empty()).then_some(state.target.as_str()),
            replacements: &replacements,
            backgrounds: backgrounds.as_ref(),
            calendar: calendar.as_ref(),
        },
        &mappings,
        &declarations,
    )
}

fn insert_quickapp(state: &mut UiState) -> Result<(), String> {
    let package = state.quickapp_package.clone();
    app_icons::validate_package(&package)?;
    if state
        .quickapps
        .iter()
        .any(|entry| entry.declaration.package == package)
    {
        return Err("此快应用标识已添加。".into());
    }
    let destination = app_icons::destination(&package);
    if icon_destinations(state).contains(destination.as_str())
        || state.replacements.contains_key(&destination)
    {
        return Err("生成的图标路径已被占用；请先移除冲突项。".into());
    }
    state.quickapps.push(QuickappEntry {
        declaration: QuickappIcon {
            destination,
            package,
        },
        template: None,
        asset: None,
    });
    state.quickapp_package.clear();
    Ok(())
}

fn add_quickapp() {
    let mut state = lock_state();
    match insert_quickapp(&mut state) {
        Ok(()) => {
            state.status = "已添加快应用。".into();
            state.error = None;
            state.field_errors.remove("icons.quickapp.package");
        }
        Err(error) => {
            state
                .field_errors
                .insert("icons.quickapp.package".into(), error.clone());
            state.error = Some(format!("无法添加快应用：{error}"));
        }
    }
    drop(state);
    render_current();
}

async fn remove_quickapp(package: &str) {
    // Removing an icon also drops its declaration, which cannot be rebuilt from
    // the pack. Confirm before discarding work the user cannot reproduce.
    let confirmed = psys_host::dialog::show_dialog(
        psys_host::dialog::DialogType::Alert,
        psys_host::dialog::DialogStyle::System,
        psys_host::dialog::DialogInfo {
            title: "移除快应用图标？".into(),
            content: format!("将移除「{package}」的图标与声明。此操作后仍可用「撤销」恢复。"),
            buttons: vec![
                psys_host::dialog::DialogButton {
                    id: "cancel".into(),
                    primary: false,
                    content: "取消".into(),
                },
                psys_host::dialog::DialogButton {
                    id: "remove".into(),
                    primary: true,
                    content: "移除".into(),
                },
            ],
        },
    )
    .await;
    if confirmed.clicked_btn_id != "remove" {
        lock_state().status = "已取消；快应用图标未更改。".into();
        render_current();
        return;
    }

    let mut state = lock_state();
    if let Some(index) = state
        .quickapps
        .iter()
        .position(|entry| entry.declaration.package == package)
    {
        push_undo(&mut state);
        state.quickapps.remove(index);
        // The destination may also back another app or an explicit firmware rule.
        // Canonical QuickApp rules were normalized to declarations during import.
        state.status = format!("已移除快应用 {package} 的图标与声明。");
        state.error = None;
    }
    drop(state);
    render_current();
}

#[derive(Clone, Copy)]
enum IconPick {
    Png,
    Binary,
    Template,
}

fn icon_destination<'a>(state: &'a UiState, package: Option<&str>) -> &'a str {
    package
        .and_then(|package| {
            state
                .quickapps
                .iter()
                .find(|entry| entry.declaration.package == package)
                .map(|entry| entry.declaration.destination.as_str())
        })
        .unwrap_or(&state.canopus_destination)
}

fn validate_icon_input(
    state: &UiState,
    package: Option<&str>,
    mode: IconPick,
    size: usize,
) -> Result<(), String> {
    // PNG output size depends on the layout; input still has an independent single-file cap.
    validate_icon_budget(size, 0, 0, matches!(mode, IconPick::Template))?;
    if !matches!(mode, IconPick::Png) {
        validate_icon_update(state, package, mode, size)?;
    }
    Ok(())
}

fn validate_icon_update(
    state: &UiState,
    package: Option<&str>,
    mode: IconPick,
    size: usize,
) -> Result<(), String> {
    if matches!(mode, IconPick::Template) {
        let old_size = package
            .and_then(|package| {
                state
                    .quickapps
                    .iter()
                    .find(|entry| entry.declaration.package == package)
            })
            .and_then(|entry| entry.template.as_ref())
            .map_or(0, |bytes| bytes.len());
        validate_icon_budget(size, template_bytes(state), old_size, true)
    } else {
        let old_size = replacement_sizes_by_destination(state)
            .get(icon_destination(state, package))
            .copied()
            .unwrap_or(0);
        validate_icon_budget(size, replacement_bytes(state), old_size, false)
    }
}

fn set_shared_icon_asset(
    state: &mut UiState,
    destination: &str,
    bytes: Vec<u8>,
    create_canopus: bool,
) {
    let asset = IconAsset::new(bytes);
    for entry in &mut state.quickapps {
        if entry.declaration.destination == destination {
            entry.asset = Some(asset.clone());
        }
    }
    if state.canopus_destination == destination && (create_canopus || state.canopus.is_some()) {
        state.canopus = Some(asset.clone());
    }
    if let Some(firmware_bytes) = state.replacements.get_mut(destination) {
        *firmware_bytes = asset.bytes.as_ref().clone();
        state.thumbnail_cache.remove(destination);
    }
}

fn mapped_resource_destination(state: &UiState, path: &str) -> Option<String> {
    let source = resource_source(path);
    // Match the device lookup without reordering imported rules. Exact files
    // override directories, and nested directories override their parents.
    let (prefix, mapping) = state
        .mappings
        .iter()
        .map(|rule| (mapping_source(&rule.source), rule))
        .filter(|(prefix, _)| {
            source == *prefix || (prefix.ends_with('/') && source.starts_with(*prefix))
        })
        .max_by_key(|(prefix, _)| prefix.len())?;
    Some(format!(
        "{}{}",
        mapping.destination,
        &source[prefix.len()..]
    ))
}

fn resource_destination(state: &UiState, path: &str) -> String {
    mapped_resource_destination(state, path).unwrap_or_else(|| path.into())
}

fn resource_replacement<'a>(state: &'a UiState, path: &str) -> Option<&'a [u8]> {
    // An unmapped archive asset is not implicitly a firmware replacement.
    destination_bytes(state, &mapped_resource_destination(state, path)?)
}

fn set_resource_replacement(state: &mut UiState, path: &str, bytes: Vec<u8>) {
    push_undo(state);
    let destination = mapped_resource_destination(state, path).unwrap_or_else(|| {
        state.mappings.push(Mapping {
            source: resource_source(path),
            destination: path.into(),
        });
        path.into()
    });
    state.thumbnail_cache.remove(path);
    set_shared_icon_asset(state, &destination, bytes.clone(), false);
    state.replacements.insert(destination.clone(), bytes);
    if !state.imported_paths.contains(&destination) {
        state.authored_paths.insert(destination);
    }
}

async fn begin_icon_pick(package: Option<&str>, mode: IconPick) {
    let (template, allow_quantize, resize_filter) = {
        let mut state = lock_state();
        if state.busy() {
            return;
        }
        let template = if let Some(package) = package {
            let Some(entry) = state
                .quickapps
                .iter()
                .find(|entry| entry.declaration.package == package)
            else {
                return;
            };
            if matches!(mode, IconPick::Png) {
                entry.template.clone()
            } else {
                None
            }
        } else {
            None
        };
        state.begin_busy(BusyKind::Background);
        state.error = None;
        state.status = match mode {
            IconPick::Png => "等待选择图标 PNG…",
            IconPick::Binary => "等待选择 LVGL 图标 BIN…",
            IconPick::Template => "等待选择原始 LVGL BIN 模板（仅用于转换，不导出）…",
        }
        .into();
        (template, state.allow_quantize, state.resize_filter)
    };
    render_current();
    let picked = psys_host::dialog::pick_file(
        psys_host::dialog::PickConfig {
            read: true,
            copy_to: None,
        },
        psys_host::dialog::FilterConfig {
            multiple: false,
            extensions: vec![
                if matches!(mode, IconPick::Png) {
                    "png"
                } else {
                    "bin"
                }
                .into(),
            ],
            default_directory: String::new(),
            default_file_name: String::new(),
        },
    )
    .await;
    let result = match picked {
        Ok(picked) if picked.data.is_empty() => Ok(None),
        Ok(picked) => {
            // The host already owns the selected bytes; bound them before decode/encode
            // can allocate or clone even when a tiny valid header has huge trailing data.
            let preflight = validate_icon_input(&lock_state(), package, mode, picked.data.len());
            preflight
                .and_then(|()| {
                    if matches!(mode, IconPick::Template) {
                        app_icons::inspect_bin(&picked.data)?;
                        Ok(picked.data)
                    } else {
                        app_icons::encode_with_filter(
                            &picked.data,
                            template.as_ref().map(|bytes| bytes.as_slice()),
                            package.is_none(),
                            matches!(mode, IconPick::Binary),
                            allow_quantize,
                            resize_filter,
                        )
                    }
                })
                .map(Some)
        }
        Err(error) => Err(format!("选择图标失败：{error}")),
    };
    let mut state = lock_state();
    state.clear_busy();
    match result {
        Ok(Some(bytes)) => {
            if let Err(error) = validate_icon_update(&state, package, mode, bytes.len()) {
                state.status = "图标未更改。".into();
                state.error = Some(error);
            } else {
                let size = bytes.len();
                push_undo(&mut state);
                if matches!(mode, IconPick::Template) {
                    if let Some(entry) = state
                        .quickapps
                        .iter_mut()
                        .find(|entry| Some(entry.declaration.package.as_str()) == package)
                    {
                        entry.template = Some(Arc::new(bytes));
                    }
                } else {
                    let destination = icon_destination(&state, package).to_string();
                    set_shared_icon_asset(&mut state, &destination, bytes, package.is_none());
                }
                state.status = if matches!(mode, IconPick::Template) {
                    format!("已加载模板（{}）。", format_bytes(size))
                } else {
                    format!("已修改图标（{}）。", format_bytes(size))
                };
                state.error = None;
            }
        }
        Ok(None) => state.status = "未选择图标文件；现有编辑保持不变。".into(),
        Err(error) => {
            state.status = "图标未更改。".into();
            state.error = Some(error);
        }
    }
    drop(state);
    render_current();
}

async fn begin_png_pick() {
    let (path, template, allow_quantize, resize_filter) = {
        let mut state = lock_state();
        if state.busy() {
            return;
        }
        let Some(path) = state.selected_path.clone() else {
            state.error = Some("请先从文件树选择一个图片资源。".into());
            drop(state);
            render_current();
            return;
        };
        let template = match state
            .firmware
            .as_ref()
            .map(|firmware| firmware.file_bytes(&path))
        {
            Some(Ok(Some(template))) => template,
            Some(Ok(None)) | None => {
                state.error = Some("无法读取原始图片模板。".into());
                drop(state);
                render_current();
                return;
            }
            Some(Err(error)) => {
                state.error = Some(format!("无法读取原始图片模板：{error}"));
                drop(state);
                render_current();
                return;
            }
        };
        if lvgl::inspect_image(template.as_slice()).is_none() {
            state.error = Some("此文件不是受支持的图片资源。".into());
            drop(state);
            render_current();
            return;
        }
        state.begin_busy(BusyKind::Background);
        state.status = "等待选择 PNG 图片…".into();
        state.error = None;
        (path, template, state.allow_quantize, state.resize_filter)
    };
    render_current();

    let picked = match psys_host::dialog::pick_file(
        psys_host::dialog::PickConfig {
            read: true,
            copy_to: None,
        },
        psys_host::dialog::FilterConfig {
            multiple: false,
            extensions: vec!["png".into()],
            default_directory: String::new(),
            default_file_name: String::new(),
        },
    )
    .await
    {
        Ok(picked) => picked,
        Err(error) => {
            {
                let mut state = lock_state();
                state.clear_busy();
                state.status = "PNG 选择未完成。".into();
                state.error = Some(format!("选择 PNG 失败：{error}；原资源未更改。"));
            }
            render_current();
            return;
        }
    };

    if !picked.data.is_empty() {
        let format_name = lvgl::inspect_image(template.as_slice())
            .map(|info| info.format.display_name())
            .unwrap_or("目标格式");
        let result = validate_icon_budget(picked.data.len(), 0, 0, false)
            .and_then(|()| {
                runtime::encode(
                    &picked.data,
                    Some(template.as_slice()),
                    false,
                    allow_quantize,
                    resize_filter,
                )
            })
            .and_then(|encoded| {
                let state = lock_state();
                let destination = resource_destination(&state, &path);
                let old_size = destination_bytes(&state, &destination).map_or(0, <[u8]>::len);
                validate_icon_budget(
                    encoded.bytes.len(),
                    replacement_bytes(&state),
                    old_size,
                    false,
                )?;
                Ok(encoded)
            });
        match result {
            Ok(encoded) => {
                let size = encoded.bytes.len();
                let quantize_status = if encoded.lossy_quantization {
                    "；已进行有损量化"
                } else {
                    ""
                };
                let (preview_uri, preview_error) = preview_from_bytes(&encoded.bytes);
                let mut state = lock_state();
                set_resource_replacement(&mut state, &path, encoded.bytes);
                state.selected_path = Some(path.clone());
                state.preview_uri = preview_uri;
                state.clear_busy();
                state.status = format!(
                    "已将 PNG 转换为 {format_name}（{}{quantize_status}）。",
                    format_bytes(size)
                );
                state.error = preview_error;
            }
            Err(error) => {
                let mut state = lock_state();
                state.clear_busy();
                state.status = "PNG 转换未完成，原资源未更改。".into();
                state.error = Some(format!("PNG 转换失败：{error}"));
            }
        }
    } else {
        let mut state = lock_state();
        state.clear_busy();
        state.status = "没有读取到 PNG 文件；原资源未更改。".into();
    }
    render_current();
}

async fn begin_binary_pick() {
    let path = {
        let mut state = lock_state();
        if state.busy() {
            return;
        }
        let Some(path) = state.selected_path.clone() else {
            state.error = Some("请先从文件树选择要替换的资源。".into());
            drop(state);
            render_current();
            return;
        };
        state.begin_busy(BusyKind::Background);
        state.status = "等待选择替换文件…".into();
        state.error = None;
        path
    };
    render_current();

    let picked = match psys_host::dialog::pick_file(
        psys_host::dialog::PickConfig {
            read: true,
            copy_to: None,
        },
        psys_host::dialog::FilterConfig {
            multiple: false,
            extensions: Vec::new(),
            default_directory: String::new(),
            default_file_name: String::new(),
        },
    )
    .await
    {
        Ok(picked) => picked,
        Err(error) => {
            {
                let mut state = lock_state();
                state.clear_busy();
                state.status = "文件替换未完成。".into();
                state.error = Some(format!("打开文件选择器失败：{error}"));
            }
            render_current();
            return;
        }
    };

    if !picked.name.is_empty() {
        let mut state = lock_state();
        let picked_size = picked.data.len();
        let new_total = replacement_bytes(&state)
            .saturating_sub(
                destination_bytes(&state, &resource_destination(&state, &path))
                    .map_or(0, <[u8]>::len),
            )
            .saturating_add(picked_size);
        if new_total > 64 * 1024 * 1024 {
            state.clear_busy();
            state.status = "替换文件没有应用。".into();
            state.error = Some("替换资源总大小不能超过 CRPack v1 的 64 MiB 上限。".into());
        } else {
            let (preview_uri, preview_error) = preview_from_bytes(&picked.data);
            set_resource_replacement(&mut state, &path, picked.data);
            state.selected_path = Some(path);
            state.preview_uri = preview_uri;
            state.clear_busy();
            state.status = format!(
                "已修改为 {}（{}；当前资源总量 {}）。",
                picked.name,
                format_bytes(picked_size),
                format_bytes(new_total)
            );
            state.error = preview_error;
        }
    } else {
        let mut state = lock_state();
        state.clear_busy();
        state.status = "没有读取到替换文件；原资源未更改。".into();
    }
    render_current();
}

fn restore_selected() {
    {
        let mut state = lock_state();
        let Some(path) = state.selected_path.clone() else {
            return;
        };
        let source = resource_source(&path);
        let destination = resource_destination(&state, &path);
        if !state.authored_paths.contains(&destination)
            || !state.mappings.iter().any(|rule| rule.source == source)
        {
            state.error =
                Some("导入或目录规则请在自定义规则中编辑/删除；现有文件保持不变。".into());
            drop(state);
            render_current();
            return;
        }
        let affected = state.authored_paths.clone();
        save_rule_undo(&mut state, &affected);
        state.mappings.retain(|rule| rule.source != source);
        remove_unreferenced_authored_assets(&mut state);
        state.thumbnail_cache.remove(&path);
        let original = state
            .firmware
            .as_ref()
            .filter(|firmware| {
                firmware
                    .file(&path)
                    .is_some_and(|file| file.image.is_some())
            })
            .map(|firmware| firmware.file_bytes(&path));
        match original {
            Some(Ok(Some(bytes))) => {
                let (preview_uri, preview_error) = preview_from_bytes(bytes.as_slice());
                state.preview_uri = preview_uri;
                state.error = preview_error;
            }
            Some(Err(error)) => {
                state.preview_uri = None;
                state.error = Some(format!("无法读取固件原始资源：{error}"));
            }
            _ => {
                state.preview_uri = None;
                state.error = None;
            }
        }
        state.status = "已撤销此文件规则；共享文件保留。可在自定义规则中撤销本次操作。".into();
    }
    render_current();
}

fn select_file(path: &str) {
    let (bytes, read_error) = {
        let mut state = lock_state();
        if state.busy() {
            return;
        }
        let Some((file_size, template_is_image)) = state
            .firmware
            .as_ref()
            .and_then(|firmware| firmware.file(path))
            .map(|file| (file.size, file.image.is_some()))
        else {
            return;
        };

        let mut read_error = None;
        let replacement = resource_replacement(&state, path);
        let bytes = if let Some(replacement) = replacement {
            lvgl::inspect_image(replacement).map(|_| Arc::new(replacement.to_vec()))
        } else if template_is_image {
            match state
                .firmware
                .as_ref()
                .map(|firmware| firmware.file_bytes(path))
            {
                Some(Ok(Some(bytes))) => Some(bytes),
                Some(Ok(None)) | None => None,
                Some(Err(error)) => {
                    read_error = Some(format!("无法读取固件原始资源：{error}"));
                    None
                }
            }
        } else {
            None
        };
        state.selected_path = Some(path.to_string());
        state.status = format!(
            "已选择 {} · {}",
            resource_source(path),
            format_bytes(file_size)
        );
        state.error = read_error.clone();
        (bytes, read_error)
    };
    let (preview_uri, preview_error) = bytes
        .as_deref()
        .map_or((None, None), |data| preview_from_bytes(data.as_slice()));
    {
        let mut state = lock_state();
        state.preview_uri = preview_uri;
        state.error = read_error.or(preview_error);
    }
    render_current();
}

async fn begin_export() {
    {
        let mut state = lock_state();
        if state.busy() {
            return;
        }
        if replacement_count(&state) == 0
            && !state.calendar.enabled
            && [
                BgSurface::Launcher,
                BgSurface::ControlCenter,
                BgSurface::Notifications,
                BgSurface::Widgets,
            ]
            .iter()
            .all(|surface| matches!(state.backgrounds.get(*surface), BgModeDraft::System))
        {
            state.error = Some("请先替换至少一个资源或第三方应用图标。".into());
            drop(state);
            render_current();
            return;
        }
        state.begin_busy(BusyKind::Background);
        state.status = "正在生成并校验 CRPack…".into();
        state.error = None;
    }
    render_current();

    let package = {
        let state = lock_state();
        build_project_pack(&state)
    };

    let package = match package {
        Ok(package) => package,
        Err(error) => {
            {
                let mut state = lock_state();
                state.clear_busy();
                state.status = "CRPack 未导出；请修正信息后重试。".into();
                state.error = Some(format!("导出校验失败：{error}"));
            }
            render_current();
            return;
        }
    };

    let (theme_id, pack_name) = {
        let state = lock_state();
        (state.theme_id.clone(), state.pack_name.clone())
    };
    let file_name = format!("{}.crpack", safe_file_stem(&theme_id));
    let session = psys_host::dialog::save_file_start(psys_host::dialog::FilterConfig {
        multiple: false,
        extensions: vec!["crpack".into()],
        default_directory: String::new(),
        default_file_name: file_name,
    })
    .await;

    let session = match session {
        Ok(session) => session,
        Err(error) => {
            let mut state = lock_state();
            state.clear_busy();
            state.status = "无法打开保存对话框。".into();
            state.error = Some(format!("保存文件失败：{error}"));
            drop(state);
            render_current();
            return;
        }
    };

    let mut write_error = false;
    for chunk in package.chunks(SAVE_CHUNK_BYTES) {
        if psys_host::dialog::save_file_write_chunk(session.session_id, chunk.to_vec())
            .await
            .is_err()
        {
            write_error = true;
            break;
        }
    }

    if write_error {
        psys_host::dialog::save_file_abort(session.session_id).await;
        let mut state = lock_state();
        state.clear_busy();
        state.status = "CRPack 写入失败。".into();
        state.error = Some("未能完整写入导出文件；请检查目标位置并重试。".into());
        drop(state);
        render_current();
        return;
    }

    if psys_host::dialog::save_file_finish(session.session_id)
        .await
        .is_err()
    {
        psys_host::dialog::save_file_abort(session.session_id).await;
        let mut state = lock_state();
        state.clear_busy();
        state.status = "CRPack 写入失败。".into();
        state.error = Some("未能完成导出文件。".into());
        drop(state);
        render_current();
        return;
    }

    {
        let mut state = lock_state();
        state.clear_busy();
        state.status = format!("已导出「{pack_name}」· {}。", format_bytes(package.len()));
        state.error = None;
    }
    render_current();
}

async fn begin_resource_extract(as_png: bool) {
    let path = {
        let mut state = lock_state();
        if state.busy() {
            return;
        }
        let Some(path) = state.selected_path.clone() else {
            state.error = Some("请先从文件树选择要提取的资源。".into());
            drop(state);
            render_current();
            return;
        };
        state.begin_busy(BusyKind::Background);
        state.error = None;
        state.status = if as_png {
            "正在将当前资源转换为 PNG…".into()
        } else {
            "正在准备提取当前资源…".into()
        };
        path
    };
    render_current();

    let bytes = {
        let state = lock_state();
        resource_bytes(&state, &path)
    };
    let bytes = match bytes {
        Ok(bytes) => bytes,
        Err(error) => {
            let mut state = lock_state();
            state.clear_busy();
            state.status = "资源提取未完成。".into();
            state.error = Some(format!("无法读取资源：{error}"));
            drop(state);
            render_current();
            return;
        }
    };
    if as_png && lvgl::inspect_image(bytes.as_slice()).is_none() {
        let mut state = lock_state();
        state.clear_busy();
        state.status = "资源提取未完成。".into();
        state.error = Some("此资源不是受支持的图片，无法转换为 PNG。".into());
        drop(state);
        render_current();
        return;
    }

    let resource_name = resource_file_name(&path);
    let file_name = if as_png {
        png_file_name(&resource_name)
    } else {
        resource_name
    };
    let extension = if as_png {
        Some("png".to_string())
    } else {
        file_extension(&file_name)
    };
    let result = if as_png {
        match lvgl::decode_image_png(bytes.as_slice()) {
            Ok((_, png)) => save_resource_file(&png, &file_name, extension.as_deref())
                .await
                .map(|()| png.len()),
            Err(error) => Err(format!("图片转 PNG 失败：{error}")),
        }
    } else {
        save_resource_file(bytes.as_slice(), &file_name, extension.as_deref())
            .await
            .map(|()| bytes.len())
    };

    let mut state = lock_state();
    state.clear_busy();
    match result {
        Ok(size) => {
            state.status = format!("已提取当前资源「{}」· {}。", file_name, format_bytes(size));
            state.error = None;
        }
        Err(error) => {
            state.status = "资源提取未完成。".into();
            state.error = Some(error);
        }
    }
    drop(state);
    render_current();
}

fn resource_bytes(state: &UiState, path: &str) -> Result<Arc<Vec<u8>>, String> {
    if let Some(bytes) = resource_replacement(state, path) {
        return Ok(Arc::new(bytes.to_vec()));
    }
    state
        .firmware
        .as_ref()
        .ok_or_else(|| "尚未加载固件。".to_string())?
        .file_bytes(path)?
        .ok_or_else(|| "所选资源已不存在。".to_string())
}

async fn save_resource_file(
    bytes: &[u8],
    file_name: &str,
    extension: Option<&str>,
) -> Result<(), String> {
    let session = psys_host::dialog::save_file_start(psys_host::dialog::FilterConfig {
        multiple: false,
        extensions: extension.map_or_else(Vec::new, |value| vec![value.to_string()]),
        default_directory: String::new(),
        default_file_name: file_name.to_string(),
    })
    .await
    .map_err(|error| format!("无法打开保存对话框：{error}"))?;

    for chunk in bytes.chunks(SAVE_CHUNK_BYTES) {
        if let Err(error) =
            psys_host::dialog::save_file_write_chunk(session.session_id, chunk.to_vec()).await
        {
            psys_host::dialog::save_file_abort(session.session_id).await;
            return Err(format!("未能完整写入提取文件：{error}"));
        }
    }

    if let Err(error) = psys_host::dialog::save_file_finish(session.session_id).await {
        psys_host::dialog::save_file_abort(session.session_id).await;
        return Err(format!("未能完成提取文件：{error}"));
    }
    Ok(())
}

fn resource_file_name(path: &str) -> String {
    path.rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or("resource.bin")
        .to_string()
}

fn file_extension(file_name: &str) -> Option<String> {
    file_name
        .rsplit_once('.')
        .filter(|(stem, extension)| !stem.is_empty() && !extension.is_empty())
        .map(|(_, extension)| extension.to_ascii_lowercase())
}

fn resource_stem(file_name: &str) -> &str {
    file_name
        .rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map_or(file_name, |(stem, _)| stem)
}

fn png_file_name(file_name: &str) -> String {
    format!("{}.png", resource_stem(file_name))
}

fn thumbnail_from_bytes(bytes: &[u8]) -> Option<String> {
    let (_, png) = lvgl::decode_i8_thumbnail_png(bytes, FILE_THUMBNAIL_SIZE).ok()?;
    Some(thumbnail_uri_from_png(png))
}

fn thumbnail_uri_from_png(png: Vec<u8>) -> String {
    format!("data:image/png;base64,{}", STANDARD.encode(png))
}

fn preview_from_bytes(bytes: &[u8]) -> (Option<String>, Option<String>) {
    match lvgl::decode_i8_png(bytes) {
        Ok((_, png)) => (
            Some(format!("data:image/png;base64,{}", STANDARD.encode(png))),
            None,
        ),
        Err(_) => (None, None),
    }
}

fn infer_target(file_name: &str) -> String {
    let name = file_name.to_ascii_lowercase();
    if name.contains("n67cn_v3.1.190_") {
        "xiaomi-band-9-pro-3.1.190".into()
    } else if name.contains("4.100.155") {
        "xiaomi-band-11-4.100.155".into()
    } else if name.contains("4.100.139") {
        "xiaomi-band-11-4.100.139".into()
    } else {
        String::new()
    }
}

fn safe_file_stem(value: &str) -> String {
    let value = value
        .bytes()
        .filter(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-' || *byte == b'_'
        })
        .map(char::from)
        .collect::<String>();
    if value.is_empty() {
        "corona".into()
    } else {
        value
    }
}

fn payload_field(payload: &str, field: &str) -> Option<String> {
    serde_json::from_str::<Value>(payload)
        .ok()?
        .get(field)?
        .as_str()
        .map(str::to_string)
        .or_else(|| {
            serde_json::from_str::<Value>(payload)
                .ok()?
                .get(field)?
                .as_bool()
                .map(|value| value.to_string())
        })
}

fn format_bytes(bytes: usize) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut amount = bytes as f64;
    let mut unit = 0;
    while amount >= 1024.0 && unit < UNITS.len() - 1 {
        amount /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{amount:.1} {}", UNITS[unit])
    }
}

fn lock_state() -> std::sync::MutexGuard<'static, UiState> {
    ui_state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn render_current() {
    let (root_id, tree) = {
        let mut state = lock_state();
        let Some(root_id) = state.root_element_id.clone() else {
            return;
        };
        (root_id, build_main_ui(snapshot(&mut state)))
    };
    psys_host::ui::render(&root_id, tree);
}

pub async fn render_main_ui(element_id: &str) {
    refresh_host_env().await;
    let tree = {
        let mut state = lock_state();
        state.root_element_id = Some(element_id.to_string());
        build_main_ui(snapshot(&mut state))
    };
    psys_host::ui::render(element_id, tree);
}

fn build_main_ui(state: UiSnapshot) -> ui::Element {
    let mut root = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Column)
        .width_full()
        .padding(12)
        .gap(12);

    let feature_edits = state.calendar.enabled
        || [
            BgSurface::Launcher,
            BgSurface::ControlCenter,
            BgSurface::Notifications,
            BgSurface::Widgets,
        ]
        .iter()
        .any(|surface| !matches!(state.backgrounds.get(*surface), BgModeDraft::System));
    // Header: identity on the left, actions on the right. The title is a real
    // heading, not one equal-width cell of a grid shared with the buttons.
    let heading = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Column)
        .flex_grow(1.0)
        .gap(2)
        .child(heading("资源包工作台", 18, "1"))
        .child(
            span(
                &format!(
                    "{} · {} 个固件文件 · {} 项替换（图标 {}）",
                    if state.firmware_name.is_empty() {
                        "未加载固件".into()
                    } else {
                        format_firmware_name(&state.firmware_name)
                    },
                    state.file_count,
                    state.replacement_count,
                    state.icon_replacement_count
                ),
                12,
            )
            .text_color("gray"),
        );

    let actions = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Row)
        .align_center()
        .gap(8)
        .child(
            button("撤销", "project.undo", "ghost", "gray")
                .disabled_if(state.busy || !state.can_undo),
        )
        .child(
            button("重做", "project.redo", "ghost", "gray")
                .disabled_if(state.busy || !state.can_redo),
        )
        .child(
            button(
                if state.firmware_name.is_empty() {
                    "选择固件"
                } else {
                    "更换固件"
                },
                "firmware.upload",
                "soft",
                "gray",
            )
            .disabled_if(state.busy),
        )
        .child(button("导入 .crpack", "pack.import", "soft", "gray").disabled_if(state.busy))
        .child(
            button("导出 .crpack", "pack.export", "solid", "accent")
                .disabled_if(state.busy || (state.replacement_count == 0 && !feature_edits)),
        );

    root = root.child(
        ui::Element::new(ui::ElementType::Div, None)
            .flex()
            .flex_direction(ui::FlexDirection::Row)
            .width_full()
            .align_center()
            .justify_start()
            .gap(12)
            .child(heading)
            .child(actions),
    );
    // Tab semantics ride on ARIA: the host has no dedicated tab element, and a
    // row of buttons tells assistive tech nothing about mutual exclusivity.
    let mut navigation = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Row)
        .gap(8)
        .prop("role", "tablist");
    for tab in [
        WorkbenchTab::Resources,
        WorkbenchTab::Backgrounds,
        WorkbenchTab::Calendar,
        WorkbenchTab::Metadata,
    ] {
        let selected = tab == state.workbench_tab;
        navigation = navigation.child(
            button(
                tab.name(),
                &format!("tab:{}", tab.key()),
                if selected { "solid" } else { "soft" },
                if selected { "accent" } else { "gray" },
            )
            .prop("role", "tab")
            .prop("aria-selected", if selected { "true" } else { "false" })
            .disabled_if(state.busy_blocks_navigation),
        );
    }
    // Status sits directly under the controls that trigger it, not at the very
    // bottom of a long scrolling page.
    root = root.child(navigation).child(build_status(&state));
    match state.workbench_tab {
        WorkbenchTab::Resources => {
            // Single column: put the inspector directly after the browser so a
            // click in the list has its effect on screen. The disclosure buttons
            // and their panels follow, instead of splitting the pair apart.
            let narrow = current_env().width < 720 && current_env().width > 0;
            let mut resources = if narrow {
                root.child(
                    ui::Element::new(ui::ElementType::Div, None)
                        .flex()
                        .flex_direction(ui::FlexDirection::Column)
                        .width_full()
                        .gap(12)
                        .child(build_browser(&state))
                        .child(build_inspector(&state)),
                )
            } else {
                root.child(
                    ui::Element::new(ui::ElementType::Grid, None)
                        .grid_template_columns("repeat(auto-fit, minmax(min(100%, 340px), 1fr))")
                        .gap(12)
                        .child(build_browser(&state))
                        .child(build_inspector(&state)),
                )
            };
            resources = resources.child(
                button(
                    if state.custom_expanded {
                        "收起自定义规则"
                    } else {
                        "展开自定义规则"
                    },
                    "resources.custom.toggle",
                    "soft",
                    "gray",
                )
                .prop(
                    "aria-expanded",
                    if state.custom_expanded {
                        "true"
                    } else {
                        "false"
                    },
                ),
            );
            if state.custom_expanded {
                resources = resources.child(build_custom_rules(&state));
            }
            resources = resources.child(
                button(
                    if state.apps_expanded {
                        "收起应用图标"
                    } else {
                        "展开应用图标"
                    },
                    "resources.apps.toggle",
                    "soft",
                    "gray",
                )
                .prop(
                    "aria-expanded",
                    if state.apps_expanded { "true" } else { "false" },
                ),
            );
            if state.apps_expanded {
                resources = resources.child(build_app_icons(&state));
            }
            resources
        }
        WorkbenchTab::Backgrounds => root.child(build_system_backgrounds(&state)),
        WorkbenchTab::Calendar => root.child(build_calendar_studio(&state)),
        WorkbenchTab::Metadata => root.child(build_metadata(&state)),
    }
}

fn build_system_backgrounds(state: &UiSnapshot) -> ui::Element {
    let mut grid = ui::Element::new(ui::ElementType::Grid, None)
        .grid_template_columns("repeat(auto-fit, minmax(min(100%, 280px), 1fr))")
        .gap(12);
    for surface in [
        BgSurface::Launcher,
        BgSurface::ControlCenter,
        BgSurface::Notifications,
        BgSurface::Widgets,
    ] {
        grid = grid.child(build_background_card(state, surface));
    }
    grid
}

fn build_background_card(state: &UiSnapshot, current_surface: BgSurface) -> ui::Element {
    let current_mode = state.backgrounds.get(current_surface);

    let mode_selector = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Row)
        .gap(8)
        .align_center()
        .child(
            button(
                "原生",
                &format!("bg.set:{}:system", current_surface.key()),
                if matches!(current_mode, BgModeDraft::System) {
                    "solid"
                } else {
                    "soft"
                },
                if matches!(current_mode, BgModeDraft::System) {
                    "accent"
                } else {
                    "gray"
                },
            )
            .disabled_if(state.busy),
        )
        .child(
            button(
                "模糊",
                &format!("bg.set:{}:blur", current_surface.key()),
                if matches!(current_mode, BgModeDraft::Blur) {
                    "solid"
                } else {
                    "soft"
                },
                if matches!(current_mode, BgModeDraft::Blur) {
                    "accent"
                } else {
                    "gray"
                },
            )
            .disabled_if(state.busy),
        )
        .child(
            button(
                "壁纸",
                &format!("bg.set:{}:image", current_surface.key()),
                if matches!(current_mode, BgModeDraft::Image { .. }) {
                    "solid"
                } else {
                    "soft"
                },
                if matches!(current_mode, BgModeDraft::Image { .. }) {
                    "accent"
                } else {
                    "gray"
                },
            )
            .disabled_if(state.busy),
        );

    let mut details = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Column)
        .gap(8)
        .width_full();

    match current_mode {
        BgModeDraft::System => {
            details = details.child(text("当前使用系统原生黑色/默认底色，无需额外资源。", 13));
        }
        BgModeDraft::Blur => {
            details = details.child(text(
                "使用 Hook 模块提供的背景模糊；实际效果需在设备上验证。",
                13,
            ));
        }
        BgModeDraft::Image {
            image_path,
            bytes,
            preview_uri,
        } => {
            details = details.child(text(
                &format!("包内壁纸路径：{image_path}（建议图片分辨率为 336×480）"),
                13,
            ));
            let mut actions = ui::Element::new(ui::ElementType::Div, None).flex().gap(8);
            actions = actions.child(
                button(
                    "选择 PNG / BIN 壁纸",
                    &format!("bg.pick:{}", current_surface.key()),
                    "solid",
                    "accent",
                )
                .disabled_if(state.busy),
            );
            if bytes.is_some() {
                actions = actions.child(
                    button(
                        "清除壁纸",
                        &format!("bg.clear:{}", current_surface.key()),
                        "ghost",
                        "gray",
                    )
                    .disabled_if(state.busy),
                );
            }
            details = details.child(actions);
            if let Some(uri) = preview_uri {
                let img = ui::Element::new(ui::ElementType::Image, Some(uri))
                    .prop("alt", "壁纸预览")
                    .prop("width", "168")
                    .prop("height", "240")
                    .radius(12);
                details = details.child(img);
            } else if let Some(b) = bytes {
                details = details.child(badge(
                    &format!("已载入壁纸文件 · {}", format_bytes(b.len())),
                    "accent",
                ));
            }
        }
    }

    ui::Element::new(ui::ElementType::Card, None)
        .prop("variant", "surface")
        .prop("size", "2")
        .radius(24)
        .padding(14)
        .flex()
        .flex_direction(ui::FlexDirection::Column)
        .width_full()
        .gap(10)
        .child(heading(current_surface.name(), 15, "3"))
        .child(mode_selector)
        .child(details)
}

fn valid_calendar_size(size: u32) -> bool {
    size == 0 || (8..=72).contains(&size)
}

fn calendar_preview_anchor(
    side: u32,
    x: i32,
    y: i32,
    align: crpack::CalendarAlign,
) -> (u32, u32, String) {
    let (left, top, shift) = match align {
        crpack::CalendarAlign::TopLeft => (0, 0, "translate(0%, 0%)"),
        crpack::CalendarAlign::TopMid => (side / 2, 0, "translate(-50%, 0%)"),
        crpack::CalendarAlign::TopRight => (side, 0, "translate(-100%, 0%)"),
        crpack::CalendarAlign::Center => (side / 2, side / 2, "translate(-50%, -50%)"),
    };
    // Host offsets are unsigned; signed device offsets use the supported transform API.
    (left, top, format!("{shift} translate({x}px, {y}px)"))
}

fn build_calendar_studio(state: &UiSnapshot) -> ui::Element {
    let cal = &state.calendar;
    let side = u32::from(state.calendar_bg_size);
    let enabled = cal.enabled;

    let header = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .align_center()
        .gap(8)
        .child(heading("动态日历图标工坊", 15, "2").flex_grow(1.0))
        .child(
            button(
                if enabled {
                    "关闭自定义日历"
                } else {
                    "启用自定义日历"
                },
                "calendar.toggle",
                if enabled { "soft" } else { "solid" },
                if enabled { "gray" } else { "accent" },
            )
            .disabled_if(state.busy),
        )
        .child(
            button("重置默认排版", "calendar.reset", "ghost", "gray")
                .disabled_if(state.busy || !enabled),
        );

    let mut card = ui::Element::new(ui::ElementType::Card, None)
        .prop("variant", "surface")
        .prop("size", "2")
        .radius(24)
        .padding(14)
        .flex()
        .flex_direction(ui::FlexDirection::Column)
        .width_full()
        .gap(10)
        .child(header)
        .child(text(
            &format!("{side}×{side} 布局预览，实际字体以设备为准。"),
            13,
        ));

    if !enabled {
        card = card.child(text(
            "未启用自定义日历：手环将遵循系统默认日历排版与原生图标。",
            13,
        ));
        return card;
    }

    let tabs = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Row)
        .gap(6)
        .child(
            button(
                "日期 (Day)",
                "calendar.tab:day",
                if cal.active_tab == CalendarActiveTab::Day {
                    "solid"
                } else {
                    "soft"
                },
                if cal.active_tab == CalendarActiveTab::Day {
                    "accent"
                } else {
                    "gray"
                },
            )
            .disabled_if(state.busy),
        )
        .child(
            button(
                "月份 (Month)",
                "calendar.tab:month",
                if cal.active_tab == CalendarActiveTab::Month {
                    "solid"
                } else {
                    "soft"
                },
                if cal.active_tab == CalendarActiveTab::Month {
                    "accent"
                } else {
                    "gray"
                },
            )
            .disabled_if(state.busy),
        )
        .child(
            button(
                "星期 (Weekday)",
                "calendar.tab:weekday",
                if cal.active_tab == CalendarActiveTab::Weekday {
                    "solid"
                } else {
                    "soft"
                },
                if cal.active_tab == CalendarActiveTab::Weekday {
                    "accent"
                } else {
                    "gray"
                },
            )
            .disabled_if(state.busy),
        );

    let cur_item = cal.current_item();
    let cur_type_str = match cur_item {
        CalendarItemDraft::None => "none",
        CalendarItemDraft::Text { .. } => "text",
        CalendarItemDraft::Image { .. } => "image",
    };

    let type_selector = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .gap(6)
        .child(
            button(
                "不显示 (None)",
                "calendar.type:none",
                if cur_type_str == "none" {
                    "solid"
                } else {
                    "soft"
                },
                if cur_type_str == "none" {
                    "accent"
                } else {
                    "gray"
                },
            )
            .disabled_if(state.busy),
        )
        .child(
            button(
                "文字排版 (Text)",
                "calendar.type:text",
                if cur_type_str == "text" {
                    "solid"
                } else {
                    "soft"
                },
                if cur_type_str == "text" {
                    "accent"
                } else {
                    "gray"
                },
            )
            .disabled_if(state.busy),
        )
        .child(
            button(
                "切图序列 (Image)",
                "calendar.type:image",
                if cur_type_str == "image" {
                    "solid"
                } else {
                    "soft"
                },
                if cur_type_str == "image" {
                    "accent"
                } else {
                    "gray"
                },
            )
            .disabled_if(state.busy),
        );

    let mut props_panel = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Column)
        .gap(8)
        .width_full();

    match cur_item {
        CalendarItemDraft::None => {
            props_panel = props_panel.child(text("此元素在日历图标中将被隐藏。", 13));
        }
        CalendarItemDraft::Text {
            x,
            y,
            align,
            size,
            color,
        } => {
            let align_str = match align {
                crpack::CalendarAlign::TopLeft => "top_left",
                crpack::CalendarAlign::TopMid => "top_mid",
                crpack::CalendarAlign::TopRight => "top_right",
                crpack::CalendarAlign::Center => "center",
            };
            let align_row = ui::Element::new(ui::ElementType::Div, None)
                .flex()
                .align_center()
                .gap(6)
                .child(text("对齐方式：", 12))
                .child(button(
                    "居中",
                    "calendar.align:center",
                    if align_str == "center" {
                        "solid"
                    } else {
                        "soft"
                    },
                    if align_str == "center" {
                        "accent"
                    } else {
                        "gray"
                    },
                ))
                .child(button(
                    "中上",
                    "calendar.align:top_mid",
                    if align_str == "top_mid" {
                        "solid"
                    } else {
                        "soft"
                    },
                    if align_str == "top_mid" {
                        "accent"
                    } else {
                        "gray"
                    },
                ))
                .child(button(
                    "左上",
                    "calendar.align:top_left",
                    if align_str == "top_left" {
                        "solid"
                    } else {
                        "soft"
                    },
                    if align_str == "top_left" {
                        "accent"
                    } else {
                        "gray"
                    },
                ))
                .child(button(
                    "右上",
                    "calendar.align:top_right",
                    if align_str == "top_right" {
                        "solid"
                    } else {
                        "soft"
                    },
                    if align_str == "top_right" {
                        "accent"
                    } else {
                        "gray"
                    },
                ));

            let x_row = ui::Element::new(ui::ElementType::Div, None)
                .flex()
                .align_center()
                .gap(6)
                .child(field("水平偏移 X", &x.to_string(), "calendar.x", "0"))
                .child(button("-5", "calendar.x:dec_5", "soft", "gray"))
                .child(button("-1", "calendar.x:dec_1", "soft", "gray"))
                .child(button("+1", "calendar.x:inc_1", "soft", "gray"))
                .child(button("+5", "calendar.x:inc_5", "soft", "gray"));

            let y_row = ui::Element::new(ui::ElementType::Div, None)
                .flex()
                .align_center()
                .gap(6)
                .child(field("垂直偏移 Y", &y.to_string(), "calendar.y", "0"))
                .child(button("-5", "calendar.y:dec_5", "soft", "gray"))
                .child(button("-1", "calendar.y:dec_1", "soft", "gray"))
                .child(button("+1", "calendar.y:inc_1", "soft", "gray"))
                .child(button("+5", "calendar.y:inc_5", "soft", "gray"));

            let size_row = ui::Element::new(ui::ElementType::Div, None)
                .flex()
                .align_center()
                .gap(6)
                .child(field(
                    "字号（0 或 8–72）",
                    &size.to_string(),
                    "calendar.size",
                    "0",
                ))
                .child(button("-2", "calendar.size:dec_2", "soft", "gray"))
                .child(button("+2", "calendar.size:inc_2", "soft", "gray"))
                .child(button("默认(0)", "calendar.size:reset", "ghost", "gray"));

            let color_field = field(
                "字体颜色 HEX (例如 #FFFFFF / #FFCC00)",
                color,
                "calendar.color",
                "#FFFFFF",
            );

            props_panel = props_panel
                .child(align_row)
                .child(x_row)
                .child(y_row)
                .child(size_row)
                .child(color_field);
        }
        CalendarItemDraft::Image { context, x, y, .. } => {
            props_panel = props_panel
                .child(field("水平偏移 X", &x.to_string(), "calendar.x", "0"))
                .child(field("垂直偏移 Y", &y.to_string(), "calendar.y", "0"))
                .child(
                    ui::Element::new(ui::ElementType::Div, None)
                        .flex()
                        .gap(6)
                        .child(button("X −1", "calendar.x:dec_1", "soft", "gray"))
                        .child(button("X +1", "calendar.x:inc_1", "soft", "gray"))
                        .child(button("Y −1", "calendar.y:dec_1", "soft", "gray"))
                        .child(button("Y +1", "calendar.y:inc_1", "soft", "gray")),
                )
                .child(
                    ui::Element::new(ui::ElementType::Div, None)
                        .flex()
                        .gap(6)
                        .child(button("居中", "calendar.align:center", "soft", "gray"))
                        .child(button("中上", "calendar.align:top_mid", "soft", "gray"))
                        .child(button("左上", "calendar.align:top_left", "soft", "gray"))
                        .child(button("右上", "calendar.align:top_right", "soft", "gray")),
                );
            let expected = match cal.active_tab {
                CalendarActiveTab::Month => 12,
                CalendarActiveTab::Day => 31,
                CalendarActiveTab::Weekday => 7,
            };
            let ready = context
                .iter()
                .filter(|path| state.replacement_sizes.contains_key(*path))
                .count();
            props_panel = props_panel
                .child(button("导入图片序列 ZIP", "calendar.pick.sequence", "solid", "accent").disabled_if(state.busy))
                .child(text("可逐帧选择 PNG / BIN；下方即导出顺序。ZIP 可选：01–31（日）、01–12（月）、01–07（周一–周日），同目录、统一 PNG 或 BIN。", 13))
                .child(text(
                    &format!("切图序列模式：需要提供恰好 {} 张切图", expected),
                    13,
                ))
                .child(badge(
                    &format!("当前素材：{}/{} 张已就绪", ready, expected),
                    "gray",
                ));
            let mut grid = ui::Element::new(ui::ElementType::Grid, None)
                .grid_template_columns("repeat(auto-fit, minmax(min(100%, 180px), 1fr))")
                .gap(8)
                .width_full();
            for index in 0..expected {
                let path = context.get(index).filter(|p| !p.is_empty());
                let mut slot = ui::Element::new(ui::ElementType::Div, None)
                    .flex()
                    .flex_direction(ui::FlexDirection::Column)
                    .gap(4)
                    .child(text(
                        &format!(
                            "{:02} · {}",
                            index + 1,
                            calendar_slot_label(cal.active_tab, index)
                        ),
                        13,
                    ));
                if let Some(uri) = path.and_then(|p| state.calendar_image_previews.get(p)) {
                    slot = slot.child(
                        ui::Element::new(ui::ElementType::Image, Some(uri))
                            .width(48)
                            .height(48)
                            .prop("alt", "帧预览"),
                    );
                }
                slot = slot
                    .child(text(
                        path.map(String::as_str).unwrap_or("空槽 · 未选择"),
                        12,
                    ))
                    .child(
                        button(
                            if path.is_some() {
                                "替换 PNG / BIN"
                            } else {
                                "选择 PNG / BIN"
                            },
                            &format!("calendar.pick.frame:{index}"),
                            "soft",
                            "gray",
                        )
                        .disabled_if(state.busy),
                    );
                grid = grid.child(slot);
            }
            props_panel = props_panel.child(
                ui::Element::new(ui::ElementType::ScrollArea, None)
                    .prop("type", "auto")
                    .prop("scrollbars", "vertical")
                    .height(list_height(0.75))
                    .width_full()
                    .child(grid),
            );
        }
    }

    let right_column = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Column)
        .gap(8)
        .width_full()
        .child(tabs)
        .child(type_selector)
        .child(props_panel);

    let weekday_name = match cal.test_weekday % 7 {
        0 => "周一",
        1 => "周二",
        2 => "周三",
        3 => "周四",
        4 => "周五",
        5 => "周六",
        _ => "周日",
    };

    let canvas_bg = if current_env().dark {
        "#161618"
    } else {
        "#E8E8ED"
    };
    let guide_color = if current_env().dark {
        "#777777"
    } else {
        "#A0A0A8"
    };
    let mut preview_box = ui::Element::new(ui::ElementType::Div, None)
        .width(side)
        .height(side)
        .relative()
        .bg(canvas_bg)
        .radius(12);

    if let Some(uri) = &state.calendar_bg_preview_uri {
        preview_box = preview_box.child(
            ui::Element::new(ui::ElementType::Image, Some(uri.as_str()))
                .prop("alt", "日历底图")
                .absolute()
                .top(0)
                .left(0)
                .width(side)
                .height(side)
                .radius(12),
        );
    }

    if cal.show_guides {
        preview_box = preview_box
            .child(
                ui::Element::new(ui::ElementType::Div, None)
                    .absolute()
                    .left(side / 2)
                    .top(0)
                    .width(1)
                    .height(side)
                    .bg(guide_color),
            )
            .child(
                ui::Element::new(ui::ElementType::Div, None)
                    .absolute()
                    .left(0)
                    .top(side / 2)
                    .width(side)
                    .height(1)
                    .bg(guide_color),
            );
    }
    for (item, label, native_size) in [
        (&cal.weekday, weekday_name.to_string(), 11),
        (&cal.day, cal.test_day.to_string(), 28),
        (&cal.month, format!("{}月", cal.test_month), 11),
    ] {
        if let CalendarItemDraft::Text {
            x,
            y,
            align,
            size,
            color,
        } = item
        {
            let (left, top, shift) = calendar_preview_anchor(side, *x, *y, *align);
            preview_box = preview_box.child(
                text(&label, if *size == 0 { native_size } else { *size })
                    .absolute()
                    .left(left)
                    .top(top)
                    .transform(&shift)
                    .text_color(if color.is_empty() { "#FFFFFF" } else { color }),
            );
        }
    }

    for (item, index) in [
        (&cal.day, cal.test_day.saturating_sub(1) as usize),
        (&cal.month, cal.test_month.saturating_sub(1) as usize),
        (&cal.weekday, (cal.test_weekday % 7) as usize),
    ] {
        if let CalendarItemDraft::Image {
            context,
            x,
            y,
            align,
        } = item
            && let Some(path) = context.get(index)
            && let Some(uri) = state.calendar_image_previews.get(path)
        {
            let (left, top, shift) = calendar_preview_anchor(side, *x, *y, *align);
            preview_box = preview_box.child(
                ui::Element::new(ui::ElementType::Image, Some(uri))
                    .prop("alt", path)
                    .absolute()
                    .left(left)
                    .top(top)
                    .transform(&shift),
            );
        }
    }

    let test_bar = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .align_center()
        .gap(6)
        .child(button("前一天", "calendar.test.prev_day", "soft", "gray"))
        .child(text(
            &format!("测试: {}日 {}", cal.test_day, weekday_name),
            12,
        ))
        .child(button("后一天", "calendar.test.next_day", "soft", "gray"));

    let left_column = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Column)
        .align_center()
        .gap(10)
        .child(preview_box)
        .child(
            button(
                if cal.show_guides {
                    "隐藏参考线"
                } else {
                    "显示参考线"
                },
                "calendar.guides.toggle",
                "soft",
                "gray",
            )
            .disabled_if(state.busy),
        )
        .child(
            button("经典居中", "calendar.preset:classic", "soft", "gray").disabled_if(state.busy),
        )
        .child(
            button("极简大日", "calendar.preset:minimal", "soft", "gray").disabled_if(state.busy),
        )
        .child(
            button("三行布局", "calendar.preset:three_rows", "soft", "gray")
                .disabled_if(state.busy),
        )
        .child(
            button(
                &format!("选择 {0}×{0} 底图", state.calendar_bg_size),
                "calendar.pick.bg",
                "soft",
                "gray",
            )
            .disabled_if(state.busy),
        )
        .child(button("移除底图规则", "calendar.clear.bg", "ghost", "gray").disabled_if(state.busy))
        .child(test_bar);

    let layout = ui::Element::new(ui::ElementType::Grid, None)
        .grid_template_columns("repeat(auto-fit, minmax(min(100%, 260px), 1fr))")
        .gap(12)
        .width_full()
        .child(left_column)
        .child(right_column);

    card.child(layout)
}

fn build_custom_rules(state: &UiSnapshot) -> ui::Element {
    let draft = &state.custom_draft;
    let editing = draft.editing.is_some();
    let mut content = ui::Element::new(ui::ElementType::Card, None)
        .prop("variant", "surface").prop("size", "2").radius(24).padding(14)
        .flex().flex_direction(ui::FlexDirection::Column).width_full().gap(10)
        .child(
            ui::Element::new(ui::ElementType::Div, None).flex().align_center().gap(8)
                .child(heading("自定义规则", 15, "2").flex_grow(1.0))
                .child(badge(&format!("{} 条规则", state.custom_rules.len()), "gray"))
                .child(button("撤销上次修改", "custom.undo", "ghost", "gray").disabled_if(state.busy || !state.can_undo_rule)),
        )
        .child(text("填写设备上的绝对文件路径，选择文件，再添加规则。无需固件；路径是否存在仅能在设备运行时验证。", 13))
        .child(field_with_error(
            "运行时来源路径",
            &draft.source,
            "custom.source",
            "/data/example/icon.bin",
            state.field_errors.get("custom.source").map(String::as_str),
        ))
        .child(
            ui::Element::new(ui::ElementType::Grid, None)
                .grid_template_columns("repeat(auto-fit, minmax(min(100%, 150px), 1fr))").gap(8).width_full()
                .child(button("选择 PNG / BIN / RLE", "custom.pick.image", "soft", "accent").disabled_if(state.busy))
                .child(button("选择原始文件", "custom.pick.raw", "soft", "gray").disabled_if(state.busy))
                .child(button(if editing { "保存规则" } else { "添加规则" }, "custom.save", "solid", "accent").disabled_if(state.busy)),
        )
        .child(text("PNG 按模板转换，无模板时默认使用 LVGL v9 ARGB8888。BIN、RLE 和原始文件保持字节不变。", 12));
    if let Some(bytes) = &draft.bytes {
        content = content.child(badge(
            &format!(
                "草稿：{} · {}（尚未保存）",
                draft.upload_name,
                format_bytes(bytes.len())
            ),
            "accent",
        ));
    } else if editing {
        content = content.child(text(
            "未选择新文件时保留已有文件。编辑共享目标会同步所有引用。",
            12,
        ));
    }
    if let Some(feedback) = &draft.feedback {
        content = content.child(text(feedback, 13));
    }
    if let Some(size) = draft.displayed_size {
        if let Some(info) = draft.displayed_image {
            content = content.child(text(
                &format!(
                    "{} {}×{} · {} · {}",
                    if draft.bytes.is_some() {
                        "草稿输出"
                    } else {
                        "当前文件"
                    },
                    info.width,
                    info.height,
                    info.format.display_name(),
                    format_bytes(size)
                ),
                12,
            ));
            if let Some(uri) = &draft.preview_uri {
                content = content.child(
                    ui::Element::new(ui::ElementType::Div, None)
                        .width_full()
                        .height(preview_height(220))
                        .flex()
                        .justify_center()
                        .align_center()
                        .child(
                            ui::Element::new(ui::ElementType::Image, Some(uri))
                                .max_width(280)
                                .max_height(preview_height(220))
                                .prop("alt", &format!("自定义资源预览：{}", draft.source))
                                .prop("draggable", "false"),
                        ),
                );
            } else {
                content = content.child(text("此文件暂不可预览；原始文件字节仍会保留。", 12));
            }
        } else {
            content = content.child(text(
                &format!(
                    "原始文件 · {}（不作为图片转换，按原始字节保存）",
                    format_bytes(size)
                ),
                12,
            ));
        }
    }
    content = content.child(
        ui::Element::new(ui::ElementType::Div, None)
            .flex()
            .gap(8)
            .child(
                button(
                    if draft.advanced {
                        "收起高级选项"
                    } else {
                        "高级：归档目标 / 模板 / 目录"
                    },
                    "custom.advanced",
                    "ghost",
                    "gray",
                )
                .disabled_if(state.busy),
            )
            .child(button("取消草稿", "custom.cancel", "ghost", "gray").disabled_if(state.busy)),
    );
    if draft.advanced {
        content = content
            .child(field_with_error(
                "归档目标（留空自动生成）",
                &draft.destination,
                "custom.destination",
                "custom/<hash>.bin",
                state.field_errors.get("custom.destination").map(String::as_str),
            ))
            .child(text("目录规则：来源与目标都以 / 结尾。下方填写每次上传的归档文件路径；同一目录规则可多次上传。规则按清单顺序保留。", 12))
            .child(field("目录内归档文件路径（单文件无需填写）", &draft.asset_path, "custom.asset_path", "custom/icons/home.bin"))
            .child(
                ui::Element::new(ui::ElementType::Div, None).flex().gap(8)
                    .child(button("选择原始 BIN / RLE 模板", "custom.pick.template", "soft", "gray").disabled_if(state.busy))
                    .child(button("不使用模板", "custom.template.clear", "ghost", "gray").disabled_if(state.busy || draft.template.is_none())),
            );
        content = content.child(if let Some(info) = draft.template.as_ref().and_then(|bytes| lvgl::inspect_image(bytes)) {
            text(&format!("原始模板 {}×{} · {}（仅转换，不导出）。选择模板后需重新选择 PNG。", info.width, info.height, info.format.display_name()), 12)
        } else { text("无模板时 PNG 保留尺寸和透明度。导入受支持的 BIN 或 RLE 后会保留原始模板，替换不会改变模板。", 12) });
        if custom_conversion_controls_visible(state) {
            content = content.child(build_template_conversion_controls(state));
        }
    }
    let search = ui::Element::new(
        ui::ElementType::Input,
        Some(state.custom_search_query.as_str()),
    )
    .prop("placeholder", "搜索规则路径或目录内文件…")
    .prop("size", "2")
    .prop("variant", "surface")
    .prop("radius", "medium")
    .flex_grow(1.0)
    .on(ui::Event::Change, "custom.search")
    .on(ui::Event::KeyDown, "custom.search.key");
    let mut search_row = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Row)
        .width_full()
        .align_center()
        .gap(6)
        .child(search)
        .child(button("筛选", "custom.apply-search", "soft", "gray").disabled_if(state.busy));
    if !state.custom_search_query.trim().is_empty() {
        search_row = search_row
            .child(button("清空", "custom.clear-search", "ghost", "gray").disabled_if(state.busy));
    }
    content = content.child(search_row);

    let (filtered_rules, filtered_unmapped) = filter_custom_rules(
        &state.custom_rules,
        &state.unmapped_assets,
        &state.custom_search_query,
    );
    let mut list = ui::Element::new(ui::ElementType::ScrollArea, None)
        .prop("type", "auto")
        .prop("scrollbars", "vertical")
        .height(list_height(0.65))
        .width_full()
        .flex()
        .flex_direction(ui::FlexDirection::Column)
        .gap(8);
    if state.custom_rules.is_empty() && state.unmapped_assets.is_empty() {
        list = list.child(
            text(
                "还没有自定义规则。上方添加第一条文件规则，或导入已有 CRPack。",
                13,
            )
            .padding(12),
        );
    } else if filtered_rules.is_empty() && filtered_unmapped.is_empty() {
        list = list.child(text("没有匹配的自定义规则或文件。", 13).padding(12));
    }
    for (rule, members) in filtered_rules {
        let mut row = ui::Element::new(ui::ElementType::Div, None)
            .flex()
            .flex_direction(ui::FlexDirection::Column)
            .gap(4)
            .width_full()
            .padding(8)
            .child(text(
                &format!("{} -> {}", rule.source, rule.destination),
                13,
            ))
            .child(text(
                &format!(
                    "{} · {} · {}",
                    if rule.source.ends_with('/') {
                        "目录规则"
                    } else {
                        "文件规则"
                    },
                    format_bytes(rule.size),
                    rule.verification
                ),
                12,
            ))
            .child(
                ui::Element::new(ui::ElementType::Div, None)
                    .flex()
                    .gap(8)
                    .child(
                        button(
                            "编辑",
                            &format!("custom.edit:{}", rule.index),
                            "soft",
                            "gray",
                        )
                        .disabled_if(state.busy),
                    )
                    .child(
                        button(
                            "删除规则",
                            &format!("custom.delete:{}", rule.index),
                            "ghost",
                            "gray",
                        )
                        .disabled_if(state.busy),
                    ),
            );
        for (path, size) in members {
            row = row.child(
                ui::Element::new(ui::ElementType::Div, None)
                    .flex()
                    .align_center()
                    .gap(8)
                    .child(text(&format!("{path} · {}", format_bytes(*size)), 12).flex_grow(1.0))
                    .child(
                        button(
                            "编辑文件",
                            &format!("custom.member:{}:{path}", rule.index),
                            "ghost",
                            "gray",
                        )
                        .disabled_if(state.busy),
                    ),
            );
        }
        list = list.child(row);
    }
    for (path, size) in filtered_unmapped {
        list = list.child(
            text(
                &format!(
                    "未映射文件：{path} · {}（保留导出，不自动生成规则）",
                    format_bytes(*size)
                ),
                12,
            )
            .padding(8),
        );
    }
    content.child(list)
}

fn filter_custom_rules<'a>(
    rules: &'a [RuleSnapshot],
    unmapped_assets: &'a [(String, usize)],
    query: &str,
) -> (
    Vec<(&'a RuleSnapshot, Vec<&'a (String, usize)>)>,
    Vec<&'a (String, usize)>,
) {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return (
            rules
                .iter()
                .map(|rule| (rule, rule.members.iter().collect()))
                .collect(),
            unmapped_assets.iter().collect(),
        );
    }

    let mut matched_rules = Vec::new();
    for rule in rules {
        let rule_matches = rule.source.to_lowercase().contains(&query)
            || rule.destination.to_lowercase().contains(&query);
        if rule_matches {
            matched_rules.push((rule, rule.members.iter().collect()));
        } else {
            let matched_members: Vec<_> = rule
                .members
                .iter()
                .filter(|(path, _)| path.to_lowercase().contains(&query))
                .collect();
            if !matched_members.is_empty() {
                matched_rules.push((rule, matched_members));
            }
        }
    }

    let matched_unmapped = unmapped_assets
        .iter()
        .filter(|(path, _)| path.to_lowercase().contains(&query))
        .collect();

    (matched_rules, matched_unmapped)
}

fn custom_conversion_controls_visible(state: &UiSnapshot) -> bool {
    state.custom_draft.advanced && state.custom_draft.template.is_some()
}

fn build_template_conversion_controls(state: &UiSnapshot) -> ui::Element {
    let setting = |label: &str, handler: &str, checked: bool| {
        checkbox_row(label, handler, checked, state.busy)
    };
    ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Column)
        .gap(8)
        .child(text("模板 PNG 转换选项（与第三方图标共享设置）", 12))
        .child(setting(
            "启用平滑抗锯齿缩放（Lanczos3；关闭时为最近邻）",
            "pack.smooth_resize",
            state.resize_filter == lvgl::ResizeFilter::Lanczos3,
        ))
        .child(setting(
            "允许调色板超限时有损量化（默认关闭，会改变图片颜色）",
            "pack.quantize",
            state.allow_quantize,
        ))
        .child(text(
            "选项改变后请重新选择 PNG；不影响已保存文件或原始 BIN 模板。",
            12,
        ))
}

fn build_app_icons(state: &UiSnapshot) -> ui::Element {
    let mut icons = ui::Element::new(ui::ElementType::Grid, None)
        .grid_template_columns("repeat(auto-fit, minmax(min(100%, 280px), 1fr))")
        .width_full()
        .gap(10)
        .child(build_icon_card(&state.canopus, true, state.busy));
    for icon in &state.quickapps {
        icons = icons.child(build_icon_card(icon, false, state.busy));
    }
    let add = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Row)
        .align_end()
        .width_full()
        .gap(8)
        .child(
            field_with_error(
                "快应用包名",
                &state.quickapp_package,
                "icons.quickapp.package",
                "输入包名",
                state
                    .field_errors
                    .get("icons.quickapp.package")
                    .map(String::as_str),
            )
            .flex_grow(1.0),
        )
        .child(button("添加", "icons.quickapp.add", "soft", "accent").disabled_if(state.busy));
    let smooth_resize = checkbox_row(
        "启用平滑抗锯齿缩放（Lanczos3，未勾选时为像素最近邻）",
        "pack.smooth_resize",
        state.resize_filter == lvgl::ResizeFilter::Lanczos3,
        state.busy,
    );
    let quantize = checkbox_row(
        "允许调色板颜色超限时进行有损量化（PNG 转换）",
        "pack.quantize",
        state.allow_quantize,
        state.busy,
    );
    ui::Element::new(ui::ElementType::Card, None)
        .prop("variant", "surface")
        .prop("size", "2")
        .radius(24)
        .padding(14)
        .flex()
        .flex_direction(ui::FlexDirection::Column)
        .align_start()
        .gap(10)
        .child(heading("第三方应用图标", 15, "2"))
        .child(add)
        .child(smooth_resize)
        .child(quantize)
        .child(icons)
}

fn build_icon_card(icon: &IconSnapshot, canopus: bool, busy: bool) -> ui::Element {
    let event = |action: &str| {
        if canopus {
            format!("icons.canopus.{action}")
        } else {
            format!("icons.quickapp.{action}:{}", icon.name)
        }
    };
    let mut content = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Column)
        .width_full()
        .gap(8)
        .child(text(&icon.name, 15))
        .child(text(&icon.destination, 12));
    if let Some(info) = icon.template_info {
        content = content.child(text(
            &format!(
                "{}：{}×{} {}{}",
                if canopus { "预设" } else { "原始模板" },
                info.width,
                info.height,
                info.format.display_name(),
                if canopus { "" } else { "（仅转换用）" },
            ),
            12,
        ));
    }
    let preview = ui::Element::new(ui::ElementType::Div, None)
        .width_full()
        .height(preview_height(140))
        .flex()
        .justify_center()
        .align_center();
    content = content.child(if let Some(uri) = &icon.preview_uri {
        preview.child(
            ui::Element::new(ui::ElementType::Image, Some(uri))
                .max_width(132)
                .max_height(132)
                .prop("alt", &icon.name)
                .prop("draggable", "false"),
        )
    } else {
        preview.child(text(
            if icon.size.is_some() {
                "此图标暂不可预览。"
            } else {
                "尚未替换图标"
            },
            13,
        ))
    });
    if let Some(size) = icon.size {
        content = content.child(badge(&format!("已修改 · {}", format_bytes(size)), "gray"));
    }
    let mut actions = ui::Element::new(ui::ElementType::Grid, None)
        .grid_template_columns("repeat(2, 1fr)")
        .width_full()
        .gap(8)
        .child(button("用 PNG 替换", &event("png"), "soft", "accent").disabled_if(busy))
        .child(button("用 BIN 替换", &event("bin"), "soft", "gray").disabled_if(busy));
    if !canopus {
        actions = actions.child(
            button("选择原始 BIN 模板", &event("template"), "ghost", "gray").disabled_if(busy),
        );
    }
    if canopus {
        actions = actions.child(
            button("撤销替换", &event("undo"), "ghost", "gray")
                .disabled_if(busy || icon.size.is_none()),
        );
    } else {
        actions =
            actions.child(button("移除", &event("remove"), "ghost", "gray").disabled_if(busy));
    }
    content = content.child(actions);
    ui::Element::new(ui::ElementType::Card, None)
        .prop("variant", "surface")
        .prop("size", "1")
        .radius(12)
        .padding(12)
        .child(content)
}

fn build_browser(state: &UiSnapshot) -> ui::Element {
    let pills = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Row)
        .align_center()
        .gap(4)
        .child(
            button(
                &format!("全部 {}", state.file_count),
                "browser.filter:all",
                if state.filter_mode == ResourceFilter::All {
                    "solid"
                } else {
                    "ghost"
                },
                if state.filter_mode == ResourceFilter::All {
                    "accent"
                } else {
                    "gray"
                },
            )
            .prop("size", "1")
            .disabled_if(state.busy_blocks_navigation),
        )
        .child(
            button(
                &format!("图片 {}", state.image_count),
                "browser.filter:images",
                if state.filter_mode == ResourceFilter::Images {
                    "solid"
                } else {
                    "ghost"
                },
                if state.filter_mode == ResourceFilter::Images {
                    "accent"
                } else {
                    "gray"
                },
            )
            .prop("size", "1")
            .disabled_if(state.busy_blocks_navigation),
        )
        .child(
            button(
                &format!("已修改 {}", state.firmware_replacement_count),
                "browser.filter:replaced",
                if state.filter_mode == ResourceFilter::Replaced {
                    "solid"
                } else if state.firmware_replacement_count > 0 {
                    "soft"
                } else {
                    "ghost"
                },
                if state.filter_mode == ResourceFilter::Replaced {
                    "accent"
                } else {
                    "gray"
                },
            )
            .prop("size", "1")
            .disabled_if(state.busy_blocks_navigation),
        );

    let title_row = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Row)
        .width_full()
        .align_center()
        .child(heading("资源浏览", 15, "2").flex_grow(1.0))
        .child(pills);

    let breadcrumbs = build_breadcrumbs(state);

    let search = ui::Element::new(ui::ElementType::Input, Some(state.search_query.as_str()))
        .prop("placeholder", "搜索路径或文件名…")
        .prop("size", "2")
        .prop("variant", "surface")
        .prop("radius", "medium")
        .flex_grow(1.0)
        .on(ui::Event::Change, "browser.search")
        .on(ui::Event::KeyDown, "browser.search.key");

    let mut search_row = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Row)
        .width_full()
        .align_center()
        .gap(6)
        .child(search)
        .child(
            button("筛选", "browser.apply-search", "soft", "gray")
                .disabled_if(state.busy_blocks_navigation),
        );

    if !state.search_query.trim().is_empty() {
        search_row = search_row.child(
            button("清空", "browser.clear-search", "ghost", "gray")
                .disabled_if(state.busy_blocks_navigation),
        );
    }

    let mut list = ui::Element::new(ui::ElementType::ScrollArea, None)
        .prop("type", "auto")
        .prop("scrollbars", "vertical")
        .height(list_height(1.0))
        .width_full()
        .radius(12)
        .padding(4)
        .flex()
        .flex_direction(ui::FlexDirection::Column)
        .gap(4);

    if state.entries.is_empty() {
        // With no firmware loaded there is nothing to browse, so answer the
        // wayfinding question directly: what is this, and what do I do first?
        if state.firmware_name.is_empty() {
            list = list.child(
                ui::Element::new(ui::ElementType::Div, None)
                    .padding(16)
                    .flex()
                    .flex_direction(ui::FlexDirection::Column)
                    .justify_center()
                    .align_center()
                    .gap(10)
                    .child(heading("尚未加载固件", 15, "3"))
                    .child(
                        text(
                            "加载固件后可浏览并替换其中的图片资源。自定义规则与第三方应用图标无需固件，可直接添加。",
                            13,
                        )
                        .text_color("gray"),
                    )
                    .child(
                        button("选择固件", "firmware.upload", "solid", "accent")
                            .disabled_if(state.busy),
                    ),
            );
        } else {
            let empty_tip = if state.filter_mode == ResourceFilter::Replaced {
                "暂无已修改资源。可从文件树选择文件，在右侧替换 PNG 或二进制。"
            } else if state.filter_mode == ResourceFilter::Images {
                "当前目录下没有图片资源。"
            } else if !state.search_query.is_empty() {
                "没有找到匹配的资源。"
            } else {
                "此目录没有可浏览的文件。"
            };
            list = list.child(
                ui::Element::new(ui::ElementType::Div, None)
                    .padding(16)
                    .flex()
                    .justify_center()
                    .align_center()
                    .child(text(empty_tip, 13)),
            );
        }
    } else {
        let show_full_path =
            !state.search_query.is_empty() || state.filter_mode == ResourceFilter::Replaced;
        for entry in &state.entries {
            let row = if entry.is_directory {
                build_directory_row(entry, state.busy_blocks_navigation)
            } else {
                let is_selected = state.selected_path.as_deref() == Some(entry.path.as_str());
                let current_size = state
                    .replacement_sizes
                    .get(&entry.path)
                    .copied()
                    .unwrap_or(entry.size);
                build_file_row(
                    entry,
                    state.thumbnail_uris.get(&entry.path).map(String::as_str),
                    is_selected,
                    current_size,
                    show_full_path,
                    state.busy_blocks_navigation,
                )
            };
            list = list.child(row);
        }
    }

    if state.hidden_entries > 0 {
        list = list.child(
            ui::Element::new(ui::ElementType::Div, None)
                .padding_top(6)
                .padding_bottom(6)
                .flex()
                .justify_center()
                .child(text(
                    &format!("还有 {} 项未显示；使用搜索框筛选。", state.hidden_entries),
                    12,
                )),
        );
    }

    let browser_content = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Column)
        .width_full()
        .gap(8)
        .child(title_row)
        .child(breadcrumbs)
        .child(search_row)
        .child(list);

    ui::Element::new(ui::ElementType::Card, None)
        .prop("variant", "surface")
        .prop("size", "2")
        .radius(24)
        .padding(14)
        .flex()
        .flex_direction(ui::FlexDirection::Column)
        .align_start()
        .gap(10)
        .child(browser_content)
}

fn build_breadcrumbs(state: &UiSnapshot) -> ui::Element {
    if state.filter_mode == ResourceFilter::Replaced {
        return ui::Element::new(ui::ElementType::Div, None)
            .flex()
            .flex_direction(ui::FlexDirection::Row)
            .width_full()
            .align_center()
            .gap(6)
            .child(
                ui::Element::new(ui::ElementType::Div, None)
                    .flex()
                    .flex_direction(ui::FlexDirection::Row)
                    .align_center()
                    .gap(6)
                    .flex_grow(1.0)
                    .child(span("全部已修改资源", 13))
                    .child(badge(
                        &format!("{} 项", state.firmware_replacement_count),
                        "gray",
                    )),
            )
            .child(
                button("返回目录浏览", "browser.filter:all", "ghost", "gray")
                    .prop("size", "1")
                    .disabled_if(state.busy_blocks_navigation),
            );
    }

    if !state.search_query.trim().is_empty() {
        return ui::Element::new(ui::ElementType::Div, None)
            .flex()
            .flex_direction(ui::FlexDirection::Row)
            .width_full()
            .align_center()
            .gap(6)
            .child(
                ui::Element::new(ui::ElementType::Div, None)
                    .flex()
                    .flex_direction(ui::FlexDirection::Row)
                    .align_center()
                    .gap(6)
                    .flex_grow(1.0)
                    .child(span(
                        &format!("搜索: \"{}\"", state.search_query.trim()),
                        13,
                    ))
                    .child(badge(&format!("{} 项", state.entries.len()), "gray")),
            )
            .child(
                button("清空搜索", "browser.clear-search", "ghost", "gray")
                    .prop("size", "1")
                    .disabled_if(state.busy_blocks_navigation),
            );
    }

    let mut trail = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Row)
        .align_center()
        .gap(4)
        .flex_grow(1.0);

    let is_root = state.current_dir.is_empty();
    trail = trail.child(
        button(
            if state.browser_root == "/" {
                "根目录"
            } else {
                "resource"
            },
            "browser.open:",
            if is_root { "soft" } else { "ghost" },
            if is_root { "accent" } else { "gray" },
        )
        .prop("size", "1")
        .disabled_if(state.busy_blocks_navigation),
    );

    if !is_root {
        let mut accumulated = String::new();
        let segments = state
            .current_dir
            .split('/')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>();
        let total = segments.len();
        for (idx, segment) in segments.into_iter().enumerate() {
            if !accumulated.is_empty() {
                accumulated.push('/');
            }
            accumulated.push_str(segment);
            let is_last = idx + 1 == total;
            trail = trail.child(span("/", 12));
            trail = trail.child(
                button(
                    segment,
                    &format!("browser.open:{accumulated}"),
                    if is_last { "soft" } else { "ghost" },
                    if is_last { "accent" } else { "gray" },
                )
                .prop("size", "1")
                .disabled_if(state.busy_blocks_navigation),
            );
        }
    }

    let mut bar = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Row)
        .width_full()
        .align_center()
        .gap(6)
        .child(trail);

    if !state.current_dir.is_empty() {
        bar = bar.child(
            button("← 上级", "browser.parent", "ghost", "gray")
                .prop("size", "1")
                .disabled_if(state.busy_blocks_navigation),
        );
    }

    bar
}

fn build_directory_row(entry: &BrowserEntry, busy: bool) -> ui::Element {
    let left = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Row)
        .align_center()
        .gap(8)
        .flex_grow(1.0)
        .child(span("▸", 13).text_color("gray"))
        .child(span(&format!("{}/", entry.name), 13));

    let mut right = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Row)
        .align_center()
        .gap(6)
        .flex_shrink(0.0);

    if entry.has_replacements {
        right = right.child(
            span("●", 12)
                .text_color("gray")
                .prop("title", "含已修改资源"),
        );
    }
    if entry.child_count > 0 {
        right = right.child(span(&format!("{} 项", entry.child_count), 12));
    }
    right = right.child(span("›", 13));

    let row = ui::Element::new(ui::ElementType::Button, None)
        .prop("variant", "ghost")
        .prop("color", "gray")
        .prop("size", "2")
        .prop("radius", "medium")
        .width_full()
        .flex()
        .flex_direction(ui::FlexDirection::Row)
        .align_center()
        .padding_left(8)
        .padding_right(8)
        .on(ui::Event::Click, &format!("browser.open:{}", entry.path))
        .disabled_if(busy);

    // Spacer keeps directory rows aligned with the selection bar of file rows.
    row.child(selected_indicator(false))
        .child(left)
        .child(right)
}

fn build_file_row(
    entry: &BrowserEntry,
    thumbnail_uri: Option<&str>,
    selected: bool,
    current_size: usize,
    show_full_path: bool,
    busy: bool,
) -> ui::Element {
    let leading = if entry.image.is_some() {
        let thumbnail = if let Some(uri) = thumbnail_uri {
            ui::Element::new(ui::ElementType::Image, Some(uri))
                .max_width(FILE_THUMBNAIL_SIZE)
                .max_height(FILE_THUMBNAIL_SIZE)
                .prop("alt", &entry.name)
                .prop("draggable", "false")
        } else {
            ui::Element::new(ui::ElementType::Div, None)
                .width(FILE_THUMBNAIL_SIZE)
                .height(FILE_THUMBNAIL_SIZE)
                .radius(4)
                .border(1, "gray")
        };
        ui::Element::new(ui::ElementType::Div, None)
            .width(32)
            .height(32)
            .flex()
            .flex_shrink(0.0)
            .justify_center()
            .align_center()
            .child(thumbnail)
    } else {
        // The extension badge beside it already identifies the format; a glyph
        // only needs to show "this is a file, not a folder".
        span("·", 13).text_color("gray")
    };

    let display_name = if show_full_path {
        &entry.path
    } else {
        &entry.name
    };

    let left = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Row)
        .align_center()
        .gap(8)
        .flex_grow(1.0)
        .child(leading)
        .child(span(display_name, 13));

    let mut right = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Row)
        .align_center()
        .gap(6)
        .flex_shrink(0.0);

    if let Some(info) = entry.image {
        right = right.child(badge(&format!("{}×{}", info.width, info.height), "gray"));
    } else if let Some(ext) = file_extension(&entry.name) {
        right = right.child(badge(&ext.to_ascii_uppercase(), "gray"));
    }

    // "Modified" is a neutral property, not the current focus: a greyed dot keeps
    // it legible without flooding the list with accent colour.
    if entry.has_replacements {
        right = right.child(span("●", 12).text_color("gray").prop("title", "已修改"));
    }

    right = right.child(span(&format_bytes(current_size), 12));

    // Selection is signalled by its own channel (a leading accent bar plus a
    // border), not by a variant tweak: `soft` and `surface` are nearly
    // indistinguishable, so variant alone cannot say "this is the current row".
    let mut row = ui::Element::new(ui::ElementType::Button, None)
        .prop("size", "2")
        .prop("radius", "medium")
        .prop("variant", if selected { "soft" } else { "ghost" });

    if !selected {
        row = row.prop("color", "gray");
    }
    if selected {
        row = row.prop("aria-current", "true").border(1, "accent");
    }

    row.width_full()
        .flex()
        .flex_direction(ui::FlexDirection::Row)
        .align_center()
        .padding_left(8)
        .padding_right(8)
        .on(ui::Event::Click, &format!("browser.select:{}", entry.path))
        .disabled_if(busy)
        .child(selected_indicator(selected))
        .child(left)
        .child(right)
}

/// Vertical accent bar marking the currently selected row.
///
/// Uses a real element rather than a border-left so it reads at the same optical
/// weight regardless of the row's own variant.
fn selected_indicator(selected: bool) -> ui::Element {
    if selected {
        ui::Element::new(ui::ElementType::Div, None)
            .width(3)
            .height(20)
            .radius(2)
            .bg("accent")
            .flex_shrink(0.0)
    } else {
        ui::Element::new(ui::ElementType::Div, None)
            .width(3)
            .height(20)
            .flex_shrink(0.0)
    }
}

fn build_inspector(state: &UiSnapshot) -> ui::Element {
    let mut content = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Column)
        .width_full()
        .gap(10)
        .child(heading(
            if state.firmware_name.is_empty() {
                "资源包信息"
            } else {
                "预览与替换"
            },
            15,
            "2",
        ));

    if let Some(path) = state.selected_path.as_deref() {
        let image_info = state.selected_image;
        let mut selection = ui::Element::new(ui::ElementType::Div, None)
            .flex()
            .flex_direction(ui::FlexDirection::Column)
            .width_full()
            .gap(4)
            .child(text(path, 13))
            .child(text(
                &format!(
                    "{} · {}{}",
                    state
                        .selected_size
                        .map(format_bytes)
                        .unwrap_or_else(|| "未知大小".into()),
                    if state.selected_replaced {
                        "已修改"
                    } else {
                        "固件原始资源"
                    },
                    image_info
                        .map(|info| {
                            if info.width > 0 && info.height > 0 {
                                format!(
                                    " · {}×{} {}",
                                    info.width,
                                    info.height,
                                    info.format.display_name()
                                )
                            } else {
                                format!(" · {}", info.format.display_name())
                            }
                        })
                        .unwrap_or_default(),
                ),
                12,
            ));
        if let Some(preview_uri) = &state.preview_uri {
            let image = ui::Element::new(ui::ElementType::Image, Some(preview_uri.as_str()))
                .width(280)
                .max_height(300)
                .prop("alt", path)
                .prop("draggable", "false");
            selection = selection.child(
                ui::Element::new(ui::ElementType::Div, None)
                    .width_full()
                    .height(preview_height(320))
                    .flex()
                    .justify_center()
                    .align_center()
                    .child(image),
            );
        } else {
            selection = selection.child(text(
                if state.selected_replaced {
                    "此替换文件不是可预览的图片。"
                } else {
                    "此资源不是受支持的图片格式。"
                },
                13,
            ));
        }
        content = content.child(selection);

        let extract_buttons = ui::Element::new(ui::ElementType::Div, None)
            .flex()
            .flex_direction(ui::FlexDirection::Row)
            .gap(8)
            .child(
                button("提取当前文件", "resource.extract", "soft", "gray").disabled_if(state.busy),
            )
            .child(
                button("转换并提取 PNG", "resource.extract.png", "soft", "accent")
                    .disabled_if(state.busy || image_info.is_none()),
            );
        content = content
            .child(extract_buttons)
            .child(text("若资源已修改，将提取修改后的版本。", 12));

        let image_buttons = ui::Element::new(ui::ElementType::Div, None)
            .flex()
            .flex_direction(ui::FlexDirection::Row)
            .gap(8)
            .child(
                button("用 PNG 替换", "replace.png", "soft", "accent")
                    .disabled_if(state.busy || !state.selected_template_image),
            )
            .child(
                button("替换任意文件", "replace.binary", "soft", "gray").disabled_if(state.busy),
            );
        content = content.child(image_buttons);

        if state.selected_template_image {
            content = content
                .child(checkbox_row(
                    "启用平滑抗锯齿缩放（Lanczos3，未勾选时为像素最近邻）",
                    "pack.smooth_resize",
                    state.resize_filter == lvgl::ResizeFilter::Lanczos3,
                    state.busy,
                ))
                .child(checkbox_row(
                    "允许调色板颜色超限时进行有损量化",
                    "pack.quantize",
                    state.allow_quantize,
                    state.busy,
                ));
        }
        if state.selected_replaced {
            content = content.child(
                button("恢复固件原文件", "replace.restore", "soft", "gray").disabled_if(state.busy),
            );
        }
    } else if !state.firmware_name.is_empty() {
        content = content.child(text("选择左侧文件；图片资源会显示预览。", 13));
    }

    ui::Element::new(ui::ElementType::Card, None)
        .padding(14)
        .child(content)
}

fn build_metadata(state: &UiSnapshot) -> ui::Element {
    let mut content = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Column)
        .gap(10)
        .child(heading("资源包信息", 15, "2"));
    let metadata = ui::Element::new(ui::ElementType::Grid, None)
        .grid_template_columns("repeat(auto-fit, minmax(min(100%, 180px), 1fr))")
        .gap(8)
        .width_full()
        .child(field_with_error(
            "包标识",
            &state.theme_id,
            "pack.id",
            "corona",
            state.field_errors.get("pack.id").map(String::as_str),
        ))
        .child(field(
            "包名称",
            &state.pack_name,
            "pack.name",
            "Corona Resource Pack",
        ))
        .child(field("版本名", &state.version, "pack.version", "1.0.0"))
        .child(field_with_error(
            "版本号（数字）",
            &state.version_code,
            "pack.version_code",
            "1",
            state
                .field_errors
                .get("pack.version_code")
                .map(String::as_str),
        ))
        .child(field("作者（可选）", &state.author, "pack.author", ""))
        .child(field(
            "目标设备（可选）",
            &state.target,
            "pack.target",
            "xiaomi-band-11-4.100.155",
        ));
    content = content.child(metadata);
    content = content.child(field(
        "描述（可选）",
        &state.description,
        "pack.description",
        "",
    ));

    ui::Element::new(ui::ElementType::Card, None)
        .prop("variant", "surface")
        .prop("size", "2")
        .radius(24)
        .padding(14)
        .flex()
        .flex_direction(ui::FlexDirection::Column)
        .align_start()
        .gap(10)
        .child(content)
}

fn build_status(state: &UiSnapshot) -> ui::Element {
    let mut status = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Row)
        .width_full()
        .align_center()
        .gap(8);

    if state.busy {
        // An indeterminate spinner tells the user work is actually happening.
        // A static sentence alone reads the same as a hung UI.
        status = status.child(
            ui::Element::new(ui::ElementType::Div, None)
                .width(14)
                .height(14)
                .radius(7)
                .border(2, "gray")
                .flex_shrink(0.0)
                .animation_preset("spin")
                .animation_duration_ms(900)
                .animation_iteration_count("infinite")
                .prop("aria-hidden", "true"),
        );
    }

    status = status.child(text(&state.status, 13).flex_grow(1.0));

    if let Some(error) = &state.error {
        status = status.child(badge(error, "red"));
    }
    status
}

/// Validate one text field's committed value.
///
/// Runs on blur rather than on submit: the user sees what is wrong while the
/// field is still on screen, instead of after pressing "add rule".
fn validate_field(event_id: &str, value: &str) -> Result<(), String> {
    match event_id {
        "custom.source" => {
            if value.trim().is_empty() {
                return Err("来源路径不能为空。".into());
            }
            crpack::validate_absolute_source(mapping_source(value))?;
            if value.starts_with(app_icons::QUICKAPP_SOURCE_PREFIX)
                || value == app_icons::CANOPUS_SOURCE
            {
                return Err("应用图标请使用上方的应用图标卡片添加。".into());
            }
            Ok(())
        }
        "custom.destination" => {
            if value.trim().is_empty() {
                return Ok(());
            }
            crpack::validate_relative_destination(value)
        }
        "icons.quickapp.package" => {
            if value.trim().is_empty() {
                return Err("请输入快应用包名。".into());
            }
            app_icons::validate_package(value)
        }
        "pack.id" => {
            if value.trim().is_empty() {
                return Err("包标识不能为空；导出时会作为文件名。".into());
            }
            if value.contains('/') || value.contains('\\') || value.contains("..") {
                return Err("包标识会用于导出文件名，不能包含路径分隔符。".into());
            }
            Ok(())
        }
        "pack.version_code" => {
            if value.trim().is_empty() {
                return Ok(());
            }
            match parse_version_code(value) {
                Ok(_) => Ok(()),
                Err(error) => Err(error),
            }
        }
        _ => Ok(()),
    }
}

/// A checkbox with its label text beside it.
///
/// The host exposes no <label> element, so the accessible name is set on the
/// checkbox itself; otherwise a screen reader announces an unnamed control.
fn checkbox_row(label: &str, handler: &str, checked: bool, busy: bool) -> ui::Element {
    ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Row)
        .align_center()
        .gap(8)
        .child(
            ui::Element::new(ui::ElementType::Checkbox, None)
                .prop("checked", if checked { "true" } else { "false" })
                .prop("aria-label", label)
                .prop("size", "2")
                .on(ui::Event::Change, handler)
                .disabled_if(busy),
        )
        .child(text(label, 13))
}

fn field(label: &str, value: &str, event_id: &str, placeholder: &str) -> ui::Element {
    field_with_error(label, value, event_id, placeholder, None)
}

fn field_with_error(
    label: &str,
    value: &str,
    event_id: &str,
    placeholder: &str,
    error: Option<&str>,
) -> ui::Element {
    let numeric = matches!(event_id, "calendar.x" | "calendar.y" | "calendar.size");
    let mut input = ui::Element::new(ui::ElementType::Input, Some(value))
        .prop("type", if numeric { "number" } else { "text" })
        .prop("aria-label", label)
        .prop("placeholder", placeholder)
        .prop("size", "2")
        .prop("variant", "surface")
        .prop("radius", "medium")
        .width_full()
        .on(ui::Event::Change, event_id);
    if validate_field(event_id, value).is_err() {
        input = input.prop("aria-invalid", "true");
    }
    // Blur is safe to re-render on: focus has already left the input.
    input = input.on(ui::Event::Blur, &format!("validate:{event_id}"));

    let mut container = ui::Element::new(ui::ElementType::Div, None)
        .flex()
        .flex_direction(ui::FlexDirection::Column)
        .width_full()
        .gap(4)
        .child(text(label, 12))
        .child(input);
    if let Some(error) = error {
        container = container.child(text(error, 12).text_color("red").prop("role", "alert"));
    }
    container
}

fn format_firmware_name(name: &str) -> String {
    const MAX_LEN: usize = 28;
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= MAX_LEN {
        return name.to_string();
    }
    let prefix: String = chars[..14].iter().collect();
    let suffix: String = chars[chars.len() - 12..].iter().collect();
    format!("{prefix}…{suffix}")
}

fn text(content: &str, size: u32) -> ui::Element {
    ui::Element::new(ui::ElementType::P, Some(content)).size(size)
}

fn span(content: &str, size: u32) -> ui::Element {
    ui::Element::new(ui::ElementType::Span, Some(content)).size(size)
}

/// A section title.
///
/// The host has no H1-H6 element, so heading semantics ride on ARIA instead;
/// without this every block title is an undifferentiated paragraph.
fn heading(content: &str, size: u32, level: &str) -> ui::Element {
    text(content, size)
        .prop("role", "heading")
        .prop("aria-level", level)
}

fn badge(content: &str, color: &str) -> ui::Element {
    let element = ui::Element::new(ui::ElementType::Badge, Some(content))
        .prop("variant", "soft")
        .prop("size", "1");
    if color == "accent" {
        element
    } else {
        element.prop("color", color)
    }
}

fn button(content: &str, event_id: &str, variant: &str, color: &str) -> ui::Element {
    let element = ui::Element::new(ui::ElementType::Button, Some(content))
        .prop("variant", variant)
        .prop("size", "2")
        .prop("radius", "medium");
    let element = if color == "accent" {
        element
    } else {
        element.prop("color", color)
    };
    element.on(ui::Event::Click, event_id)
}

trait DisabledElement {
    fn disabled_if(self, disabled: bool) -> Self;
}

impl DisabledElement for ui::Element {
    fn disabled_if(self, disabled: bool) -> Self {
        if disabled { self.disabled() } else { self }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_firmware(contents: &[u8]) -> FirmwareIndex {
        let mut data = vec![0u8; 128 + contents.len()];
        data[..8].copy_from_slice(b"-rom1fs-");
        let size = data.len() as u32;
        data[8..12].copy_from_slice(&size.to_be_bytes());
        data[16..24].copy_from_slice(b"resource");
        data[32..36].copy_from_slice(&1u32.to_be_bytes());
        data[36..40].copy_from_slice(&64u32.to_be_bytes());
        data[48..51].copy_from_slice(b"app");
        data[64..68].copy_from_slice(&1u32.to_be_bytes());
        data[68..72].copy_from_slice(&96u32.to_be_bytes());
        data[80..85].copy_from_slice(b"icons");
        data[96..100].copy_from_slice(&2u32.to_be_bytes());
        data[104..108].copy_from_slice(&(contents.len() as u32).to_be_bytes());
        data[112..120].copy_from_slice(b"test.bin");
        data[128..].copy_from_slice(contents);
        FirmwareIndex::from_firmware(data).unwrap()
    }

    #[test]
    fn calendar_single_slots_are_atomic_and_incomplete_export_is_blocked() {
        assert_eq!(calendar_slot_label(CalendarActiveTab::Day, 30), "31日");
        assert_eq!(calendar_slot_label(CalendarActiveTab::Month, 11), "12月");
        for (index, label) in ["周一", "周二", "周三", "周四", "周五", "周六", "周日"]
            .iter()
            .enumerate()
        {
            assert_eq!(
                calendar_slot_label(CalendarActiveTab::Weekday, index),
                *label
            );
        }
        let mut state = UiState::default();
        state.calendar.enabled = true;
        state.calendar.day = CalendarItemDraft::Image {
            context: vec![],
            x: 0,
            y: 0,
            align: crpack::CalendarAlign::TopMid,
        };
        commit_calendar_frames(
            &mut state,
            CalendarActiveTab::Day,
            vec![(30, ("frame.bin".into(), calendar_bin()))],
        )
        .unwrap();
        assert!(build_project_pack(&state).is_err());
        let old = state.calendar.day.clone();
        let assets = state.replacements.clone();
        let paths = state.authored_paths.clone();
        assert!(
            commit_calendar_frames(
                &mut state,
                CalendarActiveTab::Day,
                vec![(30, ("bad.bin".into(), vec![0]))]
            )
            .is_err()
        );
        assert!(
            commit_calendar_frames(
                &mut state,
                CalendarActiveTab::Day,
                vec![(30, ("big.bin".into(), vec![0; MAX_ICON_BYTES + 1]))]
            )
            .is_err()
        );
        assert_eq!(state.calendar.day, old);
        assert_eq!(state.replacements, assets);
        assert_eq!(state.authored_paths, paths);
        commit_calendar_frames(
            &mut state,
            CalendarActiveTab::Day,
            vec![(30, ("new.bin".into(), calendar_bin()))],
        )
        .unwrap();
        for (path, bytes) in assets {
            assert_eq!(state.replacements.get(&path), Some(&bytes));
        }
    }

    fn calendar_bin() -> Vec<u8> {
        let mut bytes = vec![0; 12 + 112 * 112 * 4];
        bytes[..12].copy_from_slice(&[0x19, 0x10, 0, 0, 112, 0, 112, 0, 0xc0, 1, 0, 0]);
        bytes
    }

    fn sequence_zip(entries: Vec<(String, Vec<u8>)>) -> Vec<u8> {
        use std::io::{Cursor, Write};
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            writer
                .start_file(
                    name,
                    zip::write::SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Deflated),
                )
                .unwrap();
            writer.write_all(&bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn sequence_zip_orders_numbered_images_and_rejects_bad_archives_atomically() {
        for tab in [
            CalendarActiveTab::Day,
            CalendarActiveTab::Month,
            CalendarActiveTab::Weekday,
        ] {
            let count = calendar_sequence_count(tab);
            let entries = (1..=count)
                .rev()
                .map(|i| {
                    let mut bytes = calendar_bin();
                    bytes[12] = i as u8;
                    (format!("images/{i:02}.bin"), bytes)
                })
                .collect::<Vec<_>>();
            let inputs = parse_calendar_sequence_zip(tab, &sequence_zip(entries.clone())).unwrap();
            for (i, (_, bytes)) in inputs.iter().enumerate() {
                assert_eq!(bytes[12], (i + 1) as u8);
            }
            let mut state = UiState::default();
            state.calendar.active_tab = tab;
            *state.calendar.current_item_mut() = CalendarItemDraft::Image {
                x: 0,
                y: 0,
                align: crpack::CalendarAlign::TopMid,
                context: vec![],
            };
            commit_calendar_sequence(&mut state, tab, inputs).unwrap();
            let before = state.replacements.clone();
            let item = state.calendar.current_item().clone();
            let partial =
                parse_calendar_sequence_zip(tab, &sequence_zip(entries[..count - 1].to_vec()))
                    .unwrap();
            assert_eq!(partial.len(), count - 1);
            let mixed = sequence_zip(vec![
                ("other/z.BIN".into(), calendar_bin()),
                ("images/a.png".into(), vec![1]),
                ("__MACOSX/._a.png".into(), vec![0]),
                ("images/.DS_Store".into(), vec![0]),
                ("readme.txt".into(), vec![0]),
            ]);
            let parsed = parse_calendar_sequence_zip(tab, &mixed).unwrap();
            assert_eq!(
                parsed
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect::<Vec<_>>(),
                vec!["images/a.png", "other/z.BIN"]
            );
            let excess = sequence_zip(
                (0..count + 2)
                    .map(|i| (format!("{i:02}.bin"), calendar_bin()))
                    .collect(),
            );
            assert_eq!(
                parse_calendar_sequence_zip(tab, &excess).unwrap().len(),
                count
            );
            let mut invalid = entries.clone();
            invalid[0].1 = b"invalid image".to_vec();
            let parsed = parse_calendar_sequence_zip(tab, &sequence_zip(invalid)).unwrap();
            assert!(commit_calendar_sequence(&mut state, tab, parsed).is_err());
            assert_eq!(state.replacements, before);
            assert_eq!(state.calendar.current_item(), &item);
        }
        assert!(parse_calendar_sequence_zip(CalendarActiveTab::Weekday, b"not a zip").is_err());
        assert!(
            parse_calendar_sequence_zip(CalendarActiveTab::Weekday, &vec![0; MAX_ICON_BYTES + 1])
                .is_err()
        );
        let bomb = sequence_zip(vec![("01.bin".into(), vec![0; MAX_ICON_BYTES + 1])]);
        assert!(parse_calendar_sequence_zip(CalendarActiveTab::Weekday, &bomb).is_err());
    }

    #[test]
    fn sequence_import_visibility_tracks_image_mode() {
        assert!(!calendar_sequence_import_visible(&CalendarItemDraft::None));
        assert!(!calendar_sequence_import_visible(
            &CalendarDraft::default().day
        ));
        assert!(calendar_sequence_import_visible(
            &CalendarItemDraft::Image {
                x: 0,
                y: 0,
                align: crpack::CalendarAlign::TopMid,
                context: vec![]
            }
        ));
        // AstroBox UI Element construction requires the host, so native tests cover
        // the mode discriminants used by the builders rather than a host element tree.
    }

    #[test]
    fn calendar_sequences_are_ordered_atomic_and_roundtrip() {
        for tab in [
            CalendarActiveTab::Day,
            CalendarActiveTab::Month,
            CalendarActiveTab::Weekday,
        ] {
            let mut state = UiState::default();
            state.calendar.enabled = true;
            state.calendar.active_tab = tab;
            *state.calendar.current_item_mut() = CalendarItemDraft::Image {
                x: 3,
                y: 5,
                align: crpack::CalendarAlign::TopMid,
                context: vec![],
            };
            assert!(build_project_pack(&state).is_err());
            let count = calendar_sequence_count(tab);
            let inputs = (0..count)
                .map(|i| {
                    let mut b = calendar_bin();
                    b[12] = i as u8;
                    (format!("{}.bin", count - i), b)
                })
                .collect::<Vec<_>>();
            commit_calendar_sequence(&mut state, tab, inputs.clone()).unwrap();
            let old = state.calendar.current_item().clone();
            let paths = match &old {
                CalendarItemDraft::Image { context, .. } => context.clone(),
                _ => unreachable!(),
            };
            for (i, path) in paths.iter().enumerate() {
                assert_eq!(state.replacements[path][12], i as u8);
            }
            state.imported_paths.insert(paths[0].clone());
            state.mappings.push(Mapping {
                source: "/shared.bin".into(),
                destination: paths[0].clone(),
            });
            let before = state.replacements.clone();
            let mappings = state.mappings.clone();
            assert!(
                commit_calendar_sequence(&mut state, tab, inputs[..count - 1].to_vec()).is_err()
            );
            let mut bad = inputs.clone();
            bad[count - 1].1 = b"invalid".to_vec();
            assert!(commit_calendar_sequence(&mut state, tab, bad).is_err());
            assert_eq!(state.replacements, before);
            assert_eq!(state.calendar.current_item(), &old);
            commit_calendar_sequence(&mut state, tab, inputs).unwrap();
            assert_eq!(state.mappings, mappings);
            for path in &paths {
                assert_eq!(state.replacements[path], before[path]);
            }
            let pack = parse_ui_pack(&build_project_pack(&state).unwrap()).unwrap();
            assert!(pack.calendar.is_some());
            let new_paths = match state.calendar.current_item() {
                CalendarItemDraft::Image { context, .. } => context,
                _ => unreachable!(),
            };
            for path in new_paths {
                assert_eq!(pack.replacements[path], state.replacements[path]);
            }
            let mut restored = UiState::default();
            restored.replacements = pack.replacements.clone();
            restored.mappings = pack.mappings.clone();
            restored.imported_paths = restored.replacements.keys().cloned().collect();
            import_feature_assets(
                &mut restored,
                pack.backgrounds.clone(),
                pack.calendar.clone(),
                &pack.replacements,
            );
            let again = parse_ui_pack(&build_project_pack(&restored).unwrap()).unwrap();
            assert_eq!(again.calendar, pack.calendar);
            assert_eq!(again.replacements, pack.replacements);
            assert_eq!(again.mappings, pack.mappings);
        }
    }

    #[test]
    fn band11_calendar_background_uses_launcher_convention() {
        let mut state = UiState::default();
        state.target = "xiaomi-band-11-4.100.155".into();
        commit_calendar_background(&mut state, calendar_bin()).unwrap();
        assert_eq!(
            state.mappings[0].source,
            format!("/resource/{CALENDAR_LAUNCHER}")
        );
        clear_calendar_background(&mut state).unwrap();
        assert!(state.replacements.is_empty());
        assert!(state.mappings.is_empty());
    }

    #[test]
    fn calendar_background_uses_resource_relative_path_and_clear_preserves_aliases() {
        let mut state = UiState::default();
        commit_calendar_background(&mut state, calendar_bin()).unwrap();
        assert_eq!(
            state.mappings[0].source,
            format!("/resource/{CALENDAR_BACKGROUND}")
        );
        assert_eq!(state.mappings[0].destination, CALENDAR_BACKGROUND);
        state.mappings.push(Mapping {
            source: "/data/shared.bin".into(),
            destination: CALENDAR_BACKGROUND.into(),
        });
        clear_calendar_background(&mut state).unwrap();
        assert_eq!(state.mappings.len(), 1);
        assert!(state.replacements.contains_key(CALENDAR_BACKGROUND));
        state.mappings.clear();
        state.imported_paths.insert(CALENDAR_BACKGROUND.into());
        clear_calendar_background(&mut state).unwrap();
        assert!(state.replacements.contains_key(CALENDAR_BACKGROUND));
    }

    #[test]
    fn calendar_background_validation_is_atomic_and_resolves_imported_destination() {
        let mut state = UiState::default();
        state.mappings.push(Mapping {
            source: format!("/resource/{CALENDAR_BACKGROUND}"),
            destination: "shared/calendar.bin".into(),
        });
        state.mappings.push(Mapping {
            source: "/data/alias.bin".into(),
            destination: "shared/calendar.bin".into(),
        });
        state.imported_paths.insert("shared/calendar.bin".into());
        state
            .replacements
            .insert("shared/calendar.bin".into(), calendar_bin());
        let old = state.replacements.clone();
        assert!(commit_calendar_background(&mut state, app_icons::canopus_template()).is_err());
        assert_eq!(state.replacements, old);
        assert_eq!(state.mappings.len(), 2);
        let mut valid = calendar_bin();
        valid[12] = 42;
        commit_calendar_background(&mut state, valid.clone()).unwrap();
        assert_eq!(state.replacements["shared/calendar.bin"], valid);
        clear_calendar_background(&mut state).unwrap();
        assert_eq!(state.replacements["shared/calendar.bin"], valid);
        assert_eq!(state.mappings.len(), 1);
    }

    #[test]
    fn calendar_background_budget_and_directory_clear_fail_without_mutation() {
        let mut state = UiState::default();
        state
            .replacements
            .insert("large.bin".into(), vec![0; MAX_ICON_BYTES]);
        assert!(commit_calendar_background(&mut state, calendar_bin()).is_err());
        assert!(state.mappings.is_empty());
        assert_eq!(state.replacements.len(), 1);
        state.mappings.push(Mapping {
            source: "/resource/app/".into(),
            destination: "imported/".into(),
        });
        assert!(clear_calendar_background(&mut state).is_err());
        assert_eq!(state.mappings.len(), 1);
    }

    #[test]
    fn calendar_background_rule_budget_fails_before_asset_mutation() {
        let mut state = UiState::default();
        for index in 0..256 {
            state.mappings.push(Mapping {
                source: format!("/data/{index}.bin"),
                destination: "shared.bin".into(),
            });
        }
        assert!(commit_calendar_background(&mut state, calendar_bin()).is_err());
        assert_eq!(state.mappings.len(), 256);
        assert!(state.replacements.is_empty());
    }

    #[test]
    fn calendar_size_and_position_cover_device_bounds() {
        for size in [0, 8, 72] {
            assert!(valid_calendar_size(size));
        }
        for size in [1, 7, 73, u32::MAX] {
            assert!(!valid_calendar_size(size));
        }
        assert_eq!(
            calendar_preview_anchor(112, -112, 112, crpack::CalendarAlign::Center),
            (
                56,
                56,
                "translate(-50%, -50%) translate(-112px, 112px)".into()
            )
        );
        assert_eq!(
            calendar_preview_anchor(96, 0, 0, crpack::CalendarAlign::Center).0,
            48
        );
        assert_eq!(
            calendar_preview_anchor(112, 0, 0, crpack::CalendarAlign::TopRight).0,
            112
        );
        assert_eq!(
            calendar_preview_anchor(112, 0, 0, crpack::CalendarAlign::TopLeft).0,
            0
        );
    }

    #[test]
    fn feature_only_workbench_exports_without_firmware_or_replacements() {
        let mut state = UiState::default();
        state.backgrounds.launcher = BgModeDraft::Blur;
        let pack = parse_ui_pack(&build_project_pack(&state).unwrap()).unwrap();
        assert!(pack.backgrounds.is_some());
        assert!(pack.replacements.is_empty());
        state.backgrounds = BackgroundsDraft::default();
        state.calendar.enabled = true;
        let pack = parse_ui_pack(&build_project_pack(&state).unwrap()).unwrap();
        assert!(pack.calendar.is_some());
        assert!(pack.replacements.is_empty());
    }

    fn transparent_bin() -> Vec<u8> {
        vec![
            0x19, 0x10, 0, 0, 2, 0, 1, 0, 8, 0, 0, 0, 33, 22, 11, 0, 90, 80, 70, 127,
        ]
    }

    fn stage_custom(state: &mut UiState, input: &[u8], name: &str, mode: CustomPick) {
        let (bytes, template) = prepare_custom_upload(state, input, name, mode).unwrap();
        state.custom_draft.bytes = Some(bytes);
        state.custom_draft.template = template;
        state.custom_draft.upload_name = name.into();
        if state.custom_draft.destination.ends_with('/') && state.custom_draft.asset_path.is_empty()
        {
            state.custom_draft.asset_path = custom_upload_path(state, name, input, mode);
        }
        cache_custom_preview(state);
        state.custom_draft.feedback = None;
    }

    #[test]
    fn custom_template_controls_work_without_firmware_and_quantization_is_opt_in() {
        let mut state = UiState::default();
        assert!(!custom_conversion_controls_visible(&snapshot(&mut state)));
        let mut template = vec![0u8; 12 + 256 * 4 + 257];
        template[..12].copy_from_slice(&[0x19, 0x0a, 0, 0, 1, 1, 1, 0, 1, 1, 0, 0]);
        for entry in template[12..12 + 256 * 4].as_chunks_mut::<4>().0 {
            entry[3] = 255;
        }
        let mut colorful = vec![0x19, 0x10, 0, 0, 1, 1, 1, 0, 4, 4, 0, 0];
        for x in 0..257u16 {
            colorful.extend_from_slice(&[77, (x >> 8) as u8, x as u8, 255]);
        }
        let (_, png) = lvgl::decode_image_png(&colorful).unwrap();
        state.custom_draft = CustomDraft {
            source: "/system/palette.bin".into(),
            advanced: true,
            template: Some(Arc::new(template.clone())),
            ..CustomDraft::default()
        };
        assert!(state.firmware.is_none());
        assert!(!state.allow_quantize);
        assert!(custom_conversion_controls_visible(&snapshot(&mut state)));
        assert!(prepare_custom_upload(&state, &png, "colorful.png", CustomPick::Image).is_err());
        state.allow_quantize = true;
        stage_custom(&mut state, &png, "colorful.png", CustomPick::Image);
        assert!(state.custom_draft.preview_uri.is_some());
        commit_custom_rule(&mut state).unwrap();
        let parsed = parse_ui_pack(&build_project_pack(&state).unwrap()).unwrap();
        assert_eq!(
            lvgl::inspect_image(parsed.replacements.values().next().unwrap())
                .unwrap()
                .format,
            lvgl::ImageFormatKind::Lvgl9I8
        );
        assert_eq!(
            state.custom_templates.values().next().unwrap().as_slice(),
            template
        );
    }

    #[test]
    fn custom_draft_and_existing_image_preview_without_firmware_survive_failed_upload() {
        let mut state = UiState::default();
        state.custom_draft.source = "/data/image.bin".into();
        let original = transparent_bin();
        let (_, png) = lvgl::decode_image_png(&original).unwrap();
        stage_custom(&mut state, &png, "image.png", CustomPick::Image);
        let preview = state.custom_draft.preview_uri.clone().unwrap();
        assert!(preview.starts_with("data:image/png;base64,"));
        assert_eq!(state.custom_draft.displayed_size, Some(original.len()));
        assert_eq!(state.custom_draft.displayed_image.unwrap().width, 2);
        assert!(state.firmware.is_none());
        assert_eq!(
            snapshot(&mut state).custom_draft.preview_uri.as_deref(),
            Some(preview.as_str())
        );
        assert!(
            prepare_custom_upload(&state, b"invalid", "broken.png", CustomPick::Image).is_err()
        );
        assert_eq!(
            state.custom_draft.preview_uri.as_deref(),
            Some(preview.as_str())
        );
        commit_custom_rule(&mut state).unwrap();
        edit_custom_rule(&mut state, 0);
        assert!(state.custom_draft.bytes.is_none());
        assert_eq!(
            state.custom_draft.preview_uri.as_deref(),
            Some(preview.as_str())
        );
        assert!(
            prepare_custom_upload(&state, b"invalid", "broken.bin", CustomPick::Image).is_err()
        );
        assert_eq!(
            state.custom_draft.preview_uri.as_deref(),
            Some(preview.as_str())
        );
        stage_custom(&mut state, b"raw file", "raw.dat", CustomPick::Raw);
        assert!(state.custom_draft.preview_uri.is_none());
        assert!(state.custom_draft.displayed_image.is_none());
        assert_eq!(state.custom_draft.displayed_size, Some(8));
    }

    #[test]
    fn duplicate_source_add_and_edit_preserve_assets_and_previous_undo() {
        let mut state = UiState::default();
        state.custom_draft.source = "/data/first.bin".into();
        stage_custom(&mut state, b"first", "first.dat", CustomPick::Raw);
        commit_custom_rule(&mut state).unwrap();
        let first = export_assets(&state).unwrap();
        let undo_rules = state.rule_undo.as_ref().unwrap().mappings.clone();
        let undo_assets = state.rule_undo.as_ref().unwrap().assets.clone();
        state.custom_draft.source = "/data/first.bin".into();
        stage_custom(&mut state, b"overwrite", "other.dat", CustomPick::Raw);
        assert!(
            commit_custom_rule(&mut state)
                .unwrap_err()
                .contains("已有规则")
        );
        assert_eq!(export_assets(&state).unwrap(), first);
        assert_eq!(state.rule_undo.as_ref().unwrap().mappings, undo_rules);
        assert_eq!(state.rule_undo.as_ref().unwrap().assets, undo_assets);
        state.custom_draft = CustomDraft {
            source: "/data/second.bin".into(),
            ..CustomDraft::default()
        };
        stage_custom(&mut state, b"second", "second.dat", CustomPick::Raw);
        commit_custom_rule(&mut state).unwrap();
        let both = export_assets(&state).unwrap();
        let undo_rules = state.rule_undo.as_ref().unwrap().mappings.clone();
        let undo_assets = state.rule_undo.as_ref().unwrap().assets.clone();
        edit_custom_rule(&mut state, 1);
        state.custom_draft.source = "/data/first.bin".into();
        stage_custom(&mut state, b"overwrite", "other.dat", CustomPick::Raw);
        assert!(
            commit_custom_rule(&mut state)
                .unwrap_err()
                .contains("已有规则")
        );
        assert_eq!(export_assets(&state).unwrap(), both);
        assert_eq!(state.rule_undo.as_ref().unwrap().mappings, undo_rules);
        assert_eq!(state.rule_undo.as_ref().unwrap().assets, undo_assets);
        undo_custom_rule(&mut state);
        assert_eq!(export_assets(&state).unwrap(), first);
    }

    #[test]
    fn destination_and_member_change_events_invalidate_staged_file_with_inline_feedback() {
        let original = transparent_bin();
        let mut changed = original.clone();
        changed[15] = 255;
        let (_, png) = lvgl::decode_image_png(&original).unwrap();
        {
            let mut state = lock_state();
            state.replacements = BTreeMap::from([
                ("custom/first.bin".into(), original.clone()),
                ("custom/second.bin".into(), changed.clone()),
            ]);
            state.custom_templates = state
                .replacements
                .iter()
                .map(|(path, bytes)| (path.clone(), Arc::new(bytes.clone())))
                .collect();
            state.custom_draft = CustomDraft {
                source: "/data/image.bin".into(),
                destination: "custom/first.bin".into(),
                template: original_template(&state, "custom/first.bin"),
                ..CustomDraft::default()
            };
            stage_custom(&mut state, &png, "image.png", CustomPick::Image);
        }
        process_change("custom.destination", r#"{"value":"custom/second.bin"}"#);
        {
            let mut state = lock_state();
            assert!(state.custom_draft.bytes.is_none());
            assert!(state.custom_draft.upload_name.is_empty());
            assert!(
                state
                    .custom_draft
                    .feedback
                    .as_deref()
                    .unwrap()
                    .contains("重新选择 PNG")
            );
            assert_eq!(state.replacements["custom/first.bin"], original);
            assert_eq!(state.replacements["custom/second.bin"], changed);
            state.custom_draft = CustomDraft {
                source: "/data/icons/".into(),
                destination: "custom/".into(),
                asset_path: "custom/first.bin".into(),
                template: original_template(&state, "custom/first.bin"),
                ..CustomDraft::default()
            };
            stage_custom(&mut state, &png, "image.png", CustomPick::Image);
        }
        process_change("custom.asset_path", r#"{"value":"custom/second.bin"}"#);
        {
            let mut state = lock_state();
            assert!(state.custom_draft.bytes.is_none());
            assert!(state.custom_draft.feedback.is_some());
            assert_eq!(state.replacements["custom/first.bin"], original);
            assert_eq!(state.replacements["custom/second.bin"], changed);
            state.custom_draft.asset_path = "custom/first.bin".into();
            state.custom_draft.template = original_template(&state, "custom/first.bin");
            stage_custom(&mut state, &png, "image.png", CustomPick::Image);
            // The bool feeds process_change's immediate render branch.
            assert!(change_custom_target(
                &mut state,
                "custom/second.bin".into(),
                true
            ));
            state.custom_draft = CustomDraft::default();
            state.custom_templates.clear();
            state.replacements.clear();
        }
    }

    #[test]
    fn imported_directory_members_are_visible_and_use_immutable_original_templates() {
        let original = transparent_bin();
        let destination = "custom/icons/transparent.bin";
        let mut state = UiState::default();
        import_assets(
            &mut state,
            BTreeMap::from([(destination.into(), original.clone())]),
            vec![Mapping {
                source: "/data/icons/".into(),
                destination: "custom/icons/".into(),
            }],
            vec![],
        );
        let snap = snapshot(&mut state);
        assert_eq!(
            snap.custom_rules[0].members,
            vec![(destination.into(), original.len())]
        );
        edit_custom_member(&mut state, 0, destination);
        assert_eq!(state.custom_draft.asset_path, destination);
        assert_eq!(
            state.custom_draft.template.as_ref().unwrap().as_slice(),
            original
        );
        edit_custom_rule(&mut state, 0);
        assert!(state.custom_draft.asset_path.is_empty());
        let (_, png) = lvgl::decode_image_png(&original).unwrap();
        stage_custom(&mut state, &png, "transparent.png", CustomPick::Image);
        assert_eq!(state.custom_draft.asset_path, destination);
        assert_eq!(
            state.custom_draft.template.as_ref().unwrap().as_slice(),
            original
        );
        commit_custom_rule(&mut state).unwrap();
        assert_eq!(state.replacements.len(), 1);
        assert_eq!(state.custom_templates[destination].as_slice(), original);
        assert_eq!(state.mappings.len(), 1);
    }

    #[test]
    fn custom_png_without_firmware_exports_v9_native_dimensions_and_alpha() {
        let original = transparent_bin();
        let (_, png) = lvgl::decode_image_png(&original).unwrap();
        let mut state = UiState::default();
        state.custom_draft.source = "/data/my-app/transparent.bin".into();
        stage_custom(&mut state, &png, "transparent.png", CustomPick::Image);
        assert!(state.replacements.is_empty());
        assert!(state.mappings.is_empty());
        assert!(state.custom_draft.template.is_none());
        commit_custom_rule(&mut state).unwrap();
        assert!(state.firmware.is_none());
        let destination = runtime::destination("/data/my-app/transparent.bin");
        let parsed = parse_ui_pack(&build_project_pack(&state).unwrap()).unwrap();
        assert_eq!(
            parsed.mappings,
            vec![Mapping {
                source: "/data/my-app/transparent.bin".into(),
                destination: destination.clone()
            }]
        );
        let info = lvgl::inspect_image(&parsed.replacements[&destination]).unwrap();
        assert_eq!(info.format, lvgl::ImageFormatKind::Lvgl9Argb8888);
        assert_eq!((info.width, info.height), (2, 1));
        assert_eq!(parsed.replacements[&destination], original);
        let snap = snapshot(&mut state);
        assert_eq!(snap.replacement_count, 1);
        assert_eq!(snap.custom_rules.len(), 1);
        assert_eq!(snap.firmware_replacement_count, 0);
    }

    #[test]
    fn imported_bin_original_template_survives_later_png_and_bin_updates() {
        let original = transparent_bin();
        let mut state = UiState::default();
        let destination = "custom/original.bin".to_string();
        import_assets(
            &mut state,
            BTreeMap::from([(destination.clone(), original.clone())]),
            vec![Mapping {
                source: "/data/app/icon.bin".into(),
                destination: destination.clone(),
            }],
            vec![],
        );
        let stored = state.custom_templates[&destination].clone();
        edit_custom_rule(&mut state, 0);
        let mut changed = original.clone();
        changed[15] = 255;
        stage_custom(&mut state, &changed, "changed.bin", CustomPick::Image);
        commit_custom_rule(&mut state).unwrap();
        assert_eq!(state.replacements[&destination], changed);
        assert_eq!(state.custom_templates[&destination].as_slice(), original);
        assert!(Arc::ptr_eq(&stored, &state.custom_templates[&destination]));
        edit_custom_rule(&mut state, 0);
        let (_, png) = lvgl::decode_image_png(&changed).unwrap();
        stage_custom(&mut state, &png, "changed.png", CustomPick::Image);
        commit_custom_rule(&mut state).unwrap();
        assert!(Arc::ptr_eq(&stored, &state.custom_templates[&destination]));
        let parsed = parse_ui_pack(&build_project_pack(&state).unwrap()).unwrap();
        assert_eq!(parsed.replacements[&destination], changed);
        assert_eq!(parsed.replacements.len(), 1);
    }

    #[test]
    fn generic_aliases_directories_and_unmapped_raw_assets_round_trip_in_order() {
        let rules = vec![
            Mapping {
                source: "/data/first.bin".into(),
                destination: "shared.bin".into(),
            },
            Mapping {
                source: "/system/fonts/".into(),
                destination: "fonts/".into(),
            },
            Mapping {
                source: "/resource/not-in-firmware.bin".into(),
                destination: "shared.bin".into(),
            },
            Mapping {
                source: "/data/alias.bin".into(),
                destination: "shared.bin".into(),
            },
        ];
        let assets = BTreeMap::from([
            ("shared.bin".into(), vec![0, 255, 128]),
            ("fonts/nested/font.dat".into(), vec![1, 0, 2, 0]),
            ("unused/opaque.bin".into(), vec![9, 8]),
        ]);
        let mut state = UiState::default();
        import_assets(&mut state, assets.clone(), rules.clone(), vec![]);
        state.firmware = Some(test_firmware(b"firmware"));
        let snap = snapshot(&mut state);
        assert_eq!(snap.custom_rules.len(), 4);
        assert_eq!(snap.unmapped_assets, vec![("unused/opaque.bin".into(), 2)]);
        assert!(snap.custom_rules[2].verification.contains("未验证"));
        assert!(!import_confirmation(&state).contains("不兼容"));
        let parsed = parse_ui_pack(&build_project_pack(&state).unwrap()).unwrap();
        assert_eq!(parsed.mappings, rules);
        assert_eq!(parsed.replacements, assets);
        // A directory edit can stage an arbitrary member, without decoding it.
        edit_custom_rule(&mut state, 1);
        state.custom_draft.asset_path = "fonts/new/raw.bin".into();
        stage_custom(
            &mut state,
            b"\x89PNG\r\n\x1a\nopaque",
            "raw.bin",
            CustomPick::Raw,
        );
        commit_custom_rule(&mut state).unwrap();
        assert_eq!(state.mappings, rules);
        assert_eq!(
            state.replacements["fonts/new/raw.bin"],
            b"\x89PNG\r\n\x1a\nopaque"
        );
    }

    #[test]
    fn failed_custom_edits_and_uploads_preserve_rules_bytes_templates_and_undo() {
        let mut state = UiState::default();
        state.custom_draft.source = "/system/file.bin".into();
        stage_custom(
            &mut state,
            &transparent_bin(),
            "valid.bin",
            CustomPick::Image,
        );
        commit_custom_rule(&mut state).unwrap();
        let before = export_assets(&state).unwrap();
        let templates = state.custom_templates.clone();
        edit_custom_rule(&mut state, 0);
        assert!(
            prepare_custom_upload(&state, b"invalid PNG", "invalid.png", CustomPick::Image)
                .is_err()
        );
        assert!(
            prepare_custom_upload(&state, b"not a BIN", "invalid.bin", CustomPick::Image).is_err()
        );
        state.custom_draft.source = "/system/../escape.bin".into();
        state.custom_draft.bytes = Some(Arc::new(vec![7, 8]));
        assert!(commit_custom_rule(&mut state).is_err());
        assert_eq!(export_assets(&state).unwrap(), before);
        assert_eq!(state.custom_templates, templates);
        assert!(state.rule_undo.is_some());
        state.custom_draft.source = "/system/file.bin".into();
        state.custom_draft.destination = "../unsafe.bin".into();
        assert!(commit_custom_rule(&mut state).is_err());
        state.custom_draft = CustomDraft::default();
        assert_eq!(export_assets(&state).unwrap(), before);
        assert_eq!(state.custom_templates, templates);
    }

    #[test]
    #[test]
    #[test]
    #[test]
    #[test]
    #[test]
    fn heading_levels_are_distinct_for_page_and_sections() {
        // The host has no H1-H6, so level is carried explicitly. Guard the
        // constants the builders pass, since ARIA cannot be asserted on Element.
        assert_eq!(WorkbenchTab::Resources.name(), "图标与资源");
        // Tab labels carry no emoji: pictographs render inconsistently across
        // fonts and cannot be colour-matched. Reject anything above the BMP.
        for tab in [
            WorkbenchTab::Resources,
            WorkbenchTab::Backgrounds,
            WorkbenchTab::Calendar,
            WorkbenchTab::Metadata,
        ] {
            let label = tab.name();
            assert!(
                label.chars().all(|c| (c as u32) <= 0xFFFF),
                "tab label still contains a pictograph: {label}"
            );
        }
    }

    fn list_height_falls_back_when_host_reports_no_size() {
        // get_render_size returns 0 before mount; lists must still have height.
        let mut env = host_env().lock().unwrap();
        let saved = *env;
        *env = HostEnv::default();
        drop(env);
        assert!(list_height(1.0) > 0);
        assert!(preview_height(320) > 0);
        let mut env = host_env().lock().unwrap();
        *env = saved;
    }

    #[test]
    fn list_height_scales_with_viewport_and_clamps() {
        let mut env = host_env().lock().unwrap();
        let saved = *env;

        *env = HostEnv {
            width: 1200,
            height: 300,
            dark: true,
        };
        drop(env);
        let small = list_height(1.0);
        let mut env = host_env().lock().unwrap();
        *env = HostEnv {
            width: 1200,
            height: 1200,
            dark: true,
        };
        drop(env);
        let large = list_height(1.0);
        assert!(large > small, "taller viewport should yield taller list");

        // A preview frame never grows past the viewport.
        let mut env = host_env().lock().unwrap();
        *env = HostEnv {
            width: 400,
            height: 300,
            dark: true,
        };
        drop(env);
        assert!(preview_height(320) <= 300);
        assert!(preview_height(320) >= 120);

        let mut env = host_env().lock().unwrap();
        *env = saved;
    }

    fn inline_validation_rejects_bad_sources_before_submit() {
        // Relative paths are the most common mistake and must be caught on blur.
        assert!(validate_field("custom.source", "data/icon.bin").is_err());
        assert!(validate_field("custom.source", "").is_err());
        assert!(validate_field("custom.source", "/data/icon.bin").is_ok());
        // Application keys have dedicated cards, not the generic rule editor.
        assert!(validate_field("custom.source", "@quickapp-icon/pkg").is_err());
        assert!(validate_field("custom.source", "/data/../etc").is_err());
        assert!(validate_field("custom.source", "/data//icon.bin").is_err());
    }

    #[test]
    fn inline_validation_of_destination_and_package() {
        // Empty destination is auto-generated, so blank is not an error.
        assert!(validate_field("custom.destination", "").is_ok());
        assert!(validate_field("custom.destination", "custom/a.bin").is_ok());
        assert!(validate_field("custom.destination", "/absolute").is_err());

        assert!(validate_field("icons.quickapp.package", "").is_err());
        assert!(validate_field("icons.quickapp.package", "ng.lst.corona").is_ok());
        // Control bytes are forbidden by the mappings.tsv wire format.
        assert!(validate_field("icons.quickapp.package", "bad\u{1}name").is_err());
    }

    #[test]
    fn inline_validation_of_metadata_fields() {
        assert!(validate_field("pack.id", "").is_err());
        assert!(validate_field("pack.id", "corona").is_ok());
        assert!(validate_field("pack.version_code", "").is_ok());
        assert!(validate_field("pack.version_code", "12").is_ok());
        assert!(validate_field("pack.version_code", "x").is_err());
    }

    #[test]
    fn blur_records_error_and_edit_clears_it() {
        let mut state = UiState::default();
        state.custom_draft.source = "not/absolute".into();
        // Mirror validate_on_blur without rendering.
        let value = state.custom_draft.source.clone();
        let result = validate_field("custom.source", &value);
        assert!(result.is_err());
        state
            .field_errors
            .insert("custom.source".into(), result.unwrap_err());
        assert!(state.field_errors.contains_key("custom.source"));
        state.field_errors.remove("custom.source");
        assert!(state.field_errors.is_empty());
    }

    fn undo_stack_restores_project_after_icon_removal() {
        let mut state = UiState::default();
        state.custom_draft.source = "/data/icon.bin".into();
        stage_custom(&mut state, b"icon-bytes", "icon.bin", CustomPick::Raw);
        commit_custom_rule(&mut state).unwrap();
        let destination = state.mappings[0].destination.clone();

        // Removing an icon used to clear the single-slot undo, making it
        // unrecoverable. The stack must survive it.
        push_undo(&mut state);
        state.replacements.remove(&destination);
        assert!(state.replacements.is_empty());
        assert!(undo_project(&mut state));
        assert_eq!(state.replacements[&destination], b"icon-bytes");
        assert_eq!(state.mappings.len(), 1);
    }

    #[test]
    fn undo_and_redo_round_trip() {
        let mut state = UiState::default();
        state.custom_draft.source = "/data/a.bin".into();
        stage_custom(&mut state, b"aaa", "a.bin", CustomPick::Raw);
        commit_custom_rule(&mut state).unwrap();
        let first = state.mappings[0].destination.clone();

        push_undo(&mut state);
        state.custom_draft.source = "/data/b.bin".into();
        stage_custom(&mut state, b"bbb", "b.bin", CustomPick::Raw);
        commit_custom_rule(&mut state).unwrap();
        assert_eq!(state.mappings.len(), 2);

        assert!(undo_project(&mut state));
        assert_eq!(state.mappings.len(), 1);
        assert_eq!(state.mappings[0].destination, first);

        assert!(redo_project(&mut state));
        assert_eq!(state.mappings.len(), 2);
    }

    #[test]
    fn undo_stack_is_bounded_and_redo_clears_on_new_edit() {
        let mut state = UiState::default();
        for i in 0..(UNDO_LIMIT + 5) {
            push_undo(&mut state);
            state.mappings.push(Mapping {
                source: format!("/data/{i}.bin"),
                destination: format!("custom/{i}.bin"),
            });
        }
        assert_eq!(state.undo_stack.len(), UNDO_LIMIT);

        // A fresh edit invalidates the forward branch.
        assert!(undo_project(&mut state));
        assert!(!state.redo_stack.is_empty());
        push_undo(&mut state);
        assert!(state.redo_stack.is_empty());
    }

    #[test]
    fn undo_on_empty_stack_is_a_no_op() {
        let mut state = UiState::default();
        assert!(!undo_project(&mut state));
        assert!(!redo_project(&mut state));
        assert!(state.mappings.is_empty());
    }

    fn rule_delete_cleans_only_unreferenced_authored_files_and_is_undoable() {
        let mut state = UiState::default();
        state.custom_draft.source = "/data/first.bin".into();
        stage_custom(&mut state, b"opaque", "any.file", CustomPick::Raw);
        commit_custom_rule(&mut state).unwrap();
        let destination = state.mappings[0].destination.clone();
        state.custom_draft = CustomDraft {
            source: "/data/alias.bin".into(),
            destination: destination.clone(),
            ..CustomDraft::default()
        };
        commit_custom_rule(&mut state).unwrap();
        delete_custom_rule(&mut state, 0);
        assert_eq!(state.replacements[&destination], b"opaque");
        delete_custom_rule(&mut state, 0);
        assert!(state.replacements.is_empty());
        undo_custom_rule(&mut state);
        assert_eq!(state.replacements[&destination], b"opaque");
        assert_eq!(state.mappings[0].source, "/data/alias.bin");
        state.imported_paths.insert(destination.clone());
        delete_custom_rule(&mut state, 0);
        assert_eq!(state.replacements[&destination], b"opaque");
        assert!(state.mappings.is_empty());
        let parsed = parse_ui_pack(&build_project_pack(&state).unwrap()).unwrap();
        assert!(parsed.mappings.is_empty());
    }

    #[test]
    fn generic_shared_application_destinations_update_aliases_and_undo_consistently() {
        let original = transparent_bin();
        let destination = "custom/shared.bin".to_string();
        let mut state = UiState::default();
        let rules = vec![
            Mapping {
                source: "/data/icon.bin".into(),
                destination: destination.clone(),
            },
            Mapping {
                source: "/system/alias.bin".into(),
                destination: destination.clone(),
            },
        ];
        import_assets(
            &mut state,
            BTreeMap::from([(destination.clone(), original.clone())]),
            rules.clone(),
            vec![QuickappIcon {
                package: "my-app".into(),
                destination: destination.clone(),
            }],
        );
        edit_custom_rule(&mut state, 0);
        let mut changed = original.clone();
        changed[15] = 255;
        stage_custom(&mut state, &changed, "new.bin", CustomPick::Image);
        commit_custom_rule(&mut state).unwrap();
        assert_eq!(
            state.quickapps[0].asset.as_ref().unwrap().bytes.as_slice(),
            changed
        );
        assert_eq!(state.replacements[&destination], changed);
        assert_eq!(state.mappings, rules);
        undo_custom_rule(&mut state);
        assert_eq!(
            state.quickapps[0].asset.as_ref().unwrap().bytes.as_slice(),
            original
        );
        assert_eq!(state.replacements[&destination], original);
        assert_eq!(state.mappings, rules);
    }

    #[test]
    fn resource_alias_browser_resolves_by_source_never_firmware_destination() {
        let mut state = UiState::default();
        let replacement = transparent_bin();
        state.firmware = Some(test_firmware(b"firmware original"));
        import_assets(
            &mut state,
            BTreeMap::from([("custom/alias.bin".into(), replacement.clone())]),
            vec![Mapping {
                source: "/resource/app/icons/test.bin".into(),
                destination: "custom/alias.bin".into(),
            }],
            vec![],
        );
        state.filter_mode = ResourceFilter::Replaced;
        state.selected_path = Some("app/icons/test.bin".into());
        let snap = snapshot(&mut state);
        assert_eq!(snap.entries.len(), 1);
        assert_eq!(snap.entries[0].path, "app/icons/test.bin");
        assert_eq!(snap.selected_size, Some(replacement.len()));
        assert!(snap.selected_replaced);
        assert!(snap.custom_rules[0].verification.contains("当前固件"));
        assert_eq!(
            resource_bytes(&state, "app/icons/test.bin")
                .unwrap()
                .as_slice(),
            replacement
        );
        set_resource_replacement(&mut state, "app/icons/test.bin", vec![42]);
        assert_eq!(state.replacements["custom/alias.bin"], vec![42]);
        assert_eq!(state.mappings.len(), 1);
    }

    const N67_ALARM: &str = "system/image/launcher/alarm.rle";

    #[test]
    fn n67_exact_replacement_takes_priority_over_imported_parent_rules() {
        let mut state = UiState::default();
        for (source, destination, expected) in [
            ("/system/image/", "all/", "all/launcher/alarm.rle"),
            ("/system/image/launcher/", "icons/", "icons/alarm.rle"),
            ("/system/image/launcher/alarm.rle", "clock.rle", "clock.rle"),
        ] {
            state.mappings.push(Mapping {
                source: source.into(),
                destination: destination.into(),
            });
            assert_eq!(resource_destination(&state, N67_ALARM), expected);
        }
    }

    #[test]
    fn n67_replacements_keep_imported_file_and_directory_destinations() {
        for (source, destination, member) in [
            (
                "/system/image/launcher/alarm.rle",
                "custom/clock.rle",
                "custom/clock.rle",
            ),
            ("/system/image/launcher/", "launcher/", "launcher/alarm.rle"),
        ] {
            let mut state = UiState::default();
            let rules = vec![Mapping {
                source: source.into(),
                destination: destination.into(),
            }];
            import_assets(
                &mut state,
                BTreeMap::from([(member.into(), vec![1])]),
                rules.clone(),
                vec![],
            );
            assert_eq!(resource_replacement(&state, N67_ALARM), Some(&[1][..]));
            set_resource_replacement(&mut state, N67_ALARM, vec![2]);
            let pack = parse_ui_pack(&build_project_pack(&state).unwrap()).unwrap();
            assert_eq!(pack.mappings, rules);
            assert_eq!(
                pack.replacements,
                BTreeMap::from([(member.into(), vec![2])])
            );
        }
    }

    #[test]
    fn n67_custom_source_accepts_the_lvgl_drive_and_exports_an_absolute_path() {
        let mut state = UiState::default();
        let source = format!("S:/{N67_ALARM}");
        assert!(validate_field("custom.source", &source).is_ok());
        assert!(validate_field("custom.source", "S:/data/icon.bin").is_err());
        state.custom_draft.source = source;
        stage_custom(&mut state, &[1], "alarm.rle", CustomPick::Raw);
        commit_custom_rule(&mut state).unwrap();
        set_resource_replacement(&mut state, N67_ALARM, vec![2]);
        let pack = parse_ui_pack(&build_project_pack(&state).unwrap()).unwrap();
        assert_eq!(pack.mappings.len(), 1);
        assert_eq!(pack.mappings[0].source, format!("/{N67_ALARM}"));
        assert_eq!(pack.replacements[&pack.mappings[0].destination], vec![2]);
    }

    #[test]
    fn n67_calendar_uses_the_launcher_background_and_preserves_imported_assets() {
        let mut state = UiState::default();
        state.target = infer_target("miwear.watch.n67cn_v3.1.190_full_77174e6a.bin");
        assert_eq!(state.target, "xiaomi-band-9-pro-3.1.190");
        assert_eq!(calendar_background_path(&state), CALENDAR_N67);
        assert!(commit_calendar_background(&mut state, calendar_bin()).is_err());
        assert!(state.mappings.is_empty());
        let mut template = vec![0; 4 + 1024 + 96 * 96];
        template[..4].copy_from_slice(&(10u32 | (96 << 10) | (96 << 21)).to_le_bytes());
        commit_calendar_background(&mut state, template.clone()).unwrap();
        let pack = parse_ui_pack(&build_project_pack(&state).unwrap()).unwrap();
        assert_eq!(pack.mappings[0].source, format!("/{CALENDAR_N67}"));
        state.target.clear();
        import_assets(&mut state, pack.replacements, pack.mappings, vec![]);
        assert_eq!(calendar_background_path(&state), CALENDAR_N67);
        assert!(snapshot(&mut state).calendar_bg_preview_uri.is_some());
        clear_calendar_background(&mut state).unwrap();
        assert!(state.mappings.is_empty());
        assert_eq!(state.replacements[CALENDAR_N67], template);
    }

    #[test]
    fn n67_real_firmware_image_preview_replace_and_export() {
        let Some(path) = std::env::var_os("CORONA_TEST_FIRMWARE") else {
            return;
        };
        let firmware = FirmwareIndex::from_firmware(std::fs::read(path).unwrap()).unwrap();
        if !firmware.directory_exists("system/image") {
            return;
        }
        let mut state = UiState {
            firmware: Some(firmware),
            current_dir: "system/image/launcher".into(),
            filter_mode: ResourceFilter::Images,
            search_query: format!("S:/{N67_ALARM}"),
            selected_path: Some(N67_ALARM.into()),
            ..UiState::default()
        };
        assert_eq!(browsing_status(&state), "正在浏览 /system/image/launcher/");
        let snap = snapshot(&mut state);
        assert_eq!(snap.entries.len(), 1);
        assert_eq!(snap.entries[0].name, "alarm.rle");
        assert!(snap.thumbnail_uris.contains_key(N67_ALARM));
        assert!(snap.selected_template_image);
        let info = snap.selected_image.unwrap();
        assert!(info.format.is_rle());
        let original = resource_bytes(&state, N67_ALARM).unwrap();
        assert!(preview_from_bytes(&original).0.is_some());
        let (_, png) = lvgl::decode_image_png(&calendar_bin()).unwrap();
        let encoded =
            runtime::encode(&png, Some(&original), false, true, state.resize_filter).unwrap();
        assert_ne!(&encoded.bytes, original.as_ref());
        assert_eq!(lvgl::inspect_image(&encoded.bytes), Some(info));
        set_resource_replacement(&mut state, N67_ALARM, encoded.bytes.clone());
        state.filter_mode = ResourceFilter::Replaced;
        let edited = snapshot(&mut state);
        assert!(edited.selected_replaced);
        assert_eq!(edited.firmware_replacement_count, 1);
        assert_ne!(
            edited.thumbnail_uris[N67_ALARM],
            snap.thumbnail_uris[N67_ALARM]
        );
        assert!(edited.custom_rules[0].verification.contains("当前固件"));
        assert_eq!(calendar_background_path(&state), CALENDAR_N67);
        let calendar = encode_calendar_png(&state, &png).unwrap();
        commit_calendar_background(&mut state, calendar.bytes).unwrap();
        let pack = parse_ui_pack(&build_project_pack(&state).unwrap()).unwrap();
        assert_eq!(pack.mappings[0].source, format!("/{N67_ALARM}"));
        assert_eq!(pack.mappings[1].source, format!("/{CALENDAR_N67}"));
        assert_eq!(pack.replacements[N67_ALARM], encoded.bytes);
        import_assets(&mut state, pack.replacements, pack.mappings, vec![]);
        assert!(!import_confirmation(&state).contains("未关联"));
        assert_eq!(
            resource_bytes(&state, N67_ALARM).unwrap().as_slice(),
            encoded.bytes
        );

        let mut alias = UiState::default();
        import_assets(
            &mut alias,
            BTreeMap::from([("launcher/alarm.rle".into(), original.as_ref().clone())]),
            vec![Mapping {
                source: "/system/image/launcher/".into(),
                destination: "launcher/".into(),
            }],
            vec![],
        );
        edit_custom_rule(&mut alias, 0);
        stage_custom(&mut alias, &png, "alarm.png", CustomPick::Image);
        assert_eq!(alias.custom_draft.asset_path, "launcher/alarm.rle");
        commit_custom_rule(&mut alias).unwrap();
        assert_eq!(
            resource_replacement(&alias, N67_ALARM),
            Some(encoded.bytes.as_slice())
        );
    }

    #[test]
    fn custom_editor_rejects_application_keys_and_tracks_all_template_budgets() {
        let mut state = UiState::default();
        state.custom_draft.source = "@quickapp-icon/app".into();
        state.custom_draft.bytes = Some(Arc::new(vec![1]));
        assert!(commit_custom_rule(&mut state).is_err());
        state.custom_draft.source = app_icons::CANOPUS_SOURCE.into();
        assert!(commit_custom_rule(&mut state).is_err());
        assert!(state.mappings.is_empty());
        state
            .custom_templates
            .insert("original.bin".into(), Arc::new(vec![0; 32]));
        state.quickapps.push(quickapp("app", false));
        state.quickapps[0].template = Some(Arc::new(vec![0; 64]));
        assert_eq!(template_bytes(&state), 96);
        assert!(validate_draft_budget(&state, 1, MAX_ICON_BYTES - 64, "original.bin").is_ok());
        assert!(validate_draft_budget(&state, 1, MAX_ICON_BYTES - 63, "original.bin").is_err());
        assert!(validate_draft_budget(&state, MAX_ICON_BYTES + 1, 0, "other.bin").is_err());
    }

    #[test]
    fn resize_filter_defaults_to_lanczos3_and_can_toggle() {
        let mut state = UiState::default();
        assert_eq!(state.resize_filter, lvgl::ResizeFilter::Lanczos3);

        let snap = snapshot(&mut state);
        assert_eq!(snap.resize_filter, lvgl::ResizeFilter::Lanczos3);

        state.resize_filter = lvgl::ResizeFilter::Nearest;
        let snap = snapshot(&mut state);
        assert_eq!(snap.resize_filter, lvgl::ResizeFilter::Nearest);
    }

    #[test]
    fn smooth_resize_checkbox_toggles_filter() {
        process_change("pack.smooth_resize", r#"{"checked":"false"}"#);
        assert_eq!(lock_state().resize_filter, lvgl::ResizeFilter::Nearest);
        process_change("pack.smooth_resize", r#"{"checked":"true"}"#);
        assert_eq!(lock_state().resize_filter, lvgl::ResizeFilter::Lanczos3);
    }

    #[test]
    fn quickapp_png_exports_without_firmware_or_original_template() {
        let mut state = UiState {
            quickapp_package: "my-app".into(),
            ..UiState::default()
        };
        insert_quickapp(&mut state).unwrap();
        let (_, png) = lvgl::decode_image_png(&app_icons::canopus_template()).unwrap();
        let bytes = app_icons::encode(&png, None, false, false, false).unwrap();
        let destination = state.quickapps[0].declaration.destination.clone();
        set_shared_icon_asset(&mut state, &destination, bytes, false);
        assert!(state.quickapps[0].template.is_none());
        let pack = crpack::parse_crpack(&build_project_pack(&state).unwrap()).unwrap();
        assert_eq!(pack.quickapp_icons[0].package, "my-app");
        assert_eq!(pack.quickapp_icons[0].destination, destination);
        assert_eq!(destination.len(), "quickapp-icons/".len() + 16 + 4);
        let info = app_icons::inspect_bin(&pack.replacements[&destination]).unwrap();
        assert_eq!(info.format, lvgl::ImageFormatKind::Lvgl9Argb8888);
        assert_eq!((info.width, info.height), (117, 117));
    }

    #[test]
    fn new_quickapp_rejects_a_generated_path_already_owned_by_an_imported_icon() {
        let mut state = UiState {
            quickapp_package: "new-package".into(),
            ..UiState::default()
        };
        let mut imported = quickapp("existing-package", true);
        imported.declaration.destination = app_icons::destination("new-package");
        state.quickapps.push(imported);
        assert!(insert_quickapp(&mut state).is_err());
        assert_eq!(state.quickapps.len(), 1);
        assert_eq!(state.quickapp_package, "new-package");
    }

    #[test]
    fn entered_quickapp_identifiers_are_never_trimmed_or_interpreted_as_paths() {
        let mut state = UiState::default();
        for package in ["", " ", " 快应用/ ", "../", r"a:b\c", "a..b", "a\u{0085}"] {
            state.quickapp_package = package.into();
            insert_quickapp(&mut state).unwrap();
            let entry = state.quickapps.last_mut().unwrap();
            assert_eq!(entry.declaration.package, package);
            assert_eq!(
                entry.declaration.destination,
                app_icons::destination(package)
            );
            entry.asset = Some(IconAsset::new(app_icons::canopus_template()));
        }
        let bytes = build_project_pack(&state).unwrap();
        let imported = parse_ui_pack(&bytes).unwrap();
        assert_eq!(imported.quickapp_icons.len(), state.quickapps.len());
        for (icon, entry) in imported.quickapp_icons.iter().zip(&state.quickapps) {
            assert_eq!(icon, &entry.declaration);
        }
    }

    fn quickapp(package: &str, with_asset: bool) -> QuickappEntry {
        let bytes = app_icons::canopus_template();
        QuickappEntry {
            declaration: QuickappIcon {
                package: package.into(),
                destination: app_icons::destination(package),
            },
            template: Some(Arc::new(bytes.clone())),
            asset: with_asset.then(|| IconAsset::new(bytes)),
        }
    }

    #[test]
    fn standalone_app_icons_count_and_export_without_firmware() {
        let mut state = UiState {
            canopus: Some(IconAsset::new(app_icons::canopus_template())),
            quickapps: vec![quickapp("ng.example.app", true)],
            ..UiState::default()
        };
        assert!(state.firmware.is_none());
        assert!(state.replacements.is_empty());
        let snap = snapshot(&mut state);
        assert_eq!(snap.replacement_count, 2);
        assert_eq!(snap.firmware_replacement_count, 0);
        assert!(snap.canopus.preview_uri.is_some());
        assert!(snap.quickapps[0].preview_uri.is_some());
        let unpacked = crpack::parse_crpack(&build_project_pack(&state).unwrap()).unwrap();
        assert_eq!(unpacked.replacements.len(), 2);
        assert_eq!(unpacked.quickapp_icons.len(), 1);
        assert_eq!(
            unpacked.mappings,
            vec![Mapping {
                source: app_icons::CANOPUS_SOURCE.into(),
                destination: app_icons::CANOPUS_DESTINATION.into(),
            }]
        );
        assert_eq!(unpacked.quickapp_icons[0].package, "ng.example.app");
    }

    #[test]
    fn header_snapshots_and_import_confirmation_include_icon_edits() {
        let mut state = UiState {
            canopus: Some(IconAsset::new(app_icons::canopus_template())),
            quickapps: vec![quickapp("ng.example.app", true)],
            ..UiState::default()
        };
        assert!(import_confirmation(&state).contains("共 2 项替换（规则/文件 0，第三方图标 2）"));
        // Host UI Elements require AstroBox; exercise the pure snapshots feeding both headers.
        let empty = snapshot(&mut state);
        assert_eq!(empty.replacement_count, 2);
        assert_eq!(empty.icon_replacement_count, 2);
        state.firmware_name = "firmware.bin".into();
        let loaded = snapshot(&mut state);
        assert_eq!(loaded.replacement_count, 2);
        assert_eq!(loaded.icon_replacement_count, 2);
    }

    #[test]
    fn ordinary_custom_mappings_import_and_export_without_firmware() {
        let replacements = BTreeMap::from([("custom.bin".into(), vec![1, 2, 3])]);
        let mapping = Mapping {
            source: "/data/custom/icon.bin".into(),
            destination: "custom.bin".into(),
        };
        let package = crpack::build_crpack_with_icons(
            &PackOptions {
                theme_id: "corona",
                name: "Custom",
                version: None,
                version_code: None,
                author: None,
                description: None,
                target: None,
                replacements: &replacements,
                backgrounds: None,
                calendar: None,
            },
            std::slice::from_ref(&mapping),
            &[],
        )
        .unwrap();
        assert!(crpack::parse_crpack(&package).is_ok());
        let imported = parse_ui_pack(&package).unwrap();
        let mut state = UiState::default();
        import_assets(
            &mut state,
            imported.replacements,
            imported.mappings,
            imported.quickapp_icons,
        );
        let snap = snapshot(&mut state);
        assert_eq!(snap.custom_rules.len(), 1);
        assert_eq!(snap.custom_rules[0].source, mapping.source);
        assert!(snap.custom_rules[0].verification.contains("未验证"));
        assert_eq!(snap.replacement_count, 1);
        let exported = parse_ui_pack(&build_project_pack(&state).unwrap()).unwrap();
        assert_eq!(exported.mappings, vec![mapping]);
        assert_eq!(exported.replacements, replacements);
        state.replacements.clear();
        // A missing target remains visible and in the rule list; core validation errors.
        assert_eq!(export_assets(&state).unwrap().1.len(), 1);
        assert!(build_project_pack(&state).is_err());
    }

    #[test]
    fn templates_are_not_replacements_and_incomplete_declarations_cannot_export() {
        let mut state = UiState::default();
        state.quickapps.push(quickapp("ng.example.app", false));
        assert_eq!(replacement_count(&state), 0);
        assert_eq!(replacement_bytes(&state), 0);
        assert!(
            build_project_pack(&state)
                .unwrap_err()
                .contains("尚未替换图标")
        );
        state.quickapps.clear();
        assert!(export_assets(&state).unwrap().0.is_empty());
    }

    #[test]
    fn imported_app_declarations_and_custom_canopus_mapping_round_trip() {
        let mut state = UiState::default();
        let bytes = app_icons::canopus_template();
        let canopus = Mapping {
            source: app_icons::CANOPUS_SOURCE.into(),
            destination: "custom/manager.bin".into(),
        };
        let declaration = QuickappIcon {
            package: "ng.example.app".into(),
            destination: "custom/quick.bin".into(),
        };
        import_assets(
            &mut state,
            BTreeMap::from([
                (canopus.destination.clone(), bytes.clone()),
                (declaration.destination.clone(), bytes.clone()),
                ("image.bin".into(), bytes),
            ]),
            vec![
                canopus.clone(),
                Mapping {
                    source: "/resource/image.bin".into(),
                    destination: "image.bin".into(),
                },
            ],
            vec![declaration.clone()],
        );
        assert_eq!(state.replacements.len(), 1);
        assert_eq!(replacement_count(&state), 3);
        assert!(state.quickapps[0].template.is_some());
        let unpacked = crpack::parse_crpack(&build_project_pack(&state).unwrap()).unwrap();
        assert_eq!(unpacked.quickapp_icons, vec![declaration]);
        assert!(unpacked.mappings.contains(&canopus));
        assert!(
            unpacked
                .mappings
                .iter()
                .any(|mapping| mapping.source == "/resource/image.bin")
        );
        assert!(
            !unpacked
                .mappings
                .iter()
                .any(|mapping| mapping.source == "/resource/custom/quick.bin")
        );
    }

    #[test]
    fn canonical_quickapp_mapping_import_normalizes_once() {
        let mut state = UiState::default();
        let declaration = QuickappIcon {
            package: "ng.example.app".into(),
            destination: "icons/example.bin".into(),
        };
        import_assets(
            &mut state,
            BTreeMap::from([(
                declaration.destination.clone(),
                app_icons::canopus_template(),
            )]),
            vec![Mapping {
                source: format!("@quickapp-icon/{}", declaration.package),
                destination: declaration.destination.clone(),
            }],
            vec![declaration.clone()],
        );
        assert_eq!(state.quickapps.len(), 1);
        assert!(state.mappings.is_empty());
        assert!(state.replacements.is_empty());
        let unpacked = crpack::parse_crpack(&build_project_pack(&state).unwrap()).unwrap();
        assert!(unpacked.mappings.is_empty());
        assert_eq!(unpacked.quickapp_icons, vec![declaration]);
    }

    #[test]
    fn mapping_only_quickapp_pack_becomes_one_declaration_on_import() {
        let declaration = QuickappIcon {
            package: "ng.example.app".into(),
            destination: "icons/example.bin".into(),
        };
        let replacements = BTreeMap::from([(
            declaration.destination.clone(),
            app_icons::canopus_template(),
        )]);
        let package = crpack::build_crpack_with_icons(
            &PackOptions {
                theme_id: "corona",
                name: "Icons",
                version: None,
                version_code: None,
                author: None,
                description: None,
                target: None,
                replacements: &replacements,
                backgrounds: None,
                calendar: None,
            },
            &[Mapping {
                source: format!("@quickapp-icon/{}", declaration.package),
                destination: declaration.destination.clone(),
            }],
            &[],
        )
        .unwrap();
        let unpacked = crpack::parse_crpack(&package).unwrap();
        let mut state = UiState::default();
        import_assets(
            &mut state,
            unpacked.replacements,
            unpacked.mappings,
            unpacked.quickapp_icons,
        );
        assert_eq!(state.quickapps.len(), 1);
        assert_eq!(replacement_count(&state), 1);
        let unpacked = crpack::parse_crpack(&build_project_pack(&state).unwrap()).unwrap();
        assert_eq!(unpacked.quickapp_icons, vec![declaration]);
        assert!(unpacked.mappings.is_empty());
    }

    #[test]
    fn firmware_workspace_reset_retains_all_assets_templates_and_mappings() {
        let mut state = UiState::default();
        let bytes = app_icons::canopus_template();
        set_resource_replacement(&mut state, "image.bin", bytes.clone());
        state.canopus = Some(IconAsset::new(bytes));
        state.quickapps.push(quickapp("ng.example.app", true));
        state.mappings.push(Mapping {
            source: app_icons::CANOPUS_SOURCE.into(),
            destination: state.canopus_destination.clone(),
        });
        reset_firmware_resource_edits(&mut state);
        assert_eq!(state.replacements.len(), 1);
        assert_eq!(replacement_count(&state), 3);
        assert!(state.quickapps[0].template.is_some());
        assert_eq!(state.mappings.len(), 2);
        assert!(build_project_pack(&state).is_ok());
    }

    #[test]
    fn shared_app_destinations_clone_once_and_export_all_declarations() {
        let mut state = UiState::default();
        let bytes = app_icons::canopus_template();
        let destination = "shared/icon.bin".to_string();
        let canopus = Mapping {
            source: app_icons::CANOPUS_SOURCE.into(),
            destination: destination.clone(),
        };
        let declarations = ["ng.example.one", "ng.example.two"]
            .map(|package| QuickappIcon {
                package: package.into(),
                destination: destination.clone(),
            })
            .to_vec();
        import_assets(
            &mut state,
            BTreeMap::from([(destination.clone(), bytes.clone())]),
            vec![canopus.clone()],
            declarations.clone(),
        );
        assert!(state.replacements.is_empty());
        assert_eq!(replacement_count(&state), 1);
        assert_eq!(replacement_bytes(&state), bytes.len());
        assert_eq!(icon_replacement_count(&state), 1);
        let first = state.quickapps[0].asset.as_ref().unwrap();
        let second = state.quickapps[1].asset.as_ref().unwrap();
        assert!(Arc::ptr_eq(&first.bytes, &second.bytes));
        assert!(Arc::ptr_eq(
            &first.bytes,
            &state.canopus.as_ref().unwrap().bytes
        ));
        let unpacked = parse_ui_pack(&build_project_pack(&state).unwrap()).unwrap();
        assert_eq!(unpacked.replacements.len(), 1);
        assert_eq!(unpacked.quickapp_icons, declarations);
        assert_eq!(unpacked.mappings, vec![canopus]);
    }

    #[test]
    fn shared_application_file_backed_by_firmware_mapping_is_preserved_and_updated() {
        let mut state = UiState::default();
        let bytes = app_icons::canopus_template();
        let destination = "shared.bin".to_string();
        let mappings = vec![
            Mapping {
                source: "/resource/original.bin".into(),
                destination: destination.clone(),
            },
            Mapping {
                source: app_icons::CANOPUS_SOURCE.into(),
                destination: destination.clone(),
            },
        ];
        import_assets(
            &mut state,
            BTreeMap::from([(destination.clone(), bytes)]),
            mappings.clone(),
            vec![QuickappIcon {
                package: "ng.example.app".into(),
                destination: destination.clone(),
            }],
        );
        assert!(state.replacements.contains_key(&destination));
        assert_eq!(replacement_count(&state), 1);
        let snap = snapshot(&mut state);
        assert_eq!(snap.replacement_count, 1);
        assert_eq!(snap.firmware_replacement_count, 0);
        assert_eq!(snap.custom_rules.len(), 1);
        assert_eq!(snap.custom_rules[0].source, "/resource/original.bin");
        assert_eq!(snap.icon_replacement_count, 1);
        let mut edited = app_icons::canopus_template();
        edited[12] = 255;
        set_shared_icon_asset(&mut state, &destination, edited.clone(), false);
        assert_eq!(state.replacements[&destination], edited);
        assert_eq!(
            state.quickapps[0].asset.as_ref().unwrap().bytes.as_slice(),
            edited
        );
        let unpacked = parse_ui_pack(&build_project_pack(&state).unwrap()).unwrap();
        assert_eq!(unpacked.replacements.len(), 1);
        assert_eq!(unpacked.mappings, mappings);
        assert_eq!(unpacked.replacements[&destination], edited);
    }

    #[test]
    fn unused_imported_files_remain_unmapped_even_with_new_sibling_replacements() {
        let mut state = UiState::default();
        let mapped = Mapping {
            source: "/resource/original.bin".into(),
            destination: "icons/mapped.bin".into(),
        };
        import_assets(
            &mut state,
            BTreeMap::from([
                ("icons/unused.bin".into(), vec![1]),
                ("icons/mapped.bin".into(), vec![2]),
            ]),
            vec![mapped.clone()],
            vec![],
        );
        let unchanged = parse_ui_pack(&build_project_pack(&state).unwrap()).unwrap();
        assert_eq!(unchanged.mappings, vec![mapped.clone()]);
        assert_eq!(unchanged.replacements.len(), 2);
        state
            .replacements
            .insert("icons/unreferenced.bin".into(), vec![9]);
        assert_eq!(export_assets(&state).unwrap().1, vec![mapped.clone()]);
        set_resource_replacement(&mut state, "icons/a.bin", vec![3]);
        set_resource_replacement(&mut state, "icons/b.bin", vec![4]);
        let edited = parse_ui_pack(&build_project_pack(&state).unwrap()).unwrap();
        assert_eq!(edited.replacements.len(), 5);
        assert!(edited.mappings.contains(&mapped));
        assert_eq!(edited.mappings.len(), 3);
        assert!(
            edited
                .mappings
                .iter()
                .any(|mapping| mapping.source == "/resource/icons/a.bin")
        );
        assert!(
            edited
                .mappings
                .iter()
                .any(|mapping| mapping.source == "/resource/icons/b.bin")
        );
        assert!(
            !edited
                .mappings
                .iter()
                .any(|mapping| mapping_covers(mapping, "icons/unused.bin"))
        );
    }

    #[test]
    fn firmware_first_attach_and_reload_retain_imported_and_authored_rules() {
        let mut state = UiState::default();
        let canopus = Mapping {
            source: app_icons::CANOPUS_SOURCE.into(),
            destination: "canopus.bin".into(),
        };
        import_assets(
            &mut state,
            BTreeMap::from([
                ("image.bin".into(), vec![1]),
                ("canopus.bin".into(), app_icons::canopus_template()),
            ]),
            vec![
                Mapping {
                    source: "/resource/stale.bin".into(),
                    destination: "image.bin".into(),
                },
                canopus.clone(),
            ],
            vec![],
        );
        state.firmware = Some(test_firmware(b"first"));
        reset_firmware_resource_edits(&mut state);
        assert_eq!(state.mappings.len(), 2);
        assert!(state.imported_paths.contains("image.bin"));
        assert_eq!(state.replacements["image.bin"], vec![1]);
        set_resource_replacement(&mut state, "app/icons/test.bin", vec![2]);
        state.custom_draft = CustomDraft {
            source: "/system/custom.bin".into(),
            bytes: Some(Arc::new(vec![3])),
            ..CustomDraft::default()
        };
        commit_custom_rule(&mut state).unwrap();
        let before = export_assets(&state).unwrap();
        state.firmware = Some(test_firmware(b"second"));
        reset_firmware_resource_edits(&mut state);
        let after = export_assets(&state).unwrap();
        assert_eq!(before, after);
        let unpacked = parse_ui_pack(&build_project_pack(&state).unwrap()).unwrap();
        assert!(unpacked.mappings.contains(&canopus));
        assert!(
            unpacked
                .mappings
                .iter()
                .any(|rule| rule.source == "/resource/stale.bin")
        );
        assert!(
            unpacked
                .mappings
                .iter()
                .any(|rule| rule.source == "/system/custom.bin")
        );
    }

    #[test]
    fn icon_input_size_is_rejected_before_decoding_valid_bin_with_oversized_tail() {
        let state = UiState::default();
        let mut input = app_icons::canopus_template();
        input.resize(MAX_ICON_BYTES + 1, 0);
        assert!(
            validate_icon_input(&state, None, IconPick::Binary, input.len())
                .unwrap_err()
                .contains("单个图标上传")
        );
        assert!(validate_icon_input(&state, None, IconPick::Png, input.len()).is_err());
        assert!(validate_icon_input(&state, None, IconPick::Template, input.len()).is_err());
    }

    #[test]
    fn template_and_replacement_budgets_are_independent_and_subtract_previous_size() {
        let mut state = UiState {
            quickapps: vec![
                quickapp("ng.example.one", false),
                quickapp("ng.example.two", false),
            ],
            canopus: Some(IconAsset::new(vec![0; 8])),
            ..UiState::default()
        };
        // Small payloads make the arithmetic boundary test cheap; format validation occurs
        // only after this preflight in the upload path.
        state.quickapps[0].template = Some(Arc::new(vec![0; 32]));
        state.quickapps[1].template = Some(Arc::new(vec![0; 64]));
        state.replacements.insert("resource.bin".into(), vec![0; 4]);
        assert_eq!(template_bytes(&state), 96);
        assert_eq!(replacement_bytes(&state), 12);
        assert!(
            validate_icon_update(
                &state,
                Some("ng.example.one"),
                IconPick::Template,
                MAX_ICON_BYTES - 64
            )
            .is_ok()
        );
        assert!(
            validate_icon_update(
                &state,
                Some("ng.example.one"),
                IconPick::Template,
                MAX_ICON_BYTES - 63
            )
            .unwrap_err()
            .contains("模板总大小")
        );
        assert!(validate_icon_update(&state, None, IconPick::Binary, MAX_ICON_BYTES - 4).is_ok());
        assert!(validate_icon_update(&state, None, IconPick::Binary, MAX_ICON_BYTES - 3).is_err());
        assert!(validate_icon_input(&state, None, IconPick::Png, MAX_ICON_BYTES).is_ok());
    }

    #[test]
    fn extracted_names_use_the_resource_leaf_and_png_extension() {
        assert_eq!(resource_file_name("app/icons/confirm.bin"), "confirm.bin");
        assert_eq!(png_file_name("confirm.bin"), "confirm.png");
        assert_eq!(png_file_name("icon"), "icon.png");
        let name = resource_file_name(N67_ALARM);
        assert_eq!(name, "alarm.rle");
        assert_eq!(file_extension(&name).as_deref(), Some("rle"));
        assert_eq!(png_file_name(&name), "alarm.png");
    }

    #[test]
    fn file_extension_ignores_dotfiles_and_normalizes_case() {
        assert_eq!(file_extension("confirm.BIN"), Some("bin".into()));
        assert_eq!(file_extension(".hidden"), None);
    }

    #[test]
    fn format_firmware_name_truncates_long_names_with_ellipsis() {
        assert_eq!(format_firmware_name("short.bin"), "short.bin");
        let exact_28 = "1234567890123456789012345678";
        assert_eq!(format_firmware_name(exact_28), exact_28);

        let long_name = "miwear.watch.p67tc_v3.101.043_full_a4ce8564.bin";
        assert_eq!(
            format_firmware_name(long_name),
            "miwear.watch.p…a4ce8564.bin"
        );
    }

    #[test]
    fn editor_default_builds_pack_with_default_version_code() {
        let mut state = UiState::default();
        state
            .replacements
            .insert("app/icon.bin".into(), vec![1, 2, 3]);
        let bytes = build_project_pack(&state).unwrap();
        let unpacked = parse_ui_pack(&bytes).unwrap();
        assert_eq!(unpacked.version.as_deref(), Some("1.0.0"));
        assert_eq!(unpacked.version_code, Some(1));
    }

    #[test]
    fn editor_version_code_change_and_validation() {
        let mut state = UiState::default();
        state
            .replacements
            .insert("app/icon.bin".into(), vec![1, 2, 3]);

        // Custom valid integer
        state.version_code = "42".into();
        let bytes = build_project_pack(&state).unwrap();
        let unpacked = parse_ui_pack(&bytes).unwrap();
        assert_eq!(unpacked.version_code, Some(42));

        // Empty string -> None
        state.version_code = "  ".into();
        let bytes = build_project_pack(&state).unwrap();
        let unpacked = parse_ui_pack(&bytes).unwrap();
        assert_eq!(unpacked.version_code, None);

        // Invalid cases
        for invalid in ["-1", "abc", "1.5", "9007199254740992"] {
            state.version_code = invalid.into();
            assert!(
                build_project_pack(&state).is_err(),
                "should reject invalid versionCode: {invalid}"
            );
        }
    }

    #[test]
    fn editor_import_restores_version_code() {
        let replacements = BTreeMap::from([("app/icon.bin".into(), vec![1, 2, 3])]);
        let pack = crpack::build_crpack(&PackOptions {
            theme_id: "corona",
            name: "Test",
            version: Some("2.0.0"),
            version_code: Some(123),
            author: None,
            description: None,
            target: None,
            replacements: &replacements,
            backgrounds: None,
            calendar: None,
        })
        .unwrap();

        let unpacked = parse_ui_pack(&pack).unwrap();
        let mut state = UiState::default();
        state.theme_id = unpacked.theme_id;
        state.pack_name = unpacked.name;
        state.version = unpacked.version.unwrap_or_default();
        state.version_code = unpacked
            .version_code
            .map(|v| v.to_string())
            .unwrap_or_default();
        assert_eq!(state.version, "2.0.0");
        assert_eq!(state.version_code, "123");
    }

    #[test]
    fn editor_backgrounds_and_calendar_export_and_import() {
        let mut state = UiState::default();
        state
            .replacements
            .insert("app/icon.bin".into(), vec![1, 2, 3]);
        state.backgrounds.launcher = BgModeDraft::Blur;
        state.backgrounds.control_center = BgModeDraft::Image {
            image_path: "backgrounds/controlCenter.bin".into(),
            bytes: Some(Arc::new(vec![10, 20, 30])),
            preview_uri: None,
        };
        state.calendar.enabled = true;
        state.calendar.day = CalendarItemDraft::Text {
            x: 5,
            y: 35,
            align: crpack::CalendarAlign::Center,
            size: 28,
            color: "#00FFCC".into(),
        };

        let bytes = build_project_pack(&state).unwrap();
        let unpacked = parse_ui_pack(&bytes).unwrap();
        assert_eq!(
            unpacked.backgrounds,
            Some(crpack::BackgroundsDeclaration {
                launcher: Some(crpack::BackgroundSetting::Blur),
                control_center: Some(crpack::BackgroundSetting::Image {
                    image: "backgrounds/controlCenter.bin".into()
                }),
                notifications: None,
                widgets: None,
            })
        );
        assert!(unpacked.calendar.is_some());

        // Import test
        let mut restored = UiState::default();
        import_feature_assets(
            &mut restored,
            unpacked.backgrounds,
            unpacked.calendar,
            &unpacked.replacements,
        );
        assert_eq!(restored.backgrounds.launcher, BgModeDraft::Blur);
        assert!(matches!(
            restored.backgrounds.control_center,
            BgModeDraft::Image { ref image_path, .. } if image_path == "backgrounds/controlCenter.bin"
        ));
        assert!(restored.calendar.enabled);
        assert_eq!(
            restored.calendar.day,
            CalendarItemDraft::Text {
                x: 5,
                y: 35,
                align: crpack::CalendarAlign::Center,
                size: 28,
                color: "#00FFCC".into(),
            }
        );
    }

    #[test]
    fn custom_rule_search_filters_rules_members_and_unmapped_assets() {
        let mut state = UiState::default();
        state.mappings = vec![
            Mapping {
                source: "/resource/other.bin".into(),
                destination: "custom/other.bin".into(),
            },
            Mapping {
                source: "/resource/app/".into(),
                destination: "app/".into(),
            },
        ];
        state
            .replacements
            .insert("custom/other.bin".into(), vec![1]);
        state
            .replacements
            .insert("app/common/icon/charging.bin".into(), vec![2, 3]);
        state
            .replacements
            .insert("app/common/icon/lock.bin".into(), vec![4, 5, 6]);
        state
            .replacements
            .insert("orphan/charging_extra.bin".into(), vec![7]);
        state
            .replacements
            .insert("orphan/unrelated.bin".into(), vec![8]);

        // Empty query returns everything.
        let snap_all = snapshot(&mut state);
        let (rules, unmapped) = filter_custom_rules(
            &snap_all.custom_rules,
            &snap_all.unmapped_assets,
            &snap_all.custom_search_query,
        );
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[1].1.len(), 2);
        assert_eq!(unmapped.len(), 2);

        // Searching for a member filename keeps only the directory rule and the matching member,
        // while preserving the original rule index and also filtering unmapped assets.
        state.custom_search_query = "  CHARGING  ".into();
        let snap_member = snapshot(&mut state);
        assert_eq!(snap_member.custom_search_query, "  CHARGING  ");
        let (rules, unmapped) = filter_custom_rules(
            &snap_member.custom_rules,
            &snap_member.unmapped_assets,
            &snap_member.custom_search_query,
        );
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].0.index, 1);
        assert_eq!(rules[0].1.len(), 1);
        assert_eq!(rules[0].1[0].0, "app/common/icon/charging.bin");
        assert_eq!(unmapped.len(), 1);
        assert_eq!(unmapped[0].0, "orphan/charging_extra.bin");

        // Searching by directory rule source keeps all its members.
        state.custom_search_query = "/resource/app/".into();
        let snap_dir = snapshot(&mut state);
        let (rules, unmapped) = filter_custom_rules(
            &snap_dir.custom_rules,
            &snap_dir.unmapped_assets,
            &snap_dir.custom_search_query,
        );
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].1.len(), 2);
        assert!(unmapped.is_empty());

        // Non-matching query returns empty filtered lists while leaving state intact.
        state.custom_search_query = "nonexistent_asset_xyz".into();
        let snap_none = snapshot(&mut state);
        let (rules, unmapped) = filter_custom_rules(
            &snap_none.custom_rules,
            &snap_none.unmapped_assets,
            &snap_none.custom_search_query,
        );
        assert!(rules.is_empty());
        assert!(unmapped.is_empty());
        assert_eq!(snap_none.custom_rules.len(), 2);
        assert_eq!(snap_none.unmapped_assets.len(), 2);
    }
}
