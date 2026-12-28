//! Rust NativeActivity entry point and minimal 16:9 launcher surface.

pub const ANDROID_APP_ABI_VERSION: u32 = 1;
pub const GUEST_PAGE_SIZE: usize = peanuts_memory::PAGE_SIZE;
pub const NCA_METADATA_AREA_BYTES: usize = peanuts_package::NCA_ENCRYPTED_HEADER_BYTES;
pub const GUEST_MEMORY_BUDGET_BYTES: u64 = peanuts_runtime::MAX_GUEST_MEMORY_BUDGET_BYTES;
pub const A64_STATE_BYTES: usize = core::mem::size_of::<peanuts_cpu::A64State>();

pub const fn android_app_abi_version() -> u32 {
    ANDROID_APP_ABI_VERSION
}

#[cfg(any(target_os = "android", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Viewport16x9 {
    left: usize,
    top: usize,
    width: usize,
    height: usize,
}

#[cfg(any(target_os = "android", test))]
fn viewport_16_9(width: usize, height: usize) -> Viewport16x9 {
    if width == 0 || height == 0 {
        return Viewport16x9 { left: 0, top: 0, width: 0, height: 0 };
    }
    if (width as u64) * 9 > (height as u64) * 16 {
        let content_width = height.saturating_mul(16) / 9;
        Viewport16x9 {
            left: width.saturating_sub(content_width) / 2,
            top: 0,
            width: content_width,
            height,
        }
    } else {
        let content_height = width.saturating_mul(9) / 16;
        Viewport16x9 {
            left: 0,
            top: height.saturating_sub(content_height) / 2,
            width,
            height: content_height,
        }
    }
}

#[cfg(any(target_os = "android", test))]
#[derive(Clone, Copy)]
struct Rect {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

#[cfg(any(target_os = "android", test))]
struct Canvas<'a> {
    pixels: &'a mut [u8],
    width: usize,
    height: usize,
    stride: usize,
}

#[cfg(any(target_os = "android", test))]
impl<'a> Canvas<'a> {
    fn new(pixels: &'a mut [u8], width: usize, height: usize, stride: usize) -> Option<Self> {
        if width == 0 || height == 0 || stride < width {
            return None;
        }
        let required = stride.checked_mul(height)?.checked_mul(4)?;
        if required > pixels.len() {
            return None;
        }
        Some(Self { pixels, width, height, stride })
    }

    fn fill(&mut self, rect: Rect, color: [u8; 4]) {
        let right = rect.x.saturating_add(rect.width).min(self.width);
        let bottom = rect.y.saturating_add(rect.height).min(self.height);
        let left = rect.x.min(self.width);
        let top = rect.y.min(self.height);
        for y in top..bottom {
            for x in left..right {
                let Some(offset) = y
                    .checked_mul(self.stride)
                    .and_then(|row| row.checked_add(x))
                    .and_then(|pixel| pixel.checked_mul(4))
                else {
                    return;
                };
                let Some(destination) = self.pixels.get_mut(offset..offset + 4) else {
                    return;
                };
                destination.copy_from_slice(&color);
            }
        }
    }

    fn glyph(character: u8) -> [u8; 5] {
        match character {
            b'A' => [2, 5, 7, 5, 5],
            b'B' => [6, 5, 6, 5, 6],
            b'C' => [3, 4, 4, 4, 3],
            b'D' => [6, 5, 5, 5, 6],
            b'E' => [7, 4, 6, 4, 7],
            b'F' => [7, 4, 6, 4, 4],
            b'G' => [3, 4, 5, 5, 3],
            b'H' => [5, 5, 7, 5, 5],
            b'I' => [7, 2, 2, 2, 7],
            b'J' => [1, 1, 1, 5, 2],
            b'K' => [5, 5, 6, 5, 5],
            b'L' => [4, 4, 4, 4, 7],
            b'M' => [5, 7, 7, 5, 5],
            b'N' => [5, 7, 7, 7, 5],
            b'O' => [2, 5, 5, 5, 2],
            b'P' => [6, 5, 6, 4, 4],
            b'Q' => [2, 5, 5, 7, 3],
            b'R' => [6, 5, 6, 5, 5],
            b'S' => [3, 4, 2, 1, 6],
            b'T' => [7, 2, 2, 2, 2],
            b'U' => [5, 5, 5, 5, 7],
            b'V' => [5, 5, 5, 5, 2],
            b'W' => [5, 5, 7, 7, 5],
            b'X' => [5, 5, 2, 5, 5],
            b'Y' => [5, 5, 2, 2, 2],
            b'Z' => [7, 1, 2, 4, 7],
            b'0' => [7, 5, 5, 5, 7],
            b'1' => [2, 6, 2, 2, 7],
            b'2' => [6, 1, 2, 4, 7],
            b'3' => [6, 1, 2, 1, 6],
            b'4' => [5, 5, 7, 1, 1],
            b'5' => [7, 4, 6, 1, 6],
            b'6' => [3, 4, 6, 5, 2],
            b'7' => [7, 1, 2, 2, 2],
            b'8' => [2, 5, 2, 5, 2],
            b'9' => [2, 5, 3, 1, 6],
            b':' => [0, 2, 0, 2, 0],
            b'/' => [1, 1, 2, 4, 4],
            b'-' => [0, 0, 7, 0, 0],
            b'.' => [0, 0, 0, 2, 2],
            _ => [0; 5],
        }
    }

