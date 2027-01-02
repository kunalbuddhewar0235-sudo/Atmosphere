//! Touch-operated Vulkan diagnostics UI for the Rust NativeActivity shell.
//!
//! The renderer emits one bounded colored-geometry batch using the core's
//! bootstrap passthrough shader. Text is a tiny built-in bitmap font; no Java,
//! WebView, desktop windowing, or external font files are required.

use ash::vk;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;
use crate::guest_gpu_memory_map::GuestGpuBufferIdentity;
use crate::guest_memory::{GuestMemory, Permissions, PAGE_SIZE};
use crate::guest_memory_pools::{
    GuestMemoryPoolError, GuestMemoryPoolPlan, GuestMemoryPools,
    APPLET_GAMEPLAY_DEFAULT_BYTES, APPLET_GAMEPLAY_MIN_BYTES,
    MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
};
use crate::maxwell_vulkan_graphics_pipeline::{
    GuestBufferUploadSpec, StagedGraphicsDraw, StagedGraphicsDrawBatch,
    VulkanDrawCommandPlan,
};

pub const UI_WIDTH: f32 = 960.0;
pub const UI_HEIGHT: f32 = 540.0;
const MAX_LOG_ENTRIES: usize = 128;
const MAX_LOG_MESSAGE_BYTES: usize = 1024;
const MAX_UI_VERTICES: usize = 60_000;
const UI_PIPELINE_COMPATIBILITY_KEY: u64 = 0x5045_414E_5554_5301;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DiagnosticTab {
    #[default]
    Dashboard,
    Tests,
    Memory,
    Gpu,
    Logs,
    Reports,
}

impl DiagnosticTab {
    pub const ALL: [Self; 6] = [
        Self::Dashboard, Self::Tests, Self::Memory,
        Self::Gpu, Self::Logs, Self::Reports,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Dashboard => "DASHBOARD",
            Self::Tests => "TESTS",
            Self::Memory => "MEMORY",
            Self::Gpu => "GPU",
            Self::Logs => "LOGS",
            Self::Reports => "REPORTS",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagnosticTestState {
    NotRun,
    Passed,
    Failed,
    Skipped,
}

impl DiagnosticTestState {
    const fn label(self) -> &'static str {
        match self {
            Self::NotRun => "NOT RUN",
            Self::Passed => "PASS",
            Self::Failed => "FAIL",
            Self::Skipped => "SKIP",
        }
    }

    const fn color(self) -> [f32; 4] {
        match self {
            Self::NotRun => [0.48, 0.53, 0.62, 1.0],
            Self::Passed => [0.20, 0.78, 0.48, 1.0],
            Self::Failed => [0.96, 0.28, 0.28, 1.0],
            Self::Skipped => [0.86, 0.66, 0.25, 1.0],
        }
    }
}

#[derive(Clone, Debug)]
pub struct DiagnosticTestResult {
    pub id: &'static str,
    pub title: &'static str,
    pub state: DiagnosticTestState,
    pub detail: String,
    pub elapsed_micros: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagnosticLogLevel {
    Trace,
    Info,
    Warning,
    Error,
}

impl DiagnosticLogLevel {
    const fn label(self) -> &'static str {
        match self {
            Self::Trace => "TRACE",
            Self::Info => "INFO",
            Self::Warning => "WARN",
            Self::Error => "ERROR",
        }
    }

