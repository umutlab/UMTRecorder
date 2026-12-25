//! Direct3D 11 device and the GPU step that crops, scales and converts a
//! captured BGRA picture to the NV12 format encoders want.

use crate::auto::VideoPlan;
use crate::geometry::{Rect, fit};
use std::mem::ManuallyDrop;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
    DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM, DXGI_RATIONAL,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Media::MediaFoundation::{IMFDXGIDeviceManager, MFCreateDXGIDeviceManager};
use windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11DeviceFromDXGIDevice;
use windows::core::{Error, Interface, Result};

pub(crate) fn missing() -> Error {
    Error::from_hresult(windows::Win32::Foundation::E_POINTER)
}

pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    /// Shares the device with Media Foundation.
    pub manager: IMFDXGIDeviceManager,
    /// The same device for Windows Graphics Capture.
    pub winrt: IDirect3DDevice,
}

impl Gpu {
    pub fn new() -> Result<Self> {
        let mut last = missing();
        for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
            let (mut device, mut context) = (None, None);
            // SAFETY: the out pointers are valid for the duration of the call.
            let created = unsafe {
                D3D11CreateDevice(
                    None,
                    driver,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
            };
            match created {
                Ok(()) => {
                    return Self::wrap(device.ok_or_else(missing)?, context.ok_or_else(missing)?);
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Whether shaders can draw into video pictures. Almost every card can.
    pub fn can_paint(&self) -> bool {
        // SAFETY: plain query on a live device.
        let support = unsafe { self.device.CheckFormatSupport(DXGI_FORMAT_NV12) }.unwrap_or(0);
        support & D3D11_FORMAT_SUPPORT_RENDER_TARGET.0 as u32 != 0
    }

    fn wrap(device: ID3D11Device, context: ID3D11DeviceContext) -> Result<Self> {
        // SAFETY: plain COM calls on a live device. Multithread protection is
        // required because Media Foundation uses the device on its own threads.
        unsafe {
            let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            let mut token = 0;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.ok_or_else(missing)?;
            manager.ResetDevice(&device, token)?;
            let winrt =
                CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?)?.cast()?;
            Ok(Self { device, context, manager, winrt })
        }
    }
}

/// Draws captured pictures into NV12 video pictures.
pub struct Converter(Kind);

enum Kind {
    Painter(Box<Painter>),
    Driver(DriverConverter),
}

impl Converter {
    pub fn new(gpu: &Gpu, plan: &VideoPlan) -> Result<Self> {
        if gpu.can_paint()
            && let Ok(painter) = Painter::new(gpu, plan)
        {
            return Ok(Self(Kind::Painter(Box::new(painter))));
        }
        DriverConverter::new(gpu, (plan.width, plan.height), plan.fps)
            .map(|d| Self(Kind::Driver(d)))
    }

    /// Draws `area` of `input` into slice `slice` of the NV12 texture `output`,
    /// adding black bars when the shapes differ.
    pub fn convert(
        &mut self,
        input: &ID3D11Texture2D,
        area: Rect,
        output: &ID3D11Texture2D,
        slice: u32,
    ) -> Result<()> {
        match &mut self.0 {
            Kind::Painter(p) => p.convert(input, area, output, slice),
            Kind::Driver(d) => d.convert(input, area, output, slice),
        }
    }
}

/// Converts with our own shaders (`nv12.hlsl`), which place colours exactly
/// and keep them from spilling over dark backgrounds.
struct Painter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    lock: ID3D11Multithread,
    corner: ID3D11VertexShader,
    luma: ID3D11PixelShader,
    chroma: ID3D11PixelShader,
    map: ID3D11Buffer,
    nearest: ID3D11SamplerState,
    linear: ID3D11SamplerState,
    output: (u32, u32),
    sharp: bool,
}

/// Same layout as `cbuffer Map` in `nv12.hlsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Map {
    scale: [f32; 2],
    offset: [f32; 2],
    low: [f32; 2],
    high: [f32; 2],
    texel: [f32; 2],
    sharp: f32,
    unused: f32,
}

impl Map {
    fn new(texture: (u32, u32), area: Rect, target: Rect, sharp: bool) -> Self {
        let axis = |start: i32, side: u32, target_start: i32, target_side: u32| {
            let scale = side as f32 / target_side as f32;
            let start = start as f32;
            (scale, start - target_start as f32 * scale, start + 0.5, start + side as f32 - 0.5)
        };
        let x = axis(area.x, area.w, target.x, target.w);
        let y = axis(area.y, area.h, target.y, target.h);
        Self {
            scale: [x.0, y.0],
            offset: [x.1, y.1],
            low: [x.2, y.2],
            high: [x.3, y.3],
            texel: [1.0 / texture.0 as f32, 1.0 / texture.1 as f32],
            sharp: sharp.into(),
            unused: 0.0,
        }
    }
}

/// Keeps other threads (Media Foundation) off the shared context while it exists.
struct ContextLock<'a>(&'a ID3D11Multithread);

