//! Minimal software-rendered launcher surface for Android NativeActivity.
//!
//! The menu is drawn directly into ANativeWindow buffers while no Vulkan
//! device/swapchain is attached. This keeps launcher presentation Rust/NDK-only
//! and lets the gameplay Vulkan device be created only after a package loads.

use android_activity::ndk::hardware_buffer_format::HardwareBufferFormat;
use android_activity::ndk::native_window::NativeWindow;

use crate::launcher::{LauncherState, Viewport16x9};

const DESIGN_WIDTH: u32 = 1280;
const DESIGN_HEIGHT: u32 = 720;

type Color = [u8; 4];

const BACKGROUND: Color = [12, 18, 31, 255];
const PANEL: Color = [22, 31, 49, 255];
const PANEL_ALT: Color = [29, 41, 62, 255];
const BORDER: Color = [53, 68, 94, 255];
const ACCENT: Color = [82, 160, 255, 255];
const TEXT: Color = [235, 241, 250, 255];
const MUTED: Color = [151, 166, 190, 255];
const WARNING: Color = [238, 184, 93, 255];
const GREEN: Color = [103, 205, 155, 255];

pub fn render(window: &NativeWindow, state: &LauncherState) -> Result<(), String> {
    let mut frame = window.lock(None).map_err(|error| format!("ANativeWindow_lock: {error}"))?;
    let width = u32::try_from(frame.width()).map_err(|_| "invalid window width".to_owned())?;
    let height = u32::try_from(frame.height()).map_err(|_| "invalid window height".to_owned())?;
    let stride = frame.stride();
    if width == 0 || height == 0 || stride < width as usize {
        return Err("invalid NativeWindow buffer geometry".to_owned());
    }

    let format = frame.format();
    if !matches!(
        format,
        HardwareBufferFormat::R8G8B8A8_UNORM | HardwareBufferFormat::R8G8B8X8_UNORM
    ) {
        return Err(format!("unsupported launcher buffer format: {format:?}"));
    }
    let bytes_per_pixel = format.bytes_per_pixel()
        .ok_or_else(|| "NativeWindow buffer has no packed pixel size".to_owned())?;
    if bytes_per_pixel != 4 {
        return Err(format!("expected 4-byte launcher pixels, received {bytes_per_pixel}"));
    }

    let required = stride.checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(bytes_per_pixel))
        .ok_or_else(|| "NativeWindow buffer length overflow".to_owned())?;
    let pixels = frame.bytes()
        .ok_or_else(|| "NativeWindow buffer does not expose packed bytes".to_owned())?;
    if pixels.len() < required {
        return Err("NativeWindow buffer is shorter than its declared geometry".to_owned());
    }

    for byte in pixels.iter_mut().take(required) {
        byte.write(0);
    }

    let viewport = Viewport16x9::fit(width, height)
        .ok_or_else(|| "zero-sized launcher viewport".to_owned())?;
    fill_rect(pixels, stride, viewport, 0, 0, DESIGN_WIDTH, DESIGN_HEIGHT, BACKGROUND);
    draw_rect(pixels, stride, viewport, 0, 0, DESIGN_WIDTH, 104, PANEL);
    draw_rect(pixels, stride, viewport, 0, 102, DESIGN_WIDTH, 2, BORDER);

    draw_text(pixels, stride, viewport, 48, 32, "PEANUTS ATMOSPHERE", 2, TEXT);
    draw_text(pixels, stride, viewport, 48, 78, "ANDROID SWITCH RUNTIME", 1, MUTED);

    draw_rect(pixels, stride, viewport, 1035, 24, 205, 62, PANEL_ALT);
    draw_rect(pixels, stride, viewport, 1035, 24, 4, 62, ACCENT);
    let fps_label = if state.target_fps() == 30 { "FRAME RATE 30 FPS" } else { "FRAME RATE 60 FPS" };
    draw_text(pixels, stride, viewport, 1050, 40, fps_label, 1, TEXT);

    draw_text(pixels, stride, viewport, 48, 132, "GAME LIBRARY", 2, TEXT);
    draw_text(pixels, stride, viewport, 48, 162, "NSP: SELECTABLE    XCI: INSPECTION ONLY", 1, MUTED);

    draw_rect(pixels, stride, viewport, 48, 198, 930, 464, PANEL);
    draw_rect(pixels, stride, viewport, 48, 198, 930, 2, BORDER);

    if state.games().is_empty() {
        draw_text(pixels, stride, viewport, 84, 250, "NO GAME PACKAGES FOUND", 2, WARNING);
        draw_text(pixels, stride, viewport, 84, 302, "ADD NSP OR XCI FILES TO THE GAMES FOLDER", 1, MUTED);
    } else {
        for (index, game) in state.games().iter().take(7).enumerate() {
            let y = 214 + index as u32 * 62;
            let selected = index == state.selected_index();
            let row_color = if selected { [38, 62, 94, 255] } else { PANEL_ALT };
            draw_rect(pixels, stride, viewport, 68, y, 890, 52, row_color);
            if selected {
                draw_rect(pixels, stride, viewport, 68, y, 5, 52, ACCENT);
            }
            draw_text(
                pixels, stride, viewport, 90, y + 12,
                &game.display_name, 2,
                if selected { TEXT } else { MUTED },
            );
            let kind = match game.container {
                crate::launcher::TitleContainer::Nsp => "NSP",
                crate::launcher::TitleContainer::Xci => "XCI",
            };
            let kind_color = if game.container.can_launch_with_current_loader() { GREEN } else { WARNING };
            draw_text(pixels, stride, viewport, 900, y + 18, kind, 1, kind_color);
        }
    }

    draw_rect(pixels, stride, viewport, 1000, 198, 240, 464, PANEL);
    draw_text(pixels, stride, viewport, 1024, 228, "SELECTED", 1, MUTED);
    if let Some(game) = state.selected_game() {
        draw_text(pixels, stride, viewport, 1024, 264, &game.display_name, 1, TEXT);
        let size_mib = game.file_size_bytes / (1024 * 1024);
        draw_text(pixels, stride, viewport, 1024, 308, &format!("SIZE {size_mib} MIB"), 1, MUTED);
        let launch_text = if game.container.can_launch_with_current_loader() {
            "TAP TO LAUNCH"
        } else {
            "XCI NOT READY"
        };
        draw_rect(pixels, stride, viewport, 1024, 380, 190, 58, PANEL_ALT);
        draw_rect(pixels, stride, viewport, 1024, 380, 4, 58, ACCENT);
        draw_text(pixels, stride, viewport, 1040, 402, launch_text, 1, TEXT);
    } else {
        draw_text(pixels, stride, viewport, 1024, 264, "NO SELECTION", 1, MUTED);
    }
    draw_rect(pixels, stride, viewport, 1024, 570, 190, 58, PANEL_ALT);
    draw_text(pixels, stride, viewport, 1040, 592, "RESCAN LIBRARY", 1, TEXT);

    draw_rect(pixels, stride, viewport, 48, 678, 1192, 2, BORDER);
    draw_text(pixels, stride, viewport, 48, 690, state.status(), 1, MUTED);
    draw_text(pixels, stride, viewport, 930, 690, "TOUCH / DPAD", 1, ACCENT);
    Ok(())
}