    const fn color(self) -> [f32; 4] {
        match self {
            Self::Trace => [0.48, 0.56, 0.68, 1.0],
            Self::Info => [0.76, 0.82, 0.90, 1.0],
            Self::Warning => [0.94, 0.69, 0.24, 1.0],
            Self::Error => [0.98, 0.32, 0.32, 1.0],
        }
    }
}

#[derive(Clone, Debug)]
pub struct DiagnosticLogEntry {
    pub sequence: u64,
    pub level: DiagnosticLogLevel,
    pub message: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiagnosticPoolUsage {
    pub application_used_bytes: u64,
    pub application_limit_bytes: u64,
    pub applet_used_bytes: u64,
    pub applet_limit_bytes: u64,
    pub system_core_used_bytes: u64,
    pub system_core_limit_bytes: u64,
    pub system_mod_asset_used_bytes: u64,
    pub system_mod_asset_limit_bytes: u64,
    pub emergency_borrowed_bytes: u64,
    pub emergency_borrow_limit_bytes: u64,
    pub aggregate_used_bytes: u64,
    pub aggregate_limit_bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiagnosticEnvironment {
    pub vulkan_ready: bool,
    pub swapchain_ready: bool,
    pub swapchain_width: u32,
    pub swapchain_height: u32,
    pub swapchain_images: u32,
    pub device_name: String,
    pub gpu_manager_ready: bool,
    pub gpu_budget_bytes: u64,
    pub gpu_used_bytes: u64,
    pub gpu_memory_total_bytes: u64,
    pub gpu_memory_available_bytes: u64,
    pub gpu_memory_host_reserve_bytes: u64,
    pub gpu_requested_budget_bytes: u64,
    pub gpu_manager_detail: String,
    pub gpu_probe_complete: bool,
    pub gpu_probe_passed: bool,
    pub gpu_probe_detail: String,
    pub guest_title_active: bool,
    pub guest_memory_pools: Option<DiagnosticPoolUsage>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagnosticUiAction {
    None,
    RunAllTests,
    RunTest(&'static str),
    OpenFolderPicker,
    SaveLogsToFolder,
    CancelFolderPicker,
    OpenTitlePicker,
    CancelTitlePicker,
    SkipTitleKeys,
    StartTitle,
    StopTitle,
    ClearLogs,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagnosticUiError {
    AllocationFailure,
    TooManyVertices,
    TooManyIndices,
    ArithmeticOverflow,
    InvalidFrame,
}

#[derive(Debug)]
struct Geometry {
    vertices: Vec<[f32; 7]>,
    indices: Vec<u16>,
}

impl Geometry {
    fn new() -> Self {
        Self { vertices: Vec::new(), indices: Vec::new() }
    }

    fn rect(
        &mut self,
        x: f32, y: f32, width: f32, height: f32,
        color: [f32; 4],
    ) -> Result<(), DiagnosticUiError> {
        if width <= 0.0 || height <= 0.0 {
            return Ok(());
        }
        let next = self.vertices.len().checked_add(4)
            .ok_or(DiagnosticUiError::ArithmeticOverflow)?;
        if next > MAX_UI_VERTICES || next > u16::MAX as usize {
            return Err(DiagnosticUiError::TooManyVertices);
        }
        self.vertices.try_reserve(4).map_err(|_| DiagnosticUiError::AllocationFailure)?;
        self.indices.try_reserve(6).map_err(|_| DiagnosticUiError::AllocationFailure)?;
        let x0 = (x / UI_WIDTH) * 2.0 - 1.0;
        let x1 = ((x + width) / UI_WIDTH) * 2.0 - 1.0;
        // Vulkan uses a framebuffer origin at the upper-left with a
        // positive-height viewport. NDC -1 therefore maps to the top edge;
        // increasing logical UI y must increase framebuffer y.
        let y0 = (y / UI_HEIGHT) * 2.0 - 1.0;
        let y1 = ((y + height) / UI_HEIGHT) * 2.0 - 1.0;
        let base = u16::try_from(self.vertices.len())
            .map_err(|_| DiagnosticUiError::TooManyVertices)?;
        self.vertices.push([x0, y0, 0.0, color[0], color[1], color[2], color[3]]);
        self.vertices.push([x1, y0, 0.0, color[0], color[1], color[2], color[3]]);
        self.vertices.push([x1, y1, 0.0, color[0], color[1], color[2], color[3]]);
        self.vertices.push([x0, y1, 0.0, color[0], color[1], color[2], color[3]]);
        self.indices.extend_from_slice(&[
            base, base + 1, base + 2,
            base, base + 2, base + 3,
        ]);
        Ok(())
    }

    fn text(
        &mut self,
        mut x: f32,
        mut y: f32,
        text: &str,
        scale: f32,
        color: [f32; 4],
        max_width: f32,
    ) -> Result<(), DiagnosticUiError> {
        // At the logical UI scale, one bitmap-font pixel was sub-physical-
        // pixel on the phone. Scale the glyph itself and its layout budget
        // together so labels remain readable without changing their anchors.
        let scale = scale * 2.0;
        let max_width = max_width * 2.0;
        let start_x = x;
        for character in text.chars() {
            if character == '\n' {
                x = start_x;
                y += 9.0 * scale;
                continue;
            }
            let glyph = glyph_rows(character);
            if x + 6.0 * scale > start_x + max_width {
                break;
            }
            for (row_index, row) in glyph.iter().copied().enumerate() {
                for column in 0..5 {
                    if (row & (1 << (4 - column))) != 0 {
                        self.rect(
                            x + column as f32 * scale,
                            y + row_index as f32 * scale,
                            scale * 0.96,
                            scale * 0.96,
                            color,
                        )?;
                    }
                }
            }
            x += 6.0 * scale;
        }
        Ok(())
    }

    fn finish(self) -> Result<StagedGraphicsDrawBatch, DiagnosticUiError> {
        if self.vertices.is_empty() || self.indices.is_empty() {
            return Err(DiagnosticUiError::InvalidFrame);
        }
        let vertex_bytes_len = self.vertices.len().checked_mul(28)
            .ok_or(DiagnosticUiError::ArithmeticOverflow)?;
        let vertex_aligned = vertex_bytes_len.checked_add(15)
            .ok_or(DiagnosticUiError::ArithmeticOverflow)? & !15;
        let index_bytes_len = self.indices.len().checked_mul(2)
            .ok_or(DiagnosticUiError::ArithmeticOverflow)?;
        let total = vertex_aligned.checked_add(index_bytes_len)
            .ok_or(DiagnosticUiError::ArithmeticOverflow)?;
        let mut staging_bytes = Vec::new();
        staging_bytes.try_reserve_exact(total)
            .map_err(|_| DiagnosticUiError::AllocationFailure)?;
        staging_bytes.resize(total, 0);

        let mut vertex_offset = 0usize;
        for vertex in &self.vertices {
            for component in vertex {
                staging_bytes[vertex_offset..vertex_offset + 4]
                    .copy_from_slice(&component.to_le_bytes());
                vertex_offset += 4;
            }
        }
        let mut index_offset = vertex_aligned;
        for index in &self.indices {
            staging_bytes[index_offset..index_offset + 2]
                .copy_from_slice(&index.to_le_bytes());
            index_offset += 2;
        }

        let identity = GuestGpuBufferIdentity {
            memory_handle: 0,
            allocation_generation: 0,
            allocation_offset: 0,
        };
        let vertex_upload = GuestBufferUploadSpec {
            binding_id: Some(0),
            descriptor_binding: None,
            gpu_address: 0,
            byte_len: vertex_bytes_len as u64,
            staging_offset: 0,
            identity,
            content_revision: 0,
        };
        let index_upload = GuestBufferUploadSpec {
            binding_id: None,
            descriptor_binding: None,
            gpu_address: 0,
            byte_len: index_bytes_len as u64,
            staging_offset: vertex_aligned as u64,
            identity,
            content_revision: 0,
        };
        let element_count = u32::try_from(self.indices.len())
            .map_err(|_| DiagnosticUiError::TooManyIndices)?;
        let plan = VulkanDrawCommandPlan {
            compatibility_key: UI_PIPELINE_COMPATIBILITY_KEY,
            topology: vk::PrimitiveTopology::TRIANGLE_LIST,
            indexed: true,
            index_type: Some(vk::IndexType::UINT16),
            first_vertex_or_index: 0,
            element_count,
            bindings: vec![vk::VertexInputBindingDescription {
                binding: 0,
                stride: 28,
                input_rate: vk::VertexInputRate::VERTEX,
            }],
            attributes: vec![
                vk::VertexInputAttributeDescription {
                    location: 0,
                    binding: 0,
                    format: vk::Format::R32G32B32_SFLOAT,
                    offset: 0,
                },
                vk::VertexInputAttributeDescription {
                    location: 1,
                    binding: 0,
                    format: vk::Format::R32G32B32A32_SFLOAT,
                    offset: 12,
                },
            ],
            vertex_uploads: vec![vertex_upload],
            index_upload: Some(index_upload),
            constant_buffer_uploads: Vec::new(),
            total_staging_bytes: total as u64,
        };
        Ok(StagedGraphicsDrawBatch {
            draws: vec![StagedGraphicsDraw {
                plan,
                upload_offset: 0,
                guest_shaders: None,
            }],
            staging_bytes,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TitlePickerMode {
    Package,
    UpdatePackage,
    ProdKeys,
    TitleKeys,
}

impl TitlePickerMode {
    const fn title(self) -> &'static str {
        match self {
            Self::Package => "SELECT BASE NSP PACKAGE",
            Self::UpdatePackage => "SELECT UPDATE NSP (OPTIONAL)",
            Self::ProdKeys => "SELECT PROD.KEYS",
            Self::TitleKeys => "SELECT TITLE.KEYS (OPTIONAL)",
        }
    }

    const fn file_label(self) -> &'static str {
        match self {
            Self::Package | Self::UpdatePackage => "NSP",
            Self::ProdKeys => "PROD.KEYS",
            Self::TitleKeys => "TITLE.KEYS",
        }
    }
}

#[derive(Clone, Debug)]
struct TitlePickerEntry {
    path: PathBuf,
    is_directory: bool,
}

fn title_picker_directory_error(error: &std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        "STORAGE ACCESS DENIED. ENABLE ALL FILES ACCESS FOR PEANUTS ATMOSPHERE IN SETTINGS > APPS > SPECIAL APP ACCESS, THEN REOPEN THE PICKER.".to_owned()
    } else {
        format!("CANNOT READ FOLDER: {error}")
    }
}

#[derive(Debug)]
pub struct DiagnosticUiModel {
    selected_tab: DiagnosticTab,
    tests: Vec<DiagnosticTestResult>,
    logs: Vec<DiagnosticLogEntry>,
    next_log_sequence: u64,
    dropped_log_entries: u64,
    revision: u64,
    environment: DiagnosticEnvironment,
    status_message: String,
    export_path: Option<String>,
    folder_picker_open: bool,
    folder_root: PathBuf,
    folder_path: PathBuf,
    folder_entries: Vec<PathBuf>,
    folder_scroll: usize,
    folder_error: Option<String>,
    title_picker_open: bool,
    title_picker_root: PathBuf,
    title_picker_path: PathBuf,
    title_picker_entries: Vec<TitlePickerEntry>,
    title_picker_scroll: usize,
    title_picker_error: Option<String>,
    title_picker_mode: TitlePickerMode,
    selected_title_package: Option<PathBuf>,
    selected_update_package: Option<PathBuf>,
    selected_prod_keys: Option<PathBuf>,
    selected_title_keys: Option<PathBuf>,
    title_launch_pending: bool,
    title_launch_status: String,
}

impl Default for DiagnosticUiModel {
    fn default() -> Self {
        let mut tests = Vec::new();
        let _ = tests.try_reserve_exact(6);
        tests.push(DiagnosticTestResult {
            id: "core-self-check", title: "RUST CORE SELF-CHECK",
            state: DiagnosticTestState::NotRun, detail: String::new(), elapsed_micros: 0,
        });
        tests.push(DiagnosticTestResult {
            id: "memory-pools", title: "4 GIB MEMORY POOL ACCOUNTING",
            state: DiagnosticTestState::NotRun, detail: String::new(), elapsed_micros: 0,
        });
        tests.push(DiagnosticTestResult {
            id: "vulkan-swapchain", title: "VULKAN DEVICE AND SWAPCHAIN",
            state: DiagnosticTestState::NotRun, detail: String::new(), elapsed_micros: 0,
        });
        tests.push(DiagnosticTestResult {
            id: "guest-gpu-memory", title: "NATIVE GPU MEMORY MANAGER",
            state: DiagnosticTestState::NotRun, detail: String::new(), elapsed_micros: 0,
        });
        tests.push(DiagnosticTestResult {
            id: "pool-pressure", title: "POOL PRESSURE AND ROLLBACK",
            state: DiagnosticTestState::NotRun, detail: String::new(), elapsed_micros: 0,
        });
        tests.push(DiagnosticTestResult {
            id: "active-title-pools", title: "ACTIVE TITLE MEMORY POOLS",
            state: DiagnosticTestState::NotRun, detail: String::new(), elapsed_micros: 0,
        });
        Self {
            selected_tab: DiagnosticTab::Dashboard,
            tests,
            logs: Vec::new(),
            next_log_sequence: 0,
            dropped_log_entries: 0,
            revision: 1,
            environment: DiagnosticEnvironment::default(),
            status_message: "TAP RUN ALL TESTS TO START".to_owned(),
            export_path: None,
            folder_picker_open: false,
            folder_root: PathBuf::from("/storage/emulated/0"),
            folder_path: PathBuf::from("/storage/emulated/0"),
            folder_entries: Vec::new(),
            folder_scroll: 0,
            folder_error: None,
            title_picker_open: false,
            title_picker_root: PathBuf::from("/storage/emulated/0"),
            title_picker_path: PathBuf::from("/storage/emulated/0"),
            title_picker_entries: Vec::new(),
            title_picker_scroll: 0,
            title_picker_error: None,
            title_picker_mode: TitlePickerMode::Package,
            selected_title_package: None,
            selected_update_package: None,
            selected_prod_keys: None,
            selected_title_keys: None,
            title_launch_pending: false,
            title_launch_status: "NO TITLE SELECTED".to_owned(),
        }
    }
}

impl DiagnosticUiModel {
    pub fn selected_tab(&self) -> DiagnosticTab { self.selected_tab }
    pub fn revision(&self) -> u64 { self.revision }
    pub fn tests(&self) -> &[DiagnosticTestResult] { &self.tests }
    pub fn logs(&self) -> &[DiagnosticLogEntry] { &self.logs }
    pub fn dropped_log_entries(&self) -> u64 { self.dropped_log_entries }
    pub fn environment(&self) -> &DiagnosticEnvironment { &self.environment }
    pub fn export_path(&self) -> Option<&str> { self.export_path.as_deref() }
    pub fn folder_picker_open(&self) -> bool { self.folder_picker_open }
    pub fn selected_export_directory(&self) -> &Path { &self.folder_path }
    pub fn folder_path(&self) -> &Path { &self.folder_path }
    pub fn title_picker_open(&self) -> bool { self.title_picker_open }
    pub fn selected_title_package(&self) -> Option<&Path> { self.selected_title_package.as_deref() }
    pub fn selected_update_package(&self) -> Option<&Path> { self.selected_update_package.as_deref() }
    pub fn selected_prod_keys(&self) -> Option<&Path> { self.selected_prod_keys.as_deref() }
    pub fn selected_title_keys(&self) -> Option<&Path> { self.selected_title_keys.as_deref() }
    pub fn title_launch_pending(&self) -> bool { self.title_launch_pending }
    pub fn title_can_start(&self) -> bool {
        !self.title_launch_pending
            && !self.environment.guest_title_active
            && self.selected_title_package.is_some()
            && self.selected_prod_keys.is_some()
    }

    pub fn title_launch_started(&mut self) {
        self.title_launch_pending = true;
        self.title_launch_status = "AUTHENTICATING TITLE PACKAGE".to_owned();
        self.touch_revision();
    }

    pub fn title_launch_finished(&mut self, success: bool, detail: &str) {
        self.title_launch_pending = false;
        self.title_launch_status = detail.to_owned();
        if success {
            self.push_log(DiagnosticLogLevel::Info, detail);
        } else {
            self.push_log(DiagnosticLogLevel::Error, detail);
        }
        self.touch_revision();
    }

    /// Update the visible message without changing whether a worker is pending.
    /// Use this for blocked UI actions while authentication or a title is active.
    pub fn title_launch_notice(&mut self, detail: &str) {
        self.title_launch_status = detail.to_owned();
        self.push_log(DiagnosticLogLevel::Warning, detail);
        self.touch_revision();
    }

    pub fn title_session_stopped(&mut self, detail: &str) {
        self.title_launch_pending = false;
        self.title_launch_status = detail.to_owned();
        self.push_log(DiagnosticLogLevel::Info, detail);
        self.touch_revision();
    }

    pub fn open_title_picker(&mut self) {
        self.open_title_picker_at(PathBuf::from("/storage/emulated/0"));
    }

    fn open_title_picker_at(&mut self, root: PathBuf) {
        self.title_picker_open = true;
        self.title_picker_mode = TitlePickerMode::Package;
        self.title_picker_scroll = 0;
        self.title_picker_error = None;
        self.selected_title_package = None;
        self.selected_update_package = None;
        self.selected_prod_keys = None;
        self.selected_title_keys = None;
        match root.canonicalize() {
            Ok(root) => {
                self.title_picker_root = root.clone();
                self.title_picker_path = root;
                self.refresh_title_picker_entries();
            }
            Err(error) => {
                self.title_picker_root = root.clone();
                self.title_picker_path = root;
                self.title_picker_entries.clear();
                self.title_picker_error = Some(title_picker_directory_error(&error));
            }
        }
        self.touch_revision();
    }

    fn title_picker_file_matches(&self, path: &Path) -> bool {
        let name = path.file_name().and_then(|value| value.to_str())
            .unwrap_or_default().to_ascii_lowercase();
        match self.title_picker_mode {
            TitlePickerMode::Package | TitlePickerMode::UpdatePackage => name.ends_with(".nsp"),
            TitlePickerMode::ProdKeys => name == "prod.keys",
            TitlePickerMode::TitleKeys => name == "title.keys",
        }
    }

    fn refresh_title_picker_entries(&mut self) {
        let read_dir = match std::fs::read_dir(&self.title_picker_path) {
            Ok(entries) => entries,
            Err(error) => {
                self.title_picker_entries.clear();
                self.title_picker_error = Some(title_picker_directory_error(&error));
                self.title_picker_scroll = 0;
                self.touch_revision();
                return;
            }
        };
        const MAXIMUM_DIRECTORY_SCAN_ENTRIES: usize = 4096;
        let mut entries = Vec::new();
        let mut scanned_entries = 0usize;
        for entry in read_dir {
            scanned_entries = scanned_entries.saturating_add(1);
            if scanned_entries > MAXIMUM_DIRECTORY_SCAN_ENTRIES {
                self.title_picker_error = Some(
                    "DIRECTORY SCAN LIMITED TO 4096 ITEMS; OPEN A SUBFOLDER TO NARROW THE SEARCH"
                        .to_owned(),
                );
                break;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => continue,
            };
            let name = entry.file_name();
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(_) => continue,
            };
            if file_type.is_dir() {
                if name == "Android" {
                    continue;
                }
            } else if !file_type.is_file() || !self.title_picker_file_matches(&entry.path()) {
                continue;
            }
            if entries.len() >= 512 {
                self.title_picker_error = Some("LIST LIMITED TO 512 ITEMS IN THIS FOLDER".to_owned());
                break;
            }
            if entries.try_reserve(1).is_err() {
                self.title_picker_error = Some("NOT ENOUGH MEMORY TO LIST FILES".to_owned());
                break;
            }
            entries.push(TitlePickerEntry { path: entry.path(), is_directory: file_type.is_dir() });
        }
        entries.sort_by(|left, right| {
            right.is_directory.cmp(&left.is_directory).then_with(|| {
                left.path.file_name().cmp(&right.path.file_name())
            })
        });
        self.title_picker_entries = entries;
        self.title_picker_scroll = self.title_picker_scroll
            .min(self.title_picker_entries.len().saturating_sub(7));
        if self.title_picker_entries.is_empty() && self.title_picker_error.is_none() {
            self.title_picker_error = Some(match self.title_picker_mode {
                TitlePickerMode::Package => "NO BASE NSP FILES OR SUBFOLDERS HERE".to_owned(),
                TitlePickerMode::UpdatePackage => "NO UPDATE NSP FILES; YOU MAY SKIP THIS STEP".to_owned(),
                TitlePickerMode::ProdKeys => "PROD.KEYS NOT FOUND IN THIS FOLDER".to_owned(),
                TitlePickerMode::TitleKeys => "TITLE.KEYS NOT FOUND; YOU MAY SKIP THIS STEP".to_owned(),
            });
        }
        self.touch_revision();
    }

    fn enter_title_picker_entry(&mut self, visible_index: usize) {
        let index = self.title_picker_scroll.saturating_add(visible_index);
        let Some(entry) = self.title_picker_entries.get(index).cloned() else { return; };
        match entry.path.canonicalize() {
            Ok(path) if !path.starts_with(&self.title_picker_root) => {
                self.title_picker_error = Some("ITEM IS OUTSIDE SHARED STORAGE ROOT".to_owned());
                self.touch_revision();
            }
            Ok(path) if entry.is_directory => {
                self.title_picker_path = path;
                self.title_picker_scroll = 0;
                self.title_picker_error = None;
                self.refresh_title_picker_entries();
            }
            Ok(path) => {
                match self.title_picker_mode {
                    TitlePickerMode::Package => {
                        self.selected_title_package = Some(path);
                        self.selected_update_package = None;
                        self.selected_prod_keys = None;
                        self.selected_title_keys = None;
                        self.title_picker_mode = TitlePickerMode::UpdatePackage;
                        self.title_picker_error = Some("OPTIONAL UPDATE NSP: SELECT ONE OR SKIP".to_owned());
                        self.refresh_title_picker_entries();
                    }
                    TitlePickerMode::UpdatePackage => {
                        self.selected_update_package = Some(path);
                        self.title_picker_mode = TitlePickerMode::ProdKeys;
                        self.title_picker_error = Some("NOW SELECT PROD.KEYS".to_owned());
                        self.refresh_title_picker_entries();
                    }
                    TitlePickerMode::ProdKeys => {
                        self.selected_prod_keys = Some(path);
                        self.selected_title_keys = None;
                        self.title_picker_mode = TitlePickerMode::TitleKeys;
                        self.title_picker_error = Some("TITLE.KEYS IS OPTIONAL; SELECT IT OR SKIP".to_owned());
                        self.refresh_title_picker_entries();
                    }
                    TitlePickerMode::TitleKeys => {
                        self.selected_title_keys = Some(path);
                        self.title_picker_open = false;
                        self.title_picker_error = None;
                        self.title_launch_status = "TITLE PACKAGE AND KEYS SELECTED".to_owned();
                        self.touch_revision();
                    }
                }
            }
            Err(error) => {
                self.title_picker_error = Some(format!("CANNOT OPEN ITEM: {error}"));
                self.touch_revision();
            }
        }
    }

    fn title_picker_parent(&mut self) {
        if self.title_picker_path == self.title_picker_root { return; }
        let Some(parent) = self.title_picker_path.parent() else { return; };
        if parent.starts_with(&self.title_picker_root) {
            self.title_picker_path = parent.to_path_buf();
            self.title_picker_scroll = 0;
            self.title_picker_error = None;
            self.refresh_title_picker_entries();
        }
    }

    fn cancel_title_picker(&mut self) {
        self.title_picker_open = false;
        self.title_picker_error = None;
        self.touch_revision();
    }

    fn skip_optional_title_selection(&mut self) {
        match self.title_picker_mode {
            TitlePickerMode::UpdatePackage => {
                self.selected_update_package = None;
                self.title_picker_mode = TitlePickerMode::ProdKeys;
                self.title_picker_error = Some("UPDATE NSP OMITTED; NOW SELECT PROD.KEYS".to_owned());
                self.refresh_title_picker_entries();
            }
            TitlePickerMode::TitleKeys => {
                self.selected_title_keys = None;
                self.title_picker_open = false;
                self.title_picker_error = None;
                self.title_launch_status = "TITLE.KEYS OMITTED; PROD.KEYS SELECTED".to_owned();
                self.touch_revision();
            }
            TitlePickerMode::Package | TitlePickerMode::ProdKeys => {}
        }
    }

    pub fn title_selection_summary(&self) -> String {
        let package = self.selected_title_package.as_deref()
            .and_then(Path::file_name).and_then(|name| name.to_str()).unwrap_or("NOT SELECTED");
        let update = self.selected_update_package.as_deref()
            .and_then(Path::file_name).and_then(|name| name.to_str()).unwrap_or("NONE");
        let prod = self.selected_prod_keys.as_deref()
            .and_then(Path::file_name).and_then(|name| name.to_str()).unwrap_or("NOT SELECTED");
        let title = self.selected_title_keys.as_deref()
            .and_then(Path::file_name).and_then(|name| name.to_str()).unwrap_or("OPTIONAL");
        format!("BASE: {package}  /  UPDATE: {update}  /  PROD: {prod}  /  TITLE: {title}")
    }

    fn touch_revision(&mut self) {
        self.revision = self.revision.saturating_add(1);
    }

    pub fn select_tab(&mut self, tab: DiagnosticTab) {
        if self.selected_tab != tab {
            self.selected_tab = tab;
            self.touch_revision();
        }
    }

    pub fn update_environment(&mut self, mut environment: DiagnosticEnvironment) {
        // Runtime snapshots refresh more often than the user-triggered GPU
        // probe. Keep the last probe result across those snapshots.
        if !environment.gpu_probe_complete && self.environment.gpu_probe_complete {
            environment.gpu_probe_complete = true;
            environment.gpu_probe_passed = self.environment.gpu_probe_passed;
            environment.gpu_probe_detail = self.environment.gpu_probe_detail.clone();
        }
        if self.environment != environment {
            self.environment = environment;
            self.touch_revision();
        }
    }

    pub fn reset_gpu_memory_probe(&mut self) {
        self.environment.gpu_probe_complete = false;
        self.environment.gpu_probe_passed = false;
        self.environment.gpu_probe_detail.clear();
        if let Some(test) = self.tests.iter_mut().find(|test| test.id == "guest-gpu-memory") {
            test.state = DiagnosticTestState::NotRun;
            test.detail.clear();
            test.elapsed_micros = 0;
        }
        self.touch_revision();
    }

    pub fn push_log(&mut self, level: DiagnosticLogLevel, message: &str) {
        let mut end = message.len().min(MAX_LOG_MESSAGE_BYTES);
        while !message.is_char_boundary(end) { end -= 1; }
        let mut owned = String::new();
        if owned.try_reserve_exact(end).is_err() {
            self.dropped_log_entries = self.dropped_log_entries.saturating_add(1);
            return;
        }
        owned.push_str(&message[..end]);
        if self.logs.len() == MAX_LOG_ENTRIES {
            self.logs.remove(0);
            self.dropped_log_entries = self.dropped_log_entries.saturating_add(1);
        }
        if self.logs.try_reserve(1).is_err() {
            self.dropped_log_entries = self.dropped_log_entries.saturating_add(1);
            return;
        }
        self.next_log_sequence = self.next_log_sequence.saturating_add(1);
        self.logs.push(DiagnosticLogEntry {
            sequence: self.next_log_sequence,
            level,
            message: owned,
        });
        self.touch_revision();
    }

    pub fn clear_logs(&mut self) {
        self.logs.clear();
        self.dropped_log_entries = 0;
        self.push_log(DiagnosticLogLevel::Info, "LOG HISTORY CLEARED");
        self.touch_revision();
    }

    pub fn run_all_tests(&mut self) {
        let ids = [
            "core-self-check", "memory-pools", "pool-pressure",
            "active-title-pools", "vulkan-swapchain",
        ];
        for id in ids {
            self.run_test(id);
        }
        let passed = self.passed_count();
        let failed = self.failed_count();
        let skipped = self.skipped_count();
        self.status_message = format!(
            "TEST RUN COMPLETE: {passed} PASS / {failed} FAIL / {skipped} SKIP",
        );
        self.push_log(DiagnosticLogLevel::Info, &self.status_message.clone());
        self.touch_revision();
    }

    pub fn run_test(&mut self, id: &str) {
        let started = Instant::now();
        let result = match id {
            "core-self-check" => {
                if crate::peanuts_rust_core_self_check() == 1 {
                    (DiagnosticTestState::Passed, "ALL REGISTERED RUST CORE ABI CHECKS PASSED")
                } else {
                    (DiagnosticTestState::Failed, "RUST CORE ABI SELF-CHECK FAILED")
                }
            }
            "memory-pools" => self.run_memory_pool_check(),
            "pool-pressure" => self.run_pool_pressure_check(),
            "active-title-pools" => self.run_active_title_pool_check(),
            "vulkan-swapchain" => {
                if self.environment.vulkan_ready && self.environment.swapchain_ready
                    && self.environment.swapchain_width > 0
                    && self.environment.swapchain_height > 0
                {
                    (DiagnosticTestState::Passed, "VULKAN DEVICE AND ACTIVE SWAPCHAIN VERIFIED")
                } else if !self.environment.vulkan_ready {
                    (DiagnosticTestState::Failed, "VULKAN DEVICE IS NOT INITIALIZED")
                } else {
                    (DiagnosticTestState::Failed, "VULKAN SWAPCHAIN IS NOT READY")
                }
            }
            "guest-gpu-memory" => (
                DiagnosticTestState::Failed,
                "GPU PROBE MUST RUN THROUGH THE ACTIVE VULKAN DEVICE",
            ),
            _ => (DiagnosticTestState::Skipped, "UNKNOWN DIAGNOSTIC TEST"),
        };
        let elapsed_micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        if let Some(test) = self.tests.iter_mut().find(|test| test.id == id) {
            test.state = result.0;
            test.detail.clear();
            let _ = test.detail.try_reserve_exact(result.1.len());
            test.detail.push_str(result.1);
            test.elapsed_micros = elapsed_micros;
            self.status_message = format!("{}: {}", test.title, result.0.label());
            let level = if result.0 == DiagnosticTestState::Passed {
                DiagnosticLogLevel::Info
            } else if result.0 == DiagnosticTestState::Failed {
                DiagnosticLogLevel::Error
            } else {
                DiagnosticLogLevel::Warning
            };
            self.push_log(level, &self.status_message.clone());
            self.touch_revision();
        }
    }

    /// Record the result of the Android-shell probe that exercises the
    /// actual Vulkan-backed manager. The core model cannot fabricate a pass:
    /// the shell must allocate, write, flush, read back and release a buffer.
    pub fn record_gpu_memory_probe(
        &mut self,
        result: Result<String, String>,
        elapsed_micros: u64,
    ) {
        let (state, detail, level) = match result {
            Ok(detail) => (
                DiagnosticTestState::Passed,
                detail,
                DiagnosticLogLevel::Info,
            ),
            Err(detail) => (
                DiagnosticTestState::Failed,
                detail,
                DiagnosticLogLevel::Error,
            ),
        };
        self.environment.gpu_probe_complete = true;
        self.environment.gpu_probe_passed = state == DiagnosticTestState::Passed;
        self.environment.gpu_probe_detail = detail.clone();
        if let Some(test) = self.tests.iter_mut().find(|test| test.id == "guest-gpu-memory") {
            test.state = state;
            test.detail = detail.clone();
            test.elapsed_micros = elapsed_micros;
            self.status_message = format!("{}: {}", test.title, state.label());
        }
        self.push_log(level, &format!("NATIVE GPU MEMORY PROBE: {detail}"));
        self.update_test_run_summary();
        self.touch_revision();
    }

    pub fn update_test_run_summary(&mut self) {
        self.status_message = format!(
            "TEST RUN COMPLETE: {} PASS / {} FAIL / {} SKIP",
            self.passed_count(), self.failed_count(), self.skipped_count(),
        );
        self.push_log(DiagnosticLogLevel::Info, &self.status_message.clone());
        self.touch_revision();
    }

    fn run_fragmented_guest_memory_check(pools: &GuestMemoryPools) -> bool {
        let mut memory = match GuestMemory::new_with_pools(64 * 1024, pools.clone()) {
            Ok(memory) => memory,
            Err(_) => return false,
        };
        let base = 0x0300_0000u64;

        // Create eight separated one-page mappings, then remove every other
        // mapping. The holes are deliberately non-uniform when they are reused.
        for index in 0..8usize {
            let address = base + (index as u64) * 3 * PAGE_SIZE as u64;
            if memory.map(address, PAGE_SIZE, Permissions::READ_WRITE, None).is_err() {
                return false;
            }
            let payload = [0x30u8.wrapping_add(index as u8); PAGE_SIZE];
            if memory.write(address, &payload).is_err() {
                return false;
            }
        }
        for index in (1..8usize).step_by(2) {
            let address = base + (index as u64) * 3 * PAGE_SIZE as u64;
            if memory.unmap(address).is_err() {
                return false;
            }
        }

        // Reuse each odd hole for a two-page mapping. This exercises sorted
        // region metadata, sparse page commit, recycled pages and live neighbors.
        for index in (1..8usize).step_by(2) {
            let address = base + (index as u64) * 3 * PAGE_SIZE as u64;
            if memory.map(address, PAGE_SIZE * 2, Permissions::READ_WRITE, None).is_err() {
                return false;
            }
            let payload = [0x70u8.wrapping_add(index as u8); PAGE_SIZE * 2];
            if memory.write(address, &payload).is_err() {
                return false;
            }
            let mut readback = [0u8; PAGE_SIZE * 2];
            if memory.read(address, &mut readback).is_err() || readback != payload {
                return false;
            }
        }

        // The four original even mappings must remain intact after the
        // fragmented unmap/remap sequence.
        for index in (0..8usize).step_by(2) {
            let address = base + (index as u64) * 3 * PAGE_SIZE as u64;
            let expected = [0x30u8.wrapping_add(index as u8); PAGE_SIZE];
            let mut readback = [0u8; PAGE_SIZE];
            if memory.read(address, &mut readback).is_err() || readback != expected {
                return false;
            }
        }
        if memory.committed_bytes() != (PAGE_SIZE * 12) as u64
            || pools.snapshot().application_gameplay_used_bytes != (PAGE_SIZE * 12) as u64
        {
            return false;
        }
        for index in 0..8usize {
            let address = base + (index as u64) * 3 * PAGE_SIZE as u64;
            if memory.unmap(address).is_err() {
                return false;
            }
        }
        if memory.committed_bytes() != 0
            || memory.cached_backing_bytes() != (PAGE_SIZE * 12) as u64
            || memory.trim_cached_backing_pages() != (PAGE_SIZE * 12) as u64
            || pools.snapshot().application_gameplay_used_bytes != 0
        {
            return false;
        }
        true
    }

    fn run_active_title_pool_check(&self) -> (DiagnosticTestState, &'static str) {
        if !self.environment.guest_title_active {
            return (
                DiagnosticTestState::Skipped,
                "NO ACTIVE TITLE SESSION; LAUNCH A TITLE THEN RUN THIS TEST",
            );
        }
        let Some(pools) = self.environment.guest_memory_pools else {
            return (
                DiagnosticTestState::Failed,
                "ACTIVE TITLE SESSION HAS NO READABLE MEMORY-POOL SNAPSHOT",
            );
        };
        let accounted = pools.application_used_bytes
            .checked_add(pools.applet_used_bytes)
            .and_then(|value| value.checked_add(pools.system_core_used_bytes))
            .and_then(|value| value.checked_add(pools.system_mod_asset_used_bytes));
        let within_limits = pools.application_limit_bytes > 0
            && pools.applet_limit_bytes > 0
            && pools.system_core_limit_bytes > 0
            && pools.system_mod_asset_limit_bytes > 0
            && pools.emergency_borrow_limit_bytes <= pools.application_limit_bytes
            && pools.emergency_borrowed_bytes <= pools.emergency_borrow_limit_bytes
            && pools.application_used_bytes <= pools.application_limit_bytes
            && pools.applet_used_bytes <= pools.applet_limit_bytes
            && pools.system_core_used_bytes <= pools.system_core_limit_bytes
            && pools.system_mod_asset_used_bytes <= pools.system_mod_asset_limit_bytes
            && pools.aggregate_used_bytes <= pools.aggregate_limit_bytes;
        if !within_limits || accounted != Some(pools.aggregate_used_bytes) {
            return (
                DiagnosticTestState::Failed,
                "LIVE TITLE POOL LIMIT OR AGGREGATE ACCOUNTING INVARIANT FAILED",
            );
        }
        (
            DiagnosticTestState::Passed,
            "LIVE TITLE POOL SNAPSHOT VALID; ALL POOLS WITHIN LIMITS AND AGGREGATE ACCOUNTING MATCHES",
        )
    }

    fn run_memory_pool_check(&self) -> (DiagnosticTestState, &'static str) {
        let plan = match GuestMemoryPoolPlan::calculate(
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        ) {
            Ok(plan) => plan,
            Err(_) => return (DiagnosticTestState::Failed, "4 GIB GUEST MEMORY PLAN REJECTED"),
        };
        let pools = match GuestMemoryPools::try_new(plan) {
            Ok(pools) => pools,
            Err(_) => return (DiagnosticTestState::Failed, "POOL LEDGER ALLOCATION FAILED"),
        };

        // Exercise the actual sparse guest-memory implementation rather than
        // only its reservation ledger. A 3-page RW mapping commits no backing
        // until the guest writes, then releases all three leases on unmap.
        let mut guest_memory = match GuestMemory::new_with_pools(
            64 * 1024,
            pools.clone(),
        ) {
            Ok(memory) => memory,
            Err(_) => return (DiagnosticTestState::Failed, "POOL-BOUND GUEST MEMORY CONSTRUCTION FAILED"),
        };
        let guest_base = 0x0100_0000;
        if guest_memory.map(
            guest_base,
            PAGE_SIZE * 3,
            Permissions::READ_WRITE,
            None,
        ).is_err() {
            return (DiagnosticTestState::Failed, "THREE-PAGE GUEST VIRTUAL MAPPING FAILED");
        }
        let guest_payload = [0xA5u8; PAGE_SIZE * 3];
        if guest_memory.write(guest_base, &guest_payload).is_err() {
            return (DiagnosticTestState::Failed, "LAZY GUEST PHYSICAL PAGE COMMIT FAILED");
        }
        if guest_memory.committed_bytes() != (PAGE_SIZE * 3) as u64
            || pools.snapshot().application_gameplay_used_bytes != (PAGE_SIZE * 3) as u64
        {
            return (DiagnosticTestState::Failed, "GUEST BACKING PAGES WERE NOT CHARGED TO APPLICATION POOL");
        }
        let mut guest_readback = [0u8; PAGE_SIZE * 3];
        if guest_memory.read(guest_base, &mut guest_readback).is_err()
            || guest_readback != guest_payload
        {
            return (DiagnosticTestState::Failed, "GUEST PHYSICAL PAGE READBACK MISMATCH");
        }
        if guest_memory.unmap(guest_base).is_err()
            || guest_memory.committed_bytes() != 0
            || guest_memory.cached_backing_bytes() != (PAGE_SIZE * 3) as u64
            || pools.snapshot().application_gameplay_used_bytes != (PAGE_SIZE * 3) as u64
        {
            return (DiagnosticTestState::Failed, "GUEST PHYSICAL PAGES WERE NOT RETAINED IN THE REUSE CACHE AFTER UNMAP");
        }
        if guest_memory.trim_cached_backing_pages() != (PAGE_SIZE * 3) as u64
            || pools.snapshot().application_gameplay_used_bytes != 0
        {
            return (DiagnosticTestState::Failed, "GUEST PAGE CACHE TRIM DID NOT RELEASE APPLICATION-POOL LEASES");
        }
        drop(guest_memory);

        if !Self::run_fragmented_guest_memory_check(&pools) {
            return (DiagnosticTestState::Failed, "FRAGMENTED 12-PAGE REMAP, NEIGHBOR PRESERVATION OR RECLAMATION FAILED");
        }

        let applet = match pools.allocate_applet_buffer(4096) {
            Ok(buffer) => buffer,
            Err(_) => return (DiagnosticTestState::Failed, "APPLET POOL 4 KIB ALLOCATION FAILED"),
        };
        let system = match pools.reserve_system_temporary(4096) {
            Ok(reservation) => reservation,
            Err(_) => return (DiagnosticTestState::Failed, "SYSTEM POOL 4 KIB RESERVATION FAILED"),
        };
        let during = pools.snapshot();
        let expected = 8192;
        if during.total_used_bytes != expected {
            return (DiagnosticTestState::Failed, "POOL LEDGER DID NOT ACCOUNT FOR BOTH RESERVATIONS");
        }
        drop(system);
        drop(applet);
        if pools.snapshot().total_used_bytes != 0 {
            return (DiagnosticTestState::Failed, "POOL LEASES DID NOT RELEASE AFTER DROP");
        }
        (DiagnosticTestState::Passed, "4 GIB PLAN, 3 LAZY PAGES CHARGED/READ BACK, FRAGMENTED 12-PAGE REMAP AND NEIGHBOR PRESERVATION VERIFIED, CACHE TRIM RECLAIMED, APPLET/SYSTEM VERIFIED")
    }

    /// Exercises the same live pool ledger used by the title runtime. These
    /// are bounded reservations (Application/System) plus a small Applet
    /// pressure probe; this does not claim to simulate Android LMK pressure.
    fn run_pool_pressure_check(&self) -> (DiagnosticTestState, &'static str) {
        let plan = match GuestMemoryPoolPlan::calculate(
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        ) {
            Ok(plan) => plan,
            Err(_) => return (DiagnosticTestState::Failed, "4 GIB PRESSURE PLAN REJECTED"),
        };
        let pools = match GuestMemoryPools::try_new(plan) {
            Ok(pools) => pools,
            Err(_) => return (DiagnosticTestState::Failed, "POOL LEDGER CREATION FAILED"),
        };

        let application = match pools.reserve_application_page(plan.application_gameplay_bytes) {
            Ok(lease) => lease,
            Err(_) => return (DiagnosticTestState::Failed, "APPLICATION POOL COULD NOT REACH ITS CONFIGURED LIMIT"),
        };
        if pools.reserve_application_page(1).err() != Some(GuestMemoryPoolError::PoolExhausted) {
            return (DiagnosticTestState::Failed, "APPLICATION POOL DID NOT REJECT OVER-LIMIT RESERVATION");
        }
        drop(application);
        if pools.snapshot().application_gameplay_used_bytes != 0 {
            return (DiagnosticTestState::Failed, "APPLICATION RESERVATION DID NOT ROLL BACK ON DROP");
        }

        let system = match pools.reserve_system_core(plan.system_core_bytes) {
            Ok(lease) => lease,
            Err(_) => return (DiagnosticTestState::Failed, "SYSTEM CORE POOL COULD NOT REACH ITS CONFIGURED LIMIT"),
        };
        if pools.reserve_system_temporary(1).err() != Some(GuestMemoryPoolError::PoolExhausted) {
            return (DiagnosticTestState::Failed, "SYSTEM CORE DID NOT REJECT OVER-LIMIT RESERVATION");
        }
        drop(system);
        if pools.snapshot().system_core_used_bytes != 0 {
            return (DiagnosticTestState::Failed, "SYSTEM CORE RESERVATION DID NOT ROLL BACK ON DROP");
        }

        let applet_probe = match pools.allocate_applet_buffer(4096) {
            Ok(buffer) => buffer,
            Err(_) => return (DiagnosticTestState::Failed, "APPLET PRESSURE PROBE ALLOCATION FAILED"),
        };
        if pools.apply_low_memory_pressure().is_err() {
            return (DiagnosticTestState::Failed, "APPLET LOW-MEMORY CLAMP REJECTED VALID LIVE ALLOCATION");
        }
        if pools.allocate_applet_buffer(APPLET_GAMEPLAY_MIN_BYTES).is_ok() {
            return (DiagnosticTestState::Failed, "APPLET LOW-MEMORY CLAMP ALLOWED AN OVER-LIMIT ALLOCATION");
        }
        drop(applet_probe);
        if pools.snapshot().applet_used_bytes != 0 {
            return (DiagnosticTestState::Failed, "APPLET PROBE DID NOT RELEASE AFTER PRESSURE");
        }
        pools.restore_applet_gameplay_limit();

        if pools.set_backing_budget_limit(64 * 1024).is_err() {
            return (DiagnosticTestState::Failed, "AGGREGATE TEST BUDGET COULD NOT BE APPLIED");
        }
        let aggregate_application = match pools.reserve_application_page(32 * 1024) {
            Ok(lease) => lease,
            Err(_) => return (DiagnosticTestState::Failed, "AGGREGATE APPLICATION RESERVATION FAILED"),
        };
        let aggregate_system = match pools.reserve_system_temporary(32 * 1024) {
            Ok(lease) => lease,
            Err(_) => return (DiagnosticTestState::Failed, "AGGREGATE SYSTEM RESERVATION FAILED"),
        };
        let at_limit = pools.snapshot();
        if at_limit.total_used_bytes != 64 * 1024 {
            return (DiagnosticTestState::Failed, "AGGREGATE ACCOUNTING DID NOT REACH EXACT TEST LIMIT");
        }
        if pools.reserve_system_temporary(1).err() != Some(GuestMemoryPoolError::PoolExhausted) {
            return (DiagnosticTestState::Failed, "AGGREGATE BACKING LIMIT DID NOT REJECT EXTRA BYTE");
        }
        drop(aggregate_system);
        drop(aggregate_application);
        let final_snapshot = pools.snapshot();
        if final_snapshot.total_used_bytes != 0 {
            return (DiagnosticTestState::Failed, "AGGREGATE RESERVATIONS DID NOT FULLY RECLAIM");
        }

        // Exercise physical host backing under a reduced resident ceiling.
        // Existing committed pages must survive pressure; only new page
        // commitment is rejected until the caller releases resident pages.
        let mut guest_memory = match GuestMemory::new_with_pools(64 * 1024, pools.clone()) {
            Ok(memory) => memory,
            Err(_) => return (DiagnosticTestState::Failed, "PRESSURE GUEST MEMORY CONSTRUCTION FAILED"),
        };
        let base = 0x0200_0000;
        if guest_memory.map(base, PAGE_SIZE * 8, Permissions::READ_WRITE, None).is_err() {
            return (DiagnosticTestState::Failed, "PRESSURE GUEST VIRTUAL MAPPING FAILED");
        }
        let retained_payload = [0x35u8; PAGE_SIZE * 3];
        if guest_memory.write(base, &retained_payload).is_err() {
            return (DiagnosticTestState::Failed, "PRESSURE BASELINE PAGE COMMIT FAILED");
        }
        let (previous_limit, applied_limit, committed) =
            guest_memory.set_backing_budget_limit((PAGE_SIZE * 2) as u64);
        if previous_limit != 64 * 1024
            || applied_limit != (PAGE_SIZE * 3) as u64
            || committed != (PAGE_SIZE * 3) as u64
        {
            return (DiagnosticTestState::Failed, "MEMORY PRESSURE DID NOT PRESERVE THE RESIDENT-PAGE FLOOR");
        }
        let rejected_page = [0x91u8; PAGE_SIZE];
        if guest_memory.write(base + (PAGE_SIZE * 3) as u64, &rejected_page)
            != Err(crate::guest_memory::MemoryError::BackingBudgetExceeded)
        {
            return (DiagnosticTestState::Failed, "MEMORY PRESSURE ALLOWED NEW BACKING ABOVE THE RETAINED-PAGE FLOOR");
        }
        let mut retained_readback = [0u8; PAGE_SIZE * 3];
        if guest_memory.read(base, &mut retained_readback).is_err()
            || retained_readback != retained_payload
        {
            return (DiagnosticTestState::Failed, "MEMORY PRESSURE DAMAGED ALREADY-COMMITTED GUEST PAGES");
        }
        if guest_memory.unmap(base).is_err()
            || guest_memory.committed_bytes() != 0
            || guest_memory.cached_backing_bytes() != (PAGE_SIZE * 3) as u64
            || pools.snapshot().application_gameplay_used_bytes != (PAGE_SIZE * 3) as u64
        {
            return (DiagnosticTestState::Failed, "PRESSURE-RETAINED PAGES WERE NOT KEPT IN THE REUSE CACHE AFTER UNMAP");
        }
        if guest_memory.trim_cached_backing_pages() != (PAGE_SIZE * 3) as u64
            || pools.snapshot().application_gameplay_used_bytes != 0
        {
            return (DiagnosticTestState::Failed, "PRESSURE PAGE CACHE TRIM DID NOT RECLAIM APPLICATION-POOL LEASES");
        }

        // Repeated four-worker contention against one aggregate 256 KiB cap.
        // Each worker holds a 128 KiB Application lease at the barrier, so
        // exactly two may succeed in every round; no thread can over-admit.
        let concurrent = match GuestMemoryPools::try_new(plan) {
            Ok(pools) => pools,
            Err(_) => return (DiagnosticTestState::Failed, "CONCURRENT POOL LEDGER CREATION FAILED"),
        };
        const CONCURRENT_LIMIT: u64 = 256 * 1024;
        const WORKERS: usize = 4;
        const ROUNDS: usize = 64;
        if concurrent.set_backing_budget_limit(CONCURRENT_LIMIT).is_err() {
            return (DiagnosticTestState::Failed, "CONCURRENT AGGREGATE LIMIT COULD NOT BE APPLIED");
        }
        let barrier = std::sync::Barrier::new(WORKERS + 1);
        let successes = std::sync::atomic::AtomicUsize::new(0);
        let failures = std::sync::atomic::AtomicUsize::new(0);
        let violated = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            for _ in 0..WORKERS {
                let worker_pools = concurrent.clone();
                let worker_barrier = &barrier;
                let worker_successes = &successes;
                let worker_failures = &failures;
                scope.spawn(move || {
                    for _ in 0..ROUNDS {
                        let lease = worker_pools.reserve_application_page(128 * 1024).ok();
                        if lease.is_some() {
                            worker_successes.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                        } else {
                            worker_failures.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                        }
                        worker_barrier.wait();
                        worker_barrier.wait();
                        drop(lease);
                    }
                });
            }
            for _ in 0..ROUNDS {
                barrier.wait();
                let snapshot = concurrent.snapshot();
                if snapshot.total_used_bytes != CONCURRENT_LIMIT
                    || snapshot.application_gameplay_used_bytes != CONCURRENT_LIMIT
                    || successes.load(std::sync::atomic::Ordering::Acquire) != 2
                    || failures.load(std::sync::atomic::Ordering::Acquire) != 2
                {
                    violated.store(true, std::sync::atomic::Ordering::Release);
                }
                successes.store(0, std::sync::atomic::Ordering::Release);
                failures.store(0, std::sync::atomic::Ordering::Release);
                barrier.wait();
            }
        });
        if violated.load(std::sync::atomic::Ordering::Acquire)
            || concurrent.snapshot().total_used_bytes != 0
        {
            return (DiagnosticTestState::Failed, "64-ROUND CONCURRENT ADMISSION EXCEEDED OR FAILED TO RECLAIM THE AGGREGATE LIMIT");
        }

        (DiagnosticTestState::Passed,
            "APPLICATION/SYSTEM EXHAUSTION, APPLET CLAMP, RESIDENT-PAGE PRESSURE, REUSE-CACHE/TRIM, ROLLBACK AND 64-ROUND FOUR-WORKER AGGREGATE ADMISSION VERIFIED")
    }

    pub fn passed_count(&self) -> usize {
        self.tests.iter().filter(|test| test.state == DiagnosticTestState::Passed).count()
    }

    pub fn failed_count(&self) -> usize {
        self.tests.iter().filter(|test| test.state == DiagnosticTestState::Failed).count()
    }

    pub fn skipped_count(&self) -> usize {
        self.tests.iter().filter(|test| test.state == DiagnosticTestState::Skipped).count()
    }

    pub fn export_text(&self) -> String {
        let mut output = String::new();
        let reserve = self.logs.len().saturating_mul(MAX_LOG_MESSAGE_BYTES + 40)
            .saturating_add(4096);
        if output.try_reserve_exact(reserve).is_err() {
            return "PEANUTS DIAGNOSTIC EXPORT FAILED: ALLOCATION FAILURE\n".to_owned();
        }
        let _ = writeln!(output, "PEANUTS ATMOSPHERE DIAGNOSTIC REPORT");
        let _ = writeln!(output, "DEVICE: {}", self.environment.device_name);
        let _ = writeln!(output, "VULKAN READY: {}", self.environment.vulkan_ready);
        let _ = writeln!(output, "SWAPCHAIN: {}x{} / {} IMAGES",
            self.environment.swapchain_width, self.environment.swapchain_height,
            self.environment.swapchain_images);
        let _ = writeln!(output, "GPU BUDGET: {} BYTES", self.environment.gpu_budget_bytes);
        let _ = writeln!(output, "GPU USED: {} BYTES", self.environment.gpu_used_bytes);
        let _ = writeln!(output, "GPU HOST MEMORY TOTAL: {} BYTES", self.environment.gpu_memory_total_bytes);
        let _ = writeln!(output, "GPU HOST MEMORY AVAILABLE: {} BYTES", self.environment.gpu_memory_available_bytes);
        let _ = writeln!(output, "GPU HOST RESERVE: {} BYTES", self.environment.gpu_memory_host_reserve_bytes);
        let _ = writeln!(output, "GPU REQUESTED BACKING BUDGET: {} BYTES", self.environment.gpu_requested_budget_bytes);
        let _ = writeln!(output, "GPU MANAGER STATUS: {}", self.environment.gpu_manager_detail);
        let _ = writeln!(output, "GPU PROBE COMPLETE: {}", self.environment.gpu_probe_complete);
        let _ = writeln!(output, "GPU PROBE RESULT: {}", if self.environment.gpu_probe_passed { "PASS" } else if self.environment.gpu_probe_complete { "FAIL" } else { "NOT RUN" });
        let _ = writeln!(output, "GPU PROBE DETAIL: {}", self.environment.gpu_probe_detail);
        if let Some(pools) = self.environment.guest_memory_pools {
            let _ = writeln!(output, "APPLICATION POOL: {} / {} BYTES", pools.application_used_bytes, pools.application_limit_bytes);
            let _ = writeln!(output, "APPLET POOL: {} / {} BYTES", pools.applet_used_bytes, pools.applet_limit_bytes);
            let _ = writeln!(output, "SYSTEM CORE POOL: {} / {} BYTES", pools.system_core_used_bytes, pools.system_core_limit_bytes);
            let _ = writeln!(output, "SYSTEM MOD/ASSET POOL: {} / {} BYTES", pools.system_mod_asset_used_bytes, pools.system_mod_asset_limit_bytes);
            let _ = writeln!(output, "EMERGENCY BORROW: {} / {} BYTES", pools.emergency_borrowed_bytes, pools.emergency_borrow_limit_bytes);
            let _ = writeln!(output, "AGGREGATE CPU BACKING: {} / {} BYTES", pools.aggregate_used_bytes, pools.aggregate_limit_bytes);
        } else if self.environment.guest_title_active {
            let _ = writeln!(output, "LIVE GUEST POOL USAGE: UNAVAILABLE (ACTIVE TITLE SNAPSHOT FAILED)");
        } else {
            let _ = writeln!(output, "LIVE GUEST POOL USAGE: UNAVAILABLE (NO ACTIVE TITLE SESSION)");
        }
        let _ = writeln!(output, "RESULTS: {} PASS / {} FAIL / {} SKIP",
            self.passed_count(), self.failed_count(), self.skipped_count());
        for test in &self.tests {
            let _ = writeln!(output, "{}: {} — {}", test.title, test.state.label(), test.detail);
        }
        let _ = writeln!(output, "\nLOGS ({} DROPPED):", self.dropped_log_entries);
        for entry in &self.logs {
            let _ = writeln!(output, "#{:06} [{}] {}", entry.sequence, entry.level.label(), entry.message);
        }
        output
    }

    pub fn open_folder_picker(&mut self) {
        self.open_folder_picker_at(PathBuf::from("/storage/emulated/0"));
    }

    fn open_folder_picker_at(&mut self, root: PathBuf) {
        self.folder_picker_open = true;
        self.folder_scroll = 0;
        self.folder_error = None;
        match root.canonicalize() {
            Ok(root) => {
                self.folder_root = root.clone();
                self.folder_path = root;
                self.refresh_folder_entries();
            }
            Err(error) => {
                self.folder_root = root.clone();
                self.folder_path = root;
                self.folder_entries.clear();
                self.folder_error = Some(format!("CANNOT OPEN STORAGE: {error}"));
            }
        }
        self.select_tab(DiagnosticTab::Logs);
        self.touch_revision();
    }

    fn refresh_folder_entries(&mut self) {
        let mut entries = Vec::new();
        let read_dir = match std::fs::read_dir(&self.folder_path) {
            Ok(entries) => entries,
            Err(error) => {
                self.folder_entries.clear();
                self.folder_error = Some(format!("CANNOT READ FOLDER: {error}"));
                self.folder_scroll = 0;
                self.touch_revision();
                return;
            }
        };
        for entry in read_dir {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => continue,
            };
            let name = entry.file_name();
            if name == "Android" {
                continue;
            }
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(_) => continue,
            };
            if !file_type.is_dir() {
                continue;
            }
            if entries.len() >= 512 {
                break;
            }
            if entries.try_reserve(1).is_err() {
                self.folder_error = Some("NOT ENOUGH MEMORY TO LIST FOLDERS".to_owned());
                break;
            }
            entries.push(entry.path());
        }
        entries.sort_by(|left, right| left.file_name().cmp(&right.file_name()));
        self.folder_entries = entries;
        self.folder_scroll = self.folder_scroll.min(self.folder_entries.len().saturating_sub(7));
        if self.folder_entries.is_empty() && self.folder_error.is_none() {
            self.folder_error = Some("NO SUBFOLDERS HERE. YOU CAN STILL SELECT THIS FOLDER.".to_owned());
        } else if !self.folder_entries.is_empty() {
            self.folder_error = None;
        }
        self.touch_revision();
    }

    fn enter_folder(&mut self, visible_index: usize) {
        let index = self.folder_scroll.saturating_add(visible_index);
        let Some(candidate) = self.folder_entries.get(index) else { return; };
        let candidate = candidate.clone();
        match candidate.canonicalize() {
            Ok(path) if path.starts_with(&self.folder_root) => {
                self.folder_path = path;
                self.folder_scroll = 0;
                self.folder_error = None;
                self.refresh_folder_entries();
            }
            Ok(_) => {
                self.folder_error = Some("FOLDER IS OUTSIDE SHARED STORAGE ROOT".to_owned());
                self.touch_revision();
            }
            Err(error) => {
                self.folder_error = Some(format!("CANNOT OPEN FOLDER: {error}"));
                self.touch_revision();
            }
        }
    }

    fn navigate_folder_parent(&mut self) {
        if self.folder_path == self.folder_root { return; }
        let Some(parent) = self.folder_path.parent() else { return; };
        if parent.starts_with(&self.folder_root) {
            self.folder_path = parent.to_path_buf();
            self.folder_scroll = 0;
            self.folder_error = None;
            self.refresh_folder_entries();
        }
    }

    fn cancel_folder_picker(&mut self) {
        self.folder_picker_open = false;
        self.folder_error = None;
        self.touch_revision();
    }

    pub fn export_succeeded(&mut self, path: &str) {
        self.export_path = Some(path.to_owned());
        self.folder_picker_open = false;
        self.folder_error = None;
        self.status_message = "LOGS SAVED TO SELECTED FOLDER".to_owned();
        self.push_log(DiagnosticLogLevel::Info, "DIAGNOSTIC REPORT SAVED TO SELECTED FOLDER");
        self.select_tab(DiagnosticTab::Logs);
        self.touch_revision();
    }

    pub fn export_failed(&mut self, detail: &str) {
        self.export_path = None;
        self.status_message = format!("LOG SAVE FAILED: {detail}");
        self.folder_error = Some(self.status_message.clone());
        self.push_log(DiagnosticLogLevel::Error, &self.status_message.clone());
        self.select_tab(DiagnosticTab::Logs);
        self.touch_revision();
    }

    pub fn handle_touch(
        &mut self,
        x: f32, y: f32, screen_width: u32, screen_height: u32,
    ) -> DiagnosticUiAction {
        if screen_width == 0 || screen_height == 0
            || !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0
        {
            return DiagnosticUiAction::None;
        }
        // Match the exact centered 16:9 Vulkan viewport. Touches in the
        // letterbox bars are not mapped onto visible controls.
        let width = screen_width as f32;
        let height = screen_height as f32;
        let (content_width, content_height) = if width * 9.0 > height * 16.0 {
            (height * 16.0 / 9.0, height)
        } else {
            (width, width * 9.0 / 16.0)
        };
        let offset_x = (width - content_width) * 0.5;
        let offset_y = (height - content_height) * 0.5;
        if x < offset_x || x >= offset_x + content_width
            || y < offset_y || y >= offset_y + content_height
        {
            return DiagnosticUiAction::None;
        }
        let px = (x - offset_x) * UI_WIDTH / content_width;
        let py = (y - offset_y) * UI_HEIGHT / content_height;

        if self.title_picker_open {
            if (165.0..205.0).contains(&py) && px < 190.0 {
                self.title_picker_parent();
                return DiagnosticUiAction::None;
            }
            if (208.0..418.0).contains(&py) {
                let visible_row = ((py - 208.0) / 30.0).floor() as usize;
                self.enter_title_picker_entry(visible_row);
                return DiagnosticUiAction::None;
            }
            if (440.0..492.0).contains(&py) {
                if px < 310.0 {
                    if matches!(self.title_picker_mode, TitlePickerMode::UpdatePackage | TitlePickerMode::TitleKeys) {
                        self.skip_optional_title_selection();
                        return DiagnosticUiAction::None;
                    }
                    self.cancel_title_picker();
                    return DiagnosticUiAction::CancelTitlePicker;
                }
                if px < 475.0 {
                    self.cancel_title_picker();
                    return DiagnosticUiAction::CancelTitlePicker;
                }
                if px < 620.0 {
                    self.title_picker_scroll = self.title_picker_scroll.saturating_sub(7);
                    self.touch_revision();
                } else if px < 760.0 {
                    let max_scroll = self.title_picker_entries.len().saturating_sub(7);
                    self.title_picker_scroll = self.title_picker_scroll.saturating_add(7).min(max_scroll);
                    self.touch_revision();
                }
            }
            return DiagnosticUiAction::None;
        }

        if self.folder_picker_open {
            if (165.0..205.0).contains(&py) && px < 190.0 {
                self.navigate_folder_parent();
                return DiagnosticUiAction::None;
            }
            if (208.0..418.0).contains(&py) {
                let visible_row = ((py - 208.0) / 30.0).floor() as usize;
                self.enter_folder(visible_row);
                return DiagnosticUiAction::None;
            }
            if (440.0..492.0).contains(&py) {
                if px < 310.0 {
                    return DiagnosticUiAction::SaveLogsToFolder;
                }
                if px < 475.0 {
                    self.cancel_folder_picker();
                    return DiagnosticUiAction::CancelFolderPicker;
                }
                if px < 620.0 {
                    self.folder_scroll = self.folder_scroll.saturating_sub(7);
                    self.touch_revision();
                } else {
                    let max_scroll = self.folder_entries.len().saturating_sub(7);
                    self.folder_scroll = self.folder_scroll.saturating_add(7).min(max_scroll);
                    self.touch_revision();
                }
            }
            return DiagnosticUiAction::None;
        }

        if (52.0..96.0).contains(&py) {
            let index = ((px - 18.0) / 155.0).floor().max(0.0) as usize;
            if let Some(tab) = DiagnosticTab::ALL.get(index).copied() {
                self.select_tab(tab);
            }
            return DiagnosticUiAction::None;
        }
        match self.selected_tab {
            DiagnosticTab::Dashboard if py >= 425.0 && py <= 492.0 => {
                if px < 208.0 { DiagnosticUiAction::RunAllTests }
                else if px < 392.0 { DiagnosticUiAction::OpenFolderPicker }
                else if px < 604.0 {
                    if self.title_launch_pending { DiagnosticUiAction::None }
                    else { DiagnosticUiAction::OpenTitlePicker }
                }
                else if self.title_launch_pending { DiagnosticUiAction::None }
                else if self.environment.guest_title_active { DiagnosticUiAction::StopTitle }
                else if self.title_can_start() { DiagnosticUiAction::StartTitle }
                else { DiagnosticUiAction::OpenTitlePicker }
            }
            DiagnosticTab::Tests => {
                if (420.0..490.0).contains(&py) && px < 250.0 {
                    return DiagnosticUiAction::RunAllTests;
                }
                if (145.0..415.0).contains(&py) {
                    let row = ((py - 145.0) / 44.0).floor() as usize;
                    return match row {
                        0 => DiagnosticUiAction::RunTest("core-self-check"),
                        1 => DiagnosticUiAction::RunTest("memory-pools"),
                        2 => DiagnosticUiAction::RunTest("vulkan-swapchain"),
                        3 => DiagnosticUiAction::RunTest("guest-gpu-memory"),
                        4 => DiagnosticUiAction::RunTest("pool-pressure"),
                        5 => DiagnosticUiAction::RunTest("active-title-pools"),
                        _ => DiagnosticUiAction::None,
                    };
                }
                DiagnosticUiAction::None
            }
            DiagnosticTab::Logs if py >= 430.0 && py <= 490.0 => {
                if px < 250.0 { DiagnosticUiAction::OpenFolderPicker }
                else if px < 470.0 { DiagnosticUiAction::ClearLogs }
                else { DiagnosticUiAction::None }
            }
            _ => DiagnosticUiAction::None,
        }
    }

    pub fn build_draw_batch(&self) -> Result<StagedGraphicsDrawBatch, DiagnosticUiError> {
        let mut g = Geometry::new();
        let white = [0.91, 0.94, 0.98, 1.0];
        let muted = [0.56, 0.63, 0.73, 1.0];
        let panel = [0.075, 0.10, 0.15, 1.0];
        let panel_alt = [0.095, 0.13, 0.19, 1.0];
        let accent = [0.23, 0.64, 0.96, 1.0];

        g.rect(0.0, 0.0, UI_WIDTH, UI_HEIGHT, [0.025, 0.036, 0.058, 1.0])?;
        g.rect(0.0, 0.0, UI_WIDTH, 48.0, [0.045, 0.066, 0.10, 1.0])?;
        g.text(24.0, 16.0, "PEANUTS ATMOSPHERE  /  DIAGNOSTICS", 2.0, white, 540.0)?;
        g.text(710.0, 17.0, "RUST NATIVE  /  VULKAN", 1.45, muted, 230.0)?;

        for (index, tab) in DiagnosticTab::ALL.iter().copied().enumerate() {
            let x = 18.0 + index as f32 * 155.0;
            let active = self.selected_tab == tab;
            g.rect(x, 56.0, 145.0, 32.0,
                if active { [0.10, 0.28, 0.43, 1.0] } else { panel })?;
            if active { g.rect(x, 85.0, 145.0, 3.0, accent)?; }
            g.text(x + 12.0, 68.0, tab.label(), 1.35,
                if active { white } else { muted }, 130.0)?;
        }

        g.rect(18.0, 102.0, 924.0, 420.0, panel)?;
        if self.title_picker_open {
            self.draw_title_picker(&mut g, white, muted, panel_alt, accent)?;
            return g.finish();
        }
        if self.folder_picker_open {
            self.draw_folder_picker(&mut g, white, muted, panel_alt, accent)?;
            g.text(28.0, 505.0, "CHOOSE A FOLDER  /  SAVE DIAGNOSTIC REPORT", 1.15, muted, 720.0)?;
            return g.finish();
        }
        match self.selected_tab {
            DiagnosticTab::Dashboard => self.draw_dashboard(&mut g, white, muted, panel_alt, accent)?,
            DiagnosticTab::Tests => self.draw_tests(&mut g, white, muted, panel_alt)?,
            DiagnosticTab::Memory => self.draw_memory(&mut g, white, muted, panel_alt, accent)?,
            DiagnosticTab::Gpu => self.draw_gpu(&mut g, white, muted, panel_alt, accent)?,
            DiagnosticTab::Logs => self.draw_logs(&mut g, white, muted, panel_alt)?,
            DiagnosticTab::Reports => self.draw_reports(&mut g, white, muted, panel_alt)?,
        }
        g.text(28.0, 505.0, "TOUCH A TAB  /  RUN TESTS  /  EXPORT LOGS", 1.25, muted, 630.0)?;
        g.text(805.0, 505.0, "60 FPS", 1.25, accent, 100.0)?;
        g.finish()
    }

    fn draw_dashboard(
        &self, g: &mut Geometry, white: [f32; 4], muted: [f32; 4],
        panel_alt: [f32; 4], accent: [f32; 4],
    ) -> Result<(), DiagnosticUiError> {
        g.text(36.0, 122.0, "RUNTIME STATUS", 1.8, white, 300.0)?;
        let statuses = [
            ("RUST CORE", "NATIVE", [0.20, 0.78, 0.48, 1.0]),
            ("VULKAN", if self.environment.vulkan_ready { "READY" } else { "WAITING" },
                if self.environment.vulkan_ready { [0.20, 0.78, 0.48, 1.0] } else { [0.86, 0.66, 0.25, 1.0] }),
            ("GUEST TITLE", if self.environment.guest_title_active { "ACTIVE" } else { "NOT LOADED" },
                if self.environment.guest_title_active { [0.20, 0.78, 0.48, 1.0] } else { muted }),
        ];
        for (index, (label, value, color)) in statuses.into_iter().enumerate() {
            let x = 36.0 + index as f32 * 292.0;
            g.rect(x, 152.0, 274.0, 82.0, panel_alt)?;
            g.text(x + 14.0, 166.0, label, 1.35, muted, 240.0)?;
            g.text(x + 14.0, 193.0, value, 2.1, color, 240.0)?;
        }
        g.text(36.0, 250.0, "LATEST TEST RESULTS", 1.45, white, 300.0)?;
        g.text(650.0, 251.0, &format!("{} PASS   {} FAIL   {} SKIP",
            self.passed_count(), self.failed_count(), self.skipped_count()), 1.12, accent, 250.0)?;
        for (index, test) in self.tests.iter().take(6).enumerate() {
            let y = 275.0 + index as f32 * 18.0;
            g.text(42.0, y, test.title, 0.98, muted, 480.0)?;
            g.text(620.0, y, test.state.label(), 0.98, test.state.color(), 100.0)?;
        }
        g.text(36.0, 390.0, &self.title_selection_summary(), 0.88, white, 875.0)?;
        g.text(36.0, 411.0, &self.title_launch_status, 0.9, accent, 875.0)?;
        g.rect(36.0, 430.0, 172.0, 48.0, [0.10, 0.32, 0.50, 1.0])?;
        g.text(49.0, 448.0, "RUN TESTS", 1.3, white, 150.0)?;
        g.rect(220.0, 430.0, 172.0, 48.0, [0.12, 0.18, 0.26, 1.0])?;
        g.text(235.0, 448.0, "SAVE LOGS", 1.25, white, 150.0)?;
        g.rect(404.0, 430.0, 200.0, 48.0, [0.12, 0.22, 0.32, 1.0])?;
        g.text(420.0, 448.0, "SELECT TITLE", 1.25, white, 170.0)?;
        g.rect(620.0, 430.0, 294.0, 48.0,
            if self.environment.guest_title_active { [0.42, 0.16, 0.16, 1.0] } else { [0.12, 0.32, 0.22, 1.0] })?;
        let title_button = if self.title_launch_pending { "LOADING TITLE..." }
            else if self.environment.guest_title_active { "STOP TITLE" }
            else if self.title_can_start() { "START TITLE SESSION" }
            else { "SELECT NSP/KEYS" };
        g.text(638.0, 448.0, title_button, 1.1, white, 260.0)?;
        Ok(())
    }

    fn draw_tests(
        &self, g: &mut Geometry, white: [f32; 4], muted: [f32; 4],
        panel_alt: [f32; 4],
    ) -> Result<(), DiagnosticUiError> {
        g.text(36.0, 122.0, "ON-DEVICE DIAGNOSTIC SUITE", 1.8, white, 480.0)?;
        for (index, test) in self.tests.iter().enumerate() {
            let y = 142.0 + index as f32 * 44.0;
            g.rect(36.0, y, 878.0, 40.0, panel_alt)?;
            g.text(52.0, y + 4.0, test.title, 1.18, white, 520.0)?;
            g.text(660.0, y + 4.0, test.state.label(), 1.25, test.state.color(), 90.0)?;
            g.text(52.0, y + 23.0, &test.detail, 0.72, muted, 790.0)?;
        }
        g.rect(36.0, 430.0, 195.0, 48.0, [0.10, 0.32, 0.50, 1.0])?;
        g.text(55.0, 448.0, "RUN ALL TESTS", 1.4, white, 170.0)?;
        g.text(270.0, 448.0, &self.status_message, 1.15, muted, 620.0)?;
        Ok(())
    }

    fn draw_memory(
        &self, g: &mut Geometry, white: [f32; 4], muted: [f32; 4],
        panel_alt: [f32; 4], accent: [f32; 4],
    ) -> Result<(), DiagnosticUiError> {
        let plan = GuestMemoryPoolPlan::calculate(
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES, APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).ok();
        g.text(36.0, 122.0, "4 GIB GUEST MEMORY POOLS", 1.8, white, 500.0)?;
        let Some(plan) = plan else {
            g.text(52.0, 170.0, "MEMORY PLAN COULD NOT BE CALCULATED", 1.4,
                [0.98, 0.32, 0.32, 1.0], 700.0)?;
            return Ok(());
        };

        let live = self.environment.guest_memory_pools;
        let rows = if let Some(snapshot) = live {
            [
                ("APPLICATION", snapshot.application_used_bytes,
                    plan.application_pool_bytes, [0.28, 0.62, 0.92, 1.0]),
                ("APPLET", snapshot.applet_used_bytes,
                    snapshot.applet_limit_bytes, [0.36, 0.72, 0.52, 1.0]),
                ("SYSTEM CORE", snapshot.system_core_used_bytes,
                    snapshot.system_core_limit_bytes, [0.86, 0.66, 0.25, 1.0]),
                ("SYSTEM MOD/ASSET", snapshot.system_mod_asset_used_bytes,
                    snapshot.system_mod_asset_limit_bytes, accent),
            ]
        } else {
            [
                ("APPLICATION LIMIT", plan.application_gameplay_bytes,
                    plan.application_gameplay_bytes, [0.28, 0.62, 0.92, 1.0]),
                ("APPLET LIMIT", plan.applet_gameplay_bytes,
                    plan.applet_gameplay_bytes, [0.36, 0.72, 0.52, 1.0]),
                ("SYSTEM CORE LIMIT", plan.system_core_bytes,
                    plan.system_core_bytes, [0.86, 0.66, 0.25, 1.0]),
                ("SYSTEM MOD/ASSET LIMIT", plan.system_mod_asset_heap_bytes,
                    plan.system_mod_asset_heap_bytes, accent),
            ]
        };
        for (index, (label, used, limit, color)) in rows.into_iter().enumerate() {
            let y = 164.0 + index as f32 * 66.0;
            g.rect(36.0, y, 878.0, 52.0, panel_alt)?;
            g.text(52.0, y + 8.0, label, 1.25, white, 360.0)?;
            let value = if live.is_some() {
                format!("{} / {} MIB", used / (1024 * 1024), limit / (1024 * 1024))
            } else {
                format!("{} MIB LIMIT", limit / (1024 * 1024))
            };
            g.text(640.0, y + 8.0, &value, 1.1, muted, 230.0)?;
            g.rect(52.0, y + 31.0, 560.0, 6.0, [0.14, 0.18, 0.24, 1.0])?;
            let fraction = if live.is_some() {
                used as f32 / limit.max(1) as f32
            } else {
                limit as f32 / MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES as f32
            }.clamp(0.0, 1.0);
            g.rect(52.0, y + 31.0, 560.0 * fraction, 6.0, color)?;
        }
        if let Some(snapshot) = live {
            g.text(52.0, 435.0, &format!(
                "TOTAL LIVE: {} / {} MIB",
                snapshot.aggregate_used_bytes / (1024 * 1024),
                snapshot.aggregate_limit_bytes / (1024 * 1024),
            ), 1.1, accent, 420.0)?;
            g.text(52.0, 463.0, &format!(
                "EMERGENCY BORROW: {} / {} MIB",
                snapshot.emergency_borrowed_bytes / (1024 * 1024),
                snapshot.emergency_borrow_limit_bytes / (1024 * 1024),
            ), 1.1, muted, 600.0)?;
        } else {
            g.text(52.0, 445.0, "CAPACITY POLICY ONLY; LIVE USAGE REQUIRES AN ACTIVE TITLE SESSION.",
                1.1, muted, 830.0)?;
            g.text(52.0, 470.0, &format!("APPLICATION EMERGENCY CEILING: {} MIB",
                plan.application_emergency_borrow_bytes / (1024 * 1024)), 1.1, accent, 550.0)?;
        }
        Ok(())
    }

    fn draw_gpu(
        &self, g: &mut Geometry, white: [f32; 4], muted: [f32; 4],
        panel_alt: [f32; 4], accent: [f32; 4],
    ) -> Result<(), DiagnosticUiError> {
        g.text(36.0, 122.0, "VULKAN / NATIVE GPU", 1.8, white, 400.0)?;
        let name = if self.environment.device_name.is_empty() {
            "DEVICE NOT QUERIED"
        } else {
            &self.environment.device_name
        };
        g.rect(36.0, 150.0, 878.0, 64.0, panel_alt)?;
        g.text(52.0, 159.0, "PHYSICAL DEVICE", 1.1, muted, 250.0)?;
        g.text(52.0, 181.0, name, 1.5, white, 820.0)?;
        let swapchain = if self.environment.swapchain_ready {
            format!("{} X {} / {} IMAGES", self.environment.swapchain_width,
                self.environment.swapchain_height, self.environment.swapchain_images)
        } else { "NOT READY".to_owned() };
        let manager = if self.environment.gpu_manager_ready { "READY" } else { "UNAVAILABLE" };
        let vulkan_state = if self.environment.vulkan_ready { "INITIALIZED" } else { "NOT INITIALIZED" };
        let host_total = format!("{} MIB", self.environment.gpu_memory_total_bytes / (1024 * 1024));
        let host_available = format!("{} MIB", self.environment.gpu_memory_available_bytes / (1024 * 1024));
        let host_reserve = format!("{} MIB", self.environment.gpu_memory_host_reserve_bytes / (1024 * 1024));
        let requested_budget = format!("{} MIB", self.environment.gpu_requested_budget_bytes / (1024 * 1024));
        let gpu_used = if self.environment.gpu_manager_ready {
            format!("{} MIB", self.environment.gpu_used_bytes / (1024 * 1024))
        } else { "UNAVAILABLE".to_owned() };
        let values: [(&str, &str); 8] = [
            ("VULKAN", vulkan_state),
            ("SWAPCHAIN", swapchain.as_str()),
            ("GPU MANAGER", manager),
            ("HOST RAM TOTAL", host_total.as_str()),
            ("HOST RAM AVAILABLE", host_available.as_str()),
            ("HOST RESERVE", host_reserve.as_str()),
            ("GPU REQUESTED / ACTIVE", requested_budget.as_str()),
            ("GPU LIVE / USED", gpu_used.as_str()),
        ];
        for (index, (label, value)) in values.iter().enumerate() {
            let y = 226.0 + index as f32 * 27.0;
            g.text(52.0, y, label, 1.0, muted, 320.0)?;
            g.text(420.0, y, value, 1.05,
                if index == 0 && self.environment.vulkan_ready { accent } else { white }, 480.0)?;
        }
        let manager_detail = if self.environment.gpu_manager_detail.is_empty() {
            "GPU MANAGER INITIALIZATION DETAIL NOT RECORDED"
        } else {
            &self.environment.gpu_manager_detail
        };
        g.text(52.0, 447.0, manager_detail, 0.78,
            if self.environment.gpu_manager_ready { muted } else { [0.98, 0.56, 0.30, 1.0] }, 835.0)?;
        if self.environment.gpu_probe_complete {
            g.text(52.0, 472.0, &self.environment.gpu_probe_detail, 0.78,
                if self.environment.gpu_probe_passed { [0.20, 0.78, 0.48, 1.0] } else { [0.98, 0.32, 0.32, 1.0] }, 835.0)?;
        } else {
            g.text(52.0, 472.0, "RUN TESTS > NATIVE GPU MEMORY MANAGER TO PROBE A REAL BUFFER.",
                0.78, muted, 835.0)?;
        }
        Ok(())
    }

    fn draw_logs(
        &self, g: &mut Geometry, white: [f32; 4], muted: [f32; 4],
        panel_alt: [f32; 4],
    ) -> Result<(), DiagnosticUiError> {
        g.text(36.0, 122.0, "LIVE DIAGNOSTIC LOG", 1.8, white, 400.0)?;
        let start = self.logs.len().saturating_sub(8);
        for (index, entry) in self.logs[start..].iter().enumerate() {
            let y = 145.0 + index as f32 * 25.0;
            g.rect(36.0, y - 5.0, 878.0, 21.0, panel_alt)?;
            g.text(48.0, y, &format!("#{:04} {}", entry.sequence, entry.level.label()),
                1.0, entry.level.color(), 115.0)?;
            g.text(176.0, y, &entry.message, 1.0, white, 400.0)?;
        }
        if let Some(path) = self.export_path.as_deref() {
            g.text(36.0, 355.0, "LAST REPORT SAVED TO:", 1.0, muted, 820.0)?;
            g.text(36.0, 381.0, path, 1.0, [0.30, 0.68, 0.98, 1.0], 820.0)?;
            g.text(36.0, 407.0, "USE SAVE LOGS TO CHOOSE A DIFFERENT FOLDER.", 0.95, muted, 820.0)?;
        } else {
            g.text(36.0, 355.0, "CHOOSE ANY ACCESSIBLE SHARED-STORAGE FOLDER.", 1.0, muted, 820.0)?;
            g.text(36.0, 383.0, "THE REPORT IS SAVED AS PEANUTS-DIAGNOSTICS.TXT.", 0.95, muted, 820.0)?;
        }
        g.rect(36.0, 440.0, 195.0, 42.0, [0.10, 0.32, 0.50, 1.0])?;
        g.text(55.0, 455.0, "SAVE LOGS", 1.25, white, 175.0)?;
        g.rect(248.0, 440.0, 195.0, 42.0, [0.12, 0.18, 0.26, 1.0])?;
        g.text(268.0, 455.0, "CLEAR LOGS", 1.35, white, 170.0)?;
        g.text(470.0, 455.0, &format!("{} ENTRIES / {} DROPPED",
            self.logs.len(), self.dropped_log_entries), 1.15, muted, 410.0)?;
        Ok(())
    }

    fn draw_title_picker(
        &self, g: &mut Geometry, white: [f32; 4], muted: [f32; 4],
        panel_alt: [f32; 4], accent: [f32; 4],
    ) -> Result<(), DiagnosticUiError> {
        g.text(36.0, 122.0, self.title_picker_mode.title(), 1.65, white, 850.0)?;
        g.text(36.0, 151.0, &self.title_picker_path.to_string_lossy(), 0.92, accent, 850.0)?;
        g.rect(36.0, 166.0, 150.0, 34.0, [0.12, 0.18, 0.26, 1.0])?;
        g.text(52.0, 178.0, "UP ONE LEVEL", 1.0, white, 130.0)?;
        if let Some(error) = self.title_picker_error.as_deref() {
            g.text(205.0, 178.0, error, 0.78, [0.92, 0.64, 0.28, 1.0], 700.0)?;
        }
        let end = self.title_picker_entries.len()
            .min(self.title_picker_scroll.saturating_add(7));
        for (visible_index, entry) in self.title_picker_entries[self.title_picker_scroll..end]
            .iter().enumerate()
        {
            let y = 208.0 + visible_index as f32 * 30.0;
            g.rect(36.0, y, 878.0, 26.0, panel_alt)?;
            let name = entry.path.file_name().unwrap_or_default().to_string_lossy();
            let prefix = if entry.is_directory { "[DIR]" } else { self.title_picker_mode.file_label() };
            g.text(52.0, y + 6.0, &format!("{prefix}  {name}"), 1.0, white, 820.0)?;
        }
        if self.title_picker_entries.is_empty() {
            g.text(52.0, 235.0, "NO MATCHING ITEMS. CHECK STORAGE PERMISSION OR NAVIGATE.",
                0.9, muted, 820.0)?;
        }
        if matches!(self.title_picker_mode, TitlePickerMode::UpdatePackage | TitlePickerMode::TitleKeys) {
            g.rect(36.0, 440.0, 270.0, 42.0, [0.10, 0.32, 0.50, 1.0])?;
            let label = if self.title_picker_mode == TitlePickerMode::UpdatePackage {
                "SKIP UPDATE NSP"
            } else {
                "SKIP TITLE.KEYS"
            };
            g.text(52.0, 455.0, label, 1.05, white, 240.0)?;
        } else {
            g.rect(36.0, 440.0, 270.0, 42.0, [0.12, 0.18, 0.26, 1.0])?;
            g.text(55.0, 455.0, "CANCEL", 1.25, white, 230.0)?;
        }
        g.rect(320.0, 440.0, 150.0, 42.0, [0.12, 0.18, 0.26, 1.0])?;
        g.text(340.0, 455.0, "CANCEL", 1.25, white, 120.0)?;
        g.rect(492.0, 440.0, 120.0, 42.0, [0.12, 0.18, 0.26, 1.0])?;
        g.text(515.0, 455.0, "PREV", 1.2, white, 90.0)?;
        g.rect(630.0, 440.0, 120.0, 42.0, [0.12, 0.18, 0.26, 1.0])?;
        g.text(653.0, 455.0, "NEXT", 1.2, white, 90.0)?;
        g.text(770.0, 455.0, &format!("{}/{}", self.title_picker_scroll.saturating_add(1),
            self.title_picker_entries.len().max(1)), 1.0, muted, 130.0)?;
        Ok(())
    }

    fn draw_folder_picker(
        &self, g: &mut Geometry, white: [f32; 4], muted: [f32; 4],
        panel_alt: [f32; 4], accent: [f32; 4],
    ) -> Result<(), DiagnosticUiError> {
        g.text(36.0, 122.0, "CHOOSE LOG DESTINATION FOLDER", 1.65, white, 850.0)?;
        let current = self.folder_path.to_string_lossy();
        g.text(36.0, 151.0, &current, 0.95, accent, 850.0)?;
        g.rect(36.0, 166.0, 150.0, 34.0, [0.12, 0.18, 0.26, 1.0])?;
        g.text(52.0, 178.0, "UP ONE LEVEL", 1.0, white, 130.0)?;
        if let Some(error) = self.folder_error.as_deref() {
            g.text(205.0, 178.0, error, 0.8, [0.92, 0.64, 0.28, 1.0], 690.0)?;
        }
        let end = self.folder_entries.len().min(self.folder_scroll.saturating_add(7));
        for (visible_index, path) in self.folder_entries[self.folder_scroll..end].iter().enumerate() {
            let y = 208.0 + visible_index as f32 * 30.0;
            g.rect(36.0, y, 878.0, 26.0, panel_alt)?;
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            g.text(52.0, y + 6.0, &format!("> {name}"), 1.0, white, 820.0)?;
        }
        if self.folder_entries.is_empty() {
            g.text(52.0, 235.0, "NO FOLDERS LISTED. SELECT THIS FOLDER OR CHECK STORAGE ACCESS.",
                0.9, muted, 820.0)?;
        }
        g.rect(36.0, 440.0, 270.0, 42.0, [0.10, 0.32, 0.50, 1.0])?;
        g.text(55.0, 455.0, "SAVE HERE", 1.25, white, 230.0)?;
        g.rect(320.0, 440.0, 150.0, 42.0, [0.12, 0.18, 0.26, 1.0])?;
        g.text(340.0, 455.0, "CANCEL", 1.25, white, 120.0)?;
        g.rect(492.0, 440.0, 120.0, 42.0, [0.12, 0.18, 0.26, 1.0])?;
        g.text(515.0, 455.0, "PREV", 1.2, white, 90.0)?;
        g.rect(630.0, 440.0, 120.0, 42.0, [0.12, 0.18, 0.26, 1.0])?;
        g.text(653.0, 455.0, "NEXT", 1.2, white, 90.0)?;
        g.text(770.0, 455.0, &format!("{}/{}", self.folder_scroll.saturating_add(1),
            self.folder_entries.len().max(1)), 1.0, muted, 130.0)?;
        Ok(())
    }

    fn draw_reports(
        &self, g: &mut Geometry, white: [f32; 4], muted: [f32; 4],
        panel_alt: [f32; 4],
    ) -> Result<(), DiagnosticUiError> {
        g.text(36.0, 122.0, "LATEST TEST REPORT", 1.8, white, 400.0)?;
        let counts = [
            ("PASSED", self.passed_count(), [0.20, 0.78, 0.48, 1.0]),
            ("FAILED", self.failed_count(), [0.96, 0.28, 0.28, 1.0]),
            ("SKIPPED", self.skipped_count(), [0.86, 0.66, 0.25, 1.0]),
        ];
        for (index, (label, count, color)) in counts.into_iter().enumerate() {
            let x = 36.0 + index as f32 * 292.0;
            g.rect(x, 154.0, 274.0, 76.0, panel_alt)?;
            g.text(x + 14.0, 166.0, label, 1.2, muted, 220.0)?;
            g.text(x + 14.0, 190.0, &count.to_string(), 2.2, color, 220.0)?;
        }
        for (index, test) in self.tests.iter().enumerate() {
            // Keep all six results above the final status line.
            let y = 260.0 + index as f32 * 30.0;
            g.text(48.0, y, test.title, 1.1, white, 430.0)?;
            g.text(575.0, y, test.state.label(), 1.1, test.state.color(), 100.0)?;
            g.text(700.0, y, &test.elapsed_micros.to_string(), 0.95, muted, 120.0)?;
        }
        g.text(48.0, 452.0, &self.status_message, 1.1, muted, 820.0)?;
        Ok(())
    }
}

fn glyph_rows(character: char) -> [u8; 7] {
    match character.to_ascii_uppercase() {
        'A' => [14,17,17,31,17,17,17], 'B' => [30,17,17,30,17,17,30],
        'C' => [14,17,16,16,16,17,14], 'D' => [30,17,17,17,17,17,30],
        'E' => [31,16,16,30,16,16,31], 'F' => [31,16,16,30,16,16,16],
        'G' => [14,17,16,23,17,17,15], 'H' => [17,17,17,31,17,17,17],
        'I' => [14,4,4,4,4,4,14], 'J' => [7,2,2,2,18,18,12],
        'K' => [17,18,20,24,20,18,17], 'L' => [16,16,16,16,16,16,31],
        'M' => [17,27,21,21,17,17,17], 'N' => [17,25,21,19,17,17,17],
        'O' => [14,17,17,17,17,17,14], 'P' => [30,17,17,30,16,16,16],
        'Q' => [14,17,17,17,21,18,13], 'R' => [30,17,17,30,20,18,17],
        'S' => [15,16,16,14,1,1,30], 'T' => [31,4,4,4,4,4,4],
        'U' => [17,17,17,17,17,17,14], 'V' => [17,17,17,17,17,10,4],
        'W' => [17,17,17,21,21,21,10], 'X' => [17,17,10,4,10,17,17],
        'Y' => [17,17,10,4,4,4,4], 'Z' => [31,1,2,4,8,16,31],
        '0' => [14,17,19,21,25,17,14], '1' => [4,12,4,4,4,4,14],
        '2' => [14,17,1,2,4,8,31], '3' => [30,1,1,14,1,1,30],
        '4' => [2,6,10,18,31,2,2], '5' => [31,16,16,30,1,1,30],
        '6' => [14,16,16,30,17,17,14], '7' => [31,1,2,4,8,8,8],
        '8' => [14,17,17,14,17,17,14], '9' => [14,17,17,15,1,1,14],
        '/' => [1,2,2,4,8,8,16], '-' => [0,0,0,31,0,0,0],
        '_' => [0,0,0,0,0,0,31], ':' => [0,4,4,0,4,4,0],
        '.' => [0,0,0,0,0,12,12], ',' => [0,0,0,0,4,4,8],
        '!' => [4,4,4,4,4,0,4], '?' => [14,17,1,2,4,0,4],
        '[' => [14,8,8,8,8,8,14], ']' => [14,2,2,2,2,2,14],
        '(' => [2,4,8,8,8,4,2], ')' => [8,4,2,2,2,4,8],
        '+' => [0,4,4,31,4,4,0], '=' => [0,31,0,31,0,0,0],
        '%' => [17,2,4,8,17,0,0], '|' => [4,4,4,4,4,4,4],
        ' ' => [0; 7], _ => [14,17,1,2,4,0,4],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_geometry_uses_top_left_origin_for_positive_height_vulkan_viewport() {
        let mut geometry = Geometry::new();
        geometry.rect(0.0, 0.0, 10.0, 10.0, [1.0, 1.0, 1.0, 1.0]).unwrap();
        assert_eq!(geometry.vertices[0][1], -1.0);
        assert!(geometry.vertices[2][1] > geometry.vertices[0][1]);
        let expected_bottom = 20.0 / UI_HEIGHT - 1.0;
        assert!((geometry.vertices[2][1] - expected_bottom).abs() < f32::EPSILON);
    }

    #[test]
    fn touch_navigation_selects_the_requested_tab() {
        let mut ui = DiagnosticUiModel::default();
        let x = 2.0 * 155.0 + 40.0;
        ui.handle_touch(x, 64.0, UI_WIDTH as u32, UI_HEIGHT as u32);
        assert_eq!(ui.selected_tab(), DiagnosticTab::Memory);
    }

    #[test]
    fn touch_hit_testing_uses_centered_16_by_9_viewport_and_rejects_letterbox() {
        let mut ui = DiagnosticUiModel::default();
        // 2400x1080 is 20:9. A centered 16:9 viewport is 1920x1080,
        // leaving 240px bars on each side. Tap the Memory tab inside viewport.
        ui.handle_touch(240.0 + (18.0 + 2.0 * 155.0 + 40.0) * 2.0, 64.0 * 2.0, 2400, 1080);
        assert_eq!(ui.selected_tab(), DiagnosticTab::Memory);
        // This tap falls in the left letterbox and must not select a tab.
        ui.select_tab(DiagnosticTab::Dashboard);
        ui.handle_touch(100.0, 64.0, 2400, 1080);
        assert_eq!(ui.selected_tab(), DiagnosticTab::Dashboard);
    }

    #[test]
    fn pool_pressure_and_active_title_test_rows_remain_touch_accessible() {
        let mut ui = DiagnosticUiModel::default();
        ui.select_tab(DiagnosticTab::Tests);
        // The six compact rows end before the Run All button.
        assert_eq!(
            ui.handle_touch(100.0, 340.0, UI_WIDTH as u32, UI_HEIGHT as u32),
            DiagnosticUiAction::RunTest("pool-pressure"),
        );
        assert_eq!(
            ui.handle_touch(100.0, 390.0, UI_WIDTH as u32, UI_HEIGHT as u32),
            DiagnosticUiAction::RunTest("active-title-pools"),
        );
    }

    #[test]
    fn active_title_pool_check_skips_without_a_running_title() {
        let mut ui = DiagnosticUiModel::default();
        ui.run_test("active-title-pools");
        let result = ui.tests().iter()
            .find(|test| test.id == "active-title-pools").unwrap();
        assert_eq!(result.state, DiagnosticTestState::Skipped);
        assert!(result.detail.contains("NO ACTIVE TITLE SESSION"));
    }

    #[test]
    fn active_title_pool_check_validates_live_pool_limits_and_aggregate() {
        let mut ui = DiagnosticUiModel::default();
        let pools = DiagnosticPoolUsage {
            application_used_bytes: 4_096,
            application_limit_bytes: 32 * 1_024 * 1_024,
            applet_used_bytes: 2_048,
            applet_limit_bytes: 16 * 1_024 * 1_024,
            system_core_used_bytes: 1_024,
            system_core_limit_bytes: 12 * 1_024 * 1_024,
            system_mod_asset_used_bytes: 512,
            system_mod_asset_limit_bytes: 32 * 1_024 * 1_024,
            emergency_borrowed_bytes: 512,
            emergency_borrow_limit_bytes: 10 * 1_024 * 1_024,
            aggregate_used_bytes: 7_680,
            aggregate_limit_bytes: 3 * 1_024 * 1_024 * 1_024,
        };
        ui.update_environment(DiagnosticEnvironment {
            guest_title_active: true,
            guest_memory_pools: Some(pools),
            ..DiagnosticEnvironment::default()
        });
        ui.run_test("active-title-pools");
        let result = ui.tests().iter()
            .find(|test| test.id == "active-title-pools").unwrap();
        assert_eq!(result.state, DiagnosticTestState::Passed, "{}", result.detail);
    }

    #[test]
    fn active_title_pool_check_rejects_pool_overrun_and_aggregate_mismatch() {
        let mut ui = DiagnosticUiModel::default();
        ui.update_environment(DiagnosticEnvironment {
            guest_title_active: true,
            guest_memory_pools: Some(DiagnosticPoolUsage {
                application_used_bytes: 4_096,
                application_limit_bytes: 1_024,
                applet_used_bytes: 0,
                applet_limit_bytes: 16 * 1_024 * 1_024,
                system_core_used_bytes: 0,
                system_core_limit_bytes: 12 * 1_024 * 1_024,
                system_mod_asset_used_bytes: 0,
                system_mod_asset_limit_bytes: 32 * 1_024 * 1_024,
                emergency_borrowed_bytes: 0,
                emergency_borrow_limit_bytes: 10 * 1_024 * 1_024,
                aggregate_used_bytes: 4_096,
                aggregate_limit_bytes: 3 * 1_024 * 1_024 * 1_024,
            }),
            ..DiagnosticEnvironment::default()
        });
        ui.run_test("active-title-pools");
        let result = ui.tests().iter()
            .find(|test| test.id == "active-title-pools").unwrap();
        assert_eq!(result.state, DiagnosticTestState::Failed);
        assert!(result.detail.contains("INVARIANT FAILED"));
    }

    #[test]
    fn pool_pressure_test_rejects_exhaustion_and_reclaims_all_reservations() {
        let mut ui = DiagnosticUiModel::default();
        ui.run_test("pool-pressure");
        let result = ui.tests().iter().find(|test| test.id == "pool-pressure").unwrap();
        assert_eq!(result.state, DiagnosticTestState::Passed, "{}", result.detail);
        assert!(result.detail.contains("64-ROUND FOUR-WORKER AGGREGATE ADMISSION"));
        assert!(result.elapsed_micros > 0);
    }

    #[test]
    fn guest_memory_page_commit_is_charged_to_and_released_from_application_pool() {
        let plan = GuestMemoryPoolPlan::calculate(
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap();
        let pools = GuestMemoryPools::try_new(plan).unwrap();
        let mut memory = GuestMemory::new_with_pools(64 * 1024, pools.clone()).unwrap();
        let base = 0x0100_0000;
        memory.map(base, PAGE_SIZE * 3, Permissions::READ_WRITE, None).unwrap();
        assert_eq!(memory.committed_bytes(), 0, "mapping must remain sparse before a write");
        assert_eq!(pools.snapshot().application_gameplay_used_bytes, 0);

        let input = [0x5Au8; PAGE_SIZE * 3];
        memory.write(base, &input).unwrap();
        assert_eq!(memory.committed_bytes(), (PAGE_SIZE * 3) as u64);
        assert_eq!(pools.snapshot().application_gameplay_used_bytes, (PAGE_SIZE * 3) as u64);

        let mut output = [0u8; PAGE_SIZE * 3];
        memory.read(base, &mut output).unwrap();
        assert_eq!(output, input);

        memory.unmap(base).unwrap();
        assert_eq!(memory.committed_bytes(), 0);
        assert_eq!(memory.cached_backing_bytes(), (PAGE_SIZE * 3) as u64);
        assert_eq!(pools.snapshot().application_gameplay_used_bytes, (PAGE_SIZE * 3) as u64);

        assert_eq!(memory.trim_cached_backing_pages(), (PAGE_SIZE * 3) as u64);
        assert_eq!(pools.snapshot().application_gameplay_used_bytes, 0);
    }

    #[test]
    fn memory_pool_self_test_runs_real_reserve_and_release_operations() {
        let mut ui = DiagnosticUiModel::default();
        ui.run_test("memory-pools");
        let result = ui.tests().iter().find(|test| test.id == "memory-pools").unwrap();
        assert_eq!(result.state, DiagnosticTestState::Passed, "{}", result.detail);
        assert!(result.detail.contains("FRAGMENTED 12-PAGE REMAP"));
    }

    #[test]
    fn folder_picker_lists_only_directories_and_navigates_without_leaving_root() {
        let base = std::env::temp_dir()
            .join(format!("peanuts-folder-picker-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let downloads = base.join("Downloads");
        let documents = base.join("Documents");
        std::fs::create_dir_all(&downloads).unwrap();
        std::fs::create_dir_all(&documents).unwrap();
        std::fs::write(base.join("not-a-folder.txt"), "not listed").unwrap();

        let mut ui = DiagnosticUiModel::default();
        ui.open_folder_picker_at(base.clone());
        assert!(ui.folder_picker_open());
        assert_eq!(ui.folder_entries.len(), 2);
        ui.enter_folder(0);
        assert!(ui.folder_path().starts_with(&base));
        assert!(ui.folder_path().is_dir());
        ui.navigate_folder_parent();
        assert_eq!(ui.folder_path(), base.as_path());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn folder_picker_save_and_cancel_buttons_return_expected_actions() {
        let base = std::env::temp_dir()
            .join(format!("peanuts-folder-picker-actions-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&base);
        let mut ui = DiagnosticUiModel::default();
        ui.open_folder_picker_at(base.clone());
        assert_eq!(
            ui.handle_touch(100.0, 455.0, UI_WIDTH as u32, UI_HEIGHT as u32),
            DiagnosticUiAction::SaveLogsToFolder,
        );
        assert_eq!(
            ui.handle_touch(350.0, 455.0, UI_WIDTH as u32, UI_HEIGHT as u32),
            DiagnosticUiAction::CancelFolderPicker,
        );
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn title_picker_filters_nsp_and_key_files_and_advances_in_authentication_order() {
        let base = std::env::temp_dir()
            .join(format!("peanuts-title-picker-test-{}", std::process::id()));
        let game_dir = base.join("Games");
        std::fs::create_dir_all(&game_dir).unwrap();
        std::fs::write(game_dir.join("demo.nsp"), b"fixture").unwrap();
        std::fs::write(game_dir.join("ignored.xci"), b"fixture").unwrap();
        std::fs::write(game_dir.join("prod.keys"), b"keys").unwrap();
        std::fs::write(game_dir.join("title.keys"), b"keys").unwrap();

        let mut ui = DiagnosticUiModel::default();
        ui.open_title_picker_at(base.clone());
        assert!(ui.title_picker_open());
        assert_eq!(ui.title_picker_entries.len(), 1);
        assert!(ui.title_picker_entries[0].is_directory);
        ui.enter_title_picker_entry(0);
        assert_eq!(ui.title_picker_entries.len(), 1);
        assert_eq!(ui.title_picker_entries[0].path.extension().unwrap(), "nsp");
        ui.enter_title_picker_entry(0);
        assert_eq!(ui.selected_title_package().unwrap().file_name().unwrap(), "demo.nsp");
        assert_eq!(ui.title_picker_mode, TitlePickerMode::UpdatePackage);
        let update_index = ui.title_picker_entries.iter().position(|entry| {
            entry.path.file_name().is_some_and(|name| name == "demo.nsp")
        }).unwrap();
        ui.enter_title_picker_entry(update_index);
        assert_eq!(ui.selected_update_package().unwrap().file_name().unwrap(), "demo.nsp");
        assert_eq!(ui.title_picker_mode, TitlePickerMode::ProdKeys);
        let prod_index = ui.title_picker_entries.iter().position(|entry| {
            entry.path.file_name().is_some_and(|name| name == "prod.keys")
        }).unwrap();
        ui.enter_title_picker_entry(prod_index);
        assert_eq!(ui.title_picker_mode, TitlePickerMode::TitleKeys);
        let title_index = ui.title_picker_entries.iter().position(|entry| {
            entry.path.file_name().is_some_and(|name| name == "title.keys")
        }).unwrap();
        ui.enter_title_picker_entry(title_index);
        assert_eq!(ui.selected_title_keys().unwrap().file_name().unwrap(), "title.keys");
        assert!(ui.title_can_start());
        assert!(!ui.title_picker_open());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn title_keys_can_be_skipped_after_prod_keys_are_selected() {
        let base = std::env::temp_dir()
            .join(format!("peanuts-title-picker-skip-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("game.nsp"), b"fixture").unwrap();
        std::fs::write(base.join("prod.keys"), b"keys").unwrap();
        let mut ui = DiagnosticUiModel::default();
        ui.open_title_picker_at(base.clone());
        assert_eq!(ui.title_picker_entries.len(), 1);
        ui.enter_title_picker_entry(0);
        assert_eq!(ui.selected_title_package().unwrap().file_name().unwrap(), "game.nsp");
        assert_eq!(ui.title_picker_mode, TitlePickerMode::UpdatePackage);
        ui.skip_optional_title_selection();
        assert!(ui.selected_update_package().is_none());
        assert_eq!(ui.title_picker_mode, TitlePickerMode::ProdKeys);
        ui.enter_title_picker_entry(0);
        assert_eq!(ui.selected_prod_keys().unwrap().file_name().unwrap(), "prod.keys");
        assert_eq!(ui.title_picker_mode, TitlePickerMode::TitleKeys);
        ui.skip_optional_title_selection();
        assert!(ui.title_can_start());
        assert!(ui.selected_title_keys().is_none());
        assert!(!ui.title_picker_open());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn title_launch_state_blocks_duplicate_start_requests_until_worker_finishes() {
        let mut ui = DiagnosticUiModel::default();
        ui.selected_title_package = Some(PathBuf::from("/tmp/game.nsp"));
        ui.selected_update_package = None;
        ui.selected_prod_keys = Some(PathBuf::from("/tmp/prod.keys"));
        assert!(ui.title_can_start());
        ui.title_launch_started();
        assert!(!ui.title_can_start());
        ui.title_launch_finished(false, "AUTHENTICATION FAILED");
        assert!(ui.title_can_start());
        assert!(ui.title_launch_status.contains("FAILED"));
    }

    #[test]
    fn title_launch_notice_does_not_clear_pending_worker_state() {
        let mut ui = DiagnosticUiModel::default();
        ui.selected_title_package = Some(PathBuf::from("/tmp/game.nsp"));
        ui.selected_update_package = None;
        ui.selected_prod_keys = Some(PathBuf::from("/tmp/prod.keys"));
        ui.title_launch_started();

        ui.title_launch_notice("WAIT FOR AUTHENTICATION TO FINISH");

        assert!(ui.title_launch_pending());
        assert!(!ui.title_can_start());
        assert_eq!(ui.title_launch_status, "WAIT FOR AUTHENTICATION TO FINISH");
        assert!(ui.logs().iter().any(|entry| entry.message == "WAIT FOR AUTHENTICATION TO FINISH"));
    }

    #[test]
    fn title_picker_explains_all_files_access_when_shared_storage_is_denied() {
        let error = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let message = title_picker_directory_error(&error);
        assert!(message.contains("ALL FILES ACCESS"));
        assert!(message.contains("SPECIAL APP ACCESS"));
        assert!(message.contains("REOPEN THE PICKER"));
    }

    #[test]
    fn successful_folder_export_stores_the_selected_path_and_shows_it_on_logs_tab() {
        let mut ui = DiagnosticUiModel::default();
        let path = "/storage/emulated/0/Documents/PeanutsAtmosphere/peanuts-diagnostics.txt";
        ui.export_succeeded(path);
        assert_eq!(ui.selected_tab(), DiagnosticTab::Logs);
        assert_eq!(ui.export_path(), Some(path));
        assert!(ui.status_message.contains("SAVED TO SELECTED FOLDER"));
    }

    #[test]
    fn gpu_probe_result_survives_periodic_environment_refresh() {
        let mut ui = DiagnosticUiModel::default();
        ui.record_gpu_memory_probe(
            Ok("4 KiB Vulkan buffer round-trip verified".to_owned()),
            250,
        );
        ui.update_environment(DiagnosticEnvironment {
            vulkan_ready: true,
            gpu_manager_ready: true,
            gpu_budget_bytes: 64 * 1024 * 1024,
            ..DiagnosticEnvironment::default()
        });
        let test = ui.tests().iter().find(|test| test.id == "guest-gpu-memory").unwrap();
        assert_eq!(test.state, DiagnosticTestState::Passed);
        assert!(ui.environment().gpu_probe_complete);
        assert!(ui.environment().gpu_probe_passed);
        assert!(ui.environment().gpu_probe_detail.contains("round-trip"));
    }

    #[test]
    fn unavailable_gpu_probe_is_a_failure_with_the_actual_initialization_reason() {
        let mut ui = DiagnosticUiModel::default();
        ui.update_environment(DiagnosticEnvironment {
            gpu_manager_detail: "GPU BACKING DISABLED: available host memory below reserve".to_owned(),
            ..DiagnosticEnvironment::default()
        });
        let initialization_detail = ui.environment().gpu_manager_detail.clone();
        ui.record_gpu_memory_probe(
            Err(format!("NATIVE GPU MEMORY MANAGER UNAVAILABLE: {initialization_detail}")),
            40,
        );
        let test = ui.tests().iter().find(|test| test.id == "guest-gpu-memory").unwrap();
        assert_eq!(test.state, DiagnosticTestState::Failed);
        assert!(test.detail.contains("below reserve"));
        assert!(ui.failed_count() > 0);
    }

    #[test]
    fn report_export_preserves_ticket_authentication_context_beyond_old_log_limit() {
        let mut ui = DiagnosticUiModel::default();
        let detail = format!(
            "TicketAuthenticationContext {{ ticket_file: \"{}\", certificate_file: \"{}\", rights_id_hex: 0123456789abcdef0123456789abcdef }}",
            "a".repeat(240),
            "b".repeat(240),
        );
        assert!(detail.len() > 384);
        ui.push_log(DiagnosticLogLevel::Error, &detail);
        assert_eq!(ui.logs().last().map(|entry| entry.message.as_str()), Some(detail.as_str()));
        assert!(ui.export_text().contains(&detail));
    }

    #[test]
    fn report_export_contains_test_results_and_bounded_log_entries() {
        let mut ui = DiagnosticUiModel::default();
        ui.push_log(DiagnosticLogLevel::Error, "fixture failure");
        let report = ui.export_text();
        assert!(report.contains("PEANUTS ATMOSPHERE DIAGNOSTIC REPORT"));
        assert!(report.contains("fixture failure"));
    }

    #[test]
    fn vulkan_frame_builder_produces_a_valid_bootstrap_draw_batch() {
        let ui = DiagnosticUiModel::default();
        let batch = ui.build_draw_batch().unwrap();
        assert_eq!(batch.draws.len(), 1);
        let draw = &batch.draws[0];
        assert_eq!(draw.plan.topology, vk::PrimitiveTopology::TRIANGLE_LIST);
        assert_eq!(draw.plan.attributes.len(), 2);
        assert_eq!(draw.plan.attributes[0].format, vk::Format::R32G32B32_SFLOAT);
        assert_eq!(draw.plan.attributes[1].format, vk::Format::R32G32B32A32_SFLOAT);
        assert_eq!(
            draw.plan.element_count as u64,
            draw.plan.index_upload.unwrap().byte_len / 2,
        );
        assert!(draw.plan.element_count > 0);
    }
}
