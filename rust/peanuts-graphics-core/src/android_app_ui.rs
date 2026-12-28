//! Rust-owned Android launcher UI rendered through the active Vulkan swapchain.
//!
//! The screen is deliberately a library/navigation shell: it does not claim
//! that package inspection is equivalent to authenticated title installation
//! or game execution. SAF installation and title mounting remain separate work.

#[cfg(target_os = "android")]
use android_activity::input::{InputEvent, KeyAction, MotionAction};
#[cfg(target_os = "android")]
use ash::{vk, Device};
#[cfg(target_os = "android")]
use egui_ash_renderer::{Options, Renderer};
#[cfg(target_os = "android")]
use std::sync::Arc;
#[cfg(target_os = "android")]
use crate::android_saf::{SafLibrarySnapshot, SafTreeRole};

#[cfg(target_os = "android")]
use crate::ash_vulkan_device::{
    SwapchainPresentError, SwapchainPresentOutcome, VulkanAndroidDevice,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LauncherPage {
    #[default]
    Library,
    Updates,
    Dlc,
    Settings,
}

#[cfg(target_os = "android")]
pub struct AndroidLauncherUi {
    context: egui::Context,
    renderer: Option<Renderer>,
    device: Arc<Device>,
    command_pool: vk::CommandPool,
    pending_texture_free: Vec<egui::TextureId>,
    page: LauncherPage,
    pending_events: Vec<egui::Event>,
    library_snapshot: Arc<SafLibrarySnapshot>,
    selected_document: Option<SelectedSafDocument>,
}

/// A single user selection, transferred from the egui frame to the Android
/// worker only after the input event is consumed.
#[cfg(target_os = "android")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SelectedSafDocument {
    pub role: SafTreeRole,
    pub document_id: String,
}

#[cfg(target_os = "android")]
impl AndroidLauncherUi {
    pub fn new(gpu: &VulkanAndroidDevice) -> Result<Self, String> {
        let render_pass = gpu
            .swapchain_render_pass()
            .ok_or_else(|| "Vulkan swapchain render pass is unavailable".to_owned())?;
        let device = Arc::clone(gpu.device());
        let pool_info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(gpu.graphics_queue_family())
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        let command_pool = unsafe {
            device
                .create_command_pool(&pool_info, None)
                .map_err(|error| format!("launcher texture command-pool creation failed: {error:?}"))?
        };
        let renderer = match Renderer::with_default_allocator(
            gpu.instance(),
            gpu.physical_device(),
            device.as_ref().clone(),
            render_pass,
            Options::default(),
        ) {
            Ok(renderer) => renderer,
            Err(error) => {
                unsafe { device.destroy_command_pool(command_pool, None) };
                return Err(format!("egui Vulkan renderer creation failed: {error:?}"));
            }
        };

        let context = egui::Context::default();
        context.set_visuals(egui::Visuals::dark());

        Ok(Self {
            context,
            renderer: Some(renderer),
            device,
            command_pool,
            pending_texture_free: Vec::new(),
            page: LauncherPage::Library,
            pending_events: Vec::new(),
            library_snapshot: Arc::new(SafLibrarySnapshot::default()),
            selected_document: None,
        })
    }

    pub fn page(&self) -> LauncherPage {
        self.page
    }

    pub fn set_library_snapshot(&mut self, snapshot: Arc<SafLibrarySnapshot>) {
        self.library_snapshot = snapshot;
    }

    pub fn take_selected_document(&mut self) -> Option<SelectedSafDocument> {
        self.selected_document.take()
    }