    fn draw_text(
        &mut self,
        viewport: Viewport16x9,
        text: &str,
        x: usize,
        y: usize,
        scale: usize,
        color: [u8; 4],
    ) {
        if scale == 0 {
            return;
        }
        let origin_x = viewport.left.saturating_add(x);
        let origin_y = viewport.top.saturating_add(y);
        for (index, character) in text.bytes().enumerate() {
            let glyph = Self::glyph(character);
            let advance = index.saturating_mul(4).saturating_mul(scale);
            for (row, bits) in glyph.iter().enumerate() {
                for column in 0..3 {
                    if bits & (1 << (2 - column)) != 0 {
                        self.fill(
                            Rect {
                                x: origin_x.saturating_add(advance).saturating_add(column * scale),
                                y: origin_y.saturating_add(row * scale),
                                width: scale,
                                height: scale,
                            },
                            color,
                        );
                    }
                }
            }
        }
    }
}

#[cfg(any(target_os = "android", test))]
fn draw_launcher_rgba8888(pixels: &mut [u8], width: usize, height: usize, stride: usize) {
    let Some(mut canvas) = Canvas::new(pixels, width, height, stride) else {
        return;
    };
    canvas.fill(Rect { x: 0, y: 0, width, height }, [5, 8, 16, 255]);
    let viewport = viewport_16_9(width, height);
    if viewport.width == 0 || viewport.height == 0 {
        return;
    }
    let scale = (viewport.width / 1600).min(viewport.height / 900).max(1);
    canvas.fill(
        Rect { x: viewport.left, y: viewport.top, width: viewport.width, height: viewport.height },
        [12, 19, 32, 255],
    );
    canvas.fill(
        Rect { x: viewport.left, y: viewport.top, width: viewport.width, height: 8 * scale },
        [58, 220, 174, 255],
    );

    canvas.draw_text(viewport, "PEANUTS ATMOSPHERE", 80 * scale, 65 * scale, 4 * scale, [235, 245, 255, 255]);
    canvas.draw_text(viewport, "RUST REWRITE ARM64", 84 * scale, 105 * scale, 2 * scale, [139, 165, 194, 255]);

    let left = viewport.left + 80 * scale;
    let top = viewport.top + 190 * scale;
    let left_width = 860 * scale;
    let right_x = left + left_width + 28 * scale;
    let right_width = viewport.width.saturating_sub(80 * scale + 80 * scale + left_width + 28 * scale);
    canvas.fill(Rect { x: left, y: top, width: left_width, height: 470 * scale }, [22, 32, 51, 255]);
    canvas.fill(Rect { x: right_x, y: top, width: right_width, height: 470 * scale }, [22, 32, 51, 255]);
    canvas.fill(Rect { x: left, y: top, width: 7 * scale, height: 470 * scale }, [58, 220, 174, 255]);

    canvas.draw_text(viewport, "NATIVE ACTIVITY READY", 116 * scale, 225 * scale, 4 * scale, [104, 235, 188, 255]);
    canvas.draw_text(viewport, "GUEST MEMORY 4 GB", 116 * scale, 295 * scale, 3 * scale, [235, 245, 255, 255]);
    canvas.draw_text(viewport, "PACKAGE AUTH RSA ECDSA HMAC", 116 * scale, 360 * scale, 3 * scale, [188, 207, 229, 255]);
    canvas.draw_text(viewport, "PFS0 HFS0 NCA CNMT PARSERS", 116 * scale, 415 * scale, 3 * scale, [188, 207, 229, 255]);
    canvas.draw_text(viewport, "RENDERER NOT INITIALIZED", 116 * scale, 520 * scale, 3 * scale, [255, 195, 111, 255]);
    canvas.draw_text(viewport, "GAME LAUNCH NOT CONNECTED", 116 * scale, 580 * scale, 3 * scale, [255, 195, 111, 255]);
    canvas.draw_text(viewport, "SYSTEM STATUS", 980 * scale, 225 * scale, 4 * scale, [235, 245, 255, 255]);
    canvas.draw_text(viewport, "RUST CORE PRESENT", 980 * scale, 295 * scale, 3 * scale, [104, 235, 188, 255]);
    canvas.draw_text(viewport, "VULKAN PENDING", 980 * scale, 360 * scale, 3 * scale, [255, 195, 111, 255]);
    canvas.draw_text(viewport, "HORIZON IPC PENDING", 980 * scale, 415 * scale, 3 * scale, [255, 195, 111, 255]);
    canvas.draw_text(viewport, "16 9 LAUNCHER PREVIEW", 80 * scale, 825 * scale, 2 * scale, [139, 165, 194, 255]);
}

