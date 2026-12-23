//! The native desktop shell owns the generated windows, the splash screen, the event loop and the
//! prompts shown outside the main window.
mod focus;
mod menu_bar;
#[cfg(test)]
pub(crate) mod offscreen;
pub(crate) mod prompts;
mod splash;

pub(crate) mod bindings {
    slint::include_modules!();
}

use bindings::SplashWindow;
pub(crate) use focus::watch_focus;
pub(crate) use menu_bar::show_native_menu_bar;
use slint::{ComponentHandle, PlatformError};
use splash::SPLASH_TIME;
use std::{cell::RefCell, rc::Rc};

/// Shows the splash screen, in the middle of the screen, before anything else opens.
pub(crate) fn open_splash() -> Result<SplashWindow, PlatformError> {
    let splash = SplashWindow::new()?;
    #[cfg(windows)]
    splash::center_splash(&splash);
    splash.show()?;
    Ok(splash)
}

/// Runs the event loop until the last window is closed. The main window opens before the splash
/// screen closes, so one is always open, and `opened` is told once it is on screen. (Were the
/// main window not to open, the event loop would end with the splash screen, and the error is
/// returned, as `run` would return it.)
pub(crate) fn run_event_loop(
    ui: &bindings::MainWindow,
    splash: SplashWindow,
    opened: impl Fn(&bindings::MainWindow) + 'static,
) -> Result<(), PlatformError> {
    let show_failed: Rc<RefCell<Option<PlatformError>>> = Rc::default();
    {
        let weak = ui.as_weak();
        let splash = splash.clone_strong();
        let show_failed = show_failed.clone();
        slint::Timer::single_shot(SPLASH_TIME, move || {
            if let Some(ui) = weak.upgrade() {
                match ui.show() {
                    Ok(()) => opened(&ui),
                    Err(err) => *show_failed.borrow_mut() = Some(err),
                }
            }
            let _ = splash.hide();
        });
    }
    let result = slint::run_event_loop().and_then(|()| show_failed.take().map_or(Ok(()), Err));
    let _ = ui.hide();
    result
}
