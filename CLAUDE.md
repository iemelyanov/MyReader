# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

MyReader is a desktop PDF reader: hayro (pure-Rust PDF rasterizer) for rendering, GPUI (Zed's UI framework) via `gpui-kit` for the UI. Linux-first. The README covers features and shortcuts.

## Commands

```sh
cargo build --release            # binary: target/release/myreader [file.pdf]
cargo check                      # type-check; works even without libxkbcommon headers
cargo clippy
cargo fmt                        # rustfmt.toml: 2-space indent
cargo test                       # all unit tests
cargo test kinetic::tests::fast_swipe_coasts_proportionally_to_speed   # one test
```

- Linking needs `libxkbcommon-dev libxkbcommon-x11-dev`. Without them `cargo check`/`clippy` still work but `build`/`test` fail at link time (`unable to find library -lxkbcommon`).
- `.cargo/config.toml` sets `RUST_FONTCONFIG_DLOPEN=1` so fontconfig headers aren't required; don't remove it.
- Dependencies are built with `opt-level = 3` even in dev (rendering is unusably slow otherwise).
- Every launch writes `~/.local/share/applications/myreader.desktop` and `~/.local/share/myreader/myreader.svg` (`src/desktop.rs`). When running the app for testing, set `XDG_DATA_HOME` to a temp dir to avoid touching the real home.

## GPUI notes

- GPUI comes from `gpui-kit = 0.13`, which pins `gpui-pre 0.3.16` (re-exported as `gpui_kit::*`; components under `gpui_kit::component`). The API is pre-1.0 and differs from older docs/examples (e.g. `ScrollEvent` not `ScrollWheelEvent`, `Hitbox::should_handle_scroll`). When unsure, read the sources in `~/.cargo/registry/src/*/gpui-pre-0.3.16`, `gpui-component-0.13.0`, `gpui-base-0.13.0`.
- Icons: `gpui_kit::assets::IconName` lists all of Lucide, but only GPUI Kit's ~106 default icons are embedded. Any other icon must be added to the `icon_assets!` list in `src/main.rs`, or it renders blank.
- The Linux backends never report touchpad scroll end (Wayland `axis_stop` is ignored, phase is always `Moved`), so `src/kinetic.rs` detects finger lift by a 60 ms pause.

## Architecture

**Threads and data flow.** `document.rs`, `render.rs`, `text.rs`, `kinetic.rs`, `geom.rs` are GUI-independent (use `geom::{Pos, Rect}`, not GPUI types). Background work wakes the UI through a `geom::Notify` callback → futures channel → a task spawned in `Reader::new` → `Reader::poll_background` → `cx.notify()`.

- `render::Renderer`: a worker pool. Each worker opens its own `hayro::Pdf` per document *generation* (hayro's `RenderCache` borrows the `Pdf`, so the worker loop is structured around that). The UI calls `Renderer::sync(wanted)` every frame, which *replaces* the queue: stale requests are dropped, and `in_flight` tracks keys already sent. Results are BGRA bitmaps keyed by `RenderKey` (page, scale, rotation, invert, thumbnail). Any change of document bumps the generation, so stale results are discarded.
- `text::TextExtractor`: one thread that interprets every page with a custom hayro `Device` collecting glyphs, builds `PageText` (synthesized spaces/newlines, char↔glyph maps) for search and selection.
- `document::Document`: owns the `Pdf`. The outline is resolved at open; link annotations are resolved lazily per page (`links(&mut self, page)`). Named destinations are looked up in the name tree via `/Limits` rather than collected eagerly (large documents have 100k+ names).

**Coordinate spaces** (the main source of bugs):
1. *Page points*: unrotated, top-left origin, from `page.initial_transform(true)`. Glyph rects, link rects and destinations use this.
2. *Display points*: page points after the view rotation (`PageGeom` / `render::rotation_affine`).
3. *Content px*: display × zoom, pages stacked by `DocView::layout()` with margins and gaps.
4. *Viewport-local px*: content minus `DocView::offset`; window coordinates add `DocView::origin`.

**Page canvas (`app.rs`).** The page area is a GPUI `canvas`. Its prepaint calls `entity.update(...prepaint_pages...)`, which applies fit-zoom, advances smooth/kinetic scrolling (calling `request_animation_frame` while animating), picks textures (falling back to a stretched texture at another scale), evicts far or stale textures, and syncs the renderer. Mouse handlers are registered in paint with `window.on_mouse_event` instead of div listeners, so drags keep working outside the element.
- Evicted `Arc<RenderImage>`s must be released with `cx.drop_image(...)`, or they leak in the GPU sprite atlas.
- Scrolling state: `offset` is the truth; `scroll_target` (eased wheel/keyboard/jump scrolling) and `kinetic` (touchpad inertia) animate it. Code that sets the offset directly (zoom, drags, scrollbar) must call `stop_scroll()` first. `set_zoom` already does.

**Actions and keys.** Commands are GPUI actions (`actions!` in `app.rs`) bound in `app::init`. Navigation keys (arrows, space, Ctrl+C/A, Esc…) are bound only in the `"PageView"` key context, the focused page area, so they don't steal keys from the toolbar inputs. Dropdown and context menus use `.action_context(self.focus)`, so their actions reach the root `on_action` handlers.

**Packaging.** `packaging/linux/myreader.svg` and `myreader.desktop` are embedded with `include_str!` and written out by `desktop.rs`. The window `app_id` (`"myreader"`, in `main.rs`) must match the desktop file name for GNOME to show the icon.
