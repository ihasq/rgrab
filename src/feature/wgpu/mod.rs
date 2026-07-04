use std::{marker::PhantomData, ops::Deref};
use std::sync::Arc;
use std::{error::Error, fmt::Display};

use crate::prelude::{CaptureConfig, CaptureStream, VideoFrame};

#[cfg(target_os = "macos")]
use crate::platform::macos::{capture_stream::MacosCaptureConfig, frame::MacosVideoFrame};
#[cfg(target_os = "macos")]
use crate::feature::metal::*;
#[cfg(target_os = "macos")]
use metal::MTLStorageMode;
#[cfg(target_os = "macos")]
use metal::MTLTextureUsage;
#[cfg(target_os = "windows")]
use d3d12::ComPtr;
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::WAIT_OBJECT_0;
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{CloseHandle, GENERIC_ALL};
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Direct3D11::{D3D11CreateDevice, ID3D11Device5, ID3D11DeviceContext4, ID3D11Fence, ID3D11Resource, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC};
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Direct3D12::{D3D12_CLEAR_VALUE, D3D12_FENCE_FLAG_SHARED};
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Direct3D12::{ID3D12Fence, D3D12_CPU_PAGE_PROPERTY_UNKNOWN, D3D12_HEAP_FLAG_SHARED, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_MEMORY_POOL_UNKNOWN, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON, D3D12_TEXTURE_LAYOUT_UNKNOWN};
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory, IDXGIAdapter4, IDXGIFactory5};
#[cfg(target_os = "windows")]
use windows::Win32::System::Threading::{CreateEventA, WaitForSingleObjectEx, INFINITE};

#[cfg(target_os = "windows")]
use crate::platform::windows::capture_stream::{WindowsCaptureConfig, WindowsWgpuInterop};
#[cfg(target_os = "windows")]
use crate::feature::dx11::*;
#[cfg(target_os = "windows")]
use windows::{core::{Interface, ComInterface}, Graphics::DirectX::DirectXPixelFormat, Win32::Graphics::{Direct3D11::ID3D11Texture2D, Direct3D12::{ID3D12CommandQueue, ID3D12Device, ID3D12Resource, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET}}};
#[cfg(target_os = "windows")]
use std::ffi::c_void;
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
#[cfg(target_os = "linux")]
use ash::vk;
#[cfg(target_os = "linux")]
use crate::platform::linux::{
    capture_stream::LinuxCaptureConfig,
    frame::{
        LinuxDmaBufFrameDescriptor, LinuxVideoFrameBacking, DRM_FORMAT_ABGR8888,
        DRM_FORMAT_ARGB8888, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888,
    },
};

