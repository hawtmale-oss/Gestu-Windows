//! Windows Graphics Capture with a shared, reset-resilient D3D11 device.
use std::{
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use windows::{
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::*,
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        Foundation::{E_INVALIDARG, HMODULE, HWND},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP},
            Direct3D11::*,
            Dxgi::IDXGIDevice,
            Gdi::HMONITOR,
        },
        System::{
            Com::{COINIT_MULTITHREADED, CoInitializeEx},
            WinRT::{
                Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
                Graphics::Capture::IGraphicsCaptureItemInterop,
            },
        },
    },
    core::{AgileReference, Error, HRESULT, Interface, Result, factory},
};

const DXGI_ERROR_DEVICE_REMOVED: HRESULT = HRESULT(0x887A_0005_u32 as i32);
const DXGI_ERROR_DEVICE_HUNG: HRESULT = HRESULT(0x887A_0006_u32 as i32);
const DXGI_ERROR_DEVICE_RESET: HRESULT = HRESULT(0x887A_0007_u32 as i32);
const DXGI_ERROR_DRIVER_INTERNAL_ERROR: HRESULT = HRESULT(0x887A_0020_u32 as i32);

/// A captured BGRA frame with its actual `ContentSize` (clamped to texture dimensions).
pub struct CapturedFrame {
    pub bgra: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

struct SharedDevice {
    device: ID3D11Device,
    context: Mutex<ID3D11DeviceContext>,
    winrt_device: AgileReference<IDirect3DDevice>,
    generation: u64,
}

static SHARED_DEVICE: Mutex<Option<Arc<SharedDevice>>> = Mutex::new(None);
static DEVICE_GEN: AtomicU64 = AtomicU64::new(1);
static MTA_ANCHOR: OnceLock<()> = OnceLock::new();

/// Keep the process-wide COM MTA initialized for the lifetime of the cached WinRT `IDirect3DDevice`.
fn ensure_mta_anchor() {
    MTA_ANCHOR.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
        let _ = std::thread::Builder::new()
            .name("gestu-wgc-mta".into())
            .spawn(move || {
                let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                let _ = tx.send(());
                loop {
                    std::thread::park();
                }
            });
        let _ = rx.recv_timeout(Duration::from_millis(250));
    });
}

fn is_device_lost(err: &Error) -> bool {
    matches!(
        err.code(),
        DXGI_ERROR_DEVICE_REMOVED
            | DXGI_ERROR_DEVICE_RESET
            | DXGI_ERROR_DEVICE_HUNG
            | DXGI_ERROR_DRIVER_INTERNAL_ERROR
    )
}

fn create_shared_device() -> Result<Arc<SharedDevice>> {
    ensure_mta_anchor();
    unsafe {
        let mut device = None;
        let mut context = None;
        let mut hr = D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        );
        if hr.is_err() {
            device = None;
            context = None;
            hr = D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            );
        }
        hr?;
        let device = device.ok_or_else(|| Error::from(DXGI_ERROR_DEVICE_REMOVED))?;
        let context = context.ok_or_else(|| Error::from(DXGI_ERROR_DEVICE_REMOVED))?;
        let dx: IDXGIDevice = device.cast()?;
        let winrt_raw: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dx)?.cast()?;
        let winrt_device = AgileReference::new(&winrt_raw)?;
        let generation = DEVICE_GEN.fetch_add(1, Ordering::Relaxed);
        Ok(Arc::new(SharedDevice {
            device,
            context: Mutex::new(context),
            winrt_device,
            generation,
        }))
    }
}

fn acquire_shared_device() -> Result<Arc<SharedDevice>> {
    let mut slot = SHARED_DEVICE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = slot.as_ref() {
        let healthy = unsafe { existing.device.GetDeviceRemovedReason() }.is_ok();
        if healthy {
            return Ok(existing.clone());
        }
        *slot = None;
    }
    let created = create_shared_device()?;
    *slot = Some(created.clone());
    Ok(created)
}