    /// Convert Android pointer and navigation-key input to egui events.
    /// Game-session input continues through the independent Rust HID path.
    pub fn handle_android_input(
        &mut self,
        event: &InputEvent<'_>,
        surface_size: Option<(u32, u32)>,
    ) -> bool {
        match event {
            InputEvent::MotionEvent(motion)
                if crate::android_hid::is_touch_source(motion.source().into()) =>
            {
                let Some((width, height)) = surface_size else {
                    return false;
                };
                if width == 0 || height == 0 || motion.pointer_count() == 0 {
                    return false;
                }

                match motion.action() {
                    MotionAction::Down | MotionAction::PointerDown | MotionAction::Move => {
                        let pointer_index = if motion.action() == MotionAction::Move {
                            0
                        } else {
                            motion.pointer_index()
                        };
                        if pointer_index >= motion.pointer_count() {
                            return false;
                        }
                        let pointer = motion.pointer_at_index(pointer_index);
                        let position = egui::pos2(pointer.x(), pointer.y());
                        self.pending_events.push(egui::Event::PointerMoved(position));
                        if matches!(
                            motion.action(),
                            MotionAction::Down | MotionAction::PointerDown
                        ) {
                            self.pending_events.push(egui::Event::PointerButton {
                                pos: position,
                                button: egui::PointerButton::Primary,
                                pressed: true,
                                modifiers: egui::Modifiers::NONE,
                            });
                        }
                        true
                    }
                    MotionAction::Up | MotionAction::PointerUp => {
                        let pointer_index = motion.pointer_index();
                        if pointer_index >= motion.pointer_count() {
                            self.pending_events.push(egui::Event::PointerGone);
                            return true;
                        }
                        let pointer = motion.pointer_at_index(pointer_index);
                        let position = egui::pos2(pointer.x(), pointer.y());
                        self.pending_events.push(egui::Event::PointerMoved(position));
                        self.pending_events.push(egui::Event::PointerButton {
                            pos: position,
                            button: egui::PointerButton::Primary,
                            pressed: false,
                            modifiers: egui::Modifiers::NONE,
                        });
                        if motion.action() == MotionAction::Up {
                            self.pending_events.push(egui::Event::PointerGone);
                        }
                        true
                    }
                    MotionAction::Cancel => {
                        self.pending_events.push(egui::Event::PointerGone);
                        true
                    }
                    _ => false,
                }
            }
            InputEvent::KeyEvent(key) => {
                let key_code = u32::from(key.key_code()) as i32;
                let Some(mapped) = map_android_key(key_code) else {
                    return false;
                };
                let pressed = match key.action() {
                    KeyAction::Down => true,
                    KeyAction::Up => false,
                    _ => return false,
                };
                self.pending_events.push(egui::Event::Key {
                    key: mapped,
                    physical_key: Some(mapped),
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
                true
            }
            _ => false,
        }
    }

    pub fn reset_input(&mut self) {
        self.pending_events.push(egui::Event::PointerGone);
    }

    /// Render the launcher in the swapchain's 16:9 content rectangle.
    ///
    /// Before texture updates/freeing, wait for the previous frame's fence.
    /// Texture frees are deferred until the next call, after that fence has
    /// signaled, so descriptor/image resources cannot be retired while in use.
    pub fn present(
        &mut self,
        gpu: &mut VulkanAndroidDevice,
        clear_color: [f32; 4],
    ) -> Result<SwapchainPresentOutcome, SwapchainPresentError> {
        let info = match gpu.swapchain_info() {
            Some(info) => info,
            None => {
                return Err(SwapchainPresentError {
                    error: vk::Result::ERROR_OUT_OF_DATE_KHR,
                    submitted: false,
                });
            }
        };

        if let Err(error) = gpu.wait_for_in_flight_frame() {
            return Err(SwapchainPresentError {
                error,
                submitted: false,
            });
        }

        let Some(renderer) = self.renderer.as_mut() else {
            return Err(SwapchainPresentError {
                error: vk::Result::ERROR_INITIALIZATION_FAILED,
                submitted: false,
            });
        };
        if !self.pending_texture_free.is_empty() {
            renderer.free_textures(&self.pending_texture_free);
            self.pending_texture_free.clear();
        }

        let screen_rect = letterbox_16_9(info.extent.width, info.extent.height);
        let raw_input = egui::RawInput {
            screen_rect: Some(screen_rect),
            events: core::mem::take(&mut self.pending_events),
            ..Default::default()
        };
        let context = &self.context;
        let page = &mut self.page;
        let library_snapshot = &self.library_snapshot;
        let mut selected_document = None;
        let output = context.run(raw_input, |ctx| {
            draw_launcher(ctx, page, library_snapshot, &mut selected_document)
        });
        if selected_document.is_some() {
            self.selected_document = selected_document;
        }
        self.pending_texture_free
            .extend(output.textures_delta.free.iter().copied());

        if let Err(error) = renderer.set_textures(
            gpu.graphics_queue(),
            self.command_pool,
            &output.textures_delta.set,
        ) {
            eprintln!("Peanuts launcher texture update failed: {error:?}");
            return Err(SwapchainPresentError {
                error: vk::Result::ERROR_VALIDATION_FAILED_EXT,
                submitted: false,
            });
        }

        let primitives = self
            .context
            .tessellate(output.shapes, output.pixels_per_point);
        let pixels_per_point = output.pixels_per_point;
        let mut renderer_error = None;
        let present_result = gpu.present_frame_with_recorder_tracked(
            clear_color,
            |command_buffer, _format, _render_pass, extent| {
                match renderer.cmd_draw(
                    command_buffer,
                    extent,
                    pixels_per_point,
                    &primitives,
                ) {
                    Ok(()) => Ok(()),
                    Err(error) => {
                        renderer_error = Some(format!("{error:?}"));
                        Err(vk::Result::ERROR_VALIDATION_FAILED_EXT)
                    }
                }
            },
        );
        if let Some(error) = renderer_error {
            eprintln!("Peanuts launcher Vulkan draw recording failed: {error}");
        }
        present_result
    }
}

#[cfg(target_os = "android")]
impl Drop for AndroidLauncherUi {
    fn drop(&mut self) {
        // Destroy renderer-owned Vulkan resources while the VkDevice is alive,
        // then release the separate texture-upload command pool.
        drop(self.renderer.take());
        unsafe {
            self.device.destroy_command_pool(self.command_pool, None);
        }
    }
}

#[cfg(target_os = "android")]
fn map_android_key(code: i32) -> Option<egui::Key> {
    match code {
        4 => Some(egui::Key::Escape),
        19 => Some(egui::Key::ArrowUp),
        20 => Some(egui::Key::ArrowDown),
        21 => Some(egui::Key::ArrowLeft),
        22 => Some(egui::Key::ArrowRight),
        23 | 66 | 96 => Some(egui::Key::Enter),
        61 => Some(egui::Key::Tab),
        62 => Some(egui::Key::Space),
        97 => Some(egui::Key::Escape),
        _ => None,
    }
}

#[cfg(target_os = "android")]
fn letterbox_16_9(width: u32, height: u32) -> egui::Rect {
    let surface_width = width as f32;
    let surface_height = height as f32;
    if width == 0 || height == 0 {
        return egui::Rect::NOTHING;
    }
    let target_aspect = 16.0_f32 / 9.0_f32;
    let surface_aspect = surface_width / surface_height;
    let (content_width, content_height) = if surface_aspect > target_aspect {
        (surface_height * target_aspect, surface_height)
    } else {
        (surface_width, surface_width / target_aspect)
    };
    egui::Rect::from_min_size(
        egui::pos2(
            (surface_width - content_width) * 0.5,
            (surface_height - content_height) * 0.5,
        ),
        egui::vec2(content_width, content_height),
    )
}

#[cfg(target_os = "android")]
fn draw_launcher(
    ctx: &egui::Context,
    page: &mut LauncherPage,
    library: &SafLibrarySnapshot,
    selected_document: &mut Option<SelectedSafDocument>,
) {
    use egui::{Align, Color32, Frame, Layout, RichText};

    ctx.set_visuals(egui::Visuals::dark());
    egui::CentralPanel::default()
        .frame(Frame::new().fill(Color32::from_rgb(7, 12, 22)))
        .show(ctx, |ui| {
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.heading(RichText::new("PEANUTS ATMOSPHERE").size(25.0).strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new("RUST RUNTIME")
                            .small()
                            .color(Color32::from_rgb(128, 173, 230)),
                    );
                });
            });
            ui.label(
                RichText::new("Nintendo Switch home")
                    .color(Color32::from_rgb(171, 185, 205)),
            );
            ui.add_space(8.0);
            ui.separator();

