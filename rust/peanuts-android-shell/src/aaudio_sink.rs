//! Pure-Rust Android NDK AAudio low-latency stereo `i16` output sink.
//!
//! Binds directly to the stable Android NDK `libaaudio.so` C ABI (API 26+;
//! Nothing Phone 3a / A059 runs Android 17 / API 37) with zero C/C++ wrapper
//! code and zero extra crates. Writes are non-blocking (`timeout_nanos = 0`)
//! so audio pressure can never stall the Vulkan frame loop.

use peanuts_graphics_core::horizon_audren::AudrenAudioSink;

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

    pub const AAUDIO_OK: i32 = 0;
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
        pub fn AAudioStreamBuilder_openStream(
            builder: *mut AAudioStreamBuilder,
            stream: *mut *mut AAudioStream,
        ) -> i32;
        pub fn AAudioStreamBuilder_delete(builder: *mut AAudioStreamBuilder) -> i32;
        pub fn AAudioStream_requestStart(stream: *mut AAudioStream) -> i32;
        pub fn AAudioStream_requestStop(stream: *mut AAudioStream) -> i32;
        pub fn AAudioStream_close(stream: *mut AAudioStream) -> i32;
        pub fn AAudioStream_getSampleRate(stream: *mut AAudioStream) -> i32;
        pub fn AAudioStream_write(
            stream: *mut AAudioStream,
            buffer: *const c_void,
            num_frames: i32,
            timeout_nanos: i64,
        ) -> i32;
    }
}

#[cfg(target_os = "android")]
pub struct AAudioOutputSink {
    stream: *mut ffi::AAudioStream,
    sample_rate: u32,
}

#[cfg(target_os = "android")]
unsafe impl Send for AAudioOutputSink {}

#[cfg(target_os = "android")]
impl AAudioOutputSink {
    /// Open and start a shared low-latency stereo `i16` AAudio output stream.
    pub fn open(requested_rate: u32) -> Result<Self, String> {
        unsafe {
            let mut builder: *mut ffi::AAudioStreamBuilder = core::ptr::null_mut();
            let rc = ffi::AAudio_createStreamBuilder(&mut builder);
            if rc != ffi::AAUDIO_OK || builder.is_null() {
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

            let mut stream: *mut ffi::AAudioStream = core::ptr::null_mut();
            let open_rc = ffi::AAudioStreamBuilder_openStream(builder, &mut stream);
            let _ = ffi::AAudioStreamBuilder_delete(builder);
            if open_rc != ffi::AAUDIO_OK || stream.is_null() {
                return Err(format!("AAudioStreamBuilder_openStream failed: {open_rc}"));
            }

            let actual_rate = ffi::AAudioStream_getSampleRate(stream).max(1) as u32;
            let start_rc = ffi::AAudioStream_requestStart(stream);
            if start_rc != ffi::AAUDIO_OK {
                let _ = ffi::AAudioStream_close(stream);
                return Err(format!("AAudioStream_requestStart failed: {start_rc}"));
            }

            Ok(Self {
                stream,
                sample_rate: actual_rate,
            })
        }
    }
}

#[cfg(target_os = "android")]
impl AudrenAudioSink for AAudioOutputSink {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn submit_pcm_i16_stereo(&mut self, samples: &[i16]) -> Result<(), ()> {
        let frames = i32::try_from(samples.len() / 2).map_err(|_| ())?;
        if frames <= 0 {
            return Ok(());
        }
        let written = unsafe {
            ffi::AAudioStream_write(
                self.stream,
                samples.as_ptr().cast(),
                frames,
                0, // non-blocking so audio never stalls rendering
            )
        };
        if written >= 0 {
            Ok(())
        } else {
            Err(())
        }
    }
}

#[cfg(target_os = "android")]
impl Drop for AAudioOutputSink {
    fn drop(&mut self) {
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
