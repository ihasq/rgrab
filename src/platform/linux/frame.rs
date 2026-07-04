use std::{
    fmt,
    marker::PhantomData,
    os::fd::{AsRawFd, OwnedFd, RawFd},
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{
    frame::{AudioCaptureFrame, VideoCaptureFrame, VideoFrame},
    prelude::{AudioBufferError, AudioChannelCount, AudioChannelData, AudioSampleRate, Point},
    util::{Rect, Size},
};

const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

pub const DRM_FORMAT_XRGB8888: u32 = fourcc(b'X', b'R', b'2', b'4');
pub const DRM_FORMAT_ARGB8888: u32 = fourcc(b'A', b'R', b'2', b'4');
pub const DRM_FORMAT_XBGR8888: u32 = fourcc(b'X', b'B', b'2', b'4');
pub const DRM_FORMAT_ABGR8888: u32 = fourcc(b'A', b'B', b'2', b'4');
pub const DRM_FORMAT_RGBX8888: u32 = fourcc(b'R', b'X', b'2', b'4');
pub const DRM_FORMAT_RGBA8888: u32 = fourcc(b'R', b'A', b'2', b'4');
pub const DRM_FORMAT_BGRX8888: u32 = fourcc(b'B', b'X', b'2', b'4');
pub const DRM_FORMAT_BGRA8888: u32 = fourcc(b'B', b'A', b'2', b'4');
pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;
pub const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

#[derive(Clone)]
pub struct LinuxDmaBufPlane {
    fd: Arc<OwnedFd>,
    offset: u64,
    stride: u64,
}

impl LinuxDmaBufPlane {
    pub fn new(fd: OwnedFd, offset: u64, stride: u64) -> Self {
        Self {
            fd: Arc::new(fd),
            offset,
            stride,
        }
    }

    pub fn raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    pub fn offset(&self) -> u64 {
        self.offset
    }

    pub fn stride(&self) -> u64 {
        self.stride
    }

    #[cfg(feature = "wgpu")]
    pub(crate) fn duplicate_fd(&self) -> std::io::Result<OwnedFd> {
        self.fd.try_clone()
    }
}

impl fmt::Debug for LinuxDmaBufPlane {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinuxDmaBufPlane")
            .field("fd", &self.raw_fd())
            .field("offset", &self.offset)
            .field("stride", &self.stride)
            .finish()
    }
}

#[derive(Clone, Debug)]
pub struct LinuxDmaBufFrameDescriptor {
    width: u32,
    height: u32,
    drm_format: u32,
    modifier: u64,
    planes: Vec<LinuxDmaBufPlane>,
    dpi: f64,
    content_rect: Rect,
    duration: Duration,
    origin_time: Duration,
    capture_time: Instant,
}

impl LinuxDmaBufFrameDescriptor {
    pub fn new(
        width: u32,
        height: u32,
        drm_format: u32,
        modifier: u64,
        planes: Vec<LinuxDmaBufPlane>,
    ) -> Self {
        Self {
            width,
            height,
            drm_format,
            modifier,
            planes,
            dpi: 96.0,
            content_rect: Rect {
                origin: Point { x: 0.0, y: 0.0 },
                size: Size {
                    width: width as f64,
                    height: height as f64,
                },
            },
            duration: Duration::ZERO,
            origin_time: Duration::ZERO,
            capture_time: Instant::now(),
        }
    }

    pub fn with_dpi(mut self, dpi: f64) -> Self {
        self.dpi = dpi;
        self
    }

    pub fn with_content_rect(mut self, content_rect: Rect) -> Self {
        self.content_rect = content_rect;
        self
    }

    pub fn with_timing(
        mut self,
        duration: Duration,
        origin_time: Duration,
        capture_time: Instant,
    ) -> Self {
        self.duration = duration;
        self.origin_time = origin_time;
        self.capture_time = capture_time;
        self
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn drm_format(&self) -> u32 {
        self.drm_format
    }

    pub fn modifier(&self) -> u64 {
        self.modifier
    }

    pub fn planes(&self) -> &[LinuxDmaBufPlane] {
        &self.planes
    }
}

#[derive(Clone)]
pub(crate) struct LinuxDmaBufFrame {
    pub(crate) descriptor: LinuxDmaBufFrameDescriptor,
    pub(crate) frame_id: u64,
    #[cfg(feature = "wgpu")]
    pub(crate) wgpu_device: Option<Arc<dyn AsRef<wgpu::Device> + Send + Sync + 'static>>,
}

impl fmt::Debug for LinuxDmaBufFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("LinuxDmaBufFrame");
        debug
            .field("descriptor", &self.descriptor)
            .field("frame_id", &self.frame_id);
        #[cfg(feature = "wgpu")]
        debug.field("wgpu_device", &self.wgpu_device.is_some());
        debug.finish()
    }
}

