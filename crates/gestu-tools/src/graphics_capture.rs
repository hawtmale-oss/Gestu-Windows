//! Windows Graphics Capture with a shared, reset-resilient D3D11 device
//! and a pull-on-demand persistent LRU `STREAM_POOL` with reusable staging buffers.
use std::{
    collections::VecDeque,
    ops::{Deref, DerefMut},
    sync::{
        Arc, Condvar, LazyLock, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use windows::{
    Foundation::{TimeSpan, TypedEventHandler},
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
        UI::WindowsAndMessaging::{IsIconic, IsWindow},
    },
    core::{AgileReference, Error, HRESULT, Interface, Result, factory},
};

const DXGI_ERROR_DEVICE_REMOVED: HRESULT = HRESULT(0x887A_0005_u32 as i32);
const DXGI_ERROR_DEVICE_HUNG: HRESULT = HRESULT(0x887A_0006_u32 as i32);
const DXGI_ERROR_DEVICE_RESET: HRESULT = HRESULT(0x887A_0007_u32 as i32);
const DXGI_ERROR_DRIVER_INTERNAL_ERROR: HRESULT = HRESULT(0x887A_0020_u32 as i32);

const STREAM_POOL_CAPACITY: usize = 4;
const STREAM_POOL_IDLE_TTL: Duration = Duration::from_secs(15);
/// Best-effort 16ms (~60fps) minimum update interval in 100ns WinRT `TimeSpan` ticks (Win11 24H2+).
const MIN_UPDATE_INTERVAL_100NS: i64 = 160_000;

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
static MONOTONIC_EPOCH: OnceLock<Instant> = OnceLock::new();
static LAST_INVALIDATED_MS: AtomicU64 = AtomicU64::new(0);

#[inline]
pub fn monotonic_ms() -> u64 {
    MONOTONIC_EPOCH
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis() as u64
}

pub fn last_invalidated_ms() -> u64 {
    LAST_INVALIDATED_MS.load(Ordering::Acquire)
}

/// Mark buffered frames as potentially stale after an input or window mutation
/// without tearing down warm WGC sessions in `STREAM_POOL`.
pub fn invalidate_pool() {
    LAST_INVALIDATED_MS.store(monotonic_ms().max(1), Ordering::Release);
}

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

#[derive(Debug, Clone, Copy, Default)]
struct SignalState {
    ready: bool,
    arrived_ms: u64,
    arrived_seq: u64,
}

/// Freshness boundary recorded when flushing pre-existing queued frames from a pooled WGC stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FreshnessCutoff {
    /// Minimum monotonic arrival timestamp (ms) required for post-flush `FrameArrived` signals.
    pub min_arrived_ms: u64,
    /// `FrameArrived` sequence number at flush time; fresh signals must strictly exceed this.
    pub min_arrived_seq: u64,
    /// Highest `Direct3D11CaptureFrame::SystemRelativeTime` (100ns ticks) observed before or
    /// during flush; any newly popped frame must be strictly newer when timestamps are available.
    pub min_frame_rel_time_100ns: Option<i64>,
}

impl FreshnessCutoff {
    /// Returns `true` iff a `FrameArrived` signal arrived strictly after this flush cutoff.
    pub(crate) fn signal_is_fresh(&self, arrived_seq: u64, arrived_ms: u64) -> bool {
        arrived_seq > self.min_arrived_seq && arrived_ms >= self.min_arrived_ms
    }

    /// Returns `true` iff a popped WGC frame's `SystemRelativeTime` (100ns ticks) is strictly
    /// newer than the newest frame seen or discarded up to this cutoff.
    pub(crate) fn frame_is_fresh(&self, frame_rel_time_100ns: Option<i64>) -> bool {
        match (self.min_frame_rel_time_100ns, frame_rel_time_100ns) {
            (Some(flushed_ts), Some(candidate_ts)) => candidate_ts > flushed_ts,
            _ => true,
        }
    }
}

