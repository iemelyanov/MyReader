//! MyReader — a desktop PDF reader built on GPUI (Zed's UI framework).

mod app;
mod desktop;
mod document;
mod geom;
mod kinetic;
mod render;
mod text;

use std::borrow::Cow;
use std::path::PathBuf;

use gpui_kit::component::TitleBar;
use gpui_kit::{
  AppContext as _, AssetSource, Bounds, SharedString, TaskExt as _, WindowBounds, WindowOptions,
  px, size,
};

// Lucide icons we use beyond GPUI Kit's default component set.
gpui_kit::assets::icon_assets!(ExtraIcons, [ZoomIn, ZoomOut, RotateCcw, Hand, TextCursor]);

struct AppAssets;

impl AssetSource for AppAssets {
  fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
    if let Some(bytes) = ExtraIcons.load(path)? {
      return Ok(Some(bytes));
    }
    gpui_kit::assets::Assets.load(path)
  }

  fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
    let mut paths = gpui_kit::assets::Assets.list(path)?;
    paths.extend(ExtraIcons.list(path)?);
    paths.sort();
    paths.dedup();
    Ok(paths)
  }
}

fn main() {
  let path = std::env::args_os().nth(1).map(PathBuf::from);
  desktop::register();

  gpui_kit::application()
    .with_assets(AppAssets)
    .run(move |cx| {
      gpui_kit::init(cx);
      app::init(cx);

      let bounds = Bounds::centered(None, size(px(1200.0), px(900.0)), cx);
      let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(560.0), px(400.0))),
        app_id: Some("myreader".into()),
        ..TitleBar::window_options()
      };
      gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| app::Reader::new(path, window, cx))
      })
      .detach_and_log_err(cx);
      cx.activate(true);
    });
}
