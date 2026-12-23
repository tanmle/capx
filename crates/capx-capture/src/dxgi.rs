//! Desktop Duplication grabber for Windows.
//!
//! A duplication session only carries pixels once the compositor has presented
//! a frame after the session opened, so a session opened on demand yields an
//! empty (black) first frame. Sessions are therefore opened ahead of time and
//! kept: a grab drains whatever the compositor accumulated into a staging
//! texture and reads that back. Until a session has seen its first composed
//! frame, `grab` declines and the caller uses another backend.

use image::RgbaImage;
use windows::Win32::Foundation::{HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, IDXGIAdapter1,
    IDXGIFactory1, IDXGIOutput, IDXGIOutput1, IDXGIOutputDuplication,
};
use windows::core::Interface;

struct AdapterDevice {
    luid: (u32, i32),
    device: ID3D11Device,
    context: ID3D11DeviceContext,
}

/// The duplication session lost its display (mode change, secure desktop,
/// fullscreen switch) and must be reopened.
struct SessionLost;

struct OutputSession {
    origin: (i32, i32),
    size: (u32, u32),
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    /// CPU-readable copy of the last composed frame.
    staging: ID3D11Texture2D,
    /// False until the compositor has delivered pixels to `staging`.
    has_image: bool,
}

impl OutputSession {
    fn open(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        output: &IDXGIOutput,
    ) -> Option<Self> {
        let desc = unsafe { output.GetDesc() }.ok()?;
        let upright = desc.Rotation == DXGI_MODE_ROTATION_IDENTITY
            || desc.Rotation == DXGI_MODE_ROTATION_UNSPECIFIED;
        if !upright {
            return None;
        }
        let r = desc.DesktopCoordinates;
        let size = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
        let duplication =
            unsafe { output.cast::<IDXGIOutput1>().ok()?.DuplicateOutput(device) }.ok()?;

        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging = None;
        unsafe { device.CreateTexture2D(&staging_desc, None, Some(&mut staging)) }.ok()?;

        Some(Self {
            origin: (r.left, r.top),
            size,
            context: context.clone(),
            duplication,
            staging: staging?,
            has_image: false,
        })
    }

    /// Pulls the frames composed since the last call into `staging`.
    fn refresh(&mut self) -> Result<(), SessionLost> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        match unsafe {
            self.duplication
                .AcquireNextFrame(0, &mut info, &mut resource)
        } {
            Ok(()) => {}
            // Nothing new was composed: `staging` is still current.
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(()),
            Err(_) => return Err(SessionLost),
        }
        // A zero present time marks a pointer-only update that carries no pixels.
        if info.LastPresentTime != 0
            && let Some(desktop) = resource.and_then(|r| r.cast::<ID3D11Texture2D>().ok())
        {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { desktop.GetDesc(&mut desc) };
            if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM || (desc.Width, desc.Height) != self.size
            {
                return Err(SessionLost);
            }
            unsafe { self.context.CopyResource(&self.staging, &desktop) };
            self.has_image = true;
        }
        unsafe { self.duplication.ReleaseFrame() }.map_err(|_| SessionLost)
    }

    fn read(&self) -> Option<RgbaImage> {
        if !self.has_image {
            return None;
        }
        let (width, height) = self.size;
        let row_len = width as usize * 4;
        let mut rgba = vec![0u8; row_len * height as usize];
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .ok()?;
            for (y, dst_row) in rgba.chunks_exact_mut(row_len).enumerate() {
                let src_row = std::slice::from_raw_parts(
                    (mapped.pData as *const u8).add(y * mapped.RowPitch as usize),
                    row_len,
                );
                bgra_row_to_opaque_rgba(src_row, dst_row);
            }
            self.context.Unmap(&self.staging, 0);
        }
        RgbaImage::from_raw(width, height, rgba)
    }
}

pub(crate) struct Duplicator {
    factory: IDXGIFactory1,
    devices: Vec<AdapterDevice>,
    sessions: Vec<OutputSession>,
}

impl Duplicator {
    /// Opens DXGI and a session on every upright display.
    pub(crate) fn new() -> Option<Self> {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
        let mut this = Self {
            factory,
            devices: Vec::new(),
            sessions: Vec::new(),
        };
        this.open_sessions(None);
        Some(this)
    }

    /// Grabs the display whose desktop rectangle is exactly `origin` + `size`
    /// (physical pixels). `None` means "use another backend this time".
    pub(crate) fn grab(&mut self, origin: (i32, i32), size: (u32, u32)) -> Option<RgbaImage> {
        if !unsafe { self.factory.IsCurrent() }.as_bool() {
            self.factory = unsafe { CreateDXGIFactory1() }.ok()?;
            self.devices.clear();
            self.sessions.clear();
            self.open_sessions(None);
            return None;
        }
        let Some(idx) = self.sessions.iter().position(|s| s.origin == origin) else {
            self.open_sessions(Some(origin));
            return None;
        };
        let session = &mut self.sessions[idx];
        if session.size != size || session.refresh().is_err() {
            self.sessions.swap_remove(idx);
            self.open_sessions(Some(origin));
            return None;
        }
        session.read()
    }

    /// Opens a session on every display, or only on the one at `only`.
    fn open_sessions(&mut self, only: Option<(i32, i32)>) {
        let adapters: Vec<IDXGIAdapter1> = (0..)
            .map_while(|i| unsafe { self.factory.EnumAdapters1(i) }.ok())
            .collect();
        for adapter in adapters {
            let outputs = (0..).map_while(|i| unsafe { adapter.EnumOutputs(i) }.ok());
            for output in outputs {
                let wanted = only.is_none_or(|origin| {
                    unsafe { output.GetDesc() }.is_ok_and(|d| {
                        (d.DesktopCoordinates.left, d.DesktopCoordinates.top) == origin
                    })
                });
                if !wanted {
                    continue;
                }
                let Some(idx) = self.device_index(&adapter) else {
                    continue;
                };
                let AdapterDevice {
                    device, context, ..
                } = &self.devices[idx];
                if let Some(session) = OutputSession::open(device, context, &output) {
                    self.sessions.push(session);
                }
            }
        }
    }

    fn device_index(&mut self, adapter: &IDXGIAdapter1) -> Option<usize> {
        let luid: LUID = unsafe { adapter.GetDesc1() }.ok()?.AdapterLuid;
        let key = (luid.LowPart, luid.HighPart);
        if let Some(idx) = self.devices.iter().position(|d| d.luid == key) {
            return Some(idx);
        }
        let mut device = None;
        let mut context = None;
        unsafe {
            D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .ok()?;
        self.devices.push(AdapterDevice {
            luid: key,
            device: device?,
            context: context?,
        });
        Some(self.devices.len() - 1)
    }
}

/// The desktop is opaque, but the compositor leaves alpha undefined.
fn bgra_row_to_opaque_rgba(src: &[u8], dst: &mut [u8]) {
    let (dst, _) = dst.as_chunks_mut::<4>();
    let (src, _) = src.as_chunks::<4>();
    for (d, s) in dst.iter_mut().zip(src) {
        *d = [s[2], s[1], s[0], 255];
    }
}

#[cfg(test)]
mod tests {
    use super::bgra_row_to_opaque_rgba;

    #[test]
    fn swaps_channels_and_forces_opaque_alpha() {
        let src = [10, 20, 30, 0, 1, 2, 3, 77];
        let mut dst = [0u8; 8];
        bgra_row_to_opaque_rgba(&src, &mut dst);
        assert_eq!(dst, [30, 20, 10, 255, 3, 2, 1, 255]);
    }
}