pub struct Stream {
    shared: Arc<SharedDevice>,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    token: i64,
    signal: Arc<(Mutex<SignalState>, Condvar)>,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    scratch: Vec<u8>,
    last_seen_rel_time_100ns: Option<i64>,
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
            let signal = Arc::new((Mutex::new(SignalState::default()), Condvar::new()));
            let signal_cb = signal.clone();
            let token = pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
                let (lock, cvar) = &*signal_cb;
                if let Ok(mut state) = lock.lock() {
                    state.ready = true;
                    state.arrived_seq = state.arrived_seq.wrapping_add(1);
                    state.arrived_ms = monotonic_ms().max(1);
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
            // Best-effort update cadence cap (supported on Windows 11 24H2+; safely ignored earlier).
            let _ = session.SetMinUpdateInterval(TimeSpan {
                Duration: MIN_UPDATE_INTERVAL_100NS,
            });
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
                scratch: Vec::new(),
                last_seen_rel_time_100ns: None,
            })
        }
    }

    pub fn is_healthy(&self) -> bool {
        unsafe { self.shared.device.GetDeviceRemovedReason() }.is_ok()
    }

    fn record_frame_rel_time(&mut self, frame: &Direct3D11CaptureFrame) -> Option<i64> {
        let ts = frame.SystemRelativeTime().ok().map(|t| t.Duration);
        if let Some(val) = ts {
            self.last_seen_rel_time_100ns = Some(match self.last_seen_rel_time_100ns {
                Some(prev) => prev.max(val),
                None => val,
            });
        }
        ts
    }

    /// Drain and immediately close every pre-existing queued frame in `frame_pool` with zero GPU
    /// readback, returning the number of discarded frames and the post-flush freshness cutoff.
    pub(crate) fn flush_queued_frames_with_cutoff(&mut self) -> (usize, FreshnessCutoff) {
        let (min_arrived_seq, min_arrived_ms) = {
            let (lock, _) = &*self.signal;
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            state.ready = false;
            let now_ms = monotonic_ms().max(last_invalidated_ms()).max(1);
            (state.arrived_seq, now_ms)
        };

        let mut flushed = 0usize;
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            let guard = FrameGuard(frame);
            let _ = self.record_frame_rel_time(&guard.0);
            flushed += 1;
            // `guard` drops immediately here, closing the stale frame with zero GPU copy.
        }

        let cutoff = FreshnessCutoff {
            min_arrived_ms,
            min_arrived_seq,
            min_frame_rel_time_100ns: self.last_seen_rel_time_100ns,
        };
        (flushed, cutoff)
    }

    /// Drain and immediately close every pre-existing queued frame in the WinRT frame pool
    /// with zero GPU readback.
    pub fn flush_queued_frames(&mut self) -> usize {
        self.flush_queued_frames_with_cutoff().0
    }

    /// Drain all queued frames, closing older ones with zero GPU copy, and return only the newest.
    fn drain_latest_guard(&mut self) -> Option<FrameGuard> {
        let mut latest: Option<FrameGuard> = None;
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            // Assigning replaces and immediately closes the previous `FrameGuard`.
            latest = Some(FrameGuard(frame));
        }
        latest
    }

    /// Drain queued frames and return only the newest frame strictly newer than `cutoff`,
    /// immediately closing any stale or superseded frames with zero GPU copy.
    fn drain_latest_fresh_guard(&mut self, cutoff: FreshnessCutoff) -> Option<FrameGuard> {
        let mut latest: Option<FrameGuard> = None;
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            let guard = FrameGuard(frame);
            let rel_time = guard.0.SystemRelativeTime().ok().map(|t| t.Duration);
            if cutoff.frame_is_fresh(rel_time) {
                latest = Some(guard);
            }
        }
        latest
    }

    /// Non-blocking fetch of the next single frame, closing it on every exit path.
    #[allow(dead_code)]
    pub fn next(&mut self) -> Result<Option<CapturedFrame>> {
        let Ok(frame) = self.pool.TryGetNextFrame() else {
            return Ok(None);
        };
        let frame = FrameGuard(frame);
        let _ = self.record_frame_rel_time(&frame.0);
        match self.read_frame_into_scratch(&frame.0)? {
            Some((width, height)) => Ok(Some(CapturedFrame {
                bgra: self.scratch.clone(),
                width,
                height,
            })),
            None => Ok(None),
        }
    }

    /// Non-blocking drain to the newest queued frame, performing at most one GPU readback
    /// into the reusable scratch buffer.
    pub fn drain_latest(&mut self) -> Result<Option<CapturedFrame>> {
        let Some(guard) = self.drain_latest_guard() else {
            return Ok(None);
        };
        let _ = self.record_frame_rel_time(&guard.0);
        match self.read_frame_into_scratch(&guard.0)? {
            Some((width, height)) => Ok(Some(CapturedFrame {
                bgra: self.scratch.clone(),
                width,
                height,
            })),
            None => Ok(None),
        }
    }

    fn drain_latest_fresh(&mut self, cutoff: FreshnessCutoff) -> Result<Option<CapturedFrame>> {
        let Some(guard) = self.drain_latest_fresh_guard(cutoff) else {
            return Ok(None);
        };
        let _ = self.record_frame_rel_time(&guard.0);
        match self.read_frame_into_scratch(&guard.0)? {
            Some((width, height)) => Ok(Some(CapturedFrame {
                bgra: self.scratch.clone(),
                width,
                height,
            })),
            None => Ok(None),
        }
    }

    /// Flush all pre-existing queued frames in the WinRT frame pool with zero GPU readback,
    /// then wait up to `timeout` for DWM to deliver a genuinely new post-flush frame.
    /// Returns `Ok(None)` if no new frame arrives within `timeout` (never returning stale queued frames).
    pub fn wait_fresh_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>> {
        let (_, cutoff) = self.flush_queued_frames_with_cutoff();
        if timeout.is_zero() {
            return Ok(None);
        }
        let deadline = Instant::now() + timeout;
        loop {
            let (lock, cvar) = &*self.signal;
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut fresh_signal =
                state.ready && cutoff.signal_is_fresh(state.arrived_seq, state.arrived_ms);
            if !fresh_signal {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    drop(state);
                    return self.drain_latest_fresh(cutoff);
                }
                let (guard, wait_res) = cvar
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(|e| e.into_inner());
                state = guard;
                fresh_signal =
                    state.ready && cutoff.signal_is_fresh(state.arrived_seq, state.arrived_ms);
                if wait_res.timed_out() && !fresh_signal {
                    drop(state);
                    return self.drain_latest_fresh(cutoff);
                }
            }
            state.ready = false;
            drop(state);
            if let Some(frame) = self.drain_latest_fresh(cutoff)? {
                return Ok(Some(frame));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
        }
    }

    /// Wait up to `timeout` using `FrameArrived`, returning only the newest frame (with zero
    /// wasted GPU copies on stale queued frames).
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
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            if !state.ready {
                let (guard, wait_res) = cvar
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(|e| e.into_inner());
                state = guard;
                if wait_res.timed_out() && !state.ready {
                    drop(state);
                    return self.drain_latest();
                }
            }
            state.ready = false;
            drop(state);
            if let Some(frame) = self.drain_latest()? {
                return Ok(Some(frame));
            }
        }
    }

    fn read_frame_into_scratch(
        &mut self,
        frame: &Direct3D11CaptureFrame,
    ) -> Result<Option<(u32, u32)>> {
        let res = self.read_frame_inner(frame);
        if let Err(ref err) = res {
            if is_device_lost(err)
                || unsafe { self.shared.device.GetDeviceRemovedReason() }.is_err()
            {
                invalidate_shared_device(self.shared.generation);
            }
        }
        res
    }

    fn read_frame_inner(&mut self, frame: &Direct3D11CaptureFrame) -> Result<Option<(u32, u32)>> {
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
            let total = stride * ch as usize;
            self.scratch.clear();
            if self.scratch.capacity() < total {
                self.scratch.reserve(total - self.scratch.len());
            }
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
                if pitch == stride {
                    self.scratch
                        .extend_from_slice(std::slice::from_raw_parts(map.pData.cast::<u8>(), total));
                } else {
                    for y in 0..ch as usize {
                        let row = map.pData.cast::<u8>().add(y * pitch);
                        self.scratch
                            .extend_from_slice(std::slice::from_raw_parts(row, stride));
                    }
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
            Ok(Some((cw, ch)))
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StreamKey {
    Window(usize),
    Monitor(usize),
}

struct PoolEntry<K, V> {
    key: K,
    value: V,
    last_used: Instant,
}

/// Bounded LRU pool with idle TTL eviction. Evicted values are returned to the caller so
/// they can be dropped strictly outside any mutex lock.
struct LruPool<K, V> {
    entries: VecDeque<PoolEntry<K, V>>,
    capacity: usize,
    ttl: Duration,
}

impl<K: Eq, V> LruPool<K, V> {
    fn new(capacity: usize, ttl: Duration) -> Self {
        Self {
            entries: VecDeque::with_capacity(capacity),
            capacity,
            ttl,
        }
    }

    fn drain_expired(&mut self, now: Instant, mut extra_invalid: impl FnMut(&K, &V) -> bool) -> Vec<V> {
        let mut evicted = Vec::new();
        let mut kept = VecDeque::with_capacity(self.entries.len());
        while let Some(entry) = self.entries.pop_front() {
            if now.saturating_duration_since(entry.last_used) >= self.ttl
                || extra_invalid(&entry.key, &entry.value)
            {
                evicted.push(entry.value);
            } else {
                kept.push_back(entry);
            }
        }
        self.entries = kept;
        evicted
    }

    fn checkout(&mut self, key: &K, now: Instant) -> (Option<V>, Vec<V>) {
        let evicted = self.drain_expired(now, |_, _| false);
        let pos = self.entries.iter().position(|e| &e.key == key);
        let hit = pos.and_then(|i| self.entries.remove(i)).map(|e| e.value);
        (hit, evicted)
    }

    fn checkin(&mut self, key: K, value: V, now: Instant) -> Vec<V> {
        let mut evicted = self.drain_expired(now, |_, _| false);
        if let Some(pos) = self.entries.iter().position(|e| e.key == key) {
            if let Some(old) = self.entries.remove(pos) {
                evicted.push(old.value);
            }
        }
        while self.entries.len() >= self.capacity {
            if let Some(oldest) = self.entries.pop_front() {
                evicted.push(oldest.value);
            }
        }
        self.entries.push_back(PoolEntry {
            key,
            value,
            last_used: now,
        });
        evicted
    }

    fn next_expiry(&self, now: Instant) -> Option<Duration> {
        self.entries
            .iter()
            .map(|e| {
                let elapsed = now.saturating_duration_since(e.last_used);
                self.ttl.saturating_sub(elapsed)
            })
            .min()
    }

    fn clear(&mut self) -> Vec<V> {
        self.entries.drain(..).map(|e| e.value).collect()
    }
}

static STREAM_POOL: LazyLock<(Mutex<LruPool<StreamKey, Stream>>, Condvar)> = LazyLock::new(|| {
    (
        Mutex::new(LruPool::new(STREAM_POOL_CAPACITY, STREAM_POOL_IDLE_TTL)),
        Condvar::new(),
    )
});
static REAPER_STARTED: OnceLock<()> = OnceLock::new();

fn is_pooled_stream_invalid(key: &StreamKey, stream: &Stream) -> bool {
    if !stream.is_healthy() {
        return true;
    }
    match *key {
        StreamKey::Window(raw) => unsafe {
            let hwnd = HWND(raw as *mut _);
            !IsWindow(Some(hwnd)).as_bool() || IsIconic(hwnd).as_bool()
        },
        StreamKey::Monitor(_) => false,
    }
}

fn ensure_reaper() {
    REAPER_STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new()
            .name("gestu-wgc-reaper".into())
            .spawn(|| {
                let (lock, cvar) = &*STREAM_POOL;
                loop {
                    let evicted = {
                        let mut pool = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            let now = Instant::now();
                            let stale = pool.drain_expired(now, is_pooled_stream_invalid);
                            if !stale.is_empty() {
                                break stale;
                            }
                            match pool.next_expiry(now) {
                                None => {
                                    pool = cvar.wait(pool).unwrap_or_else(|e| e.into_inner());
                                }
                                Some(wait) => {
                                    let (guard, _) = cvar
                                        .wait_timeout(pool, wait.max(Duration::from_millis(50)))
                                        .unwrap_or_else(|e| e.into_inner());
                                    pool = guard;
                                }
                            }
                        }
                    };
                    // Drop expired WGC streams outside the mutex lock.
                    drop(evicted);
                }
            });
    });
}