#[derive(Clone, Debug)]
pub(crate) enum LinuxVideoFrameBacking {
    DmaBuf(LinuxDmaBufFrame),
}

#[derive(Clone, Debug)]
pub(crate) struct LinuxVideoFrame {
    pub(crate) backing: LinuxVideoFrameBacking,
}

impl VideoFrame {
    pub unsafe fn from_linux_dma_buf(
        descriptor: LinuxDmaBufFrameDescriptor,
        frame_id: u64,
    ) -> Self {
        Self {
            impl_video_frame: LinuxVideoFrame {
                backing: LinuxVideoFrameBacking::DmaBuf(LinuxDmaBufFrame {
                    descriptor,
                    frame_id,
                    #[cfg(feature = "wgpu")]
                    wgpu_device: None,
                }),
            },
        }
    }

    #[cfg(feature = "wgpu")]
    pub unsafe fn from_linux_dma_buf_with_wgpu_device(
        descriptor: LinuxDmaBufFrameDescriptor,
        frame_id: u64,
        wgpu_device: Arc<dyn AsRef<wgpu::Device> + Send + Sync + 'static>,
    ) -> Self {
        Self {
            impl_video_frame: LinuxVideoFrame {
                backing: LinuxVideoFrameBacking::DmaBuf(LinuxDmaBufFrame {
                    descriptor,
                    frame_id,
                    wgpu_device: Some(wgpu_device),
                }),
            },
        }
    }
}

pub trait LinuxDmaBufVideoFrameExt {
    fn linux_dma_buf_descriptor(&self) -> Option<&LinuxDmaBufFrameDescriptor>;

    #[cfg(feature = "wgpu")]
    fn with_linux_wgpu_device(
        self,
        wgpu_device: Arc<dyn AsRef<wgpu::Device> + Send + Sync + 'static>,
    ) -> Self;
}

impl LinuxDmaBufVideoFrameExt for VideoFrame {
    fn linux_dma_buf_descriptor(&self) -> Option<&LinuxDmaBufFrameDescriptor> {
        match &self.impl_video_frame.backing {
            LinuxVideoFrameBacking::DmaBuf(frame) => Some(&frame.descriptor),
        }
    }

    #[cfg(feature = "wgpu")]
    fn with_linux_wgpu_device(
        mut self,
        wgpu_device: Arc<dyn AsRef<wgpu::Device> + Send + Sync + 'static>,
    ) -> Self {
        match &mut self.impl_video_frame.backing {
            LinuxVideoFrameBacking::DmaBuf(frame) => {
                frame.wgpu_device = Some(wgpu_device);
            }
        }
        self
    }
}

impl VideoCaptureFrame for LinuxVideoFrame {
    fn dpi(&self) -> f64 {
        match &self.backing {
            LinuxVideoFrameBacking::DmaBuf(frame) => frame.descriptor.dpi,
        }
    }

    fn content_rect(&self) -> Rect {
        match &self.backing {
            LinuxVideoFrameBacking::DmaBuf(frame) => frame.descriptor.content_rect,
        }
    }

    fn size(&self) -> Size {
        match &self.backing {
            LinuxVideoFrameBacking::DmaBuf(frame) => Size {
                width: frame.descriptor.width as f64,
                height: frame.descriptor.height as f64,
            },
        }
    }

    fn duration(&self) -> Duration {
        match &self.backing {
            LinuxVideoFrameBacking::DmaBuf(frame) => frame.descriptor.duration,
        }
    }

    fn origin_time(&self) -> Duration {
        match &self.backing {
            LinuxVideoFrameBacking::DmaBuf(frame) => frame.descriptor.origin_time,
        }
    }

    fn capture_time(&self) -> Instant {
        match &self.backing {
            LinuxVideoFrameBacking::DmaBuf(frame) => frame.descriptor.capture_time,
        }
    }

    fn frame_id(&self) -> u64 {
        match &self.backing {
            LinuxVideoFrameBacking::DmaBuf(frame) => frame.frame_id,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct LinuxAudioFrame {
    phantom: PhantomData<()>,
}

impl AudioCaptureFrame for LinuxAudioFrame {
    fn sample_rate(&self) -> AudioSampleRate {
        AudioSampleRate::Hz48000
    }

    fn channel_count(&self) -> AudioChannelCount {
        AudioChannelCount::Stereo
    }

    fn audio_channel_buffer(
        &mut self,
        _channel: usize,
    ) -> Result<AudioChannelData<'_>, AudioBufferError> {
        Err(AudioBufferError::Other(
            "Linux audio frames are not implemented".to_string(),
        ))
    }

    fn duration(&self) -> Duration {
        Duration::ZERO
    }

    fn origin_time(&self) -> Duration {
        Duration::ZERO
    }

    fn frame_id(&self) -> u64 {
        0
    }
}
