//! Direct3D 11 bindings (spec/ddraw.md §4): the interfaces, methods, structures and constants the renderer uses,
//! called through their vtables (`stdcall`). Windows x86 only. Method numbers count from the start of the vtable in the
//! declaration order of `d3d11.h` (IUnknown 0..=2, ID3D11DeviceChild 3..=6).

#![allow(clippy::too_many_arguments)]

use crate::error::Error;
use core::ffi::c_void;
use core::mem::transmute_copy;
use core::ptr::{null, null_mut, NonNull};

pub type HRESULT = i32;

/// Success codes → `Ok`; failure codes → [`Error::Hresult`] unchanged.
pub fn check(result: HRESULT) -> Result<(), Error> {
    if result >= 0 {
        Ok(())
    } else {
        Err(Error::Hresult(result))
    }
}

/// An owned COM interface pointer: `AddRef` on clone, `Release` on drop.
#[repr(transparent)]
pub struct Com(NonNull<c_void>);

impl Com {
    /// Takes over one reference.
    ///
    /// # Safety
    /// `raw` is null or a live COM interface pointer whose reference the caller owns.
    pub unsafe fn from_raw(raw: *mut c_void) -> Option<Self> {
        NonNull::new(raw).map(Self)
    }

    pub fn as_raw(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    /// Method `index` of the vtable as the function pointer type `F`.
    ///
    /// # Safety
    /// `F` is the `extern "system"` signature of that method.
    unsafe fn method<F: Copy>(&self, index: usize) -> F {
        let vtable = *(self.0.as_ptr() as *const *const usize);
        transmute_copy(&*vtable.add(index))
    }

    /// `IUnknown::QueryInterface`.
    pub fn query(&self, iid: &Guid) -> Result<Com, Error> {
        let mut out = null_mut();
        // SAFETY: method 0 is QueryInterface on every interface.
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HRESULT = self.method(0);
            check(f(self.as_raw(), iid, &mut out))?;
            Com::from_raw(out).ok_or(Error::Fail)
        }
    }

    /// `ID3D11DeviceChild::GetDevice` (method 3) for device children.
    fn child_device(&self) -> Option<Com> {
        let mut out = null_mut();
        // SAFETY: only called on ID3D11DeviceChild interfaces.
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) = self.method(3);
            f(self.as_raw(), &mut out);
            Com::from_raw(out)
        }
    }
}

impl Clone for Com {
    fn clone(&self) -> Self {
        // SAFETY: method 1 is AddRef.
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void) -> u32 = self.method(1);
            f(self.as_raw());
        }
        Self(self.0)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: method 2 is Release; this pointer owns one reference.
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void) -> u32 = self.method(2);
            f(self.as_raw());
        }
    }
}

