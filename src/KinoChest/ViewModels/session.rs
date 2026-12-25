//! The whole state behind a window, for tests of what reaches over several screens.
use super::*;
use crate::{Core::catalogue::CATALOGUE_FOLDER, MainWindow::offscreen::offscreen_window};
use slint::platform::software_renderer::MinimalSoftwareWindow;

/// KinoChest as [`run`] starts it, with an empty library open and nothing running. What another
/// thread finishes never arrives: there is no event loop to bring it.
pub(super) struct Session {
    pub(super) ui: MainWindow,
    root: PathBuf,
    window: Rc<MinimalSoftwareWindow>,
}

impl Session {
    pub(super) fn start(name: &str) -> Self {
        let window = offscreen_window();
        let root = std::env::temp_dir().join(format!("kinochest-{name}-{}", std::process::id()));
        let (library, program) = (root.join("Films"), root.join("KinoChest"));
        let catalog_path = program.join("data").join(CATALOGUE_FOLDER);
        for folder in [&library, &catalog_path] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let catalogue = Arc::new(Catalogue::open(&catalog_path).unwrap());
        let ui = MainWindow::new().unwrap();
        let loaded = load_app_config(&program);
        show_settings(&ui, &loaded.config);
        let disk = start_disk(&ui, catalogue);
        let keys = Arc::default();
        let service = start_posters(&ui, posters_dir(&loaded.path), Arc::clone(&keys));
        let mut state = AppState::new(
            loaded,
            None,
            catalog_path,
            disk,
            ShelfState::new(5),
            PosterState::new(service, (40, 60), keys),
        );
        state.catalog_folder = Some(library);
        state.scan.watch_generation = Some(state.catalog_generation);
        show_models(&ui, &state);
        APP.with(|cell| assert!(cell.set(Rc::new(RefCell::new(state))).is_ok()));
        Self { ui, root, window }
    }

    /// Shows the window in this size.
    pub(super) fn show(&self, width: u32, height: u32) {
        self.ui.show().unwrap();
        self.window
            .set_size(slint::PhysicalSize::new(width, height));
        self.draw();
    }

    pub(super) fn draw(&self) {
        slint::platform::update_timers_and_animations();
        self.window.request_redraw();
        self.window.draw_if_needed(|renderer| {
            let size = self.ui.window().size();
            let mut pixels = vec![slint::Rgb8Pixel::default(); (size.width * size.height) as usize];
            renderer.render(&mut pixels, size.width as usize);
        });
    }

    pub(super) fn click(&self, x: f32, y: f32) {
        use slint::platform::{PointerEventButton, WindowEvent};
        let position = slint::LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            self.ui.window().dispatch_event(event);
        }
        self.draw();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        finish_queued_work(&self.ui);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