            ui.horizontal_wrapped(|ui| {
                for (candidate, label) in [
                    (LauncherPage::Library, "Library"),
                    (LauncherPage::Updates, "Updates"),
                    (LauncherPage::Dlc, "DLC"),
                    (LauncherPage::Settings, "Settings"),
                ] {
                    if ui.selectable_label(*page == candidate, label).clicked() {
                        *page = candidate;
                    }
                }
            });
            ui.add_space(12.0);

            match page {
                LauncherPage::Library => {
                    draw_package_folder(ui, "Games folder", SafTreeRole::Games, library.folder(SafTreeRole::Games), selected_document);
                }
                LauncherPage::Updates => {
                    draw_package_folder(ui, "Updates folder", SafTreeRole::Updates, library.folder(SafTreeRole::Updates), selected_document);
                }
                LauncherPage::Dlc => {
                    draw_package_folder(ui, "DLC folder", SafTreeRole::Dlc, library.folder(SafTreeRole::Dlc), selected_document);
                }
                LauncherPage::Settings => {
                    ui.heading("Runtime settings");
                    ui.group(|ui| {
                        ui.label("Renderer: Vulkan");
                        ui.label("Presentation: FIFO / surface-controlled");
                        ui.label("UI content viewport: centered 16:9");
                        ui.label("Input: Android touch and navigation keys");
                        ui.label("Guest memory policy: fixed 4 GiB target");
                    });
                }
            }

            ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                ui.add_space(4.0);
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Peanuts • Rust NativeActivity")
                            .small()
                            .color(Color32::from_rgb(118, 135, 157)),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new("Vulkan")
                                .small()
                                .color(Color32::from_rgb(128, 173, 230)),
                        );
                    });
                });
            });
        });
}

