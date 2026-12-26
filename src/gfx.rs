//! Drawing with Direct3D 11.
//!
//! The interface is laid out by egui and drawn here with a small renderer of
//! our own rather than through OpenGL: an OpenGL context costs about 100 MB of
//! this process's memory in the graphics driver before anything is drawn, a
//! Direct3D 11 device about 20 MB. The video wallpaper is decoded on this same
//! device, so its frames go from the decoder to the screen without leaving
//! the graphics card.

use anyhow::{anyhow, Context, Result};
use egui::epaint::{ImageDelta, Primitive};
use egui::{ClippedPrimitive, ImageData, TextureFilter, TextureId};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Foundation::{HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

/// Font atlas and pictures are never wider or taller than this.
pub const MAX_TEXTURE_SIDE: usize = 4096;

/// What the vertex shader is told once per frame.
#[repr(C)]
struct Constants {
    screen_size: [f32; 2],
    unused: [f32; 2],
}

struct Texture {
    texture: ID3D11Texture2D,
    view: Option<ID3D11ShaderResourceView>,
    size: [usize; 2],
    nearest: bool,
    /// Drawn as it is, whatever its alpha says (video frames).
    opaque: bool,
}

/// One run of triangles that share a texture and a clip rectangle.
struct Draw {
    clip: RECT,
    texture: TextureId,
    first_index: u32,
    indices: u32,
    base_vertex: i32,
}

/// A device handle that may cross to the video decoder's thread: the device
/// itself is free-threaded, and is switched to multithread protection below.
pub struct SharedDevice(pub ID3D11Device);
unsafe impl Send for SharedDevice {}

pub struct Gfx {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    /// Taken around every group of calls that has to stay together: the
    /// video decoder uses the same device from its own threads.
    lock: ID3D11Multithread,
    chain: IDXGISwapChain1,
    target: Option<ID3D11RenderTargetView>,
    size: [u32; 2],
    vertex_shader: ID3D11VertexShader,
    pixel_shader: ID3D11PixelShader,
    layout: ID3D11InputLayout,
    blend: ID3D11BlendState,
    raster: ID3D11RasterizerState,
    depth: ID3D11DepthStencilState,
    linear: Option<ID3D11SamplerState>,
    nearest: Option<ID3D11SamplerState>,
    constants: Option<ID3D11Buffer>,
    vertices: Option<(ID3D11Buffer, usize)>,
    indices: Option<(ID3D11Buffer, usize)>,
    textures: HashMap<TextureId, Texture>,
    next_user: u64,
    /// When to have the device finish what it was asked to release: see `settle`.
    settle_at: Vec<Instant>,
    /// The last frame laid out, kept so that it can be drawn again as it is
    /// (see `draw`) when only the video behind it has moved on.
    draws: Vec<Draw>,
    screen: [f32; 2],
    /// Whether the device decodes VP9 video itself: asked once, when the
    /// device is made. See `decodes_vp9`.
    vp9: bool,
    /// Whether the device is Windows' software renderer.
    software: bool,
}

fn create_device(kind: D3D_DRIVER_TYPE, flags: D3D11_CREATE_DEVICE_FLAG) -> Option<(ID3D11Device, ID3D11DeviceContext)> {
    let mut device = None;
    let mut context = None;
    unsafe {
        D3D11CreateDevice(
            None,
            kind,
            HMODULE::default(),
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .ok()?;
    }
    Some((device?, context?))
}

/// Whether `device` is Windows' software renderer. Not told by what was asked
/// for: with no graphics card there (its driver is being replaced, say),
/// Windows gives its software renderer to whoever asks for a card, too.
fn is_software(device: &ID3D11Device) -> bool {
    let adapter = unsafe { device.cast::<IDXGIDevice>().and_then(|d| d.GetAdapter()) }.and_then(|a| a.cast::<IDXGIAdapter1>());
    adapter.and_then(|a| unsafe { a.GetDesc1() }).is_ok_and(|d| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0)
}

/// Whether a graphics card is there to be used: one is asked for a device,
/// which is let go of again. For a window drawn by the software renderer.
pub fn card_there() -> bool {
    create_device(D3D_DRIVER_TYPE_HARDWARE, D3D11_CREATE_DEVICE_BGRA_SUPPORT).is_some_and(|(device, _)| !is_software(&device))
}

/// Whether a device that offers these decoder profiles decodes the videos
/// of the wallpapers, which are VP9 with eight bits a channel (profile 0).
/// The ten-bit profile alone would not do for them.
fn has_vp9(mut profiles: impl Iterator<Item = windows::core::GUID>) -> bool {
    profiles.any(|p| p == D3D11_DECODER_PROFILE_VP9_VLD_PROFILE0)
}

/// Whether `device` decodes VP9 video itself. `software`: it is Windows'
/// software renderer, which decodes nothing. A device that will not say
/// what it decodes counts as one that cannot.
fn decodes_vp9(device: &ID3D11Device, software: bool) -> bool {
    use std::sync::atomic::{AtomicU8, Ordering};
    // HOYOMI_DEBUG_VP9=1 or 0: as on a card that can, or one that cannot
    // (testing what the wallpaper does on each).
    let pretended = std::env::var("HOYOMI_DEBUG_VP9").ok().map(|v| v == "1");
    let (profiles, found) = match (software, device.cast::<ID3D11VideoDevice>()) {
        (false, Ok(video)) => unsafe {
            let count = video.GetVideoDecoderProfileCount();
            (count, has_vp9((0..count).filter_map(|i| video.GetVideoDecoderProfile(i).ok())))
        },
        _ => (0, false),
    };
    let answer = pretended.unwrap_or(found);
    // In the log once, and again only if it changes (another card took
    // over): the device is made anew each time the window comes back.
    static SAID: AtomicU8 = AtomicU8::new(0);
    if SAID.swap(1 + answer as u8, Ordering::Relaxed) != 1 + answer as u8 {
        let card = unsafe { device.cast::<IDXGIDevice>().and_then(|d| d.GetAdapter()).and_then(|a| a.GetDesc()) }
            .map(|d| String::from_utf16_lossy(&d.Description).trim_end_matches('\0').to_string())
            .unwrap_or_default();
        crate::note!(
            "graphics: {}{}; {} video decoder profiles, VP9 among them: {}{}; video wallpapers {}",
            if card.is_empty() { "unnamed device" } else { &card },
            if software { " (software renderer)" } else { "" },
            profiles,
            if found { "yes" } else { "no" },
            pretended.map_or(String::new(), |p| format!(" (HOYOMI_DEBUG_VP9 says {})", if p { "yes" } else { "no" })),
            if answer { "can play" } else { "stay still pictures" },
        );
    }
    answer
}

impl Gfx {
    /// A device and a swap chain for the window `hwnd`, `size` pixels large.
    /// `card`: not the software renderer where there is a graphics card, as
    /// ever but in a test.
    pub fn new(hwnd: isize, size: [u32; 2], card: bool) -> Result<Self> {
        // The graphics card, able to decode video if it can; without a usable
        // card, Windows' own software renderer.
        let made = [D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_CREATE_DEVICE_BGRA_SUPPORT]
            .into_iter()
            .filter(|_| card)
            .find_map(|flags| create_device(D3D_DRIVER_TYPE_HARDWARE, flags));
        let (device, context) = made
            .or_else(|| create_device(D3D_DRIVER_TYPE_WARP, D3D11_CREATE_DEVICE_BGRA_SUPPORT))
            .ok_or_else(|| anyhow!("Direct3D 11 is not available on this computer"))?;
        let software = is_software(&device);
        let vp9 = decodes_vp9(&device, software);
        unsafe {
            let lock: ID3D11Multithread = device.cast()?;
            let _ = lock.SetMultithreadProtected(true);

            let factory: IDXGIFactory2 = device.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent()?;
            let hwnd = HWND(hwnd as _);
            let mut desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: size[0].max(1),
                Height: size[1].max(1),
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                ..Default::default()
            };
            let chain = match factory.CreateSwapChainForHwnd(&device, hwnd, &desc, None, None) {
                Ok(c) => c,
                Err(_) => {
                    // Before Windows 10: the older way of presenting.
                    desc.SwapEffect = DXGI_SWAP_EFFECT_DISCARD;
                    desc.BufferCount = 1;
                    factory
                        .CreateSwapChainForHwnd(&device, hwnd, &desc, None, None)
                        .context("cannot create a swap chain for the window")?
                }
            };
            // Alt+Enter is not ours to give away to an exclusive full screen.
            let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);

            let vs_code: &[u8] = include_bytes!("../assets/shaders/ui_vs.cso");
            let ps_code: &[u8] = include_bytes!("../assets/shaders/ui_ps.cso");
            let mut vertex_shader = None;
            device.CreateVertexShader(vs_code, None, Some(&mut vertex_shader))?;
            let mut pixel_shader = None;
            device.CreatePixelShader(ps_code, None, Some(&mut pixel_shader))?;
            let element = |name: windows::core::PCSTR, format: DXGI_FORMAT, offset: u32| D3D11_INPUT_ELEMENT_DESC {
                SemanticName: name,
                SemanticIndex: 0,
                Format: format,
                InputSlot: 0,
                AlignedByteOffset: offset,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            };
            // egui's vertex: position, texture coordinate, colour (20 bytes).
            let elements = [
                element(windows::core::s!("POSITION"), DXGI_FORMAT_R32G32_FLOAT, 0),
                element(windows::core::s!("TEXCOORD"), DXGI_FORMAT_R32G32_FLOAT, 8),
                element(windows::core::s!("COLOR"), DXGI_FORMAT_R8G8B8A8_UNORM, 16),
            ];
            let mut layout = None;
            device.CreateInputLayout(&elements, vs_code, Some(&mut layout))?;

            // Colours come premultiplied by their alpha.
            let mut blend_desc = D3D11_BLEND_DESC::default();
            blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_ONE,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_INV_DEST_ALPHA,
                DestBlendAlpha: D3D11_BLEND_ONE,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            let mut blend = None;
            device.CreateBlendState(&blend_desc, Some(&mut blend))?;

            let raster_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                ScissorEnable: true.into(),
                DepthClipEnable: true.into(),
                ..Default::default()
            };
            let mut raster = None;
            device.CreateRasterizerState(&raster_desc, Some(&mut raster))?;

            let depth_desc = D3D11_DEPTH_STENCIL_DESC {
                DepthEnable: false.into(),
                DepthWriteMask: D3D11_DEPTH_WRITE_MASK_ZERO,
                DepthFunc: D3D11_COMPARISON_ALWAYS,
                ..Default::default()
            };
            let mut depth = None;
            device.CreateDepthStencilState(&depth_desc, Some(&mut depth))?;

            let sampler = |filter: D3D11_FILTER| -> Result<Option<ID3D11SamplerState>> {
                let desc = D3D11_SAMPLER_DESC {
                    Filter: filter,
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    ComparisonFunc: D3D11_COMPARISON_NEVER,
                    MaxLOD: f32::MAX,
                    ..Default::default()
                };
                let mut s = None;
                device.CreateSamplerState(&desc, Some(&mut s))?;
                Ok(s)
            };
            let linear = sampler(D3D11_FILTER_MIN_MAG_MIP_LINEAR)?;
            let nearest = sampler(D3D11_FILTER_MIN_MAG_MIP_POINT)?;

            let constants_desc = D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of::<Constants>() as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut constants = None;
            device.CreateBuffer(&constants_desc, None, Some(&mut constants))?;

            let missing = || anyhow!("Direct3D returned nothing");
            let mut me = Self {
                device,
                context,
                lock,
                chain,
                target: None,
                size: [0, 0],
                vertex_shader: vertex_shader.ok_or_else(missing)?,
                pixel_shader: pixel_shader.ok_or_else(missing)?,
                layout: layout.ok_or_else(missing)?,
                blend: blend.ok_or_else(missing)?,
                raster: raster.ok_or_else(missing)?,
                depth: depth.ok_or_else(missing)?,
                linear,
                nearest,
                constants,
                vertices: None,
                indices: None,
                textures: HashMap::new(),
                next_user: 0,
                settle_at: Vec::new(),
                draws: Vec::new(),
                screen: [1.0, 1.0],
                vp9,
                software,
            };
            me.size = [desc.Width, desc.Height];
            me.make_target()?;
            Ok(me)
        }
    }

    unsafe fn make_target(&mut self) -> Result<()> {
        let back: ID3D11Texture2D = self.chain.GetBuffer(0)?;
        let mut view = None;
        self.device.CreateRenderTargetView(&back, None, Some(&mut view))?;
        self.target = view;
        Ok(())
    }

    /// The window has a new size, in pixels.
    pub fn resize(&mut self, size: [u32; 2]) -> Result<()> {
        if size == self.size || size[0] == 0 || size[1] == 0 {
            return Ok(());
        }
        unsafe {
            self.lock.Enter();
            // Nothing may still point at the old buffers.
            self.context.OMSetRenderTargets(None, None);
            self.target = None;
            let res = self.chain.ResizeBuffers(0, size[0], size[1], DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0));
            self.lock.Leave();
            res?;
            self.size = size;
            self.make_target()
        }
    }

    /// The device, for the video decoder to work on.
    pub fn device(&self) -> SharedDevice {
        SharedDevice(self.device.clone())
    }

    /// Whether the device decodes VP9 video itself, as the video wallpaper
    /// needs it to: where it does not, Windows would decode on the
    /// processor without a word, at the cost of half a core.
    pub fn decodes_vp9(&self) -> bool {
        self.vp9
    }

    /// Whether it is Windows' software renderer that draws: on the processor,
    /// where a graphics card costs next to nothing.
    pub fn software(&self) -> bool {
        self.software
    }

    // -------------------------------------------------------------- textures

    unsafe fn create_texture(&self, size: [usize; 2], format: DXGI_FORMAT, pixels: Option<&[u8]>) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size[0] as u32,
            Height: size[1] as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let init = pixels.map(|p| D3D11_SUBRESOURCE_DATA {
            pSysMem: p.as_ptr() as _,
            SysMemPitch: (size[0] * 4) as u32,
            SysMemSlicePitch: 0,
        });
        let mut texture = None;
        self.device
            .CreateTexture2D(&desc, init.as_ref().map(|i| i as *const _), Some(&mut texture))?;
        texture.ok_or_else(|| anyhow!("Direct3D returned no texture"))
    }

    unsafe fn view_of(&self, texture: &ID3D11Texture2D) -> Result<Option<ID3D11ShaderResourceView>> {
        let mut view = None;
        self.device.CreateShaderResourceView(texture, None, Some(&mut view))?;
        Ok(view)
    }

    /// Create or change one of egui's textures (the font atlas, a picture).
    pub fn set_texture(&mut self, id: TextureId, delta: &ImageDelta) {
        let size = delta.image.size();
        if size[0] == 0 || size[1] == 0 {
            return;
        }
        // Four bytes a pixel: red, green, blue, alpha.
        let converted: Vec<egui::Color32>;
        let pixels: &[egui::Color32] = match &delta.image {
            ImageData::Color(image) => &image.pixels,
            ImageData::Font(image) => {
                converted = image.srgba_pixels(None).collect();
                &converted
            }
        };
        if pixels.len() != size[0] * size[1] {
            return;
        }
        let bytes = unsafe { std::slice::from_raw_parts(pixels.as_ptr() as *const u8, pixels.len() * 4) };
        let nearest = delta.options.magnification == TextureFilter::Nearest;
        unsafe {
            match delta.pos {
                // A part of a texture that exists (new glyphs in the atlas).
                Some([x, y]) => {
                    let Some(t) = self.textures.get(&id) else { return };
                    if x + size[0] > t.size[0] || y + size[1] > t.size[1] {
                        return;
                    }
                    let region = D3D11_BOX {
                        left: x as u32,
                        top: y as u32,
                        front: 0,
                        right: (x + size[0]) as u32,
                        bottom: (y + size[1]) as u32,
                        back: 1,
                    };
                    self.context.UpdateSubresource(
                        &t.texture,
                        0,
                        Some(&region),
                        bytes.as_ptr() as _,
                        (size[0] * 4) as u32,
                        0,
                    );
                }
                None => {
                    let made = self
                        .create_texture(size, DXGI_FORMAT_R8G8B8A8_UNORM, Some(bytes))
                        .and_then(|texture| Ok((self.view_of(&texture)?, texture)));
                    if let Ok((view, texture)) = made {
                        let opaque = false;
                        self.textures.insert(id, Texture { texture, view, size, nearest, opaque });
                    }
                }
            }
        }
    }

    pub fn free_texture(&mut self, id: TextureId) {
        self.textures.remove(&id);
        if matches!(id, TextureId::User(_)) {
            // A video has stopped.
            self.settle_soon();
        }
    }

    /// A video has stopped, or is being stopped. Its decoder winds down on
    /// its own threads over the next seconds, and Direct3D frees what has
    /// been released only when it is next told to get on with things,
    /// which a window that is not being redrawn never does: have it told.
    pub fn settle_soon(&mut self) {
        let now = Instant::now();
        self.settle_at = vec![now + Duration::from_millis(1500), now + Duration::from_secs(7)];
    }

    /// When `settle` wants calling next.
    pub fn settle_due(&self) -> Option<Instant> {
        self.settle_at.first().copied()
    }

    /// Have the device free what has been released.
    pub fn settle(&mut self) {
        if !self.settle_at.is_empty() {
            self.settle_at.remove(0);
        }
        unsafe { self.context.Flush() };
    }

    /// A texture of our own, outside egui's bookkeeping, that video frames
    /// are copied into. `like` is a decoder texture whose size and pixel
    /// format it takes; without one it is `size` large and takes the pixels
    /// that `upload` gives it.
    pub fn video_texture(&mut self, like: Option<&ID3D11Texture2D>, size: [usize; 2]) -> Result<TextureId> {
        unsafe {
            let (size, format) = match like {
                Some(source) => {
                    let mut desc = D3D11_TEXTURE2D_DESC::default();
                    source.GetDesc(&mut desc);
                    ([desc.Width as usize, desc.Height as usize], desc.Format)
                }
                None => (size, DXGI_FORMAT_R8G8B8A8_UNORM),
            };
            let texture = self.create_texture(size, format, None)?;
            let view = self.view_of(&texture)?;
            let id = TextureId::User(self.next_user);
            self.next_user += 1;
            self.textures.insert(
                id,
                Texture {
                    texture,
                    view,
                    size,
                    nearest: false,
                    opaque: true,
                },
            );
            Ok(id)
        }
    }

    pub fn texture_size(&self, id: TextureId) -> Option<[usize; 2]> {
        self.textures.get(&id).map(|t| t.size)
    }

    /// Whether `source` can be copied into the texture `id` as it is.
    pub fn matches(&self, id: TextureId, source: &ID3D11Texture2D) -> bool {
        let Some(t) = self.textures.get(&id) else { return false };
        unsafe {
            let (mut a, mut b) = (D3D11_TEXTURE2D_DESC::default(), D3D11_TEXTURE2D_DESC::default());
            t.texture.GetDesc(&mut a);
            source.GetDesc(&mut b);
            a.Width == b.Width && a.Height == b.Height && a.Format == b.Format
        }
    }

    /// Copy a decoded frame into the texture `id`, on the graphics card.
    pub fn copy_frame(&self, id: TextureId, source: &ID3D11Texture2D, subresource: u32) {
        if let Some(t) = self.textures.get(&id) {
            unsafe {
                self.context
                    .CopySubresourceRegion(&t.texture, 0, 0, 0, 0, source, subresource, None);
            }
        }
    }

    /// Replace the pixels of the texture `id` (frames decoded in software).
    pub fn upload(&self, id: TextureId, pixels: &[egui::Color32]) {
        if let Some(t) = self.textures.get(&id) {
            if pixels.len() == t.size[0] * t.size[1] {
                unsafe {
                    self.context
                        .UpdateSubresource(&t.texture, 0, None, pixels.as_ptr() as _, (t.size[0] * 4) as u32, 0);
                }
            }
        }
    }

    // --------------------------------------------------------------- drawing

    unsafe fn buffer(&self, bytes: usize, bind: D3D11_BIND_FLAG) -> Result<ID3D11Buffer> {
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: bytes as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: bind.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            ..Default::default()
        };
        let mut buffer = None;
        self.device.CreateBuffer(&desc, None, Some(&mut buffer))?;
        buffer.ok_or_else(|| anyhow!("Direct3D returned no buffer"))
    }

    unsafe fn fill(&self, buffer: &ID3D11Buffer, parts: impl Iterator<Item = (*const u8, usize)>) -> Result<()> {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        self.context.Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
        let mut at = mapped.pData as *mut u8;
        for (data, len) in parts {
            std::ptr::copy_nonoverlapping(data, at, len);
            at = at.add(len);
        }
        self.context.Unmap(buffer, 0);
        Ok(())
    }

    /// Take over a frame that egui has laid out: `draw` shows it, as often
    /// as it is called. `scale` is pixels per point.
    pub fn prepare(&mut self, primitives: &[ClippedPrimitive], scale: f32) -> Result<()> {
        const VERTEX: usize = std::mem::size_of::<egui::epaint::Vertex>();
        self.draws.clear();
        self.screen = [self.size[0] as f32 / scale, self.size[1] as f32 / scale];
        let meshes = || {
            primitives.iter().filter_map(|p| match &p.primitive {
                Primitive::Mesh(m) if !m.indices.is_empty() => Some((p.clip_rect, m)),
                _ => None,
            })
        };
        let (mut vertex_count, mut index_count) = (0usize, 0usize);
        for (clip, mesh) in meshes() {
            let clamp = |v: f32, max: u32| (v * scale).round().clamp(0.0, max as f32) as i32;
            let clip = RECT {
                left: clamp(clip.min.x, self.size[0]),
                top: clamp(clip.min.y, self.size[1]),
                right: clamp(clip.max.x, self.size[0]),
                bottom: clamp(clip.max.y, self.size[1]),
            };
            if clip.right > clip.left && clip.bottom > clip.top {
                self.draws.push(Draw {
                    clip,
                    texture: mesh.texture_id,
                    first_index: index_count as u32,
                    indices: mesh.indices.len() as u32,
                    base_vertex: vertex_count as i32,
                });
            }
            vertex_count += mesh.vertices.len();
            index_count += mesh.indices.len();
        }
        if vertex_count == 0 {
            return Ok(());
        }
        unsafe {
            // Room to grow into, so the buffers are not remade every frame.
            if self.vertices.as_ref().is_none_or(|(_, room)| *room < vertex_count) {
                let room = (vertex_count * 3 / 2).max(4096);
                self.vertices = Some((self.buffer(room * VERTEX, D3D11_BIND_VERTEX_BUFFER)?, room));
            }
            if self.indices.as_ref().is_none_or(|(_, room)| *room < index_count) {
                let room = (index_count * 3 / 2).max(8192);
                self.indices = Some((self.buffer(room * 4, D3D11_BIND_INDEX_BUFFER)?, room));
            }
            if let (Some((vertices, _)), Some((indices, _))) = (&self.vertices, &self.indices) {
                self.fill(vertices, meshes().map(|(_, m)| (m.vertices.as_ptr() as *const u8, m.vertices.len() * VERTEX)))?;
                self.fill(indices, meshes().map(|(_, m)| (m.indices.as_ptr() as *const u8, m.indices.len() * 4)))?;
            }
        }
        Ok(())
    }

    /// Draw the prepared frame over `clear` and show it. `false` when the
    /// device is gone (driver update, card removed) and everything has to be
    /// made again.
    pub fn draw(&mut self, clear: [f32; 4]) -> bool {
        let Some(target) = self.target.clone() else { return true };
        unsafe {
            let c = &self.context;
            // Every state is set afresh and the calls are kept together: the
            // video decoder works on this device too, and leaves its own
            // settings behind.
            self.lock.Enter();
            c.ClearRenderTargetView(&target, &clear);
            if let (Some((vertices, _)), Some((indices, _)), false) = (&self.vertices, &self.indices, self.draws.is_empty()) {
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                if let Some(constants) = &self.constants {
                    if c.Map(constants, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped)).is_ok() {
                        (mapped.pData as *mut Constants).write(Constants {
                            screen_size: self.screen,
                            unused: [0.0; 2],
                        });
                        c.Unmap(constants, 0);
                    }
                }
                c.OMSetRenderTargets(Some(&[Some(target)]), None);
                let mut blended: Option<bool> = None;
                c.OMSetDepthStencilState(&self.depth, 0);
                c.RSSetState(&self.raster);
                c.RSSetViewports(Some(&[D3D11_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: self.size[0] as f32,
                    Height: self.size[1] as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                }]));
                c.IASetInputLayout(&self.layout);
                c.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                let stride = std::mem::size_of::<egui::epaint::Vertex>() as u32;
                c.IASetVertexBuffers(0, 1, Some(&Some(vertices.clone())), Some(&stride), Some(&0));
                c.IASetIndexBuffer(indices, DXGI_FORMAT_R32_UINT, 0);
                c.VSSetShader(&self.vertex_shader, None);
                c.VSSetConstantBuffers(0, Some(std::slice::from_ref(&self.constants)));
                c.PSSetShader(&self.pixel_shader, None);
                let mut bound: Option<TextureId> = None;
                for d in &self.draws {
                    let Some(texture) = self.textures.get(&d.texture) else { continue };
                    if blended != Some(!texture.opaque) {
                        // No state at all means: write the colour as it is.
                        let state = (!texture.opaque).then_some(&self.blend);
                        c.OMSetBlendState(state, Some(&[0.0; 4]), u32::MAX);
                        blended = Some(!texture.opaque);
                    }
                    if bound != Some(d.texture) {
                        c.PSSetShaderResources(0, Some(std::slice::from_ref(&texture.view)));
                        let sampler = if texture.nearest { &self.nearest } else { &self.linear };
                        c.PSSetSamplers(0, Some(std::slice::from_ref(sampler)));
                        bound = Some(d.texture);
                    }
                    c.RSSetScissorRects(Some(&[d.clip]));
                    c.DrawIndexed(d.indices, d.first_index, d.base_vertex);
                }
                // Let go of the textures, so that one freed meanwhile is gone at once.
                c.PSSetShaderResources(0, Some(&[None]));
            }
            self.lock.Leave();
            // Waits for the monitor's next refresh.
            let shown = self.chain.Present(1, DXGI_PRESENT(0));
            shown != DXGI_ERROR_DEVICE_REMOVED && shown != DXGI_ERROR_DEVICE_RESET
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_card_with_the_eight_bit_vp9_profile_plays_the_videos() {
        let old_card = [D3D11_DECODER_PROFILE_MPEG2_VLD, D3D11_DECODER_PROFILE_H264_VLD_NOFGT, D3D11_DECODER_PROFILE_HEVC_VLD_MAIN];
        assert!(!has_vp9(old_card.into_iter()));
        assert!(!has_vp9(std::iter::empty()), "a device that lists nothing");
        assert!(!has_vp9([D3D11_DECODER_PROFILE_VP9_VLD_10BIT_PROFILE2].into_iter()), "ten bits only");
        assert!(has_vp9(old_card.into_iter().chain([D3D11_DECODER_PROFILE_VP9_VLD_PROFILE0])));
        assert!(has_vp9([D3D11_DECODER_PROFILE_VP9_VLD_10BIT_PROFILE2, D3D11_DECODER_PROFILE_VP9_VLD_PROFILE0].into_iter()));
    }
}