fn invalidate_shared_device(generation: u64) {
    let mut slot = SHARED_DEVICE.lock().unwrap_or_else(|e| e.into_inner());
    if slot.as_ref().is_some_and(|d| d.generation == generation) {
        *slot = None;
    }
}

/// RAII guard guaranteeing `Direct3D11CaptureFrame::Close()` on every return path.
struct FrameGuard(Direct3D11CaptureFrame);
impl Drop for FrameGuard {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}

/// RAII guard guaranteeing `ID3D11DeviceContext::Unmap` even on panic or early return.
struct UnmapGuard<'a> {
    ctx: &'a ID3D11DeviceContext,
    tex: &'a ID3D11Texture2D,
}
impl Drop for UnmapGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            self.ctx.Unmap(self.tex, 0);
        }
    }
}

pub struct Stream {
    shared: Arc<SharedDevice>,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    token: i64,
    signal: Arc<(Mutex<bool>, Condvar)>,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
}

impl Stream {
    pub fn start(monitor: HMONITOR) -> Result<Self> {
        Self::open_with_retry(monitor, None)
    }

    pub fn window(hwnd: HWND) -> Result<Self> {
        Self::open_with_retry(HMONITOR::default(), Some(hwnd))
    }

    fn open_with_retry(monitor: HMONITOR, window: Option<HWND>) -> Result<Self> {
        let shared = acquire_shared_device()?;
        match Self::open_on(shared.clone(), monitor, window) {
            Ok(stream) => Ok(stream),
            Err(err) => {
                let removed = is_device_lost(&err)
                    || unsafe { shared.device.GetDeviceRemovedReason() }.is_err();
                if removed {
                    invalidate_shared_device(shared.generation);
                    let fresh = acquire_shared_device()?;
                    Self::open_on(fresh, monitor, window)
                } else {
                    Err(err)
                }
            }
        }
    }

