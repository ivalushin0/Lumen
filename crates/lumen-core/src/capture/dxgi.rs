//! Native Windows DXGI Desktop Duplication capture with 1-pass HLSL GPU downscale
//! supporting both SDR (`BGRA8`) and true HDR (`RGBA16F`) with < 1ms CPU overhead.

use half::f16;
use windows::core::{Interface, HRESULT, PCSTR};
use windows::Win32::Foundation::{E_ACCESSDENIED, HMODULE};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    ID3DBlob, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader,
    ID3D11RenderTargetView, ID3D11Resource, ID3D11SamplerState, ID3D11ShaderResourceView,
    ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_COMPARISON_NEVER, D3D11_CPU_ACCESS_READ,
    D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_SAMPLER_DESC, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutput5,
    IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO,
};

const DOWNSCALE_W: u32 = 160;
const DOWNSCALE_H: u32 = 90;

const DXGI_ERR_INVALID_CALL: HRESULT = HRESULT(0x887A0001u32 as i32);
const DXGI_ERR_NOT_CURRENTLY_AVAILABLE: HRESULT = HRESULT(0x887A0022u32 as i32);
const DXGI_ERR_SESSION_DISCONNECTED: HRESULT = HRESULT(0x887A0028u32 as i32);

const DOWNSCALE_HLSL: &str = r#"
Texture2D src_tex : register(t0);
SamplerState lin_samp : register(s0);

struct VSOut {
    float4 pos : SV_POSITION;
    float2 uv  : TEXCOORD0;
};

VSOut vs_main(uint id : SV_VertexID) {
    VSOut o;
    float2 uv = float2((id << 1) & 2, id & 2);
    o.uv = uv;
    o.pos = float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    return o;
}

float4 ps_main(VSOut i) : SV_TARGET {
    uint w, h;
    src_tex.GetDimensions(w, h);
    float2 texel = (w > 0 && h > 0) ? (1.0 / float2((float)w, (float)h)) : float2(1.0/1920.0, 1.0/1080.0);
    float2 d = texel * 1.5;
    float4 c = src_tex.Sample(lin_samp, i.uv + float2(-d.x, -d.y));
    c += src_tex.Sample(lin_samp, i.uv + float2( d.x, -d.y));
    c += src_tex.Sample(lin_samp, i.uv + float2(-d.x,  d.y));
    c += src_tex.Sample(lin_samp, i.uv + float2( d.x,  d.y));
    return c * 0.25;
}
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureFormat {
    SdrBgra8,
    HdrFloat16,
}

pub struct CapturedFrame {
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    pub format: CaptureFormat,
    pub gpu_copy_us: u128,
    pub data: Vec<u8>,
}

#[inline]
pub fn read_f16_channel(data: &[u8], offset: usize) -> f32 {
    let bits = u16::from_le_bytes([data[offset], data[offset + 1]]);
    let v = f16::from_bits(bits).to_f32();
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

#[inline]
fn is_transient_error(code: HRESULT) -> bool {
    code == DXGI_ERROR_ACCESS_LOST
        || code == E_ACCESSDENIED
        || code == DXGI_ERR_NOT_CURRENTLY_AVAILABLE
        || code == DXGI_ERR_SESSION_DISCONNECTED
        || code == DXGI_ERR_INVALID_CALL
}

struct FrameGuard<'a>(&'a IDXGIOutputDuplication);
impl Drop for FrameGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.ReleaseFrame();
        }
    }
}

struct ShaderPass {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
}

struct DownscaleTargets {
    format: DXGI_FORMAT,
    _rt_tex: ID3D11Texture2D,
    rt_res: ID3D11Resource,
    rtv: ID3D11RenderTargetView,
    _staging: ID3D11Texture2D,
    staging_res: ID3D11Resource,
}

pub struct DxgiCapturer {
    device: Option<ID3D11Device>,
    context: Option<ID3D11DeviceContext>,
    dupl: Option<IDXGIOutputDuplication>,
    shader: Option<ShaderPass>,
    targets: Option<DownscaleTargets>,
    format: CaptureFormat,
    buf: Vec<u8>,
    /// Cooldown after `DXGI_ERROR_ACCESS_LOST` (e.g. Chrome exiting fullscreen YouTube video)
    /// so we don't hammer `DuplicateOutput1` and lock DWM during swapchain transitions.
    reinit_after: Option<std::time::Instant>,
}