/// A capture config which can be supplied with a Wgpu device
pub trait WgpuCaptureConfigExt: Sized {
    fn with_wgpu_device(self, device: Arc<dyn AsRef<wgpu::Device> + Send + Sync + 'static>) -> Result<Self, String>;
    fn with_wgpu_device_zero_copy(self, device: Arc<dyn AsRef<wgpu::Device> + Send + Sync + 'static>) -> Result<Self, String>;
}

impl WgpuCaptureConfigExt for CaptureConfig {
    /// Supply a Wgpu device to the config, allowing the generation of Wgpu textures from video frames
    fn with_wgpu_device(self, wgpu_device: Arc<dyn AsRef<wgpu::Device> + Send + Sync + 'static>) -> Result<Self, String> {
        #[cfg(target_os = "macos")]
        {
            unsafe {
                let device = AsRef::<wgpu::Device>::as_ref(&*wgpu_device).as_hal::<wgpu::hal::api::Metal, _, _>(move |device| {
                    if let Some(device) = device {
                        Some(device.raw_device().lock().clone())
                    } else {
                        None
                    }
                }).expect("Expected metal device underneath wgpu");
                Ok(Self {
                    impl_capture_config: MacosCaptureConfig {
                        metal_device: device,
                        wgpu_device: Some(wgpu_device.clone()),
                        ..self.impl_capture_config
                    },
                    ..self
                })
            }
        }
        #[cfg(target_os = "windows")]
        {
            unsafe {
                let mut dxgi_adapter_result = Err("Unimplemented for this wgpu backend".to_string());
                AsRef::<wgpu::Device>::as_ref(wgpu_device.as_ref()).as_hal::<wgpu::hal::api::Dx12, _, _>(|device| {
                    let Some(device) = device else {
                        return;
                    };
                    let raw_device_ptr = device.raw_device().as_ptr() as *mut c_void;
                    let Some(d3d12_device) = ID3D12Device::from_raw_borrowed(&raw_device_ptr) else {
                        dxgi_adapter_result = Err("Failed to borrow wgpu d3d12 device".to_string());
                        return;
                    };
                    let adapter_luid = d3d12_device.GetAdapterLuid();
                    let dxgi_factory: IDXGIFactory5 = match CreateDXGIFactory() {
                        Err(error) => {
                            dxgi_adapter_result = Err(format!("Failed to create dxgi factory: {}", error.to_string()));
                            return;
                        },
                        Ok(factory) => factory,
                    };
                    dxgi_adapter_result = dxgi_factory.EnumAdapterByLuid::<IDXGIAdapter4>(adapter_luid)
                        .map_err(|error| format!("Failed to find matching dxgi adapter for wgpu device: {}", error.to_string()));
                });
                let dxgi_adapter = dxgi_adapter_result?;
                let mut d3d11_device = None;
                D3D11CreateDevice (
                    &dxgi_adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    None,
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&[D3D_FEATURE_LEVEL_11_0]),
                    D3D11_SDK_VERSION,
                    Some(&mut d3d11_device),
                    None,
                    None
                ).map_err(|error| format!("Failed to create d3d11 device from dxgi adapter: {}", error.to_string()))?;
                let d3d11_device = d3d11_device.unwrap();
                Ok(Self {
                    impl_capture_config: WindowsCaptureConfig {
                        d3d11_device: Some(d3d11_device),
                        wgpu_device: Some(wgpu_device),
                        dxgi_adapter: Some(dxgi_adapter),
                        ..self.impl_capture_config
                    },
                    ..self
                })
            }
        }
        #[cfg(target_os = "linux")]
        {
            Ok(Self {
                impl_capture_config: LinuxCaptureConfig {
                    wgpu_device: Some(wgpu_device),
                    ..self.impl_capture_config
                },
                ..self
            })
        }
    }

    /// Supply a Wgpu device and back Windows capture with D3D11On12 for zero-copy frame texture access.
    fn with_wgpu_device_zero_copy(self, wgpu_device: Arc<dyn AsRef<wgpu::Device> + Send + Sync + 'static>) -> Result<Self, String> {
        #[cfg(target_os = "macos")]
        {
            self.with_wgpu_device(wgpu_device)
        }
        #[cfg(target_os = "windows")]
        {
            let (dxgi_adapter, d3d11_device, wgpu_interop) = WindowsWgpuInterop::new(&wgpu_device)?;
            Ok(Self {
                impl_capture_config: WindowsCaptureConfig {
                    d3d11_device: Some(d3d11_device),
                    wgpu_device: Some(wgpu_device),
                    wgpu_interop: Some(wgpu_interop),
                    dxgi_adapter: Some(dxgi_adapter),
                    ..self.impl_capture_config
                },
                ..self
            })
        }
        #[cfg(target_os = "linux")]
        {
            linux_validate_wgpu_device_for_dmabuf(AsRef::<wgpu::Device>::as_ref(wgpu_device.as_ref()))?;
            Ok(Self {
                impl_capture_config: LinuxCaptureConfig {
                    wgpu_device: Some(wgpu_device),
                    ..self.impl_capture_config
                },
                ..self
            })
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
/// Identifies planes of a video frame
pub enum WgpuVideoFramePlaneTexture {
     /// The single RGBA plane for an RGBA format frame
     Rgba,
     /// The Luminance (Y, brightness) plane for a YCbCr format frame
     Luminance,
     /// The Chrominance (CbCr, Blue/Red) plane for a YCbCr format frame
     Chroma
}


/// Represents an error getting the texture from a video frame
#[derive(Clone, Debug)]
pub enum WgpuVideoFrameError {
    /// the backend texture couldn't be fetched
    NoBackendTexture,
    /// The requested plane isn't valid for this frame
    InvalidVideoPlaneTexture,
    /// No Wgpu device was supplied to the capture stream
    NoWgpuDevice,
    Other(String)
}


impl Display for WgpuVideoFrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoBackendTexture => f.write_str("WgpuVideoFrameError::NoBackendTexture"),
            Self::InvalidVideoPlaneTexture => f.write_str("WgpuVideoFrameError::InvalidVideoPlaneTexture"),
            Self::NoWgpuDevice => f.write_str("WgpuVideoFrameError::NoWgpuDevice"),
            Self::Other(error) => f.write_fmt(format_args!("WgpuVideoFrameError::Other(\"{}\")", error)),
        }
    }
}

impl Error for WgpuVideoFrameError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        None
    }

    fn description(&self) -> &str {
        "description() is deprecated; use Display"
    }

    fn cause(&self) -> Option<&dyn Error> {
        self.source()
    }
}

/// A Wgpu texture view of a captured frame.
///
/// On Windows zero-copy paths this guard owns the D3D11On12 unwrap lifetime. Keep it alive
/// until all GPU work using the texture has been submitted and completed.
pub struct WgpuFrameTexture<'frame> {
    texture: Option<wgpu::Texture>,
    #[cfg(target_os = "windows")]
    windows_zero_copy_guard: Option<WindowsWgpuZeroCopyGuard>,
    phantom_frame: PhantomData<&'frame VideoFrame>,
}

impl WgpuFrameTexture<'_> {
    /// Borrow the wrapped Wgpu texture.
    pub fn texture(&self) -> &wgpu::Texture {
        self.texture.as_ref().expect("texture is only taken during drop")
    }
}

impl AsRef<wgpu::Texture> for WgpuFrameTexture<'_> {
    fn as_ref(&self) -> &wgpu::Texture {
        self.texture()
    }
}

impl Deref for WgpuFrameTexture<'_> {
    type Target = wgpu::Texture;

    fn deref(&self) -> &Self::Target {
        self.texture()
    }
}

impl Drop for WgpuFrameTexture<'_> {
    fn drop(&mut self) {
        drop(self.texture.take());
        #[cfg(target_os = "windows")]
        drop(self.windows_zero_copy_guard.take());
    }
}

#[cfg(target_os = "windows")]
struct WindowsWgpuZeroCopyGuard {
    interop: Arc<WindowsWgpuInterop>,
    d3d11_resource: ID3D11Resource,
    wgpu_device: Arc<dyn AsRef<wgpu::Device> + Send + Sync + 'static>,
}

#[cfg(target_os = "windows")]
impl Drop for WindowsWgpuZeroCopyGuard {
    fn drop(&mut self) {
        let _ = AsRef::<wgpu::Device>::as_ref(self.wgpu_device.as_ref()).poll(wgpu::Maintain::Wait);
        unsafe {
            let _ = self.interop.d3d11on12_device.ReturnUnderlyingResource(
                &self.d3d11_resource,
                0,
                std::ptr::null(),
                std::ptr::null(),
            );
            self.interop.d3d11_context.Flush();
        }
    }
}