impl<'a> ContextLock<'a> {
    fn new(lock: &'a ID3D11Multithread) -> Self {
        // SAFETY: balanced by Leave in Drop, on the same thread.
        unsafe { lock.Enter() };
        Self(lock)
    }
}

impl Drop for ContextLock<'_> {
    fn drop(&mut self) {
        // SAFETY: see `new`.
        unsafe { self.0.Leave() };
    }
}

impl Painter {
    fn new(gpu: &Gpu, plan: &VideoPlan) -> Result<Self> {
        let d = &gpu.device;
        let sampler = |filter| {
            let desc = D3D11_SAMPLER_DESC {
                Filter: filter,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                ..Default::default()
            };
            let mut s = None;
            // SAFETY: valid descriptor and out pointer.
            unsafe { d.CreateSamplerState(&desc, Some(&mut s)) }.and(s.ok_or_else(missing))
        };
        let (mut corner, mut luma, mut chroma, mut map) = (None, None, None, None);
        // SAFETY: the shaders were compiled by build.rs; all out pointers are valid.
        unsafe {
            d.CreateVertexShader(
                include_bytes!(concat!(env!("OUT_DIR"), "/corner.cso")),
                None,
                Some(&mut corner),
            )?;
            d.CreatePixelShader(
                include_bytes!(concat!(env!("OUT_DIR"), "/luma.cso")),
                None,
                Some(&mut luma),
            )?;
            d.CreatePixelShader(
                include_bytes!(concat!(env!("OUT_DIR"), "/chroma.cso")),
                None,
                Some(&mut chroma),
            )?;
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: size_of::<Map>() as u32,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            d.CreateBuffer(&desc, None, Some(&mut map))?;
        }
        Ok(Self {
            device: d.clone(),
            context: gpu.context.clone(),
            lock: gpu.device.cast()?,
            corner: corner.ok_or_else(missing)?,
            luma: luma.ok_or_else(missing)?,
            chroma: chroma.ok_or_else(missing)?,
            map: map.ok_or_else(missing)?,
            nearest: sampler(D3D11_FILTER_MIN_MAG_MIP_POINT)?,
            linear: sampler(D3D11_FILTER_MIN_MAG_LINEAR_MIP_POINT)?,
            output: (plan.width, plan.height),
            sharp: plan.sharp,
        })
    }

    /// One plane of an NV12 picture as a drawing target.
    fn plane(
        &self,
        texture: &ID3D11Texture2D,
        slice: u32,
        format: DXGI_FORMAT,
    ) -> Result<ID3D11RenderTargetView> {
        let desc = D3D11_RENDER_TARGET_VIEW_DESC {
            Format: format,
            ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2DARRAY,
            Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 {
                Texture2DArray: D3D11_TEX2D_ARRAY_RTV {
                    MipSlice: 0,
                    FirstArraySlice: slice,
                    ArraySize: 1,
                },
            },
        };
        let mut view = None;
        // SAFETY: the descriptor matches the texture; valid out pointer.
        unsafe { self.device.CreateRenderTargetView(texture, Some(&desc), Some(&mut view))? };
        view.ok_or_else(missing)
    }