#[cfg(target_os = "android")]
fn draw_package_folder(
    ui: &mut egui::Ui,
    title: &str,
    role: SafTreeRole,
    folder: &crate::android_saf::SafFolderLibrary,
    selected_document: &mut Option<SelectedSafDocument>,
) {
    use egui::{RichText, ScrollArea};

    ui.heading(title);
    if let Some(path) = folder.storage_path.as_deref() {
        ui.label(format!("Package folder: {path}"));
        ui.label("Copy NSP/XCI files into this app-specific directory.");
    }
    if !folder.connected {
        ui.label("App-specific package storage is unavailable.");
        if let Some(error) = folder.error.as_deref() {
            ui.colored_label(egui::Color32::from_rgb(220, 160, 120), error);
        }
        ui.label("Android SAF / ContentResolver import is not enabled in this no-JNI build.");
        return;
    }

    let access = if folder.write_granted { "read/write" } else { "read-only" };
    ui.label(format!(
        "{} package candidates · {access} permission",
        folder.package_documents.len()
    ));
    if let Some(error) = folder.error.as_deref() {
        ui.colored_label(
            egui::Color32::from_rgb(220, 160, 120),
            format!("Folder listing error: {error}"),
        );
    }
    if folder.package_documents.is_empty() {
        ui.label("No NSP/XCI files found in this folder.");
    } else {
        ScrollArea::vertical()
            .max_height(250.0)
            .show_rows(ui, 24.0, folder.package_documents.len(), |ui, rows| {
                for index in rows {
                    let document = &folder.package_documents[index];
                    ui.horizontal(|ui| {
                        if ui.button(RichText::new(&document.display_name).strong()).clicked() {
                            *selected_document = Some(SelectedSafDocument {
                                role,
                                document_id: document.document_id.clone(),
                            });
                        }
                        if let Some(size) = document.size_bytes {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| ui.label(format!("{:.1} MiB", size as f64 / 1_048_576.0)),
                            );
                        }
                    });
                }
            });
    }
    ui.add_space(5.0);
    ui.label(
        RichText::new(
            "Listing only: package installation, update/DLC mounting and authenticated title launch are not connected yet.",
        )
        .small()
        .color(egui::Color32::from_rgb(190, 166, 120)),
    );
}

#[cfg(test)]
mod tests {
    use super::LauncherPage;

    #[test]
    fn launcher_pages_are_stable_and_library_is_the_default() {
        assert_eq!(LauncherPage::default(), LauncherPage::Library);
        assert_ne!(LauncherPage::Library, LauncherPage::Settings);
    }
}