#[cfg(target_os = "windows")]
fn directx_pixel_format_to_wgpu_format(pixel_format: DirectXPixelFormat) -> Result<wgpu::TextureFormat, WgpuVideoFrameError> {
    match pixel_format {
        DirectXPixelFormat::B8G8R8A8Typeless => Ok(wgpu::TextureFormat::Bgra8Unorm),
        DirectXPixelFormat::B8G8R8A8UIntNormalized => Ok(wgpu::TextureFormat::Bgra8Unorm),
        DirectXPixelFormat::B8G8R8A8UIntNormalizedSrgb => Ok(wgpu::TextureFormat::Bgra8UnormSrgb),
        DirectXPixelFormat::R10G10B10A2Typeless => Ok(wgpu::TextureFormat::Rgb10a2Uint),
        DirectXPixelFormat::R10G10B10A2UInt => Ok(wgpu::TextureFormat::Rgb10a2Uint),
        DirectXPixelFormat::R10G10B10A2UIntNormalized => Ok(wgpu::TextureFormat::Rgb10a2Unorm),
        DirectXPixelFormat::R16G16B16A16Float => Ok(wgpu::TextureFormat::Rgba16Float),
        _ => Err(WgpuVideoFrameError::Other("Unsupported DirectXPixelFormat".to_string()))
    }
}

#[cfg(target_os = "linux")]
struct LinuxWgpuImportedTextureDrop {
    device: ash::Device,
    image: vk::Image,
    memory: vk::DeviceMemory,
    _descriptor: LinuxDmaBufFrameDescriptor,
}

#[cfg(target_os = "linux")]
impl Drop for LinuxWgpuImportedTextureDrop {
    fn drop(&mut self) {
        unsafe {
            self.device.destroy_image(self.image, None);
            self.device.free_memory(self.memory, None);
        }
    }
}

#[cfg(target_os = "linux")]
fn linux_drm_format_to_wgpu_format(
    drm_format: u32,
) -> Result<wgpu::TextureFormat, WgpuVideoFrameError> {
    match drm_format {
        DRM_FORMAT_ARGB8888 | DRM_FORMAT_XRGB8888 => Ok(wgpu::TextureFormat::Bgra8Unorm),
        DRM_FORMAT_ABGR8888 | DRM_FORMAT_XBGR8888 => Ok(wgpu::TextureFormat::Rgba8Unorm),
        _ => Err(WgpuVideoFrameError::Other(format!(
            "Unsupported DRM fourcc format for wgpu DMA-BUF import: 0x{drm_format:08x}"
        ))),
    }
}

#[cfg(target_os = "linux")]
fn linux_wgpu_format_to_vk_format(
    format: wgpu::TextureFormat,
) -> Result<vk::Format, WgpuVideoFrameError> {
    match format {
        wgpu::TextureFormat::Bgra8Unorm => Ok(vk::Format::B8G8R8A8_UNORM),
        wgpu::TextureFormat::Rgba8Unorm => Ok(vk::Format::R8G8B8A8_UNORM),
        _ => Err(WgpuVideoFrameError::Other(format!(
            "Unsupported wgpu texture format for Vulkan DMA-BUF import: {format:?}"
        ))),
    }
}

#[cfg(target_os = "linux")]
fn linux_required_vulkan_extensions_enabled(
    hal_device: &wgpu::hal::vulkan::Device,
) -> Result<(), WgpuVideoFrameError> {
    let enabled_extensions = hal_device.enabled_device_extensions();
    let required_extensions = [
        ash::extensions::khr::ExternalMemoryFd::name(),
        vk::ExtExternalMemoryDmaBufFn::name(),
        ash::extensions::ext::ImageDrmFormatModifier::name(),
    ];

    for required_extension in required_extensions {
        if !enabled_extensions
            .iter()
            .any(|enabled_extension| *enabled_extension == required_extension)
        {
            return Err(WgpuVideoFrameError::Other(format!(
                "wgpu Vulkan device is missing required DMA-BUF extension {}",
                required_extension.to_string_lossy()
            )));
        }
    }

    Ok(())
}

#[cfg(target_os = "linux")]
fn linux_validate_wgpu_device_for_dmabuf(device: &wgpu::Device) -> Result<(), String> {
    unsafe {
        device
            .as_hal::<wgpu::hal::api::Vulkan, _, _>(|hal_device| {
                let hal_device = hal_device.ok_or_else(|| {
                    "Linux zero-copy DMA-BUF import requires a Vulkan-backed wgpu device".to_string()
                })?;
                linux_required_vulkan_extensions_enabled(hal_device).map_err(|error| error.to_string())
            })
            .unwrap_or_else(|| {
                Err("Linux zero-copy DMA-BUF import requires a wgpu-core device".to_string())
            })
    }
}