impl PartialEq for Com {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

macro_rules! interfaces {
    ($($name:ident),* $(,)?) => {$(
        #[derive(Clone, PartialEq)]
        #[repr(transparent)]
        pub struct $name(pub Com);

        impl $name {
            pub fn as_raw(&self) -> *mut c_void {
                self.0.as_raw()
            }

            /// # Safety
            /// See [`Com::from_raw`]; `raw` is this interface.
            pub unsafe fn from_raw(raw: *mut c_void) -> Option<Self> {
                Com::from_raw(raw).map(Self)
            }
        }
    )*};
}

interfaces!(
    Device,
    Context,
    Texture2D,
    Resource,
    ShaderResourceView,
    RenderTargetView,
    Buffer,
    VertexShader,
    PixelShader,
    InputLayout,
    BlendState,
    SamplerState,
    RasterizerState,
    Blob,
    SwapChain,
);

/// Raw pointer of an optional interface (null for `None`).
pub fn raw<T: AsRaw>(value: Option<&T>) -> *mut c_void {
    value.map_or(null_mut(), AsRaw::as_raw)
}

pub trait AsRaw {
    fn as_raw(&self) -> *mut c_void;
}

macro_rules! as_raw {
    ($($name:ident),*) => {$(
        impl AsRaw for $name {
            fn as_raw(&self) -> *mut c_void {
                self.0.as_raw()
            }
        }
    )*};
}

as_raw!(Texture2D, Resource, ShaderResourceView, RenderTargetView, Buffer, PixelShader, BlendState, SamplerState);

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Guid(pub u32, pub u16, pub u16, pub [u8; 8]);

pub const IID_TEXTURE2D: Guid = Guid(0x6f15aaf2, 0xd208, 0x4e89, [0x9a, 0xb4, 0x48, 0x95, 0x35, 0xd3, 0x4f, 0x9c]);
const IID_DXGI_DEVICE: Guid = Guid(0x54ec77fa, 0x1377, 0x44e6, [0x8c, 0x32, 0x88, 0xfd, 0x5f, 0x44, 0xc8, 0x4c]);
const IID_DXGI_FACTORY: Guid = Guid(0x7b7166ec, 0x21c7, 0x44ae, [0xb2, 0x1a, 0xc9, 0xae, 0x32, 0x1a, 0xe3, 0x69]);

// DXGI_FORMAT
pub const FORMAT_R32G32B32A32_FLOAT: u32 = 2;
pub const FORMAT_R32G32B32A32_SINT: u32 = 4;
pub const FORMAT_R32G32_FLOAT: u32 = 16;
pub const FORMAT_R32G32_UINT: u32 = 17;
pub const FORMAT_R8G8B8A8_UNORM: u32 = 28;
pub const FORMAT_R32_UINT: u32 = 42;
pub const FORMAT_R8_UINT: u32 = 62;
pub const FORMAT_B8G8R8A8_UNORM: u32 = 87;

pub const SRV_DIMENSION_BUFFER: u32 = 1;
pub const SRV_DIMENSION_TEXTURE2D: u32 = 4;
pub const RTV_DIMENSION_TEXTURE2D: u32 = 4;

pub const USAGE_DEFAULT: u32 = 0;
pub const USAGE_DYNAMIC: u32 = 2;
pub const USAGE_STAGING: u32 = 3;
pub const BIND_VERTEX_BUFFER: u32 = 0x1;
pub const BIND_CONSTANT_BUFFER: u32 = 0x4;
pub const BIND_SHADER_RESOURCE: u32 = 0x8;
pub const BIND_RENDER_TARGET: u32 = 0x20;
pub const CPU_ACCESS_WRITE: u32 = 0x10000;
pub const CPU_ACCESS_READ: u32 = 0x20000;
pub const MAP_READ: u32 = 1;
pub const MAP_WRITE_DISCARD: u32 = 4;
pub const MAP_WRITE_NO_OVERWRITE: u32 = 5;
pub const INPUT_PER_INSTANCE_DATA: u32 = 1;
pub const PRIMITIVE_TOPOLOGY_TRIANGLELIST: u32 = 4;
pub const FILTER_MIN_MAG_MIP_POINT: u32 = 0;
pub const FILTER_MIN_MAG_MIP_LINEAR: u32 = 0x15;
pub const TEXTURE_ADDRESS_CLAMP: u32 = 3;
pub const FLOAT32_MAX: f32 = 3.402_823_466e38;
pub const FILL_SOLID: u32 = 3;
pub const CULL_NONE: u32 = 1;

pub const BLEND_ZERO: u32 = 1;
pub const BLEND_ONE: u32 = 2;
pub const BLEND_SRC_COLOR: u32 = 3;
pub const BLEND_SRC_ALPHA: u32 = 5;
pub const BLEND_INV_SRC_ALPHA: u32 = 6;
pub const BLEND_DEST_ALPHA: u32 = 7;
pub const BLEND_DEST_COLOR: u32 = 9;
pub const BLEND_BLEND_FACTOR: u32 = 14;
pub const BLEND_INV_BLEND_FACTOR: u32 = 15;
pub const BLEND_OP_ADD: u32 = 1;
pub const COLOR_WRITE_RGB: u8 = 0x7;
pub const COLOR_WRITE_ALL: u8 = 0xf;
pub const USAGE_RENDER_TARGET_OUTPUT: u32 = 0x20;
pub const SWAP_EFFECT_DISCARD: u32 = 0;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Texture2DDesc {
    pub width: u32,
    pub height: u32,
    pub mip_levels: u32,
    pub array_size: u32,
    pub format: u32,
    pub sample_count: u32,
    pub sample_quality: u32,
    pub usage: u32,
    pub bind_flags: u32,
    pub cpu_access_flags: u32,
    pub misc_flags: u32,
}

/// `D3D11_SHADER_RESOURCE_VIEW_DESC`; `union[0]` = `Texture2D.MostDetailedMip` / `Buffer.FirstElement`,
/// `union[1]` = `Texture2D.MipLevels` / `Buffer.NumElements`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ShaderResourceViewDesc {
    pub format: u32,
    pub dimension: u32,
    pub union: [u32; 4],
}

