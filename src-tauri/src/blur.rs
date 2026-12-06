use std::{cell::RefCell, mem::size_of};
use windows::{
    core::{Error as WinError, HRESULT, Interface, Result as WinResult},
    Foundation::Numerics::{Vector2, Vector3},
    System::{DispatcherQueue, DispatcherQueueController},
    UI::Composition::{
        Desktop::DesktopWindowTarget, CompositionRoundedRectangleGeometry, Compositor,
        ContainerVisual, SpriteVisual, Visual,
    },
    Win32::{
        Foundation::{BOOL, HWND},
        Graphics::{
            Dwm::{DwmSetWindowAttribute, DWMWA_USE_HOSTBACKDROPBRUSH},
            Gdi::{
                CombineRgn, CreateEllipticRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject,
                SetWindowRgn, HRGN, RGN_COMBINE_MODE, RGN_DIFF, RGN_ERROR, RGN_OR,
            },
        },
        System::WinRT::{
            Composition::ICompositorDesktopInterop, CreateDispatcherQueueController,
            DispatcherQueueOptions, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT,
        },
    },
};

struct DispatcherLifetime(Option<DispatcherQueueController>);

impl Drop for DispatcherLifetime {
    fn drop(&mut self) {
        if let Some(controller) = &self.0 {
            // Only shut down queues we created, never Tauri's existing queue.
            let _ = controller.ShutdownQueueAsync();
        }
    }
}

thread_local! {
    // The UI thread, not whichever island happened to be created first, owns
    // our queue. Keep it alive across every window disable and hotplug cycle.
    static DISPATCHER: RefCell<Option<DispatcherLifetime>> = const { RefCell::new(None) };
}

fn ensure_dispatcher() -> WinResult<()> {
    DISPATCHER.with(|slot| {
        if slot.borrow().is_none() {
            let controller = if DispatcherQueue::GetForCurrentThread().is_ok() { None } else {
                Some(unsafe {
                    CreateDispatcherQueueController(DispatcherQueueOptions {
                        dwSize: size_of::<DispatcherQueueOptions>() as u32,
                        threadType: DQTYPE_THREAD_CURRENT,
                        apartmentType: DQTAT_COM_NONE,
                    })?
                })
            };
            *slot.borrow_mut() = Some(DispatcherLifetime(controller));
        }
        Ok(())
    })
}

struct ShoulderStrip {
    left: SpriteVisual,
    right: SpriteVisual,
    inset: f32,
}

/// Created on the HWND's UI thread; its WinRT members are agile (and the
/// generated bindings implement Send + Sync). Mutations may run on the
/// desktop worker after that thread initializes WinRT.
pub struct Backdrop {
    target: DesktopWindowTarget,
    root: ContainerVisual,
    body: SpriteVisual,
    body_geometry: CompositionRoundedRectangleGeometry,
    shoulders: Vec<ShoulderStrip>,
    compositor: Compositor,
}

impl Backdrop {
    pub fn new(hwnd: HWND) -> Result<Self, String> {
        Self::create(hwnd)
            .map_err(|error| format!("Windows no pudo crear el desenfoque de escritorio de la isla: {error}"))
    }

