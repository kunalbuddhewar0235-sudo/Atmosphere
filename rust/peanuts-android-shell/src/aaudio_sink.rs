//! Pure-Rust Android NDK AAudio low-latency stereo `i16` output sink.
//!
//! Binds directly to the stable Android NDK `libaaudio.so` C ABI (API 26+;
//! Nothing Phone 3a / A059 runs Android 17 / API 37) with zero C/C++ wrapper
//! code and zero extra crates. Writes are non-blocking (`timeout_nanos = 0`)
//! so audio pressure can never stall the Vulkan frame loop.

use peanuts_graphics_core::horizon_audren::AudrenAudioSink;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Clone, Debug, Default)]
pub struct AAudioDiagnostics {
    pub active: bool,
    pub sample_rate: u32,
    pub paused: bool,
    pub muted: bool,
    pub disconnected: bool,
    pub xrun_count: i32,
    pub partial_writes: u64,
    pub write_errors: u64,
    pub last_error_code: i32,
}

static GLOBAL_AUDIO_MUTED: AtomicBool = AtomicBool::new(false);
static GLOBAL_AUDIO_PAUSED: AtomicBool = AtomicBool::new(false);
static GLOBAL_AUDIO_RATE: AtomicI32 = AtomicI32::new(0);
static GLOBAL_AUDIO_XRUNS: AtomicI32 = AtomicI32::new(0);
static GLOBAL_AUDIO_DISCONNECTED: AtomicBool = AtomicBool::new(false);
static GLOBAL_AUDIO_PARTIAL_WRITES: AtomicU64 = AtomicU64::new(0);
static GLOBAL_AUDIO_WRITE_ERRORS: AtomicU64 = AtomicU64::new(0);
static GLOBAL_AUDIO_LAST_ERROR: AtomicI32 = AtomicI32::new(0);
static GLOBAL_AUDIO_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn set_global_audio_muted(muted: bool) {
    GLOBAL_AUDIO_MUTED.store(muted, Ordering::Release);
}

pub fn is_global_audio_muted() -> bool {
    GLOBAL_AUDIO_MUTED.load(Ordering::Acquire)
}

pub fn set_global_audio_paused(paused: bool) {
    GLOBAL_AUDIO_PAUSED.store(paused, Ordering::Release);
}

pub fn snapshot_audio_diagnostics() -> AAudioDiagnostics {
    AAudioDiagnostics {
        active: GLOBAL_AUDIO_ACTIVE.load(Ordering::Acquire),
        sample_rate: GLOBAL_AUDIO_RATE.load(Ordering::Acquire).max(0) as u32,
        paused: GLOBAL_AUDIO_PAUSED.load(Ordering::Acquire),
        muted: GLOBAL_AUDIO_MUTED.load(Ordering::Acquire),
        disconnected: GLOBAL_AUDIO_DISCONNECTED.load(Ordering::Acquire),
        xrun_count: GLOBAL_AUDIO_XRUNS.load(Ordering::Acquire),
        partial_writes: GLOBAL_AUDIO_PARTIAL_WRITES.load(Ordering::Acquire),
        write_errors: GLOBAL_AUDIO_WRITE_ERRORS.load(Ordering::Acquire),
        last_error_code: GLOBAL_AUDIO_LAST_ERROR.load(Ordering::Acquire),
    }
}

#[cfg(target_os = "android")]
mod ffi {
    use core::ffi::c_void;

    #[repr(C)]
    pub struct AAudioStreamBuilder {
        _opaque: [u8; 0],
    }

    #[repr(C)]
    pub struct AAudioStream {
        _opaque: [u8; 0],
    }

    pub type AAudioErrorCallback = Option<
        unsafe extern "C" fn(stream: *mut AAudioStream, user_data: *mut c_void, error: i32),
    >;

    pub const AAUDIO_OK: i32 = 0;
    pub const AAUDIO_ERROR_DISCONNECTED: i32 = -899;
    pub const AAUDIO_DIRECTION_OUTPUT: i32 = 0;
    pub const AAUDIO_FORMAT_PCM_I16: i32 = 1;
    // Verified from Android NDK aaudio/AAudio.h: EXCLUSIVE=0, SHARED=1.
    pub const AAUDIO_SHARING_MODE_SHARED: i32 = 1;
    pub const AAUDIO_PERFORMANCE_MODE_LOW_LATENCY: i32 = 12;