/// Immediately evict and close every stream held in `STREAM_POOL` (e.g. on display/DPI change).
pub fn clear_pool() {
    let (lock, _) = &*STREAM_POOL;
    let drained = {
        let mut pool = lock.lock().unwrap_or_else(|e| e.into_inner());
        pool.clear()
    };
    drop(drained);
}

/// RAII lease for a `Stream` checked out of `STREAM_POOL`.
/// Healthy, non-poisoned streams are automatically returned to the pool on drop.
pub struct PooledStream {
    key: StreamKey,
    stream: Option<Stream>,
    warm: bool,
    poisoned: bool,
}

impl PooledStream {
    pub fn is_warm(&self) -> bool {
        self.warm
    }

    pub fn poison(&mut self) {
        self.poisoned = true;
    }
}

impl Deref for PooledStream {
    type Target = Stream;
    fn deref(&self) -> &Self::Target {
        self.stream.as_ref().expect("PooledStream active")
    }
}

impl DerefMut for PooledStream {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.stream.as_mut().expect("PooledStream active")
    }
}

impl Drop for PooledStream {
    fn drop(&mut self) {
        let Some(stream) = self.stream.take() else {
            return;
        };
        if self.poisoned || is_pooled_stream_invalid(&self.key, &stream) {
            drop(stream);
            return;
        }
        ensure_reaper();
        let (lock, cvar) = &*STREAM_POOL;
        let evicted = {
            let mut pool = lock.lock().unwrap_or_else(|e| e.into_inner());
            let out = pool.checkin(self.key, stream, Instant::now());
            cvar.notify_one();
            out
        };
        drop(evicted);
    }
}

