//! Screen and window capture with Windows Graphics Capture.

use crate::clock::SECOND;
use crate::gpu::Gpu;
use crate::system::monitor_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::IsWindow;
use windows::core::{AgileReference, Interface, Result, factory};

/// What to capture. Holds raw handle values so it can move between threads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Monitor(isize),
    Window(isize),
}

const BUFFERS: i32 = 3;

/// A captured picture. Gives its buffer back to Windows when dropped.
pub struct Frame {
    frame: Direct3D11CaptureFrame,
    /// Size of the content; the texture can be larger after a window shrinks.
    pub size: (u32, u32),
}

impl Frame {
    pub fn texture(&self) -> Result<ID3D11Texture2D> {
        let access: IDirect3DDxgiInterfaceAccess = self.frame.Surface()?.cast()?;
        // SAFETY: the surface of a capture frame is always a D3D11 texture.
        unsafe { access.GetInterface() }
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        let _ = self.frame.Close();
    }
}

#[derive(Default)]
struct Shared {
    latest: Mutex<Option<Frame>>,
    closed: AtomicBool,
}

pub struct Capture {
    target: Target,
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    frame_token: i64,
    closed_token: i64,
    shared: Arc<Shared>,
    size: (u32, u32),
}

impl Capture {
    pub fn start(gpu: &Gpu, target: Target, cursor: bool, fps: u32) -> Result<Self> {
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        // SAFETY: a stale handle makes these calls fail, it is never dereferenced here.
        let item: GraphicsCaptureItem = unsafe {
            match target {
                Target::Monitor(h) => interop.CreateForMonitor(HMONITOR(h as _))?,
                Target::Window(h) => interop.CreateForWindow(HWND(h as _))?,
            }
        };
        let size = item.Size()?;
        let format = DirectXPixelFormat::B8G8R8A8UIntNormalized;
        let pool =
            Direct3D11CaptureFramePool::CreateFreeThreaded(&gpu.winrt, format, BUFFERS, size)?;
        let shared = Arc::new(Shared::default());

        let frame_token = pool.FrameArrived(&TypedEventHandler::new({
            let shared = shared.clone();
            let device = AgileReference::new(&gpu.winrt)?;
            let pool_size = Mutex::new(size);
            move |pool: windows::core::Ref<Direct3D11CaptureFramePool>, _| {
                let Some(pool) = pool.as_ref() else { return Ok(()) };
                let frame = pool.TryGetNextFrame()?;
                let content = frame.ContentSize()?;
                let frame = Frame {
                    frame,
                    size: (content.Width.max(0) as u32, content.Height.max(0) as u32),
                };
                let mut known = pool_size.lock().unwrap_or_else(PoisonError::into_inner);
                if content != *known && content.Width > 0 && content.Height > 0 {
                    // The window was resized: the next frame comes in the new size.
                    drop(frame);
                    pool.Recreate(&device.resolve()?, format, BUFFERS, content)?;
                    *known = content;
                    return Ok(());
                }
                let old =
                    shared.latest.lock().unwrap_or_else(PoisonError::into_inner).replace(frame);
                drop(old);
                Ok(())
            }
        }))?;
        let closed_token = item.Closed(&TypedEventHandler::new({
            let shared = shared.clone();
            move |_, _| {
                shared.closed.store(true, Ordering::Relaxed);
                Ok(())
            }
        }))?;

        let session = pool.CreateCaptureSession(&item)?;
        session.SetIsCursorCaptureEnabled(cursor)?;
        // Both are newer than Windows Graphics Capture itself; older systems show a
        // yellow border or deliver more frames than needed, which is acceptable.
        let _ = session.SetIsBorderRequired(false);
        let _ = session
            .SetMinUpdateInterval(TimeSpan { duration: SECOND / (i64::from(fps.max(1)) * 2) });
        session.StartCapture()?;

        let size = (size.Width.max(1) as u32, size.Height.max(1) as u32);
        Ok(Self { target, item, pool, session, frame_token, closed_token, shared, size })
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// The newest picture, if one arrived since the last call.
    pub fn take(&self) -> Option<Frame> {
        self.shared.latest.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// The window was closed or the monitor was unplugged.
    ///
    /// The `Closed` event alone is not enough: it is only delivered when the
    /// creating thread runs a message loop, which the recorder does not.
    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::Relaxed)
            || match self.target {
                // SAFETY: only asks whether the handle is still valid.
                Target::Window(h) => !unsafe { IsWindow(Some(HWND(h as _))) }.as_bool(),
                Target::Monitor(_) => monitor_of(self.target).is_none(),
            }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.frame_token);
        let _ = self.item.RemoveClosed(self.closed_token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
