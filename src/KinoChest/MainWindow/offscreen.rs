//! A window without a display, for the tests that drive the real interface.
use slint::platform::{
    Clipboard, Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::{cell::RefCell, rc::Rc};

pub(crate) fn offscreen_window() -> Rc<MinimalSoftwareWindow> {
    offscreen_window_with_clipboard().0
}

/// The window, and the text on its clipboard.
pub(crate) fn offscreen_window_with_clipboard() -> (Rc<MinimalSoftwareWindow>, Rc<RefCell<String>>)
{
    struct Offscreen(Rc<MinimalSoftwareWindow>, Rc<RefCell<String>>);
    impl Platform for Offscreen {
        fn clipboard_text(&self, _: Clipboard) -> Option<String> {
            Some(self.1.borrow().clone())
        }
        fn set_clipboard_text(&self, text: &str, clipboard: Clipboard) {
            if clipboard == Clipboard::DefaultClipboard {
                self.1.replace(text.into());
            }
        }
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clipboard = Rc::new(RefCell::new(String::new()));
    slint::platform::set_platform(Box::new(Offscreen(window.clone(), clipboard.clone()))).unwrap();
    (window, clipboard)
}