    fn convert(
        &self,
        input: &ID3D11Texture2D,
        area: Rect,
        output: &ID3D11Texture2D,
        slice: u32,
    ) -> Result<()> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `desc` is a valid out pointer.
        unsafe { input.GetDesc(&mut desc) };
        let target = fit((area.w, area.h), self.output);
        // Doubled pixels must stay crisp; every other size is smoothed.
        let doubled = (target.w, target.h) == (area.w * 2, area.h * 2);
        let map = Map::new((desc.Width, desc.Height), area, target, self.sharp && doubled);
        let sampler = if doubled { &self.nearest } else { &self.linear };
        let bars = (target.w, target.h) != self.output;

        let mut source = None;
        // SAFETY: valid out pointer; captured textures can be read by shaders.
        unsafe { self.device.CreateShaderResourceView(input, None, Some(&mut source))? };
        let planes = [
            (self.plane(output, slice, DXGI_FORMAT_R8_UNORM)?, &self.luma, 1.0, 16.0),
            (self.plane(output, slice, DXGI_FORMAT_R8G8_UNORM)?, &self.chroma, 0.5, 128.0),
        ];
        let c = &self.context;
        let _lock = ContextLock::new(&self.lock);
        // SAFETY: all objects belong to one device, the lock keeps the calls
        // together, and both pictures are unbound again at the end.
        unsafe {
            c.UpdateSubresource(&self.map, 0, None, (&raw const map).cast(), 0, 0);
            c.IASetInputLayout(None);
            c.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            c.VSSetShader(&self.corner, None);
            c.GSSetShader(None, None);
            c.HSSetShader(None, None);
            c.DSSetShader(None, None);
            c.RSSetState(None);
            c.OMSetBlendState(None, None, u32::MAX);
            c.OMSetDepthStencilState(None, 0);
            c.PSSetConstantBuffers(0, Some(&[Some(self.map.clone())]));
            c.PSSetSamplers(0, Some(&[Some(sampler.clone())]));
            c.PSSetShaderResources(0, Some(&[source]));
            for (view, shader, size, black) in planes {
                if bars {
                    c.ClearRenderTargetView(&view, &[black / 255.0; 4]);
                }
                c.OMSetRenderTargets(Some(&[Some(view)]), None);
                c.RSSetViewports(Some(&[D3D11_VIEWPORT {
                    TopLeftX: target.x as f32 * size,
                    TopLeftY: target.y as f32 * size,
                    Width: target.w as f32 * size,
                    Height: target.h as f32 * size,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                }]));
                c.PSSetShader(shader, None);
                c.Draw(3, 0);
            }
            c.OMSetRenderTargets(None, None);
            c.PSSetShaderResources(0, Some(&[None]));
        }
        Ok(())
    }
}

/// The converter built into the graphics driver, for cards that cannot draw
/// into NV12 pictures.
struct DriverConverter {
    device: ID3D11VideoDevice,
    context: ID3D11VideoContext1,
    output: (u32, u32),
    fps: u32,
    processor: Option<Processor>,
}

/// Built for one input texture size; rebuilt when a captured window is resized.
struct Processor {
    input: (u32, u32),
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
}

impl DriverConverter {
    fn new(gpu: &Gpu, output: (u32, u32), fps: u32) -> Result<Self> {
        Ok(Self {
            device: gpu.device.cast()?,
            context: gpu.context.cast()?,
            output,
            fps,
            processor: None,
        })
    }

