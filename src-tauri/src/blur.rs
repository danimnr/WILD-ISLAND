use std::{ffi::c_void, mem::size_of, sync::OnceLock};
use windows::{
    core::{s, w, Error as WinError, HRESULT, Result as WinResult},
    Win32::{
        Foundation::{BOOL, HWND},
        Graphics::Gdi::{
            CombineRgn, CreateEllipticRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject,
            SetWindowRgn, HRGN, RGN_COMBINE_MODE, RGN_DIFF, RGN_ERROR, RGN_OR,
        },
        System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
    },
};

// The accent ABI is also used by window-vibrancy 0.8.1. Unlike that helper,
// check the BOOL result: an unavailable/failed native effect is not CSS blur.
#[repr(C)]
struct AccentPolicy {
    state: u32,
    flags: u32,
    gradient_color: u32,
    animation_id: u32,
}

#[repr(C)]
struct CompositionAttributeData {
    attribute: u32,
    data: *mut c_void,
    size: usize,
}

type SetCompositionAttribute = unsafe extern "system" fn(HWND, *mut CompositionAttributeData) -> BOOL;
// Keep the declared Rust 1.77 MSRV; LazyLock requires Rust 1.80.
static SET_COMPOSITION_ATTRIBUTE: OnceLock<Option<SetCompositionAttribute>> = OnceLock::new();

pub fn set_enabled(hwnd: HWND, enabled: bool) -> Result<(), String> {
    let function = SET_COMPOSITION_ATTRIBUTE.get_or_init(|| unsafe {
        let module = GetModuleHandleW(w!("user32.dll")).ok()?;
        let address = GetProcAddress(module, s!("SetWindowCompositionAttribute"))?;
        Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, SetCompositionAttribute>(address))
    }).ok_or_else(|| "El desenfoque nativo no está disponible en esta versión de Windows.".to_string())?;
    let mut policy = AccentPolicy {
        state: if enabled { 3 } else { 0 }, // ACCENT_ENABLE_BLURBEHIND / ACCENT_DISABLED
        flags: 2,
        gradient_color: 0,
        animation_id: 0,
    };
    let mut data = CompositionAttributeData {
        attribute: 19, // WCA_ACCENT_POLICY
        data: (&mut policy as *mut AccentPolicy).cast(),
        size: size_of::<AccentPolicy>(),
    };
    if !unsafe { function(hwnd, &mut data) }.as_bool() {
        return Err("Windows no pudo cambiar el desenfoque nativo de la isla.".into());
    }
    Ok(())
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