#[cfg(target_os = "linux")]
fn linux_select_memory_type(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    memory_type_bits: u32,
) -> Option<u32> {
    let memory_properties =
        unsafe { instance.get_physical_device_memory_properties(physical_device) };
    for memory_type_index in 0..memory_properties.memory_type_count {
        if (memory_type_bits & (1 << memory_type_index)) != 0 {
            return Some(memory_type_index);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn linux_import_dmabuf_texture(
    device: &wgpu::Device,
    descriptor: &LinuxDmaBufFrameDescriptor,
    label: Option<&'static str>,
) -> Result<wgpu::Texture, WgpuVideoFrameError> {
    unsafe {
        device
            .as_hal::<wgpu::hal::api::Vulkan, _, _>(|hal_device| {
                let hal_device = hal_device.ok_or_else(|| {
                    WgpuVideoFrameError::Other(
                        "Linux zero-copy DMA-BUF import requires a Vulkan-backed wgpu device"
                            .to_string(),
                    )
                })?;
                linux_import_dmabuf_texture_from_hal(device, hal_device, descriptor, label)
            })
            .unwrap_or_else(|| {
                Err(WgpuVideoFrameError::Other(
                    "Linux zero-copy DMA-BUF import requires a wgpu-core device".to_string(),
                ))
            })
    }
}

#[cfg(target_os = "linux")]
unsafe fn linux_import_dmabuf_texture_from_hal(
    device: &wgpu::Device,
    hal_device: &wgpu::hal::vulkan::Device,
    descriptor: &LinuxDmaBufFrameDescriptor,
    label: Option<&'static str>,
) -> Result<wgpu::Texture, WgpuVideoFrameError> {
    linux_required_vulkan_extensions_enabled(hal_device)?;

    if descriptor.planes().len() != 1 {
        return Err(WgpuVideoFrameError::Other(
            "Only single-plane DMA-BUF frames are supported for Vulkan wgpu import".to_string(),
        ));
    }

    let wgpu_format = linux_drm_format_to_wgpu_format(descriptor.drm_format())?;
    let vk_format = linux_wgpu_format_to_vk_format(wgpu_format)?;
    let plane = &descriptor.planes()[0];
    let plane_size = plane
        .stride()
        .checked_mul(descriptor.height() as u64)
        .ok_or_else(|| WgpuVideoFrameError::Other("DMA-BUF plane size overflow".to_string()))?;
    let plane_layouts = [vk::SubresourceLayout {
        offset: plane.offset(),
        size: plane_size,
        row_pitch: plane.stride(),
        array_pitch: 0,
        depth_pitch: 0,
    }];

    let mut external_memory_info = vk::ExternalMemoryImageCreateInfo::builder()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
        .build();
    let mut drm_modifier_info = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::builder()
        .drm_format_modifier(descriptor.modifier())
        .plane_layouts(&plane_layouts)
        .build();
    let image_info = vk::ImageCreateInfo::builder()
        .push_next(&mut external_memory_info)
        .push_next(&mut drm_modifier_info)
        .flags(vk::ImageCreateFlags::empty())
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk_format)
        .extent(vk::Extent3D {
            width: descriptor.width(),
            height: descriptor.height(),
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED);

    let raw_device = hal_device.raw_device();
    let image = raw_device
        .create_image(&image_info, None)
        .map_err(|error| WgpuVideoFrameError::Other(format!("vkCreateImage failed: {error:?}")))?;
    let memory_requirements = raw_device.get_image_memory_requirements(image);
    let memory_type_index = linux_select_memory_type(
        hal_device.shared_instance().raw_instance(),
        hal_device.raw_physical_device(),
        memory_requirements.memory_type_bits,
    )
    .ok_or_else(|| {
        raw_device.destroy_image(image, None);
        WgpuVideoFrameError::Other(
            "No compatible Vulkan memory type for imported DMA-BUF image".to_string(),
        )
    })?;

    let imported_fd = plane.duplicate_fd().map_err(|error| {
        raw_device.destroy_image(image, None);
        WgpuVideoFrameError::Other(format!("Failed to duplicate DMA-BUF fd: {error}"))
    })?;
    let mut import_fd_info = vk::ImportMemoryFdInfoKHR::builder()
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
        .fd(imported_fd.as_raw_fd())
        .build();
    let mut dedicated_info = vk::MemoryDedicatedAllocateInfo::builder()
        .image(image)
        .build();
    let allocate_info = vk::MemoryAllocateInfo::builder()
        .push_next(&mut import_fd_info)
        .push_next(&mut dedicated_info)
        .allocation_size(memory_requirements.size)
        .memory_type_index(memory_type_index);
    let memory = match raw_device.allocate_memory(&allocate_info, None) {
        Ok(memory) => {
            std::mem::forget(imported_fd);
            memory
        }
        Err(error) => {
            raw_device.destroy_image(image, None);
            return Err(WgpuVideoFrameError::Other(format!(
                "vkAllocateMemory DMA-BUF import failed: {error:?}"
            )));
        }
    };

    if let Err(error) = raw_device.bind_image_memory(image, memory, 0) {
        raw_device.destroy_image(image, None);
        raw_device.free_memory(memory, None);
        return Err(WgpuVideoFrameError::Other(format!(
            "vkBindImageMemory failed for imported DMA-BUF: {error:?}"
        )));
    }

    let wgpu_size = wgpu::Extent3d {
        width: descriptor.width(),
        height: descriptor.height(),
        depth_or_array_layers: 1,
    };
    let hal_descriptor = wgpu::hal::TextureDescriptor {
        label,
        size: wgpu_size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu_format,
        usage: wgpu::hal::TextureUses::COPY_SRC | wgpu::hal::TextureUses::RESOURCE,
        memory_flags: wgpu::hal::MemoryFlags::empty(),
        view_formats: Vec::new(),
    };
    let hal_texture = wgpu::hal::vulkan::Device::texture_from_raw(
        image,
        &hal_descriptor,
        Some(Box::new(LinuxWgpuImportedTextureDrop {
            device: raw_device.clone(),
            image,
            memory,
            _descriptor: descriptor.clone(),
        })),
    );
    let descriptor = wgpu::TextureDescriptor {
        label,
        size: wgpu_size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu_format,
        usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    };

    Ok(device.create_texture_from_hal::<wgpu::hal::api::Vulkan>(
        hal_texture,
        &descriptor,
    ))
}

/// A video frame which can be used to create Wgpu textures
pub trait WgpuVideoFrameExt {
    /// Get the texture for the given plane of the video frame
    fn get_wgpu_texture(&self, plane: WgpuVideoFramePlaneTexture, label: Option<&'static str>) -> Result<wgpu::Texture, WgpuVideoFrameError>;
    /// Get a zero-copy texture for the given plane of the video frame.
    fn get_wgpu_texture_zero_copy<'frame>(&'frame self, plane: WgpuVideoFramePlaneTexture, label: Option<&'static str>) -> Result<WgpuFrameTexture<'frame>, WgpuVideoFrameError>;
}

impl WgpuVideoFrameExt for VideoFrame {
    fn get_wgpu_texture(&self, plane: WgpuVideoFramePlaneTexture, label: Option<&'static str>) -> Result<wgpu::Texture, WgpuVideoFrameError> {
        #[cfg(target_os = "macos")]
        {
            let wgpu_device = match &self.impl_video_frame {
                MacosVideoFrame::SCStream(sc_stream_frame) => sc_stream_frame.wgpu_device.clone(),
                MacosVideoFrame::CGDisplayStream(cg_display_stream_frame) => cg_display_stream_frame.wgpu_device.clone(),
            }.ok_or(WgpuVideoFrameError::NoWgpuDevice)?;
            let metal_plane = match plane {
                WgpuVideoFramePlaneTexture::Rgba => MetalVideoFramePlaneTexture::Rgba,
                WgpuVideoFramePlaneTexture::Chroma => MetalVideoFramePlaneTexture::Chroma,
                WgpuVideoFramePlaneTexture::Luminance => MetalVideoFramePlaneTexture::Luminance,
            };
            match MetalVideoFrameExt::get_metal_texture(self, metal_plane) {
                Ok(metal_texture) => {
                    unsafe {
                        let descriptor = wgpu::TextureDescriptor {
                            label,
                            size: wgpu::Extent3d {
                                width: metal_texture.width() as u32,
                                height: metal_texture.height() as u32,
                                depth_or_array_layers: metal_texture.depth() as u32,
                            },
                            mip_level_count: metal_texture.mipmap_level_count() as u32,
                            sample_count: metal_texture.sample_count() as u32,
                            dimension: match metal_texture.texture_type() {
                                metal::MTLTextureType::D2 |
                                metal::MTLTextureType::D2Multisample=> wgpu::TextureDimension::D2,
                                _ => return Err(WgpuVideoFrameError::Other("Unsupported metal texture type".to_string()))
                            },
                            format: match metal_texture.pixel_format() {
                                metal::MTLPixelFormat::BGRA8Unorm => wgpu::TextureFormat::Bgra8Unorm,
                                metal::MTLPixelFormat::BGRA8Unorm_sRGB => wgpu::TextureFormat::Bgra8UnormSrgb,
                                metal::MTLPixelFormat::RGBA8Sint => wgpu::TextureFormat::Rgba8Sint,
                                metal::MTLPixelFormat::RGBA8Uint => wgpu::TextureFormat::Rgba8Uint,
                                metal::MTLPixelFormat::RGBA8Unorm => wgpu::TextureFormat::Rgba8Unorm,
                                metal::MTLPixelFormat::RGBA8Unorm_sRGB => wgpu::TextureFormat::Rgba8UnormSrgb,
                                metal::MTLPixelFormat::RGBA8Snorm => wgpu::TextureFormat::Rgba8Snorm,
                                metal::MTLPixelFormat::RGB10A2Uint => wgpu::TextureFormat::Rgb10a2Uint,
                                metal::MTLPixelFormat::RGB10A2Unorm => wgpu::TextureFormat::Rgb10a2Unorm,
                                metal::MTLPixelFormat::RG8Sint => wgpu::TextureFormat::Rg8Sint,
                                metal::MTLPixelFormat::RG8Snorm => wgpu::TextureFormat::Rg8Snorm,
                                metal::MTLPixelFormat::RG8Uint => wgpu::TextureFormat::Rg8Uint,
                                metal::MTLPixelFormat::RG8Unorm => wgpu::TextureFormat::Rg8Unorm,
                                metal::MTLPixelFormat::R8Sint => wgpu::TextureFormat::R8Sint,
                                metal::MTLPixelFormat::R8Snorm => wgpu::TextureFormat::R8Snorm,
                                metal::MTLPixelFormat::R8Uint => wgpu::TextureFormat::R8Uint,
                                metal::MTLPixelFormat::R8Unorm => wgpu::TextureFormat::R8Unorm,
                                _ => return Err(WgpuVideoFrameError::Other(format!("Unsupported metal texture format: {:?}", metal_texture.pixel_format()))),
                            },
                            usage: {
                                let metal_usage = metal_texture.usage();
                                let storage_mode = metal_texture.storage_mode();
                                if metal_usage.contains(MTLTextureUsage::RenderTarget) { wgpu::TextureUsages::RENDER_ATTACHMENT } else { wgpu::TextureUsages::empty() }.union(
                                    if metal_usage.contains(MTLTextureUsage::ShaderRead ) { wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING } else { wgpu::TextureUsages::empty() } ).union( 
                                    if metal_usage.contains(MTLTextureUsage::ShaderWrite) { wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING } else { wgpu::TextureUsages::empty() } ).union(
                                        match storage_mode {
                                            MTLStorageMode::Managed |
                                            MTLStorageMode::Private |
                                            MTLStorageMode::Shared => wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
                                            MTLStorageMode::Memoryless => wgpu::TextureUsages::empty(),
                                        }
                                    )
                            },
                            view_formats: &[],
                        };
                        let wgpu_metal_texture = wgpu::hal::metal::Device::texture_from_raw(
                            metal_texture.clone(),
                            descriptor.format,
                            metal_texture.texture_type(),
                            metal_texture.array_length() as u32,
                            metal_texture.mipmap_level_count() as u32,
                            wgpu::hal::CopyExtent { width: metal_texture.width() as u32, height: metal_texture.height() as u32, depth: metal_texture.depth() as u32 }
                        );
                        Ok((&*wgpu_device).as_ref().create_texture_from_hal::<wgpu::hal::api::Metal>(wgpu_metal_texture, &descriptor))
                    }
                },
                Err(MacosVideoFrameError::InvalidVideoPlaneTexture) => Err(WgpuVideoFrameError::InvalidVideoPlaneTexture),
                Err(MacosVideoFrameError::NoImageBuffer) |
                Err(MacosVideoFrameError::NoIoSurface) => Err(WgpuVideoFrameError::NoBackendTexture),
                Err(MacosVideoFrameError::Other(e)) => Err(WgpuVideoFrameError::Other(e)),
            }
        }
        #[cfg(target_os = "windows")]
        {
            if plane != WgpuVideoFramePlaneTexture::Rgba {
                return Err(WgpuVideoFrameError::InvalidVideoPlaneTexture);
            }
            let wgpu_device = self.impl_video_frame.wgpu_device.as_ref()
                .ok_or(WgpuVideoFrameError::NoWgpuDevice)?.clone();
            let d3d11_5_device = self.impl_video_frame.device.cast::<ID3D11Device5>()
                .map_err(|error| WgpuVideoFrameError::Other(format!("Device is incompatible with resource sharing interface: {}", error)))?;
            let (frame_texture, pixel_format) = WindowsDx11VideoFrame::get_dx11_texture(self)
                .map_err(|_| WgpuVideoFrameError::NoBackendTexture)?;
            
            let wgpu_format = match pixel_format {
                DirectXPixelFormat::B8G8R8A8Typeless => wgpu::TextureFormat::Bgra8Unorm,
                DirectXPixelFormat::B8G8R8A8UIntNormalized => wgpu::TextureFormat::Bgra8Unorm,
                DirectXPixelFormat::B8G8R8A8UIntNormalizedSrgb => wgpu::TextureFormat::Bgra8UnormSrgb,
                DirectXPixelFormat::R10G10B10A2Typeless => wgpu::TextureFormat::Rgb10a2Uint,
                DirectXPixelFormat::R10G10B10A2UInt => wgpu::TextureFormat::Rgb10a2Uint,
                DirectXPixelFormat::R10G10B10A2UIntNormalized => wgpu::TextureFormat::Rgb10a2Unorm,
                DirectXPixelFormat::R16G16B16A16Float => wgpu::TextureFormat::Rgba16Float,
                _ => return Err(WgpuVideoFrameError::Other("Unsupported DirectXPixelFormat".to_string()))
            };
            unsafe {
                AsRef::as_ref(&*wgpu_device).as_hal::<wgpu::hal::api::Dx12, _, _>(|wgpu_dx12_device| {
                    let wgpu_dx12_device = wgpu_dx12_device.unwrap();
                    let d3d12_device_ptr = wgpu_dx12_device.raw_device().as_ptr() as *mut c_void;
                    let d3d12_device = ID3D12Device::from_raw_borrowed(&d3d12_device_ptr).unwrap();
                    let d3d12_queue_ptr = wgpu_dx12_device.raw_queue().as_ptr() as *mut c_void;
                    let d3d12_queue = ID3D12CommandQueue::from_raw_borrowed(&d3d12_queue_ptr).unwrap();

                    let mut frame_desc = D3D11_TEXTURE2D_DESC::default();
                    frame_texture.GetDesc(&mut frame_desc as *mut _);

                    let wgpu_size = wgpu::Extent3d {
                        width: frame_desc.Width,
                        height: frame_desc.Height,
                        depth_or_array_layers: frame_desc.ArraySize,
                    };

                    let d3d12_texture_desc = D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Alignment: 0,
                        Width: frame_desc.Width as u64,
                        Height: frame_desc.Height,
                        DepthOrArraySize: frame_desc.ArraySize as u16,
                        MipLevels: frame_desc.MipLevels as u16,
                        Format: frame_desc.Format,
                        SampleDesc: frame_desc.SampleDesc,
                        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
                    };
                    let d3d12_texture_heap_properties = D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
                        MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
                        CreationNodeMask: 0,
                        VisibleNodeMask: 0,
                    };  
                    let d3d12_texture_clear_value = D3D12_CLEAR_VALUE {
                        Format: frame_desc.Format,
                        Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_VALUE_0 {
                            Color: [0.0, 0.0, 0.0, 0.0]
                        }
                    };

                    let mut d3d12_texture = None;
                    d3d12_device.CreateCommittedResource(
                        &d3d12_texture_heap_properties as *const _,
                        D3D12_HEAP_FLAG_SHARED,
                        &d3d12_texture_desc as *const _,
                        D3D12_RESOURCE_STATE_COMMON,
                        Some(&d3d12_texture_clear_value),
                        &mut d3d12_texture as *mut _
                    ).map_err(|error| WgpuVideoFrameError::Other(format!("Failed to create d3d12 texture: {}", error.to_string())))?;
                    let d3d12_texture: ID3D12Resource = d3d12_texture.unwrap();

                    let dxgi_shared_texture_handle = d3d12_device.CreateSharedHandle(
                        &d3d12_texture,
                        None,
                        GENERIC_ALL.0,
                        None
                    ).map_err(|error| WgpuVideoFrameError::Other(format!("Failed to share d3d12 texture: {}", error.to_string())))?;

                    let d3d11_shared_texture: ID3D11Texture2D = d3d11_5_device.OpenSharedResource1(dxgi_shared_texture_handle)
                    .map_err(|error| WgpuVideoFrameError::Other(format!("Failed to use dxgi shared texture in d3d11: {}", error.to_string())))?;

                    let d3d12_fence: ID3D12Fence = d3d12_device.CreateFence(0, D3D12_FENCE_FLAG_SHARED)
                        .map_err(|error|  WgpuVideoFrameError::Other(format!("Failed to create fence: {}", error)))?;
                    let fence_event = CreateEventA(None, false, false, None)
                        .map_err(|error|  WgpuVideoFrameError::Other(format!("Failed to create fence event: {}", error)))?;
                    d3d12_fence.SetEventOnCompletion(1, fence_event)
                        .map_err(|error|  WgpuVideoFrameError::Other(format!("Failed to set fence completion event: {}", error.to_string())))?;

                    let dxgi_shared_fence_handle = d3d12_device.CreateSharedHandle(
                        &d3d12_fence,
                        None,
                        GENERIC_ALL.0,
                        None
                    ).map_err(|error| WgpuVideoFrameError::Other(format!("Failed to share fence with dxgi: {}", error.to_string())))?;

                    let mut d3d11_shared_fence = None;
                    d3d11_5_device.OpenSharedFence(dxgi_shared_fence_handle, &mut d3d11_shared_fence)
                        .map_err(|error| WgpuVideoFrameError::Other(format!("Failed to use dxgi shared fence: {}", error.to_string())))?;
                    let d3d11_shared_fence: ID3D11Fence = d3d11_shared_fence.unwrap();

                    {
                        let device_context: ID3D11DeviceContext4 = self.impl_video_frame.device.GetImmediateContext()
                            .map_err(|error| WgpuVideoFrameError::Other(format!("Failed to get d3d11 device context: {}", error.to_string())))?
                            .cast()
                            .map_err(|error| WgpuVideoFrameError::Other(format!("Failed to get d3d11 device context v4: {}", error.to_string())))?;
                        device_context.CopyResource(&d3d11_shared_texture, &frame_texture);
                        device_context.Signal(&d3d11_shared_fence, 1)
                            .map_err(|error| WgpuVideoFrameError::Other(format!("Failed to queue fence signal: {}", error.to_string())))?;
                        drop(frame_texture);
                        drop(d3d11_shared_texture);
                        drop(d3d11_shared_fence);
                        device_context.Flush();
                    }

                    CloseHandle(dxgi_shared_texture_handle)
                        .map_err(|error| WgpuVideoFrameError::Other(format!("Failed to close shared texture handle: {}", error.to_string())))?;

                    let texture_ptr: ComPtr<winapi::um::d3d12::ID3D12Resource> = d3d12::ComPtr::from_raw(d3d12_texture.into_raw() as *mut _);

                    let hal_texture = wgpu::hal::dx12::Device::texture_from_raw(
                        texture_ptr.clone(),
                        wgpu_format,
                        wgpu::TextureDimension::D2,
                        wgpu_size,
                        frame_desc.MipLevels.max(1),
                        frame_desc.SampleDesc.Count
                    );

                    d3d12_queue.Wait(&d3d12_fence, 1)
                        .map_err(|error| WgpuVideoFrameError::Other(format!("Failed to enqueue wait on fence: {}", error.to_string())))?;

                    if WaitForSingleObjectEx(fence_event, INFINITE, false) != WAIT_OBJECT_0 {
                        Err(WgpuVideoFrameError::Other(format!("Failed wait on completion fence")))?
                    }

                    CloseHandle(dxgi_shared_fence_handle)
                        .map_err(|error| WgpuVideoFrameError::Other(format!("Failed to close shared fence handle: {}", error.to_string())))?;
                    CloseHandle(fence_event)
                        .map_err(|error| WgpuVideoFrameError::Other(format!("Failed to close fence event handle: {}", error.to_string())))?;
                    
                    let desc = wgpu::TextureDescriptor {
                        label,
                        size: wgpu_size,
                        mip_level_count: frame_desc.MipLevels.max(1),
                        sample_count: frame_desc.SampleDesc.Count,
                        dimension: wgpu::TextureDimension::D2,
                        format: wgpu_format,
                        usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[wgpu_format]
                    };
                    let result = Ok((*wgpu_device).as_ref().create_texture_from_hal::<wgpu::hal::api::Dx12>(hal_texture, &desc));

                    // dirty hack to reduce the refount
                    std::mem::drop(std::mem::transmute_copy::<_, ComPtr<winapi::um::d3d12::ID3D12Resource>>(&texture_ptr));

                    result
                }).unwrap()
            }
        }
        #[cfg(target_os = "linux")]
        {
            if plane != WgpuVideoFramePlaneTexture::Rgba {
                return Err(WgpuVideoFrameError::InvalidVideoPlaneTexture);
            }
            match &self.impl_video_frame.backing {
                LinuxVideoFrameBacking::DmaBuf(frame) => {
                    let wgpu_device = frame
                        .wgpu_device
                        .as_ref()
                        .ok_or(WgpuVideoFrameError::NoWgpuDevice)?;
                    linux_import_dmabuf_texture(
                        AsRef::<wgpu::Device>::as_ref(wgpu_device.as_ref()),
                        &frame.descriptor,
                        label,
                    )
                }
            }
        }
    }

    fn get_wgpu_texture_zero_copy<'frame>(&'frame self, plane: WgpuVideoFramePlaneTexture, label: Option<&'static str>) -> Result<WgpuFrameTexture<'frame>, WgpuVideoFrameError> {
        #[cfg(target_os = "macos")]
        {
            let texture = self.get_wgpu_texture(plane, label)?;
            Ok(WgpuFrameTexture {
                texture: Some(texture),
                phantom_frame: PhantomData,
            })
        }
        #[cfg(target_os = "windows")]
        {
            if plane != WgpuVideoFramePlaneTexture::Rgba {
                return Err(WgpuVideoFrameError::InvalidVideoPlaneTexture);
            }

            let wgpu_device = self.impl_video_frame.wgpu_device.as_ref()
                .ok_or(WgpuVideoFrameError::NoWgpuDevice)?.clone();
            let interop = self.impl_video_frame.wgpu_interop.as_ref()
                .ok_or_else(|| WgpuVideoFrameError::Other("Capture stream was not created with a D3D11On12-backed wgpu device".to_string()))?
                .clone();
            let (frame_texture, pixel_format) = WindowsDx11VideoFrame::get_dx11_texture(self)
                .map_err(|_| WgpuVideoFrameError::NoBackendTexture)?;
            let wgpu_format = directx_pixel_format_to_wgpu_format(pixel_format)?;

            unsafe {
                let mut frame_desc = D3D11_TEXTURE2D_DESC::default();
                frame_texture.GetDesc(&mut frame_desc as *mut _);
                let d3d11_resource: ID3D11Resource = frame_texture.cast()
                    .map_err(|error| WgpuVideoFrameError::Other(format!("Failed to cast frame texture to ID3D11Resource: {}", error)))?;
                let d3d12_resource: ID3D12Resource = interop.d3d11on12_device.UnwrapUnderlyingResource(
                    &d3d11_resource,
                    &interop.d3d12_queue,
                ).map_err(|error| WgpuVideoFrameError::Other(format!("Failed to unwrap D3D11On12 frame resource: {}", error)))?;

                let wgpu_size = wgpu::Extent3d {
                    width: frame_desc.Width,
                    height: frame_desc.Height,
                    depth_or_array_layers: frame_desc.ArraySize,
                };
                let texture_ptr: ComPtr<winapi::um::d3d12::ID3D12Resource> = d3d12::ComPtr::from_raw(d3d12_resource.into_raw() as *mut _);
                let hal_texture = wgpu::hal::dx12::Device::texture_from_raw(
                    texture_ptr,
                    wgpu_format,
                    wgpu::TextureDimension::D2,
                    wgpu_size,
                    frame_desc.MipLevels.max(1),
                    frame_desc.SampleDesc.Count,
                );
                let desc = wgpu::TextureDescriptor {
                    label,
                    size: wgpu_size,
                    mip_level_count: frame_desc.MipLevels.max(1),
                    sample_count: frame_desc.SampleDesc.Count,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu_format,
                    usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[wgpu_format],
                };
                let texture = AsRef::<wgpu::Device>::as_ref(wgpu_device.as_ref()).create_texture_from_hal::<wgpu::hal::api::Dx12>(hal_texture, &desc);

                Ok(WgpuFrameTexture {
                    texture: Some(texture),
                    windows_zero_copy_guard: Some(WindowsWgpuZeroCopyGuard {
                        interop,
                        d3d11_resource,
                        wgpu_device,
                    }),
                    phantom_frame: PhantomData,
                })
            }
        }
        #[cfg(target_os = "linux")]
        {
            let texture = self.get_wgpu_texture(plane, label)?;
            Ok(WgpuFrameTexture {
                texture: Some(texture),
                phantom_frame: PhantomData,
            })
        }
    }
}

/// A capture stream which may have had a Wgpu device instance supplied to it
pub trait WgpuCaptureStreamExt {
    /// Gets the Wgpu device wrapper supplied to `CaptureConfig::with_wgpu_device(..)`
    fn get_wgpu_device_wrapper(&self) -> Option<Arc<dyn AsRef<wgpu::Device> + Send + Sync + 'static>>;
    /// Gets the Wgpu device referenced by device wrapper supplied to `CaptureConfig::with_wgpu_device(..)`
    fn get_wgpu_device(&self) -> Option<&wgpu::Device>;
}

impl WgpuCaptureStreamExt for CaptureStream {
    fn get_wgpu_device(&self) -> Option<&wgpu::Device> {
        #[cfg(target_os = "macos")]
        { self.impl_capture_stream.wgpu_device.as_ref().map(|wgpu_device| AsRef::<wgpu::Device>::as_ref(wgpu_device.as_ref())) }
        #[cfg(target_os = "windows")]
        { self.impl_capture_stream.wgpu_device.as_ref().map(|wgpu_device| AsRef::<wgpu::Device>::as_ref(wgpu_device.as_ref())) }
        #[cfg(target_os = "linux")]
        { self.impl_capture_stream.wgpu_device.as_ref().map(|wgpu_device| AsRef::<wgpu::Device>::as_ref(wgpu_device.as_ref())) }
    }

    fn get_wgpu_device_wrapper(&self) -> Option<Arc<dyn AsRef<wgpu::Device> + Send + Sync + 'static>> {
        #[cfg(target_os = "macos")]
        { self.impl_capture_stream.wgpu_device.clone() }
        #[cfg(target_os = "windows")]
        { self.impl_capture_stream.wgpu_device.clone() }
        #[cfg(target_os = "linux")]
        { self.impl_capture_stream.wgpu_device.clone() }
    }
}