    fn convert(
        &mut self,
        input: &ID3D11Texture2D,
        area: Rect,
        output: &ID3D11Texture2D,
        slice: u32,
    ) -> Result<()> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `desc` is a valid out pointer.
        unsafe { input.GetDesc(&mut desc) };
        let size = (desc.Width, desc.Height);
        if self.processor.as_ref().is_none_or(|p| p.input != size) {
            self.processor = Some(self.build(size)?);
        }
        let Some(p) = &self.processor else { return Err(missing()) };

        let source = to_win(area);
        let target = to_win(fit((area.w, area.h), self.output));
        // SAFETY: all objects belong to the same device, the descriptors match
        // the texture dimensions, and the stream's view is released below.
        unsafe {
            let input_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut input_view = None;
            self.device.CreateVideoProcessorInputView(
                input,
                &p.enumerator,
                &input_desc,
                Some(&mut input_view),
            )?;

            let mut output_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2DARRAY,
                ..Default::default()
            };
            output_desc.Anonymous.Texture2DArray =
                D3D11_TEX2D_ARRAY_VPOV { MipSlice: 0, FirstArraySlice: slice, ArraySize: 1 };
            let mut output_view = None;
            self.device.CreateVideoProcessorOutputView(
                output,
                &p.enumerator,
                &output_desc,
                Some(&mut output_view),
            )?;
            let output_view = output_view.ok_or_else(missing)?;

            let c = &self.context;
            c.VideoProcessorSetStreamSourceRect(&p.processor, 0, true, Some(&source));
            c.VideoProcessorSetStreamDestRect(&p.processor, 0, true, Some(&target));
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(input_view),
                ..Default::default()
            };
            let result =
                c.VideoProcessorBlt(&p.processor, &output_view, 0, std::slice::from_ref(&stream));
            ManuallyDrop::drop(&mut stream.pInputSurface);
            result
        }
    }

    fn build(&self, input: (u32, u32)) -> Result<Processor> {
        let rate = DXGI_RATIONAL { Numerator: self.fps, Denominator: 1 };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: input.0,
            InputHeight: input.1,
            OutputFrameRate: rate,
            OutputWidth: self.output.0,
            OutputHeight: self.output.1,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        // SAFETY: the descriptor is fully initialised; the setters only read.
        unsafe {
            let enumerator = self.device.CreateVideoProcessorEnumerator(&desc)?;
            let processor = self.device.CreateVideoProcessor(&enumerator, 0)?;
            let c = &self.context;
            c.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            // Drivers may "enhance" video by default; a recording must stay faithful.
            c.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            c.VideoProcessorSetStreamColorSpace1(
                &processor,
                0,
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            );
            c.VideoProcessorSetOutputColorSpace1(
                &processor,
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            );
            let mut black = D3D11_VIDEO_COLOR::default();
            black.Anonymous.RGBA = D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 };
            c.VideoProcessorSetOutputBackgroundColor(&processor, false, &black);
            Ok(Processor { input, enumerator, processor })
        }
    }
}

fn to_win(r: Rect) -> RECT {
    RECT { left: r.x, top: r.y, right: r.x + r.w as i32, bottom: r.y + r.h as i32 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_map_to_the_whole_video_and_nothing_outside_them() {
        let area = Rect { x: 100, y: 50, w: 640, h: 360 };
        let target = Rect { x: 0, y: 0, w: 1280, h: 720 };
        let m = Map::new((1920, 1080), area, target, true);
        assert_eq!((m.scale, m.offset), ([0.5, 0.5], [100.0, 50.0]));
        assert_eq!((m.low, m.high), ([100.5, 50.5], [739.5, 409.5]));
    }

    #[test]
    fn black_bars_shift_the_picture() {
        let area = Rect { x: 0, y: 0, w: 1000, h: 1000 };
        let target = fit((1000, 1000), (1920, 1080));
        let m = Map::new((1000, 1000), area, target, false);
        let at = |x: f32| x * m.scale[0] + m.offset[0];
        assert!(at(420.0).abs() < 0.01 && (at(1500.0) - 1000.0).abs() < 0.01);
    }
}