/// `D3D11_RENDER_TARGET_VIEW_DESC`; `union[0]` = `Texture2D.MipSlice`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct RenderTargetViewDesc {
    pub format: u32,
    pub dimension: u32,
    pub union: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct BufferDesc {
    pub byte_width: u32,
    pub usage: u32,
    pub bind_flags: u32,
    pub cpu_access_flags: u32,
    pub misc_flags: u32,
    pub structure_byte_stride: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SamplerDesc {
    pub filter: u32,
    pub address_u: u32,
    pub address_v: u32,
    pub address_w: u32,
    pub mip_lod_bias: f32,
    pub max_anisotropy: u32,
    pub comparison_func: u32,
    pub border_color: [f32; 4],
    pub min_lod: f32,
    pub max_lod: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct RasterizerDesc {
    pub fill_mode: u32,
    pub cull_mode: u32,
    pub front_counter_clockwise: i32,
    pub depth_bias: i32,
    pub depth_bias_clamp: f32,
    pub slope_scaled_depth_bias: f32,
    pub depth_clip_enable: i32,
    pub scissor_enable: i32,
    pub multisample_enable: i32,
    pub antialiased_line_enable: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RenderTargetBlendDesc {
    pub blend_enable: i32,
    pub src_blend: u32,
    pub dest_blend: u32,
    pub blend_op: u32,
    pub src_blend_alpha: u32,
    pub dest_blend_alpha: u32,
    pub blend_op_alpha: u32,
    pub write_mask: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct BlendDesc {
    pub alpha_to_coverage_enable: i32,
    pub independent_blend_enable: i32,
    pub render_target: [RenderTargetBlendDesc; 8],
}

#[repr(C)]
pub struct InputElementDesc {
    pub semantic_name: *const u8,
    pub semantic_index: u32,
    pub format: u32,
    pub input_slot: u32,
    pub aligned_byte_offset: u32,
    pub input_slot_class: u32,
    pub instance_data_step_rate: u32,
}

#[repr(C)]
pub struct MappedSubresource {
    pub data: *mut c_void,
    pub row_pitch: u32,
    pub depth_pitch: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Viewport {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub min_depth: f32,
    pub max_depth: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// `DXGI_SWAP_CHAIN_DESC`.
#[repr(C)]
pub struct SwapChainDesc {
    pub width: u32,
    pub height: u32,
    pub refresh_rate: [u32; 2],
    pub format: u32,
    pub scanline_ordering: u32,
    pub scaling: u32,
    pub sample_count: u32,
    pub sample_quality: u32,
    pub buffer_usage: u32,
    pub buffer_count: u32,
    pub output_window: *mut c_void,
    pub windowed: i32,
    pub swap_effect: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Box3 {
    pub left: u32,
    pub top: u32,
    pub front: u32,
    pub right: u32,
    pub bottom: u32,
    pub back: u32,
}

type Out = *mut *mut c_void;
type This = *mut c_void;

fn created<T>(result: HRESULT, out: *mut c_void, wrap: unsafe fn(*mut c_void) -> Option<T>) -> Result<T, Error> {
    check(result)?;
    // SAFETY: a successful Create* call stores an owned interface pointer.
    unsafe { wrap(out) }.ok_or(Error::Fail)
}

impl Device {
    pub fn create_buffer(&self, desc: &BufferDesc) -> Result<Buffer, Error> {
        let mut out = null_mut();
        // SAFETY: ID3D11Device::CreateBuffer = method 3.
        let result = unsafe {
            let f: unsafe extern "system" fn(This, *const BufferDesc, *const c_void, Out) -> HRESULT = self.0.method(3);
            f(self.as_raw(), desc, null(), &mut out)
        };
        created(result, out, Buffer::from_raw)
    }

    pub fn create_texture2d(&self, desc: &Texture2DDesc) -> Result<Texture2D, Error> {
        let mut out = null_mut();
        // SAFETY: CreateTexture2D = method 5.
        let result = unsafe {
            let f: unsafe extern "system" fn(This, *const Texture2DDesc, *const c_void, Out) -> HRESULT = self.0.method(5);
            f(self.as_raw(), desc, null(), &mut out)
        };
        created(result, out, Texture2D::from_raw)
    }

    /// `desc` = `None` for a view of the whole resource in its own format.
    pub fn create_shader_resource_view(
        &self,
        resource: *mut c_void,
        desc: Option<&ShaderResourceViewDesc>,
    ) -> Result<ShaderResourceView, Error> {
        let mut out = null_mut();
        // SAFETY: CreateShaderResourceView = method 7.
        let result = unsafe {
            let f: unsafe extern "system" fn(This, This, *const ShaderResourceViewDesc, Out) -> HRESULT = self.0.method(7);
            f(self.as_raw(), resource, desc.map_or(null(), |d| d as *const _), &mut out)
        };
        created(result, out, ShaderResourceView::from_raw)
    }

    pub fn create_render_target_view(&self, resource: *mut c_void) -> Result<RenderTargetView, Error> {
        let mut out = null_mut();
        // SAFETY: CreateRenderTargetView = method 9.
        let result = unsafe {
            let f: unsafe extern "system" fn(This, This, *const c_void, Out) -> HRESULT = self.0.method(9);
            f(self.as_raw(), resource, null(), &mut out)
        };
        created(result, out, RenderTargetView::from_raw)
    }

    pub fn create_input_layout(&self, elements: &[InputElementDesc], code: &[u8]) -> Result<InputLayout, Error> {
        let mut out = null_mut();
        // SAFETY: CreateInputLayout = method 11.
        let result = unsafe {
            let f: unsafe extern "system" fn(This, *const InputElementDesc, u32, *const c_void, usize, Out) -> HRESULT =
                self.0.method(11);
            f(self.as_raw(), elements.as_ptr(), elements.len() as u32, code.as_ptr().cast(), code.len(), &mut out)
        };
        created(result, out, InputLayout::from_raw)
    }

    pub fn create_vertex_shader(&self, code: &[u8]) -> Result<VertexShader, Error> {
        let mut out = null_mut();
        // SAFETY: CreateVertexShader = method 12.
        let result = unsafe {
            let f: unsafe extern "system" fn(This, *const c_void, usize, This, Out) -> HRESULT = self.0.method(12);
            f(self.as_raw(), code.as_ptr().cast(), code.len(), null_mut(), &mut out)
        };
        created(result, out, VertexShader::from_raw)
    }

    pub fn create_pixel_shader(&self, code: &[u8]) -> Result<PixelShader, Error> {
        let mut out = null_mut();
        // SAFETY: CreatePixelShader = method 15.
        let result = unsafe {
            let f: unsafe extern "system" fn(This, *const c_void, usize, This, Out) -> HRESULT = self.0.method(15);
            f(self.as_raw(), code.as_ptr().cast(), code.len(), null_mut(), &mut out)
        };
        created(result, out, PixelShader::from_raw)
    }

    pub fn create_blend_state(&self, desc: &BlendDesc) -> Result<BlendState, Error> {
        let mut out = null_mut();
        // SAFETY: CreateBlendState = method 20.
        let result = unsafe {
            let f: unsafe extern "system" fn(This, *const BlendDesc, Out) -> HRESULT = self.0.method(20);
            f(self.as_raw(), desc, &mut out)
        };
        created(result, out, BlendState::from_raw)
    }

    pub fn create_rasterizer_state(&self, desc: &RasterizerDesc) -> Result<RasterizerState, Error> {
        let mut out = null_mut();
        // SAFETY: CreateRasterizerState = method 22.
        let result = unsafe {
            let f: unsafe extern "system" fn(This, *const RasterizerDesc, Out) -> HRESULT = self.0.method(22);
            f(self.as_raw(), desc, &mut out)
        };
        created(result, out, RasterizerState::from_raw)
    }

    pub fn create_sampler_state(&self, desc: &SamplerDesc) -> Result<SamplerState, Error> {
        let mut out = null_mut();
        // SAFETY: CreateSamplerState = method 23.
        let result = unsafe {
            let f: unsafe extern "system" fn(This, *const SamplerDesc, Out) -> HRESULT = self.0.method(23);
            f(self.as_raw(), desc, &mut out)
        };
        created(result, out, SamplerState::from_raw)
    }

    /// A swap chain from the factory of the device's adapter: `IDXGIDevice::GetAdapter` (7),
    /// `IDXGIObject::GetParent` (6), `IDXGIFactory::CreateSwapChain` (10).
    pub fn create_swap_chain(&self, desc: &SwapChainDesc) -> Result<SwapChain, Error> {
        let dxgi = self.0.query(&IID_DXGI_DEVICE)?;
        let mut out = null_mut();
        // SAFETY: method 7 of IDXGIDevice; the adapter is owned on success.
        let result = unsafe {
            let f: unsafe extern "system" fn(This, Out) -> HRESULT = dxgi.method(7);
            f(dxgi.as_raw(), &mut out)
        };
        let adapter = created(result, out, Com::from_raw)?;
        let mut out = null_mut();
        // SAFETY: method 6 of IDXGIObject; the factory is owned on success.
        let result = unsafe {
            let f: unsafe extern "system" fn(This, *const Guid, Out) -> HRESULT = adapter.method(6);
            f(adapter.as_raw(), &IID_DXGI_FACTORY, &mut out)
        };
        let factory = created(result, out, Com::from_raw)?;
        let mut out = null_mut();
        // SAFETY: method 10 of IDXGIFactory; the swap chain is owned on success.
        let result = unsafe {
            let f: unsafe extern "system" fn(This, This, *const SwapChainDesc, Out) -> HRESULT = factory.method(10);
            f(factory.as_raw(), self.as_raw(), desc, &mut out)
        };
        created(result, out, SwapChain::from_raw)
    }
}

impl SwapChain {
    /// `Present` (8); status codes such as `DXGI_STATUS_OCCLUDED` count as success.
    pub fn present(&self, sync_interval: u32) -> Result<(), Error> {
        // SAFETY: method 8 of IDXGISwapChain.
        check(unsafe {
            let f: unsafe extern "system" fn(This, u32, u32) -> HRESULT = self.0.method(8);
            f(self.as_raw(), sync_interval, 0)
        })
    }

    /// `GetBuffer(0)` (9) as a texture.
    pub fn buffer(&self) -> Result<Texture2D, Error> {
        let mut out = null_mut();
        // SAFETY: method 9 of IDXGISwapChain; the buffer is owned on success.
        let result = unsafe {
            let f: unsafe extern "system" fn(This, u32, *const Guid, Out) -> HRESULT = self.0.method(9);
            f(self.as_raw(), 0, &IID_TEXTURE2D, &mut out)
        };
        created(result, out, Texture2D::from_raw)
    }

    /// `ResizeBuffers` (13); every reference to the old buffers must be released first.
    pub fn resize_buffers(&self, count: u32, width: u32, height: u32, format: u32) -> Result<(), Error> {
        // SAFETY: method 13 of IDXGISwapChain.
        check(unsafe {
            let f: unsafe extern "system" fn(This, u32, u32, u32, u32, u32) -> HRESULT = self.0.method(13);
            f(self.as_raw(), count, width, height, format, 0)
        })
    }
}

impl Context {
    pub fn device(&self) -> Option<Com> {
        self.0.child_device()
    }

    /// Slots of the context vtable (ID3D11DeviceContext declaration order).
    unsafe fn call<F: Copy>(&self, index: usize) -> F {
        self.0.method(index)
    }

    pub fn vs_set_constant_buffers(&self, slot: u32, buffers: &[*mut c_void]) {
        // SAFETY: VSSetConstantBuffers = 7.
        unsafe {
            let f: unsafe extern "system" fn(This, u32, u32, *const *mut c_void) = self.call(7);
            f(self.as_raw(), slot, buffers.len() as u32, buffers.as_ptr())
        }
    }

    pub fn ps_set_shader_resources(&self, slot: u32, views: &[*mut c_void]) {
        // SAFETY: PSSetShaderResources = 8.
        unsafe {
            let f: unsafe extern "system" fn(This, u32, u32, *const *mut c_void) = self.call(8);
            f(self.as_raw(), slot, views.len() as u32, views.as_ptr())
        }
    }

    pub fn ps_set_shader(&self, shader: *mut c_void) {
        // SAFETY: PSSetShader = 9.
        unsafe {
            let f: unsafe extern "system" fn(This, This, *const c_void, u32) = self.call(9);
            f(self.as_raw(), shader, null(), 0)
        }
    }

    pub fn ps_set_samplers(&self, slot: u32, samplers: &[*mut c_void]) {
        // SAFETY: PSSetSamplers = 10.
        unsafe {
            let f: unsafe extern "system" fn(This, u32, u32, *const *mut c_void) = self.call(10);
            f(self.as_raw(), slot, samplers.len() as u32, samplers.as_ptr())
        }
    }

    pub fn vs_set_shader(&self, shader: *mut c_void) {
        // SAFETY: VSSetShader = 11.
        unsafe {
            let f: unsafe extern "system" fn(This, This, *const c_void, u32) = self.call(11);
            f(self.as_raw(), shader, null(), 0)
        }
    }

    pub fn draw(&self, vertices: u32, first: u32) {
        // SAFETY: Draw = 13.
        unsafe {
            let f: unsafe extern "system" fn(This, u32, u32) = self.call(13);
            f(self.as_raw(), vertices, first)
        }
    }

    pub fn map(&self, resource: *mut c_void, map_type: u32) -> Result<MappedSubresource, Error> {
        let mut mapped = MappedSubresource { data: null_mut(), row_pitch: 0, depth_pitch: 0 };
        // SAFETY: Map = 14.
        let result = unsafe {
            let f: unsafe extern "system" fn(This, This, u32, u32, u32, *mut MappedSubresource) -> HRESULT = self.call(14);
            f(self.as_raw(), resource, 0, map_type, 0, &mut mapped)
        };
        check(result).map(|()| mapped)
    }

    pub fn unmap(&self, resource: *mut c_void) {
        // SAFETY: Unmap = 15.
        unsafe {
            let f: unsafe extern "system" fn(This, This, u32) = self.call(15);
            f(self.as_raw(), resource, 0)
        }
    }

    pub fn ps_set_constant_buffers(&self, slot: u32, buffers: &[*mut c_void]) {
        // SAFETY: PSSetConstantBuffers = 16.
        unsafe {
            let f: unsafe extern "system" fn(This, u32, u32, *const *mut c_void) = self.call(16);
            f(self.as_raw(), slot, buffers.len() as u32, buffers.as_ptr())
        }
    }

    pub fn ia_set_input_layout(&self, layout: *mut c_void) {
        // SAFETY: IASetInputLayout = 17.
        unsafe {
            let f: unsafe extern "system" fn(This, This) = self.call(17);
            f(self.as_raw(), layout)
        }
    }

    pub fn ia_set_vertex_buffer(&self, buffer: *mut c_void, stride: u32) {
        let offset = 0u32;
        // SAFETY: IASetVertexBuffers = 18.
        unsafe {
            let f: unsafe extern "system" fn(This, u32, u32, *const *mut c_void, *const u32, *const u32) = self.call(18);
            f(self.as_raw(), 0, 1, &buffer, &stride, &offset)
        }
    }

    pub fn draw_instanced(&self, vertices: u32, instances: u32, first_vertex: u32, first_instance: u32) {
        // SAFETY: DrawInstanced = 21.
        unsafe {
            let f: unsafe extern "system" fn(This, u32, u32, u32, u32) = self.call(21);
            f(self.as_raw(), vertices, instances, first_vertex, first_instance)
        }
    }

    pub fn gs_set_shader(&self, shader: *mut c_void) {
        // SAFETY: GSSetShader = 23.
        unsafe {
            let f: unsafe extern "system" fn(This, This, *const c_void, u32) = self.call(23);
            f(self.as_raw(), shader, null(), 0)
        }
    }

    pub fn ia_set_primitive_topology(&self, topology: u32) {
        // SAFETY: IASetPrimitiveTopology = 24.
        unsafe {
            let f: unsafe extern "system" fn(This, u32) = self.call(24);
            f(self.as_raw(), topology)
        }
    }

    pub fn vs_set_shader_resources(&self, slot: u32, views: &[*mut c_void]) {
        // SAFETY: VSSetShaderResources = 25.
        unsafe {
            let f: unsafe extern "system" fn(This, u32, u32, *const *mut c_void) = self.call(25);
            f(self.as_raw(), slot, views.len() as u32, views.as_ptr())
        }
    }

    pub fn om_set_render_target(&self, target: *mut c_void) {
        // SAFETY: OMSetRenderTargets = 33.
        unsafe {
            let f: unsafe extern "system" fn(This, u32, *const *mut c_void, This) = self.call(33);
            f(self.as_raw(), 1, &target, null_mut())
        }
    }

    /// Binds no render targets.
    pub fn om_unbind_render_targets(&self) {
        // SAFETY: OMSetRenderTargets = 33.
        unsafe {
            let f: unsafe extern "system" fn(This, u32, *const *mut c_void, This) = self.call(33);
            f(self.as_raw(), 0, null(), null_mut())
        }
    }

    /// `factor` = `None` passes a null blend factor.
    pub fn om_set_blend_state(&self, state: *mut c_void, factor: Option<&[f32; 4]>) {
        // SAFETY: OMSetBlendState = 35.
        unsafe {
            let f: unsafe extern "system" fn(This, This, *const f32, u32) = self.call(35);
            f(self.as_raw(), state, factor.map_or(null(), |v| v.as_ptr()), 0xffff_ffff)
        }
    }

    pub fn rs_set_state(&self, state: *mut c_void) {
        // SAFETY: RSSetState = 43.
        unsafe {
            let f: unsafe extern "system" fn(This, This) = self.call(43);
            f(self.as_raw(), state)
        }
    }

    pub fn rs_set_viewport(&self, viewport: &Viewport) {
        // SAFETY: RSSetViewports = 44.
        unsafe {
            let f: unsafe extern "system" fn(This, u32, *const Viewport) = self.call(44);
            f(self.as_raw(), 1, viewport)
        }
    }

    pub fn rs_set_scissor_rect(&self, rect: &Rect) {
        // SAFETY: RSSetScissorRects = 45.
        unsafe {
            let f: unsafe extern "system" fn(This, u32, *const Rect) = self.call(45);
            f(self.as_raw(), 1, rect)
        }
    }

    /// Copies `region` of subresource 0 of `source` to (`x`, `y`) of subresource 0 of `target`.
    pub fn copy_subresource_region(&self, target: *mut c_void, x: u32, y: u32, source: *mut c_void, region: &Box3) {
        // SAFETY: CopySubresourceRegion = 46.
        unsafe {
            let f: unsafe extern "system" fn(This, This, u32, u32, u32, u32, This, u32, *const Box3) = self.call(46);
            f(self.as_raw(), target, 0, x, y, 0, source, 0, region)
        }
    }

    /// # Safety
    /// `data` covers `region` (`None`: the whole subresource) with rows of `row_pitch` bytes.
    pub unsafe fn update_subresource(&self, resource: *mut c_void, region: Option<&Box3>, data: *const c_void, row_pitch: u32) {
        // UpdateSubresource = 48.
        let f: unsafe extern "system" fn(This, This, u32, *const Box3, *const c_void, u32, u32) = self.call(48);
        f(self.as_raw(), resource, 0, region.map_or(null(), |r| r as *const _), data, row_pitch, 0)
    }

    pub fn clear_render_target_view(&self, target: *mut c_void, color: &[f32; 4]) {
        // SAFETY: ClearRenderTargetView = 50.
        unsafe {
            let f: unsafe extern "system" fn(This, This, *const f32) = self.call(50);
            f(self.as_raw(), target, color.as_ptr())
        }
    }

    pub fn hs_set_shader(&self, shader: *mut c_void) {
        // SAFETY: HSSetShader = 60.
        unsafe {
            let f: unsafe extern "system" fn(This, This, *const c_void, u32) = self.call(60);
            f(self.as_raw(), shader, null(), 0)
        }
    }

    pub fn ds_set_shader(&self, shader: *mut c_void) {
        // SAFETY: DSSetShader = 64.
        unsafe {
            let f: unsafe extern "system" fn(This, This, *const c_void, u32) = self.call(64);
            f(self.as_raw(), shader, null(), 0)
        }
    }

    pub fn clear_state(&self) {
        // SAFETY: ClearState = 110.
        unsafe {
            let f: unsafe extern "system" fn(This) = self.call(110);
            f(self.as_raw())
        }
    }
}

const DRIVER_TYPE_UNKNOWN: u32 = 0;
const DRIVER_TYPE_HARDWARE: u32 = 1;
const DRIVER_TYPE_WARP: u32 = 5;
const SDK_VERSION: u32 = 7;
/// 11_0, 10_1, 10_0: the shaders need 10_0.
const FEATURE_LEVELS: [u32; 3] = [0xb000, 0xa100, 0xa000];
const IID_DXGI_FACTORY1: Guid = Guid(0x770aae78, 0xf26f, 0x4dba, [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87]);

#[link(name = "d3d11")]
extern "system" {
    fn D3D11CreateDevice(adapter: This, driver_type: u32, software: This, flags: u32, levels: *const u32,
        level_count: u32, sdk_version: u32, device: Out, level: *mut u32, context: Out) -> HRESULT;
}

#[link(name = "dxgi")]
extern "system" {
    fn CreateDXGIFactory1(iid: *const Guid, factory: Out) -> HRESULT;
}

/// `IDXGIFactory1::EnumAdapters1(0)` (method 12) of a new factory.
fn first_adapter() -> Option<Com> {
    let mut factory = null_mut();
    // SAFETY: CreateDXGIFactory1 stores an owned IDXGIFactory1 on success.
    let factory = unsafe { check(CreateDXGIFactory1(&IID_DXGI_FACTORY1, &mut factory)).ok().and_then(|()| Com::from_raw(factory))? };
    let mut adapter = null_mut();
    // SAFETY: method 12 of IDXGIFactory1 = EnumAdapters1; the adapter is owned on success.
    unsafe {
        let f: unsafe extern "system" fn(This, u32, Out) -> HRESULT = factory.method(12);
        check(f(factory.as_raw(), 0, &mut adapter)).ok()?;
        Com::from_raw(adapter)
    }
}

/// A device of feature level 10_0 or higher: hardware, then the first adapter explicitly (layers that do not map a
/// null adapter), then WARP. Wine translates D3D11 to OpenGL or Vulkan; some of those reject a request without a level
/// list or the hardware driver type. The error is that of the last attempt made.
pub fn create_device() -> Result<(Device, Context), Error> {
    let mut last = Err(Error::Fail);
    for driver in [DRIVER_TYPE_HARDWARE, DRIVER_TYPE_UNKNOWN, DRIVER_TYPE_WARP] {
        let adapter = if driver == DRIVER_TYPE_UNKNOWN {
            match first_adapter() {
                Some(adapter) => Some(adapter),
                None => continue,
            }
        } else {
            None
        };
        let (mut device, mut context) = (null_mut(), null_mut());
        // SAFETY: plain call; the device and context are owned on success.
        let result = unsafe {
            D3D11CreateDevice(adapter.as_ref().map_or(null_mut(), Com::as_raw), driver, null_mut(), 0,
                FEATURE_LEVELS.as_ptr(), FEATURE_LEVELS.len() as u32, SDK_VERSION, &mut device, null_mut(), &mut context)
        };
        // SAFETY: owned pointers or null.
        let (device, context) = unsafe { (Device::from_raw(device), Context::from_raw(context)) };
        last = check(result).and_then(|()| match (device, context) {
            (Some(device), Some(context)) => Ok((device, context)),
            _ => Err(Error::Fail),
        });
        if last.is_ok() {
            break;
        }
    }
    last
}

/// `ID3D11View` (ShaderResourceView / RenderTargetView): device, resource and description.
macro_rules! view {
    ($name:ident, $desc:ty) => {
        impl $name {
            pub fn device(&self) -> Option<Com> {
                self.0.child_device()
            }

            /// `ID3D11View::GetResource` (method 7).
            pub fn resource(&self) -> Option<Resource> {
                let mut out = null_mut();
                // SAFETY: method 7 of a view.
                unsafe {
                    let f: unsafe extern "system" fn(This, Out) = self.0.method(7);
                    f(self.as_raw(), &mut out);
                    Resource::from_raw(out)
                }
            }

            /// `GetDesc` (method 8).
            pub fn desc(&self) -> $desc {
                let mut desc = <$desc>::default();
                // SAFETY: method 8 of this view type.
                unsafe {
                    let f: unsafe extern "system" fn(This, *mut $desc) = self.0.method(8);
                    f(self.as_raw(), &mut desc);
                }
                desc
            }
        }
    };
}

view!(ShaderResourceView, ShaderResourceViewDesc);
view!(RenderTargetView, RenderTargetViewDesc);

impl Resource {
    pub fn texture2d(&self) -> Result<Texture2D, Error> {
        self.0.query(&IID_TEXTURE2D).map(Texture2D)
    }
}

impl Texture2D {
    /// `ID3D11Texture2D::GetDesc` (method 10).
    pub fn desc(&self) -> Texture2DDesc {
        let mut desc = Texture2DDesc::default();
        // SAFETY: method 10 of ID3D11Texture2D.
        unsafe {
            let f: unsafe extern "system" fn(This, *mut Texture2DDesc) = self.0.method(10);
            f(self.as_raw(), &mut desc);
        }
        desc
    }
}

impl Blob {
    /// `GetBufferPointer` (3) / `GetBufferSize` (4) as a slice borrowed from the blob.
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: the blob owns its buffer for its lifetime.
        unsafe {
            let pointer: unsafe extern "system" fn(This) -> *const u8 = self.0.method(3);
            let size: unsafe extern "system" fn(This) -> usize = self.0.method(4);
            let (data, len) = (pointer(self.as_raw()), size(self.as_raw()));
            if data.is_null() {
                &[]
            } else {
                core::slice::from_raw_parts(data, len)
            }
        }
    }
}

const D3DCOMPILE_ENABLE_STRICTNESS: u32 = 1 << 11;

type D3DCompile = unsafe extern "system" fn(
    *const c_void,
    usize,
    *const u8,
    *const c_void,
    *const c_void,
    *const u8,
    *const u8,
    u32,
    u32,
    Out,
    Out,
) -> HRESULT;

extern "system" {
    fn FreeLibrary(module: pcore::ffi::HMODULE) -> i32;
}

/// `D3DCompile`, resolved at run time instead of imported: a missing `d3dcompiler_47.dll` (some Wine / Proton prefixes)
/// would otherwise stop the game from loading this library. Any of these versions compiles shader model 4.0.
fn d3d_compile() -> Option<D3DCompile> {
    use std::sync::OnceLock;
    static FUNCTION: OnceLock<Option<usize>> = OnceLock::new();
    let address = *FUNCTION.get_or_init(|| {
        for name in ["d3dcompiler_47.dll", "d3dcompiler_46.dll", "d3dcompiler_43.dll"] {
            let wide = pcore::wide(std::ffi::OsStr::new(name));
            // SAFETY: plain library load / lookup; the module stays loaded once the function is found.
            unsafe {
                let module = pcore::ffi::LoadLibraryW(wide.as_ptr());
                if module.is_null() {
                    continue;
                }
                let found = pcore::ffi::GetProcAddress(module, c"D3DCompile".as_ptr().cast());
                if !found.is_null() {
                    return Some(found as usize);
                }
                FreeLibrary(module);
            }
        }
        None
    });
    // SAFETY: the address is D3DCompile.
    address.map(|a| unsafe { transmute_copy::<usize, D3DCompile>(&a) })
}

/// Compiles `entry` of `source` for `target` (`vs_4_0` / `ps_4_0`) with strictness;
/// [`Error::Win32`]`(126)` (module not found) without a compiler DLL.
pub fn compile(source: &str, entry: &core::ffi::CStr, target: &core::ffi::CStr) -> Result<Blob, Error> {
    let compile = d3d_compile().ok_or(Error::Win32(126))?;
    let mut code = null_mut();
    // SAFETY: D3DCompile with a source buffer of its exact length; the code blob is owned on success.
    let result = unsafe {
        compile(
            source.as_ptr().cast(),
            source.len(),
            null(),
            null(),
            null(),
            entry.as_ptr().cast(),
            target.as_ptr().cast(),
            D3DCOMPILE_ENABLE_STRICTNESS,
            0,
            &mut code,
            null_mut(),
        )
    };
    created(result, code, Blob::from_raw)
}
