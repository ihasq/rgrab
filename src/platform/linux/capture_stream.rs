use std::fmt;
#[cfg(feature = "wgpu")]
use std::sync::Arc;

use crate::{
    capturable_content::Capturable,
    capture_stream::{CaptureConfig, StreamCreateError, StreamError, StreamEvent, StreamStopError},
    prelude::CapturePixelFormat,
};

#[derive(Clone, Copy, Debug)]
pub(crate) struct LinuxCaptureAccessToken;

unsafe impl Send for LinuxCaptureAccessToken {}
unsafe impl Sync for LinuxCaptureAccessToken {}

impl LinuxCaptureAccessToken {
    pub(crate) fn allows_borderless(&self) -> bool {
        true
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct LinuxAudioCaptureConfig;

impl LinuxAudioCaptureConfig {
    pub fn new() -> Self {
        Self
    }
}

#[derive(Clone, Default)]
pub(crate) struct LinuxCaptureConfig {
    #[cfg(feature = "wgpu")]
    pub(crate) wgpu_device: Option<Arc<dyn AsRef<wgpu::Device> + Send + Sync + 'static>>,
}

impl fmt::Debug for LinuxCaptureConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("LinuxCaptureConfig");
        #[cfg(feature = "wgpu")]
        debug.field("wgpu_device", &self.wgpu_device.is_some());
        debug.finish()
    }
}

impl LinuxCaptureConfig {
    pub fn new() -> Self {
        Self {
            #[cfg(feature = "wgpu")]
            wgpu_device: None,
        }
    }
}

pub(crate) struct LinuxCaptureStream {
    #[cfg(feature = "wgpu")]
    pub(crate) wgpu_device: Option<Arc<dyn AsRef<wgpu::Device> + Send + Sync + 'static>>,
}

impl LinuxCaptureStream {
    pub fn supported_pixel_formats() -> &'static [CapturePixelFormat] {
        &[CapturePixelFormat::Bgra8888]
    }

    pub fn check_access(_borderless: bool) -> Option<LinuxCaptureAccessToken> {
        Some(LinuxCaptureAccessToken)
    }

    pub async fn request_access(_borderless: bool) -> Option<LinuxCaptureAccessToken> {
        Some(LinuxCaptureAccessToken)
    }

    pub fn new(
        _token: LinuxCaptureAccessToken,
        capture_config: CaptureConfig,
        _callback: Box<impl FnMut(Result<StreamEvent, StreamError>) + Send + 'static>,
    ) -> Result<Self, StreamCreateError> {
        let _ = (
            capture_config.output_size,
            capture_config.show_cursor,
            capture_config.pixel_format,
            &capture_config.capture_audio,
            &capture_config.impl_capture_config,
            capture_config.buffer_count,
        );
        match &capture_config.target {
            Capturable::Window(window) => {
                let _ = window;
            }
            Capturable::Display(display) => {
                let _ = display;
            }
        }
        Err(StreamCreateError::Other(
            "Linux CaptureStream is not implemented; construct VideoFrame from DMA-BUF for zero-copy wgpu import".to_string(),
        ))
    }

    pub fn stop(&mut self) -> Result<(), StreamStopError> {
        Ok(())
    }
}