#[cfg(target_os = "android")]
fn render_native_window(window: &ndk::native_window::NativeWindow) {
    let native_window = window.ptr().as_ptr() as *mut ndk_sys::ANativeWindow;
    unsafe {
        let geometry_status = ndk_sys::ANativeWindow_setBuffersGeometry(native_window, 0, 0, 1);
        if geometry_status != 0 {
            return;
        }
        let mut buffer = core::mem::MaybeUninit::<ndk_sys::ANativeWindow_Buffer>::zeroed().assume_init();
        let mut dirty = ndk_sys::ARect { left: 0, top: 0, right: 0, bottom: 0 };
        if ndk_sys::ANativeWindow_lock(native_window, &mut buffer, &mut dirty) != 0 {
            return;
        }
        if buffer.format == 1 && !buffer.bits.is_null() {
            let width = usize::try_from(buffer.width).unwrap_or(0);
            let height = usize::try_from(buffer.height).unwrap_or(0);
            let stride = usize::try_from(buffer.stride).unwrap_or(0);
            if let Some(byte_count) = stride.checked_mul(height).and_then(|count| count.checked_mul(4)) {
                let pixel_bytes = core::slice::from_raw_parts_mut(buffer.bits.cast::<u8>(), byte_count);
                draw_launcher_rgba8888(pixel_bytes, width, height, stride);
            }
        }
        let _ = ndk_sys::ANativeWindow_unlockAndPost(native_window);
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(app: android_activity::AndroidApp) {
    use android_activity::{MainEvent, PollEvent};
    use std::time::Duration;
    let mut destroy_requested = false;
    while !destroy_requested {
        app.poll_events(Some(Duration::from_millis(16)), |event| match event {
            PollEvent::Main(MainEvent::Destroy) => destroy_requested = true,
            PollEvent::Main(MainEvent::InitWindow { .. })
            | PollEvent::Main(MainEvent::WindowResized { .. })
            | PollEvent::Main(MainEvent::RedrawNeeded { .. })
            | PollEvent::Main(MainEvent::GainedFocus) => {
                if let Some(window) = app.native_window() {
                    render_native_window(&window);
                }
            }
            PollEvent::Main(MainEvent::TerminateWindow { .. }) => {
                eprintln!("Peanuts Rust rewrite surface detached");
            }
            _ => {}
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_app_contract_is_stable() {
        assert_eq!(android_app_abi_version(), 1);
        assert_eq!(GUEST_PAGE_SIZE, 4096);
        assert_eq!(NCA_METADATA_AREA_BYTES, 0xC00);
        assert_eq!(GUEST_MEMORY_BUDGET_BYTES, 4 * 1024 * 1024 * 1024);
        assert!(A64_STATE_BYTES >= 31 * core::mem::size_of::<u64>());
    }

    #[test]
    fn viewport_is_centered_at_sixteen_nine() {
        assert_eq!(
            viewport_16_9(1280, 720),
            Viewport16x9 { left: 0, top: 0, width: 1280, height: 720 }
        );
        let wide = viewport_16_9(2392, 1080);
        assert_eq!(wide, Viewport16x9 { left: 236, top: 0, width: 1920, height: 1080 });
        let portrait = viewport_16_9(1080, 2392);
        assert!(portrait.width * 9 >= portrait.height * 16);
        assert!(portrait.width * 9 - portrait.height * 16 < 16);
    }

    #[test]
    fn launcher_draws_pixels_and_preserves_stride() {
        let width = 1200usize;
        let height = 675usize;
        let stride = width + 8;
        let mut pixels = vec![0u8; stride * height * 4];
        draw_launcher_rgba8888(&mut pixels, width, height, stride);
        let bottom_left = ((height - 1) * stride) * 4;
        assert_eq!(&pixels[bottom_left..bottom_left + 4], &[12, 19, 32, 255]);
        let middle = (height / 2 * stride + width / 2) * 4;
        assert_ne!(&pixels[middle..middle + 4], &[5, 8, 16, 255]);
    }
}