fn fill_rect(
    pixels: &mut [core::mem::MaybeUninit<u8>],
    stride: usize,
    viewport: Viewport16x9,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    color: Color,
) {
    draw_rect(pixels, stride, viewport, x, y, width, height, color);
}

fn draw_rect(
    pixels: &mut [core::mem::MaybeUninit<u8>],
    stride: usize,
    viewport: Viewport16x9,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    color: Color,
) {
    let x0 = viewport.x as u64 + (u64::from(x) * u64::from(viewport.width) / u64::from(DESIGN_WIDTH));
    let y0 = viewport.y as u64 + (u64::from(y) * u64::from(viewport.height) / u64::from(DESIGN_HEIGHT));
    let x1 = viewport.x as u64 + (u64::from(x.saturating_add(width)) * u64::from(viewport.width) / u64::from(DESIGN_WIDTH));
    let y1 = viewport.y as u64 + (u64::from(y.saturating_add(height)) * u64::from(viewport.height) / u64::from(DESIGN_HEIGHT));
    let frame_width = viewport.x as u64 + u64::from(viewport.width);
    let frame_height = viewport.y as u64 + u64::from(viewport.height);
    for py in y0.min(frame_height)..y1.min(frame_height) {
        for px in x0.min(frame_width)..x1.min(frame_width) {
            let offset = ((py as usize * stride) + px as usize) * 4;
            if let Some(pixel) = pixels.get_mut(offset..offset + 4) {
                pixel[0].write(color[0]);
                pixel[1].write(color[1]);
                pixel[2].write(color[2]);
                pixel[3].write(color[3]);
            }
        }
    }
}