impl DxgiCapturer {
    pub fn new() -> Result<Self, String> {
        let mut cap = Self {
            device: None,
            context: None,
            dupl: None,
            shader: None,
            targets: None,
            format: CaptureFormat::SdrBgra8,
            buf: Vec::new(),
            reinit_after: None,
        };
        cap.init()?;
        Ok(cap)
    }

    pub fn format(&self) -> CaptureFormat {
        self.format
    }

    fn compile_shader(device: &ID3D11Device) -> Result<ShaderPass, String> {
        unsafe {
            let src = DOWNSCALE_HLSL.as_bytes();
            let mut vs_blob: Option<ID3DBlob> = None;
            let mut ps_blob: Option<ID3DBlob> = None;
            D3DCompile(
                src.as_ptr() as *const _,
                src.len(),
                PCSTR::null(),
                None,
                None,
                PCSTR(b"vs_main\0".as_ptr()),
                PCSTR(b"vs_5_0\0".as_ptr()),
                0,
                0,
                &mut vs_blob,
                None,
            )
            .map_err(|e| format!("D3DCompile VS: {e}"))?;
            D3DCompile(
                src.as_ptr() as *const _,
                src.len(),
                PCSTR::null(),
                None,
                None,
                PCSTR(b"ps_main\0".as_ptr()),
                PCSTR(b"ps_5_0\0".as_ptr()),
                0,
                0,
                &mut ps_blob,
                None,
            )
            .map_err(|e| format!("D3DCompile PS: {e}"))?;

            let vs_blob = vs_blob.ok_or("Missing VS blob")?;
            let ps_blob = ps_blob.ok_or("Missing PS blob")?;
            let vs_slice = std::slice::from_raw_parts(
                vs_blob.GetBufferPointer() as *const u8,
                vs_blob.GetBufferSize(),
            );
            let ps_slice = std::slice::from_raw_parts(
                ps_blob.GetBufferPointer() as *const u8,
                ps_blob.GetBufferSize(),
            );

            let mut vs: Option<ID3D11VertexShader> = None;
            device
                .CreateVertexShader(vs_slice, None, Some(&mut vs))
                .map_err(|e| format!("CreateVertexShader: {e}"))?;
            let mut ps: Option<ID3D11PixelShader> = None;
            device
                .CreatePixelShader(ps_slice, None, Some(&mut ps))
                .map_err(|e| format!("CreatePixelShader: {e}"))?;

            let samp_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                MinLOD: 0.0,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            let mut sampler: Option<ID3D11SamplerState> = None;
            device
                .CreateSamplerState(&samp_desc, Some(&mut sampler))
                .map_err(|e| format!("CreateSamplerState: {e}"))?;

            Ok(ShaderPass {
                vs: vs.ok_or("Missing VS")?,
                ps: ps.ok_or("Missing PS")?,
                sampler: sampler.ok_or("Missing Sampler")?,
            })
        }
    }

