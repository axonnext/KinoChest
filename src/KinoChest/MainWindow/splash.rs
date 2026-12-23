//! The splash screen's timing and its place on the screen.
#[cfg(windows)]
use super::bindings::SplashWindow;
#[cfg(windows)]
use slint::ComponentHandle;
use std::time::Duration;

/// How long the splash screen stays at startup before the main window opens in its place.
pub(super) const SPLASH_TIME: Duration = Duration::from_secs(3);

/// Places the splash screen in the middle of the main display's work area (the screen less the
/// taskbar), where Windows would otherwise put a new window near its top left corner.
#[cfg(windows)]
pub(super) fn center_splash(splash: &SplashWindow) {
    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SystemParametersInfoW(action: u32, param: u32, data: *mut Rect, win_ini: u32) -> i32;
        fn GetDpiForSystem() -> u32;
    }
    const SPI_GETWORKAREA: u32 = 0x0030;
    let mut area = Rect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: SPI_GETWORKAREA writes one RECT to the pointer given, which points at `area`;
    // GetDpiForSystem takes nothing and only returns a number.
    let (found, dpi) = unsafe {
        (
            SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut area, 0),
            GetDpiForSystem(),
        )
    };
    if found == 0 {
        return;
    }
    // The splash's size in the display's pixels: its own size at the display's scaling.
    let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
    let width = (splash.get_splash_width() * scale).round() as i32;
    let height = (splash.get_splash_height() * scale).round() as i32;
    let x = area.left + (area.right - area.left - width) / 2;
    let y = area.top + (area.bottom - area.top - height) / 2;
    splash.window().set_position(slint::PhysicalPosition::new(
        x.max(area.left),
        y.max(area.top),
    ));
}