fn try_checkout_warm(key: StreamKey) -> Option<PooledStream> {
    let (lock, _) = &*STREAM_POOL;
    let (hit, evicted) = {
        let mut pool = lock.lock().unwrap_or_else(|e| e.into_inner());
        pool.checkout(&key, Instant::now())
    };
    drop(evicted);
    let stream = hit?;
    if is_pooled_stream_invalid(&key, &stream) {
        drop(stream);
        return None;
    }
    Some(PooledStream {
        key,
        stream: Some(stream),
        warm: true,
        poisoned: false,
    })
}

/// Check out an active warm WGC window stream from `STREAM_POOL`, or open a fresh one on miss.
pub fn checkout_window(hwnd: HWND) -> Result<PooledStream> {
    let key = StreamKey::Window(hwnd.0 as usize);
    if let Some(warm) = try_checkout_warm(key) {
        return Ok(warm);
    }
    let stream = Stream::window(hwnd)?;
    Ok(PooledStream {
        key,
        stream: Some(stream),
        warm: false,
        poisoned: false,
    })
}

/// Check out an active warm WGC monitor stream from `STREAM_POOL`, or open a fresh one on miss.
pub fn checkout_monitor(monitor: HMONITOR) -> Result<PooledStream> {
    let key = StreamKey::Monitor(monitor.0 as usize);
    if let Some(warm) = try_checkout_warm(key) {
        return Ok(warm);
    }
    let stream = Stream::start(monitor)?;
    Ok(PooledStream {
        key,
        stream: Some(stream),
        warm: false,
        poisoned: false,
    })
}