    fn open_on(shared: Arc<SharedDevice>, monitor: HMONITOR, window: Option<HWND>) -> Result<Self> {
        unsafe {
            let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let item: GraphicsCaptureItem = match window {
                Some(hwnd) => interop.CreateForWindow(hwnd)?,
                None => interop.CreateForMonitor(monitor)?,
            };
            let size = item.Size()?;
            if size.Width <= 0 || size.Height <= 0 {
                return Err(Error::from(E_INVALIDARG));
            }
            let winrt_device = shared.winrt_device.resolve()?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                size,
            )?;
            let signal = Arc::new((Mutex::new(false), Condvar::new()));
            let signal_cb = signal.clone();
            let token = pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
                let (lock, cvar) = &*signal_cb;
                if let Ok(mut ready) = lock.lock() {
                    *ready = true;
                }
                cvar.notify_one();
                Ok(())
            }))?;
            let session = match pool.CreateCaptureSession(&item) {
                Ok(s) => s,
                Err(e) => {
                    let _ = pool.RemoveFrameArrived(token);
                    let _ = pool.Close();
                    return Err(e);
                }
            };
            // Best-effort borderless capture (supported on Windows 10 2104+ / Windows 11).
            let _ = session.SetIsBorderRequired(false);
            if let Err(e) = session.StartCapture() {
                let _ = pool.RemoveFrameArrived(token);
                let _ = session.Close();
                let _ = pool.Close();
                return Err(e);
            }
            Ok(Self {
                shared,
                pool,
                session,
                token,
                signal,
                staging: None,
            })
        }
    }

    /// Non-blocking fetch of the next frame, always closing the frame on every exit path.
    pub fn next(&mut self) -> Result<Option<CapturedFrame>> {
        let Ok(frame) = self.pool.TryGetNextFrame() else {
            return Ok(None);
        };
        let frame = FrameGuard(frame);
        let res = self.read_frame(&frame.0);
        if let Err(ref err) = res {
            if is_device_lost(err)
                || unsafe { self.shared.device.GetDeviceRemovedReason() }.is_err()
            {
                invalidate_shared_device(self.shared.generation);
            }
        }
        res
    }

    /// Wait up to `timeout` using the `FrameArrived` event, returning the newest available frame.
    pub fn wait_next(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>> {
        if let Some(frame) = self.drain_latest()? {
            return Ok(Some(frame));
        }
        if timeout.is_zero() {
            return Ok(None);
        }
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return self.drain_latest();
            }
            let (lock, cvar) = &*self.signal;
            let mut ready = lock.lock().unwrap_or_else(|e| e.into_inner());
            if !*ready {
                let (guard, wait_res) = cvar
                    .wait_timeout(ready, remaining)
                    .unwrap_or_else(|e| e.into_inner());
                ready = guard;
                if wait_res.timed_out() && !*ready {
                    drop(ready);
                    return self.drain_latest();
                }
            }
            *ready = false;
            drop(ready);
            if let Some(frame) = self.drain_latest()? {
                return Ok(Some(frame));
            }
        }
    }

    fn drain_latest(&mut self) -> Result<Option<CapturedFrame>> {
        let mut latest = None;
        while let Some(frame) = self.next()? {
            latest = Some(frame);
        }
        Ok(latest)
    }

    fn read_frame(&mut self, frame: &Direct3D11CaptureFrame) -> Result<Option<CapturedFrame>> {
        unsafe {
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            let src: ID3D11Texture2D = access.GetInterface()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            src.GetDesc(&mut desc);
            let content = frame.ContentSize()?;
            let cw = (content.Width.max(0) as u32).min(desc.Width);
            let ch = (content.Height.max(0) as u32).min(desc.Height);
            if cw == 0 || ch == 0 {
                return Ok(None);
            }
            let needs_staging = !matches!(
                self.staging,
                Some((_, sw, sh)) if sw == desc.Width && sh == desc.Height
            );
            if needs_staging {
                let mut staging_desc = desc;
                staging_desc.Usage = D3D11_USAGE_STAGING;
                staging_desc.BindFlags = 0;
                staging_desc.MiscFlags = 0;
                staging_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                let mut tex = None;
                self.shared
                    .device
                    .CreateTexture2D(&staging_desc, None, Some(&mut tex))?;
                let tex = tex.ok_or_else(|| Error::from(DXGI_ERROR_DEVICE_REMOVED))?;
                self.staging = Some((tex, desc.Width, desc.Height));
            }
            let (dst, _, _) = self.staging.as_ref().unwrap();
            let stride = cw as usize * 4;
            let mut raw = Vec::with_capacity(stride * ch as usize);
            {
                let ctx = self
                    .shared
                    .context
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                ctx.CopyResource(dst, &src);
                let mut map = D3D11_MAPPED_SUBRESOURCE::default();
                ctx.Map(dst, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
                let _unmap = UnmapGuard {
                    ctx: &ctx,
                    tex: dst,
                };
                let pitch = map.RowPitch as usize;
                if pitch < stride || map.pData.is_null() {
                    return Ok(None);
                }
                for y in 0..ch as usize {
                    let row = map.pData.cast::<u8>().add(y * pitch);
                    raw.extend_from_slice(std::slice::from_raw_parts(row, stride));
                }
            }
            // If the captured window grew beyond the current pool size, recreate the pool for subsequent frames.
            if content.Width > desc.Width as i32 || content.Height > desc.Height as i32 {
                if let Ok(winrt_device) = self.shared.winrt_device.resolve() {
                    let _ = self.pool.Recreate(
                        &winrt_device,
                        DirectXPixelFormat::B8G8R8A8UIntNormalized,
                        2,
                        content,
                    );
                }
            }
            Ok(Some(CapturedFrame {
                bgra: raw,
                width: cw,
                height: ch,
            }))
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_dxgi_device_loss_errors() {
        assert!(is_device_lost(&Error::from(DXGI_ERROR_DEVICE_REMOVED)));
        assert!(is_device_lost(&Error::from(DXGI_ERROR_DEVICE_RESET)));
        assert!(is_device_lost(&Error::from(DXGI_ERROR_DEVICE_HUNG)));
        assert!(is_device_lost(&Error::from(
            DXGI_ERROR_DRIVER_INTERNAL_ERROR
        )));
        assert!(!is_device_lost(&Error::from(E_INVALIDARG)));
    }
}