    #[link(name = "aaudio")]
    extern "C" {
        pub fn AAudio_createStreamBuilder(builder: *mut *mut AAudioStreamBuilder) -> i32;
        pub fn AAudioStreamBuilder_setDirection(builder: *mut AAudioStreamBuilder, direction: i32);
        pub fn AAudioStreamBuilder_setSampleRate(
            builder: *mut AAudioStreamBuilder,
            sample_rate: i32,
        );
        pub fn AAudioStreamBuilder_setChannelCount(
            builder: *mut AAudioStreamBuilder,
            channel_count: i32,
        );
        pub fn AAudioStreamBuilder_setFormat(builder: *mut AAudioStreamBuilder, format: i32);
        pub fn AAudioStreamBuilder_setSharingMode(
            builder: *mut AAudioStreamBuilder,
            sharing_mode: i32,
        );
        pub fn AAudioStreamBuilder_setPerformanceMode(
            builder: *mut AAudioStreamBuilder,
            mode: i32,
        );
        pub fn AAudioStreamBuilder_setErrorCallback(
            builder: *mut AAudioStreamBuilder,
            callback: AAudioErrorCallback,
            user_data: *mut c_void,
        );
        pub fn AAudioStreamBuilder_openStream(
            builder: *mut AAudioStreamBuilder,
            stream: *mut *mut AAudioStream,
        ) -> i32;
        pub fn AAudioStreamBuilder_delete(builder: *mut AAudioStreamBuilder) -> i32;
        pub fn AAudioStream_requestStart(stream: *mut AAudioStream) -> i32;
        pub fn AAudioStream_requestPause(stream: *mut AAudioStream) -> i32;
        pub fn AAudioStream_requestStop(stream: *mut AAudioStream) -> i32;
        pub fn AAudioStream_close(stream: *mut AAudioStream) -> i32;
        pub fn AAudioStream_getSampleRate(stream: *mut AAudioStream) -> i32;
        pub fn AAudioStream_getXRunCount(stream: *mut AAudioStream) -> i32;
        pub fn AAudioStream_write(
            stream: *mut AAudioStream,
            buffer: *const c_void,
            num_frames: i32,
            timeout_nanos: i64,
        ) -> i32;
    }
}

#[cfg(target_os = "android")]
unsafe extern "C" fn on_aaudio_error(
    _stream: *mut ffi::AAudioStream,
    user_data: *mut core::ffi::c_void,
    error: i32,
) {
    GLOBAL_AUDIO_LAST_ERROR.store(error, Ordering::Release);
    if error == ffi::AAUDIO_ERROR_DISCONNECTED {
        GLOBAL_AUDIO_DISCONNECTED.store(true, Ordering::Release);
        if !user_data.is_null() {
            let flag = &*(user_data as *const AtomicBool);
            flag.store(true, Ordering::Release);
        }
    }
}

#[cfg(target_os = "android")]
pub struct AAudioOutputSink {
    stream: *mut ffi::AAudioStream,
    sample_rate: u32,
    disconnected: Arc<AtomicBool>,
    locally_paused: bool,
    silence_buf: Vec<i16>,
}

#[cfg(target_os = "android")]
unsafe impl Send for AAudioOutputSink {}

#[cfg(target_os = "android")]
impl AAudioOutputSink {
    /// Open and start a shared low-latency stereo `i16` AAudio output stream.
    pub fn open(requested_rate: u32) -> Result<Self, String> {
        GLOBAL_AUDIO_DISCONNECTED.store(false, Ordering::Release);
        GLOBAL_AUDIO_LAST_ERROR.store(0, Ordering::Release);
        let disconnected = Arc::new(AtomicBool::new(false));
        let user_data = Arc::as_ptr(&disconnected) as *mut core::ffi::c_void;
        unsafe {
            let mut builder: *mut ffi::AAudioStreamBuilder = core::ptr::null_mut();
            let rc = ffi::AAudio_createStreamBuilder(&mut builder);
            if rc != ffi::AAUDIO_OK || builder.is_null() {
                GLOBAL_AUDIO_LAST_ERROR.store(rc, Ordering::Release);
                return Err(format!("AAudio_createStreamBuilder failed: {rc}"));
            }
            ffi::AAudioStreamBuilder_setDirection(builder, ffi::AAUDIO_DIRECTION_OUTPUT);
            ffi::AAudioStreamBuilder_setSampleRate(builder, requested_rate as i32);
            ffi::AAudioStreamBuilder_setChannelCount(builder, 2);
            ffi::AAudioStreamBuilder_setFormat(builder, ffi::AAUDIO_FORMAT_PCM_I16);
            ffi::AAudioStreamBuilder_setSharingMode(builder, ffi::AAUDIO_SHARING_MODE_SHARED);
            ffi::AAudioStreamBuilder_setPerformanceMode(
                builder,
                ffi::AAUDIO_PERFORMANCE_MODE_LOW_LATENCY,
            );
            ffi::AAudioStreamBuilder_setErrorCallback(builder, Some(on_aaudio_error), user_data);

            let mut stream: *mut ffi::AAudioStream = core::ptr::null_mut();
            let open_rc = ffi::AAudioStreamBuilder_openStream(builder, &mut stream);
            let _ = ffi::AAudioStreamBuilder_delete(builder);
            if open_rc != ffi::AAUDIO_OK || stream.is_null() {
                GLOBAL_AUDIO_LAST_ERROR.store(open_rc, Ordering::Release);
                return Err(format!("AAudioStreamBuilder_openStream failed: {open_rc}"));
            }

            let actual_rate = ffi::AAudioStream_getSampleRate(stream).max(1) as u32;
            let start_rc = ffi::AAudioStream_requestStart(stream);
            if start_rc != ffi::AAUDIO_OK {
                GLOBAL_AUDIO_LAST_ERROR.store(start_rc, Ordering::Release);
                let _ = ffi::AAudioStream_close(stream);
                return Err(format!("AAudioStream_requestStart failed: {start_rc}"));
            }

            GLOBAL_AUDIO_RATE.store(actual_rate as i32, Ordering::Release);
            GLOBAL_AUDIO_ACTIVE.store(true, Ordering::Release);
            GLOBAL_AUDIO_XRUNS.store(0, Ordering::Release);

            Ok(Self {
                stream,
                sample_rate: actual_rate,
                disconnected,
                locally_paused: false,
                silence_buf: Vec::new(),
            })
        }
    }

