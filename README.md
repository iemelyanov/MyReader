<p align="center">
  <img src="packaging/linux/myreader.svg" width="128" alt="MyReader icon">
</p>

<h1 align="center">MyReader</h1>

<p align="center">A fast, native PDF reader for the Linux desktop, written in Rust.</p>

MyReader renders PDFs with [hayro](https://github.com/LaurenzV/hayro), a pure-Rust PDF
rasterizer, and draws its interface with [GPUI](https://www.gpui.rs), the GPU-accelerated UI
framework behind the [Zed](https://zed.dev) editor, styled with [GPUI Kit](https://gpui-kit.com).
No Poppler, MuPDF or PDFium is involved.

## Features

- **Smooth reading**: continuous page scrolling with GPU-drawn pages, eased mouse-wheel and
  keyboard scrolling, and kinetic (inertial) touchpad scrolling.
- **Fast with large documents**: pages render on background threads, only around the visible
  area. A 5,000-page manual opens in about half a second.
- **Zoom**: fit width, fit page, presets from 25% to 800%, and Ctrl + scroll zoom around
  the pointer.
- **Navigation**: page thumbnails and a bookmarks (outline) tree in a resizable sidebar, clickable
  links inside the document, and a go-to-page box.
- **Search**: case-insensitive find across the whole document with highlighted matches.
- **Text selection**: drag to select, double-click for a word, copy to the clipboard.
- **View options**: rotation, night mode (inverted pages), hand tool, hideable toolbar and
  full screen.
- **Also**: password-protected PDFs, document properties, recent files, and drag-and-drop to open.
- **Desktop integration without an installer**: the app registers its own launcher and icon, so
  it appears in the dock, in Activities and under "Open With" for PDFs.

## Building

Requires Rust 1.92 or newer ([rustup.rs](https://rustup.rs)) and, on Ubuntu/Debian:

```sh
sudo apt install libxkbcommon-dev libxkbcommon-x11-dev
```

Then:

```sh
cargo build --release
```

The binary is `target/release/myreader`. Fontconfig is loaded at runtime (see
`.cargo/config.toml`), so its development headers aren't needed.

At runtime it needs a Vulkan-capable graphics driver, which standard Ubuntu desktops already
include.

## Running

```sh
./target/release/myreader [file.pdf]
```

Without a file it shows a start screen with an **Open** button and your recent files. You can
also drop a PDF onto the window.

On each launch, MyReader writes `~/.local/share/applications/myreader.desktop` and its icon to
`~/.local/share/myreader/`, pointing at the binary you ran. That is what gives it a proper icon
in GNOME's dock and top bar (Wayland takes app icons from desktop files). To make it your default
PDF viewer:

```sh
xdg-mime default myreader.desktop application/pdf
```

To remove that integration, delete those two paths.

## Keyboard shortcuts

| Action | Shortcut |
|---|---|
| Open / close document | Ctrl+O / Ctrl+W |
| Find, next, previous | Ctrl+F, F3, Shift+F3 |
| Go to page | Ctrl+G |
| Zoom in / out | Ctrl++ / Ctrl+− (or Ctrl + scroll) |
| Fit page / actual size / fit width | Ctrl+0 / Ctrl+1 / Ctrl+2 |
| Rotate clockwise / counterclockwise | Ctrl+R / Ctrl+Shift+R |
| Previous / next page | ← / → |
| First / last page | Home / End |
| Scroll a line / a screen | ↑ ↓ / PgUp PgDn, Space, Shift+Space |
| Copy selection / select page text | Ctrl+C / Ctrl+A |
| Toggle sidebar / toolbar | F4 / F8 |
| Night mode | Ctrl+Shift+N |
| Full screen | F11 |
| Document properties | Ctrl+D |
| Clear selection, leave full screen | Esc |
| Quit | Ctrl+Q |

The middle mouse button pans the page in any mode.

## Project layout

| Path | Contents |
|---|---|
| `src/main.rs` | App startup, window and bundled assets |
| `src/app.rs` | The user interface: page canvas, toolbar, menus, sidebar, dialogs |
| `src/document.rs` | Loading PDFs, outline, links, named destinations, metadata |
| `src/render.rs` | Background page rendering on a worker pool |
| `src/text.rs` | Text extraction, search and selection |
| `src/kinetic.rs` | Touchpad inertia physics |
| `src/desktop.rs` | Self-registration of the launcher and icon |
| `src/geom.rs` | Small geometry types |
| `packaging/linux/` | Icon and desktop-entry template (embedded into the binary) |

Run the tests with `cargo test`.

## Limitations

- No printing, annotations, form filling or editing yet.
- Scanned PDFs without a text layer can be viewed, but not searched or selected (no OCR).
- Built and tested on Linux. GPUI also supports macOS and Windows, but the desktop integration
  here is Linux-only.

## License

[MIT](LICENSE) © 2026 Igor Yemelyanov

MyReader builds on many open-source projects, including hayro (MIT/Apache-2.0), GPUI and GPUI
Kit (Apache-2.0), and the [Lucide](https://lucide.dev) icon set (ISC).