    pub fn init(&mut self) -> Result<(), String> {
        self.dupl = None;
        self.targets = None;
        self.shader = None;
        self.device = None;
        self.context = None;

        unsafe {
            let factory: IDXGIFactory1 =
                CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1: {e}"))?;
            let adapter: IDXGIAdapter1 = factory
                .EnumAdapters1(0)
                .map_err(|e| format!("EnumAdapters1: {e}"))?;

            let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                Default::default(),
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| format!("D3D11CreateDevice: {e}"))?;

            let device = device.ok_or("D3D11 device null")?;
            let context = context.ok_or("D3D11 context null")?;
            let shader = Self::compile_shader(&device)?;

            let output = adapter
                .EnumOutputs(0)
                .map_err(|e| format!("EnumOutputs(0): {e}"))?;

            // Prefer IDXGIOutput5::DuplicateOutput1 so Windows HDR (RGBA16F) is captured linearly
            let dupl: IDXGIOutputDuplication = if let Ok(out5) = output.cast::<IDXGIOutput5>() {
                let fmts = [
                    DXGI_FORMAT_R16G16B16A16_FLOAT,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
                ];
                match out5.DuplicateOutput1(&device, 0, &fmts) {
                    Ok(d) => d,
                    Err(_) => {
                        let out1: IDXGIOutput1 = output
                            .cast()
                            .map_err(|e| format!("IDXGIOutput1 cast: {e}"))?;
                        out1.DuplicateOutput(&device)
                            .map_err(|e| format!("DuplicateOutput: {e}"))?
                    }
                }
            } else {
                let out1: IDXGIOutput1 = output
                    .cast()
                    .map_err(|e| format!("IDXGIOutput1 cast: {e}"))?;
                out1.DuplicateOutput(&device)
                    .map_err(|e| format!("DuplicateOutput: {e}"))?
            };

            self.device = Some(device);
            self.context = Some(context);
            self.shader = Some(shader);
            self.dupl = Some(dupl);
            Ok(())
        }
    }

    fn ensure_targets(device: &ID3D11Device, fmt: DXGI_FORMAT) -> Result<DownscaleTargets, String> {
        unsafe {
            let rt_desc = D3D11_TEXTURE2D_DESC {
                Width: DOWNSCALE_W,
                Height: DOWNSCALE_H,
                MipLevels: 1,
                ArraySize: 1,
                Format: fmt,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                ..Default::default()
            };
            let mut rt_tex: Option<ID3D11Texture2D> = None;
            device
                .CreateTexture2D(&rt_desc, None, Some(&mut rt_tex))
                .map_err(|e| format!("CreateTexture2D RT: {e}"))?;
            let rt_tex = rt_tex.ok_or("RT tex null")?;

            let mut rtv: Option<ID3D11RenderTargetView> = None;
            device
                .CreateRenderTargetView(&rt_tex, None, Some(&mut rtv))
                .map_err(|e| format!("CreateRenderTargetView: {e}"))?;
            let rtv = rtv.ok_or("RTV null")?;
            let rt_res: ID3D11Resource = rt_tex.cast().map_err(|e| format!("RT cast: {e}"))?;

            let st_desc = D3D11_TEXTURE2D_DESC {
                Width: DOWNSCALE_W,
                Height: DOWNSCALE_H,
                MipLevels: 1,
                ArraySize: 1,
                Format: fmt,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..Default::default()
            };
            let mut staging: Option<ID3D11Texture2D> = None;
            device
                .CreateTexture2D(&st_desc, None, Some(&mut staging))
                .map_err(|e| format!("CreateTexture2D Staging: {e}"))?;
            let staging = staging.ok_or("Staging null")?;
            let staging_res: ID3D11Resource =
                staging.cast().map_err(|e| format!("Staging cast: {e}"))?;

            Ok(DownscaleTargets {
                format: fmt,
                _rt_tex: rt_tex,
                rt_res,
                rtv,
                _staging: staging,
                staging_res,
            })
        }
    }

    /// Lightweight duplication-only re-attach reusing the existing D3D11Device & compiled HLSL shaders.
    /// Avoids D3D11 device recreation and shader recompilation stalls when Chrome/games toggle fullscreen.
    fn recreate_dupl(&mut self) -> Result<(), String> {
        let Some(device) = self.device.as_ref() else {
            return self.init();
        };
        unsafe {
            let factory: IDXGIFactory1 =
                CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1: {e}"))?;
            let adapter: IDXGIAdapter1 = factory
                .EnumAdapters1(0)
                .map_err(|e| format!("EnumAdapters1: {e}"))?;
            let output = adapter
                .EnumOutputs(0)
                .map_err(|e| format!("EnumOutputs(0): {e}"))?;

            let dupl: IDXGIOutputDuplication = if let Ok(out5) = output.cast::<IDXGIOutput5>() {
                let fmts = [
                    DXGI_FORMAT_R16G16B16A16_FLOAT,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
                ];
                match out5.DuplicateOutput1(device, 0, &fmts) {
                    Ok(d) => d,
                    Err(_) => {
                        let out1: IDXGIOutput1 = output
                            .cast()
                            .map_err(|e| format!("IDXGIOutput1 cast: {e}"))?;
                        out1.DuplicateOutput(device)
                            .map_err(|e| format!("DuplicateOutput: {e}"))?
                    }
                }
            } else {
                let out1: IDXGIOutput1 = output
                    .cast()
                    .map_err(|e| format!("IDXGIOutput1 cast: {e}"))?;
                out1.DuplicateOutput(device)
                    .map_err(|e| format!("DuplicateOutput: {e}"))?
            };
            self.dupl = Some(dupl);
            self.reinit_after = None;
            Ok(())
        }
    }

    /// Captures and GPU-downscales one desktop frame to 160x90.
    /// Returns `Ok(None)` when the desktop has not changed within `timeout_ms` (zero wasted CPU!).
    pub fn acquire_frame(&mut self, timeout_ms: u32) -> Result<Option<CapturedFrame>, String> {
        if self.dupl.is_none() {
            if let Some(until) = self.reinit_after {
                if std::time::Instant::now() < until {
                    return Ok(None);
                }
            }
            if self.recreate_dupl().is_err() {
                self.reinit_after =
                    Some(std::time::Instant::now() + std::time::Duration::from_millis(400));
                return Ok(None);
            }
        }

        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res: Option<IDXGIResource> = None;
        let acquire_res = unsafe {
            self.dupl
                .as_ref()
                .unwrap()
                .AcquireNextFrame(timeout_ms, &mut info, &mut res)
        };

        if let Err(e) = acquire_res {
            let code = e.code();
            if code == DXGI_ERROR_WAIT_TIMEOUT {
                return Ok(None);
            }
            if is_transient_error(code) {
                self.dupl = None;
                // Wait 350ms so Chrome / games finish fullscreen<->windowed MPO transition cleanly
                self.reinit_after =
                    Some(std::time::Instant::now() + std::time::Duration::from_millis(350));
                return Ok(None);
            }
            return Err(format!("AcquireNextFrame: {e}"));
        }

        let dupl_ref = self.dupl.as_ref().unwrap();
        let _guard = FrameGuard(dupl_ref);

        // Skip cursor-only moves (no desktop image update) to avoid unnecessary GPU flushes
        if info.LastPresentTime == 0 && info.TotalMetadataBufferSize == 0 {
            return Ok(None);
        }
        let res = res.ok_or("AcquireNextFrame returned null resource")?;
        let gpu_start = std::time::Instant::now();

        unsafe {
            let src_tex: ID3D11Texture2D = res.cast().map_err(|e| format!("Tex cast: {e}"))?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            src_tex.GetDesc(&mut desc);

            let device = self.device.as_ref().unwrap();
            let context = self.context.as_ref().unwrap();
            let shader = self.shader.as_ref().unwrap();

            let is_hdr = desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT;
            self.format = if is_hdr {
                CaptureFormat::HdrFloat16
            } else {
                CaptureFormat::SdrBgra8
            };
            let target_fmt = if is_hdr {
                DXGI_FORMAT_R16G16B16A16_FLOAT
            } else {
                DXGI_FORMAT_B8G8R8A8_UNORM
            };

            if self
                .targets
                .as_ref()
                .map(|t| t.format != target_fmt)
                .unwrap_or(true)
            {
                self.targets = Some(Self::ensure_targets(device, target_fmt)?);
            }
            let targets = self.targets.as_ref().unwrap();

            let mut srv: Option<ID3D11ShaderResourceView> = None;
            device
                .CreateShaderResourceView(&src_tex, None, Some(&mut srv))
                .map_err(|e| format!("CreateSRV: {e}"))?;
            let srv = srv.ok_or("SRV null")?;

            let vp = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: DOWNSCALE_W as f32,
                Height: DOWNSCALE_H as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };

            context.OMSetRenderTargets(Some(&[Some(targets.rtv.clone())]), None);
            context.RSSetViewports(Some(&[vp]));
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&shader.vs, None);
            context.PSSetShader(&shader.ps, None);
            context.PSSetSamplers(0, Some(&[Some(shader.sampler.clone())]));
            context.PSSetShaderResources(0, Some(&[Some(srv)]));
            context.Draw(3, 0);

            // Unbind SRV & RTV so DXGI resource is released cleanly
            context.PSSetShaderResources(0, Some(&[None]));
            context.OMSetRenderTargets(None, None);

            context.CopyResource(&targets.staging_res, &targets.rt_res);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context
                .Map(&targets.staging_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("Map staging: {e}"))?;

            let stride = mapped.RowPitch as usize;
            let total_bytes = stride * (DOWNSCALE_H as usize);
            self.buf.resize(total_bytes, 0);
            std::ptr::copy_nonoverlapping(
                mapped.pData as *const u8,
                self.buf.as_mut_ptr(),
                total_bytes,
            );
            context.Unmap(&targets.staging_res, 0);

            Ok(Some(CapturedFrame {
                width: DOWNSCALE_W as usize,
                height: DOWNSCALE_H as usize,
                stride,
                format: self.format,
                gpu_copy_us: gpu_start.elapsed().as_micros(),
                data: self.buf.clone(),
            }))
        }
    }
}