/// Return a warm WGC monitor stream only if one is already live in `STREAM_POOL`.
pub fn try_checkout_warm_monitor(monitor: HMONITOR) -> Option<PooledStream> {
    try_checkout_warm(StreamKey::Monitor(monitor.0 as usize))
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

    #[test]
    fn lru_pool_evicts_oldest_and_expired_entries() {
        let t0 = Instant::now();
        let mut pool = LruPool::<u32, &'static str>::new(2, Duration::from_secs(15));
        assert!(pool.checkin(1, "a", t0).is_empty());
        assert!(pool.checkin(2, "b", t0 + Duration::from_secs(1)).is_empty());

        // Touch key 1 so key 2 becomes LRU.
        let (hit, evicted) = pool.checkout(&1, t0 + Duration::from_secs(2));
        assert_eq!(hit, Some("a"));
        assert!(evicted.is_empty());
        assert!(pool.checkin(1, "a", t0 + Duration::from_secs(2)).is_empty());

        // Inserting key 3 evicts LRU key 2 ("b"), keeping keys 1 and 3.
        let evicted = pool.checkin(3, "c", t0 + Duration::from_secs(3));
        assert_eq!(evicted, vec!["b"]);

        // After 15s from key 1's last use (t0 + 17s), key 1 expires while key 3 (t0 + 3s) stays live.
        let (miss, expired) = pool.checkout(&1, t0 + Duration::from_secs(17));
        assert_eq!(miss, None);
        assert_eq!(expired, vec!["a"]);
        let (still_live, expired2) = pool.checkout(&3, t0 + Duration::from_secs(17));
        assert_eq!(still_live, Some("c"));
        assert!(expired2.is_empty());
    }

    #[test]
    fn freshness_cutoff_rejects_pre_flush_signals_and_stale_frame_timestamps() {
        let cutoff = FreshnessCutoff {
            min_arrived_ms: 2_000,
            min_arrived_seq: 14,
            min_frame_rel_time_100ns: Some(18_500_000),
        };

        // Pre-flush / same-sequence signal must be rejected even if timestamp is recent.
        assert!(!cutoff.signal_is_fresh(14, 2_010));
        assert!(!cutoff.signal_is_fresh(10, 2_500));
        // Higher sequence but pre-cutoff monotonic timestamp (e.g. delayed pre-invalidation event).
        assert!(!cutoff.signal_is_fresh(15, 1_999));
        // Strictly newer sequence at or after cutoff timestamp is accepted.
        assert!(cutoff.signal_is_fresh(15, 2_000));
        assert!(cutoff.signal_is_fresh(16, 2_016));

        // Frame timestamps equal to or older than the flushed stale frame are rejected.
        assert!(!cutoff.frame_is_fresh(Some(18_000_000)));
        assert!(!cutoff.frame_is_fresh(Some(18_500_000)));
        // Strictly newer post-flush DWM frame timestamp is accepted.
        assert!(cutoff.frame_is_fresh(Some(18_660_000)));
        // Missing frame timestamp falls back to accepting (pool already flushed).
        assert!(cutoff.frame_is_fresh(None));

        // When the pool was empty before flush (`min_frame_rel_time_100ns == None`), any newly
        // arriving frame timestamp is fresh.
        let empty_pool_cutoff = FreshnessCutoff {
            min_arrived_ms: 500,
            min_arrived_seq: 3,
            min_frame_rel_time_100ns: None,
        };
        assert!(empty_pool_cutoff.frame_is_fresh(Some(1)));
        assert!(!empty_pool_cutoff.signal_is_fresh(3, 500));
        assert!(empty_pool_cutoff.signal_is_fresh(4, 500));
    }

    #[test]
    fn freshness_cutoff_preserves_monotonic_watermark_across_consecutive_flushes() {
        // Simulates flush_pre_settle() discarding a 2-second-old frame (ts = 10_000_000),
        // followed immediately by wait_fresh_frame() flushing an already-empty pool.
        // Keeping `last_seen_rel_time_100ns` ensures the second cutoff still rejects <= 10_000_000.
        let mut last_seen_rel_time_100ns: Option<i64> = Some(5_000_000);
        for flushed_ts in [8_000_000i64, 10_000_000i64] {
            last_seen_rel_time_100ns = Some(
                last_seen_rel_time_100ns
                    .map_or(flushed_ts, |prev| prev.max(flushed_ts)),
            );
        }
        let second_flush_cutoff = FreshnessCutoff {
            min_arrived_ms: 2_500,
            min_arrived_seq: 9,
            min_frame_rel_time_100ns: last_seen_rel_time_100ns,
        };
        assert!(!second_flush_cutoff.frame_is_fresh(Some(8_000_000)));
        assert!(!second_flush_cutoff.frame_is_fresh(Some(10_000_000)));
        assert!(second_flush_cutoff.frame_is_fresh(Some(10_160_000)));
    }
}