fn draw_text(
    pixels: &mut [core::mem::MaybeUninit<u8>],
    stride: usize,
    viewport: Viewport16x9,
    x: u32,
    y: u32,
    text: &str,
    scale: u32,
    color: Color,
) {
    let mut cursor_x = x;
    for character in text.chars().take(80) {
        let rows = glyph(character);
        for (row_index, row) in rows.iter().enumerate() {
            for column in 0..5 {
                if row & (1 << (4 - column)) != 0 {
                    draw_rect(
                        pixels, stride, viewport,
                        cursor_x + column * scale,
                        y + row_index as u32 * scale,
                        scale.max(1), scale.max(1), color,
                    );
                }
            }
        }
        cursor_x = cursor_x.saturating_add(6 * scale);
        if cursor_x > 1240 {
            break;
        }
    }
}

fn glyph(character: char) -> [u8; 7] {
    match character.to_ascii_uppercase() {
        'A' => [14, 17, 17, 31, 17, 17, 17],
        'B' => [30, 17, 17, 30, 17, 17, 30],
        'C' => [14, 17, 16, 16, 16, 17, 14],
        'D' => [30, 17, 17, 17, 17, 17, 30],
        'E' => [31, 16, 16, 30, 16, 16, 31],
        'F' => [31, 16, 16, 30, 16, 16, 16],
        'G' => [14, 17, 16, 23, 17, 17, 15],
        'H' => [17, 17, 17, 31, 17, 17, 17],
        'I' => [14, 4, 4, 4, 4, 4, 14],
        'J' => [7, 2, 2, 2, 18, 18, 12],
        'K' => [17, 18, 20, 24, 20, 18, 17],
        'L' => [16, 16, 16, 16, 16, 16, 31],
        'M' => [17, 27, 21, 21, 17, 17, 17],
        'N' => [17, 25, 21, 19, 17, 17, 17],
        'O' => [14, 17, 17, 17, 17, 17, 14],
        'P' => [30, 17, 17, 30, 16, 16, 16],
        'Q' => [14, 17, 17, 17, 21, 18, 13],
        'R' => [30, 17, 17, 30, 20, 18, 17],
        'S' => [15, 16, 16, 14, 1, 1, 30],
        'T' => [31, 4, 4, 4, 4, 4, 4],
        'U' => [17, 17, 17, 17, 17, 17, 14],
        'V' => [17, 17, 17, 17, 17, 10, 4],
        'W' => [17, 17, 17, 21, 21, 21, 10],
        'X' => [17, 17, 10, 4, 10, 17, 17],
        'Y' => [17, 17, 10, 4, 4, 4, 4],
        'Z' => [31, 1, 2, 4, 8, 16, 31],
        '0' => [14, 17, 19, 21, 25, 17, 14],
        '1' => [4, 12, 4, 4, 4, 4, 14],
        '2' => [14, 17, 1, 2, 4, 8, 31],
        '3' => [30, 1, 1, 14, 1, 1, 30],
        '4' => [2, 6, 10, 18, 31, 2, 2],
        '5' => [31, 16, 16, 30, 1, 1, 30],
        '6' => [14, 16, 16, 30, 17, 17, 14],
        '7' => [31, 1, 2, 4, 8, 8, 8],
        '8' => [14, 17, 17, 14, 17, 17, 14],
        '9' => [14, 17, 17, 15, 1, 1, 14],
        '.' => [0, 0, 0, 0, 0, 6, 6],
        ',' => [0, 0, 0, 0, 6, 6, 4],
        ':' => [0, 6, 6, 0, 6, 6, 0],
        ';' => [0, 6, 6, 0, 6, 6, 4],
        '-' => [0, 0, 0, 31, 0, 0, 0],
        '_' => [0, 0, 0, 0, 0, 0, 31],
        '/' => [1, 2, 2, 4, 8, 8, 16],
        '\\' => [16, 8, 8, 4, 2, 2, 1],
        '(' => [2, 4, 8, 8, 8, 4, 2],
        ')' => [8, 4, 2, 2, 2, 4, 8],
        ' ' => [0; 7],
        _ => [31, 17, 5, 4, 4, 0, 4],
    }
}