    fn create(hwnd: HWND) -> WinResult<Self> {
        // CURRENT uses the existing UI apartment; it must not reinitialize COM.
        // A queue created here belongs to the UI lifetime, never to one island.
        ensure_dispatcher()?;
        let compositor = Compositor::new()?;
        let interop: ICompositorDesktopInterop = compositor.cast()?;
        // false puts the composition tree below child HWNDs (the WebView).
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, false)? };
        let root = compositor.CreateContainerVisual()?;
        root.SetClip(&compositor.CreateInsetClip()?)?;
        let children = root.Children()?;
        let brush = compositor.CreateHostBackdropBrush()?;
        let body = compositor.CreateSpriteVisual()?;
        body.SetBrush(&brush)?;
        let body_geometry = compositor.CreateRoundedRectangleGeometry()?;
        body.SetClip(&compositor.CreateGeometricClipWithGeometry(&body_geometry)?)?;
        children.InsertAtTop(&body)?;

        // Allocate the shoulder visuals only once. Each one-DIP strip stays
        // inside the circle difference, so it cannot blur an exterior gutter.
        let mut shoulders = Vec::with_capacity(12);
        for row in 0..12 {
            let left = compositor.CreateSpriteVisual()?;
            let right = compositor.CreateSpriteVisual()?;
            left.SetBrush(&brush)?;
            right.SetBrush(&brush)?;
            children.InsertAtTop(&left)?;
            children.InsertAtTop(&right)?;
            let distance = 11.0 - row as f32;
            shoulders.push(ShoulderStrip {
                left,
                right,
                inset: (144.0 - distance * distance).sqrt(),
            });
        }

        // This authorizes sampling desktop pixels; it does not install an
        // HWND-wide acrylic/system backdrop. Only the clipped sprites draw.
        let enabled = BOOL(1);
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_HOSTBACKDROPBRUSH,
                (&enabled as *const BOOL).cast(),
                size_of::<BOOL>() as u32,
            )?;
        }
        // The target starts without a root: enabling is an explicit operation.
        Ok(Self {
            target, root, body, body_geometry, shoulders, compositor,
        })
    }

    pub fn set_enabled(&self, enabled: bool) -> Result<(), String> {
        // Detaching the tree actually removes the host-backdrop visuals from
        // composition; opacity zero alone would leave the brush attached.
        let result = if enabled {
            self.target.SetRoot(&self.root)
        } else {
            self.target.SetRoot(None::<&Visual>)
        };
        result.map_err(|error| format!("Windows no pudo cambiar el desenfoque de escritorio de la isla: {error}"))
    }

    pub fn set_bounds(&self, dpi: u32, width: f64, height: f64, radius: f64) -> Result<(), String> {
        self.update_bounds(dpi, width, height, radius)
            .map_err(|error| format!("Windows no pudo ajustar la silueta del desenfoque de la isla: {error}"))
    }

    fn update_bounds(&self, dpi: u32, width: f64, height: f64, radius: f64) -> WinResult<()> {
        // DesktopWindowTarget uses physical pixels, not WebView CSS pixels.
        let scale = dpi as f32 / 96.0;
        let width = width as f32;
        let height = height as f32;
        let radius = radius as f32;
        let origin = (600.0 - width) / 2.0;
        self.root.SetSize(Vector2 { X: 600.0 * scale, Y: 320.0 * scale })?;
        let body_size = Vector2 {
            X: (width - 24.0) * scale,
            Y: (height + radius) * scale,
        };
        // Move the upper round corners above the canvas. The root's inset
        // clip cuts y < 0, leaving square upper and rounded lower corners.
        self.body.SetOffset(Vector3 {
            X: (origin + 12.0) * scale, Y: -radius * scale, Z: 0.0,
        })?;
        self.body.SetSize(body_size)?;
        self.body_geometry.SetSize(body_size)?;
        self.body_geometry.SetCornerRadius(Vector2 {
            X: radius * scale, Y: radius * scale,
        })?;
        for (row, strip) in self.shoulders.iter().enumerate() {
            let size = Vector2 { X: (12.0 - strip.inset) * scale, Y: scale };
            let y = row as f32 * scale;
            strip.left.SetOffset(Vector3 {
                X: (origin + strip.inset) * scale, Y: y, Z: 0.0,
            })?;
            strip.right.SetOffset(Vector3 {
                X: (origin + width - 12.0) * scale, Y: y, Z: 0.0,
            })?;
            strip.left.SetSize(size)?;
            strip.right.SetSize(size)?;
        }
        Ok(())
    }
}

impl Drop for Backdrop {
    fn drop(&mut self) {
        let _ = self.target.SetRoot(None::<&Visual>);
        let _ = self.target.Close();
        let _ = self.compositor.Close();
        // The dispatcher lifetime is dropped last, after composition objects.
    }
}

struct Region(HRGN);

impl Region {
    fn new(handle: HRGN) -> WinResult<Self> {
        if handle.is_invalid() { return Err(region_error()); }
        Ok(Self(handle))
    }

    fn combine(&self, other: &Self, operation: RGN_COMBINE_MODE) -> WinResult<()> {
        if unsafe { CombineRgn(self.0, self.0, other.0, operation) } == RGN_ERROR {
            return Err(region_error());
        }
        Ok(())
    }

    fn install(self, hwnd: HWND) -> WinResult<()> {
        if unsafe { SetWindowRgn(hwnd, self.0, true) } == 0 { return Err(region_error()); }
        // SetWindowRgn transfers ownership only on success.
        std::mem::forget(self);
        Ok(())
    }
}

impl Drop for Region {
    fn drop(&mut self) { unsafe { let _ = DeleteObject(self.0); } }
}

fn region_error() -> WinError {
    WinError::new(HRESULT(0x80004005_u32 as i32), "Windows no pudo crear o aplicar la silueta de la isla.")
}

pub fn clip(hwnd: HWND, dpi: u32, width: f64, height: f64, radius: f64) -> WinResult<()> {
    let scale = f64::from(dpi) / 96.0;
    let origin = (600.0 - width) / 2.0;
    let low = |value: f64| (value * scale).floor() as i32;
    let high = |value: f64| (value * scale).ceil() as i32;
    // Extend the rounded body above y=0: only the lower corners are rounded.
    // Outward rounding keeps fractional-DPI surface pixels inside the region.
    let body = Region::new(unsafe {
        if radius == 0.0 {
            CreateRectRgn(low(origin + 12.0), 0, high(origin + width - 12.0), high(height))
        } else {
            CreateRoundRectRgn(low(origin + 12.0), low(-radius),
                high(origin + width - 12.0), high(height), high(radius * 2.0), high(radius * 2.0))
        }
    })?;
    // Each 12px shoulder is a square minus the circle centered at its outer
    // lower corner. Do not include a rectangular shadow gutter in native blur.
    for (left, center) in [(origin, origin), (origin + width - 12.0, origin + width)] {
        let shoulder = Region::new(unsafe { CreateRectRgn(low(left), 0, high(left + 12.0), high(12.0)) })?;
        let cutout = Region::new(unsafe {
            CreateEllipticRgn(low(center - 12.0), 0, high(center + 12.0), high(24.0))
        })?;
        shoulder.combine(&cutout, RGN_DIFF)?;
        body.combine(&shoulder, RGN_OR)?;
    }
    body.install(hwnd)
}