    fn sync_pause_state(&mut self) {
        let want_paused = GLOBAL_AUDIO_PAUSED.load(Ordering::Acquire);
        if want_paused == self.locally_paused {
            return;
        }
        unsafe {
            let rc = if want_paused {
                ffi::AAudioStream_requestPause(self.stream)
            } else {
                ffi::AAudioStream_requestStart(self.stream)
            };
            if rc == ffi::AAUDIO_OK {
                self.locally_paused = want_paused;
            } else {
                GLOBAL_AUDIO_LAST_ERROR.store(rc, Ordering::Release);
                if rc == ffi::AAUDIO_ERROR_DISCONNECTED {
                    self.disconnected.store(true, Ordering::Release);
                    GLOBAL_AUDIO_DISCONNECTED.store(true, Ordering::Release);
                }
            }
        }
    }
}

#[cfg(target_os = "android")]
impl AudrenAudioSink for AAudioOutputSink {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn submit_pcm_i16_stereo(&mut self, samples: &[i16]) -> Result<(), ()> {
        if self.disconnected.load(Ordering::Acquire) {
            GLOBAL_AUDIO_WRITE_ERRORS.fetch_add(1, Ordering::Relaxed);
            return Err(());
        }
        self.sync_pause_state();
        if self.locally_paused {
            return Ok(());
        }
        let total_frames = i32::try_from(samples.len() / 2).map_err(|_| ())?;
        if total_frames <= 0 {
            return Ok(());
        }
        let data_ptr = if GLOBAL_AUDIO_MUTED.load(Ordering::Acquire) {
            if self.silence_buf.len() < samples.len() {
                self.silence_buf.resize(samples.len(), 0);
            }
            self.silence_buf.as_ptr()
        } else {
            samples.as_ptr()
        };

        let mut offset_frames: i32 = 0;
        let mut attempts = 0;
        while offset_frames < total_frames && attempts < 3 {
            let remaining = total_frames - offset_frames;
            let written = unsafe {
                ffi::AAudioStream_write(
                    self.stream,
                    data_ptr.add((offset_frames as usize) * 2).cast(),
                    remaining,
                    0, // non-blocking so audio never stalls Vulkan rendering
                )
            };
            if written < 0 {
                GLOBAL_AUDIO_LAST_ERROR.store(written, Ordering::Release);
                GLOBAL_AUDIO_WRITE_ERRORS.fetch_add(1, Ordering::Relaxed);
                if written == ffi::AAUDIO_ERROR_DISCONNECTED {
                    self.disconnected.store(true, Ordering::Release);
                    GLOBAL_AUDIO_DISCONNECTED.store(true, Ordering::Release);
                }
                return Err(());
            }
            if written == 0 {
                GLOBAL_AUDIO_PARTIAL_WRITES.fetch_add(1, Ordering::Relaxed);
                break;
            }
            offset_frames += written;
            if offset_frames < total_frames {
                GLOBAL_AUDIO_PARTIAL_WRITES.fetch_add(1, Ordering::Relaxed);
            }
            attempts += 1;
        }
        let xruns = unsafe { ffi::AAudioStream_getXRunCount(self.stream) };
        if xruns >= 0 {
            GLOBAL_AUDIO_XRUNS.store(xruns, Ordering::Release);
        }
        Ok(())
    }
}

#[cfg(target_os = "android")]
impl Drop for AAudioOutputSink {
    fn drop(&mut self) {
        GLOBAL_AUDIO_ACTIVE.store(false, Ordering::Release);
        if !self.stream.is_null() {
            unsafe {
                let _ = ffi::AAudioStream_requestStop(self.stream);
                let _ = ffi::AAudioStream_close(self.stream);
            }
            self.stream = core::ptr::null_mut();
        }
    }
}

#[cfg(not(target_os = "android"))]
pub struct AAudioOutputSink;

#[cfg(not(target_os = "android"))]
impl AAudioOutputSink {
    pub fn open(_requested_rate: u32) -> Result<Self, String> {
        Err("AAudio is only available on Android".to_owned())
    }
}

#[cfg(not(target_os = "android"))]
impl AudrenAudioSink for AAudioOutputSink {
    fn sample_rate(&self) -> u32 {
        0
    }
    fn submit_pcm_i16_stereo(&mut self, _samples: &[i16]) -> Result<(), ()> {
        Err(())
    }
}
