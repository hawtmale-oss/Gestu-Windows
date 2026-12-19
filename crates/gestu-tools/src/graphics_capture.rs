//! Dedicated capture thread. The Direct3D immediate context and staging texture stay here.
use windows::{
    Graphics::{
        Capture::*,
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE, Direct3D11::*, Dxgi::IDXGIDevice, Gdi::HMONITOR,
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
        },
    },
    core::{Interface, Result, factory},
};

pub struct Stream {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    staging: Option<ID3D11Texture2D>,
    width: u32,
    height: u32,
}
impl Stream {
    pub fn start(monitor: HMONITOR, width: u32, height: u32) -> Result<Self> {
        Self::open(monitor, None, width, height)
    }
    pub fn window(hwnd: windows::Win32::Foundation::HWND, width: u32, height: u32) -> Result<Self> {
        Self::open(HMONITOR::default(), Some(hwnd), width, height)
    }
    fn open(
        monitor: HMONITOR,
        window: Option<windows::Win32::Foundation::HWND>,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        unsafe {
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device = device.unwrap();
            let context = context.unwrap();
            let dx: IDXGIDevice = device.cast()?;
            let d: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dx)?.cast()?;
            let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let item: GraphicsCaptureItem = match window {
                Some(hwnd) => interop.CreateForWindow(hwnd)?,
                None => interop.CreateForMonitor(monitor)?,
            };
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &d,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                item.Size()?,
            )?;
            let session = pool.CreateCaptureSession(&item)?;
            session.StartCapture()?;
            Ok(Self {
                pool,
                session,
                device,
                context,
                staging: None,
                width,
                height,
            })
        }
    }
    pub fn next(&mut self) -> Result<Option<Vec<u8>>> {
        let Ok(frame) = self.pool.TryGetNextFrame() else {
            return Ok(None);
        };
        unsafe {
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            let src: ID3D11Texture2D = access.GetInterface()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            src.GetDesc(&mut desc);
            let size = frame.ContentSize()?;
            if (desc.Width, desc.Height) != (self.width, self.height)
                || (size.Width, size.Height) != (self.width as i32, self.height as i32)
            {
                return Ok(None);
            }
            if self.staging.is_none() {
                desc.Usage = D3D11_USAGE_STAGING;
                desc.BindFlags = 0;
                desc.MiscFlags = 0;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                self.device
                    .CreateTexture2D(&desc, None, Some(&mut self.staging))?;
            }
            let dst = self.staging.as_ref().unwrap();
            self.context.CopyResource(dst, &src);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(dst, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            let stride = self.width as usize * 4;
            let mut raw = Vec::with_capacity(stride * self.height as usize);
            for y in 0..self.height as usize {
                let row = map.pData.cast::<u8>().add(y * map.RowPitch as usize);
                raw.extend_from_slice(std::slice::from_raw_parts(row, stride));
            }
            self.context.Unmap(dst, 0);
            frame.Close()?;
            Ok(Some(raw))
        }
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
