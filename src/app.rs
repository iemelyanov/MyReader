//! The reader UI, built with GPUI and GPUI Component.
//!
//! The page area is a custom `canvas` element: page bitmaps rendered by the
//! background workers are painted as GPU textures, and scrolling, zooming,
//! scrollbars, link hit-testing and text selection are handled here.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use futures::StreamExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{
  ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, TitleBar,
  WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
  AnyElement, App, AppContext as _, Bounds, ClickEvent, ClipboardItem, ContentMask, Context,
  Corners, CursorStyle, DispatchPhase, DragMoveEvent, EmptyView, Entity, ExternalPaths,
  FocusHandle, Focusable as _, Hitbox, HitboxBehavior, Hsla, InteractiveElement as _, IntoElement,
  KeyBinding, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _,
  PathPromptOptions, Pixels, Point, Render, RenderImage, ScrollDelta, ScrollEvent, ScrollStrategy,
  SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
  UniformListScrollHandle, Window, actions, canvas, div, fill, hsla, img, px, rgb, uniform_list,
};

use crate::document::{Document, LinkTarget, OpenError, OutlineItem};
use crate::geom::{Notify, Pos, Rect};
use crate::kinetic::Kinetic;
use crate::render::{PageImage, RenderKey, Renderer, rotation_affine};
use crate::text::{PageText, TextExtractor, normalize_query};

const PAGE_GAP: f32 = 14.0;
const MARGIN: f32 = 20.0;
const SCROLLBAR: f32 = 10.0;
const MIN_ZOOM: f32 = 0.1;
const MAX_ZOOM: f32 = 8.0;
const ZOOM_STEPS: [f32; 19] = [
  0.1, 0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 6.0,
  8.0,
];
const SIDEBAR_DEFAULT_W: f32 = 220.0;
const SIDEBAR_MIN_W: f32 = 140.0;
const SIDEBAR_MAX_W: f32 = 600.0;
/// Horizontal room around a thumbnail inside the sidebar.
const THUMB_PADDING: f32 = 100.0;
/// Space below a thumbnail for its page number.
const THUMB_LABEL: f32 = 30.0;

/// Drag payload for the sidebar's resize handle.
struct SidebarResize;
const MAX_RECENT: usize = 10;
/// Smooth-scroll easing rate (1/s): larger settles faster. The remaining
/// distance shrinks by `exp(-rate * dt)` each frame, independent of frame rate.
const SCROLL_EASING: f32 = 18.0;
/// Pixels scrolled per mouse-wheel line.
const WHEEL_LINE: f32 = 50.0;

/// Key context of the page area; navigation keys only apply there, so they
/// never interfere with typing into the toolbar inputs.
const PAGE_CONTEXT: &str = "PageView";

actions!(
  reader,
  [
    Open,
    CloseDocument,
    Quit,
    ZoomIn,
    ZoomOut,
    ActualSize,
    FitPage,
    FitWidth,
    RotateClockwise,
    RotateCounterclockwise,
    NextPage,
    PrevPage,
    FirstPage,
    LastPage,
    ScrollUp,
    ScrollDown,
    ScreenUp,
    ScreenDown,
    Find,
    FindNext,
    FindPrevious,
    GoToPage,
    ToggleSidebar,
    ToggleToolbar,
    ToggleNightMode,
    ToggleHandTool,
    ToggleFullscreen,
    Properties,
    CopySelection,
    SelectAll,
    Cancel,
    About,
  ]
);

pub fn init(cx: &mut App) {
  let page = Some(PAGE_CONTEXT);
  cx.bind_keys([
    KeyBinding::new("ctrl-o", Open, None),
    KeyBinding::new("ctrl-w", CloseDocument, None),
    KeyBinding::new("ctrl-q", Quit, None),
    KeyBinding::new("ctrl-=", ZoomIn, None),
    KeyBinding::new("ctrl-+", ZoomIn, None),
    KeyBinding::new("ctrl--", ZoomOut, None),
    KeyBinding::new("ctrl-0", FitPage, None),
    KeyBinding::new("ctrl-1", ActualSize, None),
    KeyBinding::new("ctrl-2", FitWidth, None),
    KeyBinding::new("ctrl-r", RotateClockwise, None),
    KeyBinding::new("ctrl-shift-r", RotateCounterclockwise, None),
    KeyBinding::new("ctrl-f", Find, None),
    KeyBinding::new("f3", FindNext, None),
    KeyBinding::new("shift-f3", FindPrevious, None),
    KeyBinding::new("ctrl-g", GoToPage, None),
    KeyBinding::new("f4", ToggleSidebar, None),
    KeyBinding::new("f8", ToggleToolbar, None),
    KeyBinding::new("ctrl-shift-n", ToggleNightMode, None),
    KeyBinding::new("f11", ToggleFullscreen, None),
    KeyBinding::new("ctrl-d", Properties, None),
    KeyBinding::new("ctrl-c", CopySelection, page),
    KeyBinding::new("ctrl-a", SelectAll, page),
    KeyBinding::new("escape", Cancel, page),
    KeyBinding::new("home", FirstPage, page),
    KeyBinding::new("end", LastPage, page),
    KeyBinding::new("ctrl-home", FirstPage, page),
    KeyBinding::new("ctrl-end", LastPage, page),
    KeyBinding::new("left", PrevPage, page),
    KeyBinding::new("right", NextPage, page),
    KeyBinding::new("up", ScrollUp, page),
    KeyBinding::new("down", ScrollDown, page),
    KeyBinding::new("pageup", ScreenUp, page),
    KeyBinding::new("pagedown", ScreenDown, page),
    KeyBinding::new("shift-space", ScreenUp, page),
    KeyBinding::new("space", ScreenDown, page),
  ]);
  cx.on_action(|_: &Quit, cx| cx.quit());
  cx.on_window_closed(|cx, _| {
    if cx.windows().is_empty() {
      cx.quit();
    }
  })
  .detach();
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fit {
  None,
  Width,
  Page,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SidebarTab {
  Pages,
  Bookmarks,
}

/// Maps between page points (top-left origin, unrotated) and the displayed,
/// possibly rotated page (unscaled points).
#[derive(Clone, Copy)]
struct PageGeom {
  w: f32,
  h: f32,
  rotation: u8,
}

impl PageGeom {
  fn display_size(self) -> (f32, f32) {
    if self.rotation % 2 == 1 {
      (self.h, self.w)
    } else {
      (self.w, self.h)
    }
  }

  fn affine(self) -> hayro::kurbo::Affine {
    rotation_affine(self.rotation, self.w as f64, self.h as f64)
  }

  fn to_display(self, p: Pos) -> Pos {
    let q = self.affine() * hayro::kurbo::Point::new(p.x as f64, p.y as f64);
    Pos::new(q.x as f32, q.y as f32)
  }

  fn display_to_page(self, p: Pos) -> Pos {
    let q = self.affine().inverse() * hayro::kurbo::Point::new(p.x as f64, p.y as f64);
    Pos::new(q.x as f32, q.y as f32)
  }

  fn rect_to_display(self, r: Rect) -> Rect {
    Rect::from_two_pos(self.to_display(r.min), self.to_display(r.max))
  }
}

/// Page positions in content space (logical pixels).
struct Layout {
  tops: Vec<f32>,
  sizes: Vec<(f32, f32)>,
  content_w: f32,
  content_h: f32,
}

impl Layout {
  fn page_left(&self, i: usize) -> f32 {
    (self.content_w - self.sizes[i].0) / 2.0
  }

  fn page_at(&self, y: f32) -> usize {
    self.tops.partition_point(|t| *t <= y).saturating_sub(1)
  }
}

struct Hit {
  page: usize,
  rects: Vec<Rect>,
}

#[derive(Default)]
struct Search {
  needle: Vec<char>,
  hits: Vec<Hit>,
  current: Option<usize>,
  awaiting_first: bool,
}

#[derive(Clone, Copy)]
struct Selection {
  page: usize,
  anchor: usize,
  head: usize,
}

impl Selection {
  fn range(self) -> Range<usize> {
    self.anchor.min(self.head)..self.anchor.max(self.head) + 1
  }
}

#[derive(Clone)]
enum Drag {
  None,
  Select,
  Pan { last: Pos },
  ScrollV { grab: f32 },
  ScrollH { grab: f32 },
  Link { start: Pos, target: LinkTarget },
}

struct ScrollbarGeom {
  track: Rect,
  thumb: Rect,
}

enum Op {
  Quad(Bounds<Pixels>, Hsla),
  Image(Bounds<Pixels>, Arc<RenderImage>),
}

/// State of one open document.
struct DocView {
  doc: Document,
  generation: u64,
  zoom: f32,
  fit: Fit,
  rotation: u8,
  images: HashMap<usize, Vec<(RenderKey, Arc<RenderImage>)>>,
  thumbs: HashMap<usize, (RenderKey, Arc<RenderImage>)>,
  in_flight: HashSet<RenderKey>,
  wanted_pages: Vec<RenderKey>,
  wanted_thumbs: Vec<RenderKey>,
  texts: Vec<Option<PageText>>,
  texts_done: usize,
  extractor: Option<TextExtractor>,
  current_page: usize,
  /// Scroll offset of the viewport within the content (logical px).
  offset: (f32, f32),
  /// Where an in-progress smooth scroll is heading, and when it last moved.
  scroll_target: Option<(f32, f32)>,
  last_scroll_frame: Option<Instant>,
  /// Touchpad inertia: keeps scrolling after the fingers lift.
  kinetic: Kinetic,
  /// Viewport size and window position, from the last prepaint.
  view: (f32, f32),
  origin: Point<Pixels>,
  selection: Option<Selection>,
  search: Search,
  hover_uri: Option<String>,
  cursor: CursorStyle,
  drag: Drag,
  thumbs_follow: bool,
  outline_open: HashSet<Vec<usize>>,
}

impl DocView {
  fn geom(&self, page: usize) -> PageGeom {
    let p = &self.doc.pages[page];
    PageGeom {
      w: p.width,
      h: p.height,
      rotation: self.rotation,
    }
  }

  fn layout(&self) -> Layout {
    let n = self.doc.page_count();
    let mut tops = Vec::with_capacity(n);
    let mut sizes = Vec::with_capacity(n);
    let mut y = MARGIN;
    let mut max_w: f32 = 0.0;
    for i in 0..n {
      let (w, h) = self.geom(i).display_size();
      let (w, h) = (w * self.zoom, h * self.zoom);
      tops.push(y);
      sizes.push((w, h));
      y += h + PAGE_GAP;
      max_w = max_w.max(w);
    }
    Layout {
      tops,
      sizes,
      content_w: (max_w + 2.0 * MARGIN).max(self.view.0),
      content_h: y - PAGE_GAP + MARGIN,
    }
  }

  fn clamp_offset(&mut self, l: &Layout) {
    let max_x = (l.content_w - self.view.0).max(0.0);
    let max_y = (l.content_h - self.view.1).max(0.0);
    self.offset.0 = self.offset.0.clamp(0.0, max_x);
    self.offset.1 = self.offset.1.clamp(0.0, max_y);
    if let Some(t) = &mut self.scroll_target {
      t.0 = t.0.clamp(0.0, max_x);
      t.1 = t.1.clamp(0.0, max_y);
    }
  }

  /// Starts (or retargets) a smooth scroll to the given offset. Long jumps
  /// start one screen short of the destination, so they read as motion
  /// without a lengthy glide across many pages.
  fn scroll_to_smooth(&mut self, x: f32, y: f32) {
    self.kinetic.cancel();
    if self.scroll_target.is_none() {
      self.last_scroll_frame = None;
    }
    self.scroll_target = Some((x, y));
    let l = self.layout();
    self.clamp_offset(&l);
    let (tx, ty) = self.scroll_target.unwrap_or((x, y));
    let screen = self.view.1.max(1.0);
    if (ty - self.offset.1).abs() > screen * 3.0 {
      self.offset.1 = ty - screen * (ty - self.offset.1).signum();
    }
    if (tx - self.offset.0).abs() > self.view.0.max(1.0) * 3.0 {
      self.offset.0 = tx;
    }
  }

  /// Smoothly scrolls by a delta, accumulating onto any scroll in progress.
  fn scroll_by_smooth(&mut self, dx: f32, dy: f32) {
    let (x, y) = self.scroll_target.unwrap_or(self.offset);
    self.scroll_to_smooth(x + dx, y + dy);
  }

  /// Cancels any smooth scroll, leaving the view where it currently is.
  fn stop_scroll(&mut self) {
    self.scroll_target = None;
    self.last_scroll_frame = None;
    self.kinetic.cancel();
  }

  /// Advances touchpad inertia; returns whether it needs another frame.
  fn animate_kinetic(&mut self, now: Instant, l: &Layout) -> bool {
    if !self.kinetic.is_active() {
      return false;
    }
    let (dx, dy) = self.kinetic.step(now);
    if dx != 0.0 || dy != 0.0 {
      let before = self.offset;
      self.offset.0 += dx;
      self.offset.1 += dy;
      self.clamp_offset(l);
      // Ran into the start/end of the document: stop coasting that way.
      let hit_x = dx != 0.0 && (self.offset.0 - before.0).abs() < dx.abs() * 0.5;
      let hit_y = dy != 0.0 && (self.offset.1 - before.1).abs() < dy.abs() * 0.5;
      self.kinetic.stop_axis(hit_x, hit_y);
    }
    self.kinetic.is_active()
  }

  /// Jumps to the end of any smooth scroll in progress.
  fn finish_scroll(&mut self) {
    if let Some(t) = self.scroll_target.take() {
      self.offset = t;
    }
    self.last_scroll_frame = None;
  }

  /// Advances the smooth scroll; returns whether it needs another frame.
  fn animate_scroll(&mut self, now: Instant) -> bool {
    let Some((tx, ty)) = self.scroll_target else {
      return false;
    };
    let dt = self
      .last_scroll_frame
      .map_or(1.0 / 60.0, |t| now.duration_since(t).as_secs_f32())
      .clamp(0.0, 0.05);
    self.last_scroll_frame = Some(now);
    let k = 1.0 - (-SCROLL_EASING * dt).exp();
    self.offset.0 += (tx - self.offset.0) * k;
    self.offset.1 += (ty - self.offset.1) * k;
    if (tx - self.offset.0).abs() < 0.5 && (ty - self.offset.1).abs() < 0.5 {
      self.offset = (tx, ty);
      self.stop_scroll();
      return false;
    }
    true
  }

  fn fit_zoom(&self) -> Option<f32> {
    let avail_w = self.view.0 - 2.0 * MARGIN - SCROLLBAR;
    let max_w = (0..self.doc.page_count())
      .map(|i| self.geom(i).display_size().0)
      .fold(1.0f32, f32::max);
    let fit_w = avail_w / max_w;
    let z = match self.fit {
      Fit::None => return None,
      Fit::Width => fit_w,
      Fit::Page => {
        let (w, h) = self.geom(self.current_page).display_size();
        (avail_w / w).min((self.view.1 - 2.0 * MARGIN) / h)
      }
    };
    Some(z.clamp(MIN_ZOOM, MAX_ZOOM))
  }

  /// Changes zoom while keeping the content under `anchor` (viewport-local)
  /// in place.
  fn set_zoom(&mut self, zoom: f32, anchor: Pos) {
    let zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
    if (zoom - self.zoom).abs() < 1e-4 {
      return;
    }
    // Zooming re-anchors the view; a scroll target in old coordinates would
    // be meaningless afterwards.
    self.stop_scroll();
    let l = self.layout();
    let cx = self.offset.0 + anchor.x;
    let cy = self.offset.1 + anchor.y;
    let p = l.page_at(cy);
    let wx = (cx - l.page_left(p)) / self.zoom;
    let wy = (cy - l.tops[p]) / self.zoom;
    self.zoom = zoom;
    let l = self.layout();
    self.offset = (
      l.page_left(p) + wx * zoom - anchor.x,
      l.tops[p] + wy * zoom - anchor.y,
    );
    self.clamp_offset(&l);
  }

  fn go_to_page(&mut self, page: usize) {
    self.go_to(page, None);
  }

  /// Scrolls to `page`, optionally to `y` in page points (unrotated).
  fn go_to(&mut self, page: usize, y: Option<f32>) {
    let page = page.min(self.doc.page_count() - 1);
    let l = self.layout();
    let within = match y {
      Some(y) => (self.geom(page).to_display(Pos::new(0.0, y)).y - 10.0).max(0.0) * self.zoom,
      None => -PAGE_GAP * 0.5,
    };
    let x = self.scroll_target.map_or(self.offset.0, |t| t.0);
    self.scroll_to_smooth(x, l.tops[page] + within);
    self.current_page = page;
    self.thumbs_follow = true;
  }

  fn scrollbars(&self, l: &Layout) -> (Option<ScrollbarGeom>, Option<ScrollbarGeom>) {
    let (vw, vh) = self.view;
    let v = (l.content_h > vh).then(|| {
      let track = Rect::from_two_pos(Pos::new(vw - SCROLLBAR, 0.0), Pos::new(vw, vh));
      let len = (vh * vh / l.content_h).max(28.0).min(vh);
      let top = self.offset.1 / (l.content_h - vh) * (vh - len);
      let thumb = Rect::from_two_pos(
        Pos::new(vw - SCROLLBAR + 2.0, top),
        Pos::new(vw - 2.0, top + len),
      );
      ScrollbarGeom { track, thumb }
    });
    let h = (l.content_w > vw + 0.5).then(|| {
      let track = Rect::from_two_pos(Pos::new(0.0, vh - SCROLLBAR), Pos::new(vw, vh));
      let len = (vw * vw / l.content_w).max(28.0).min(vw);
      let left = self.offset.0 / (l.content_w - vw) * (vw - len);
      let thumb = Rect::from_two_pos(
        Pos::new(left, vh - SCROLLBAR + 2.0),
        Pos::new(left + len, vh - 2.0),
      );
      ScrollbarGeom { track, thumb }
    });
    (v, h)
  }

  /// The page under a viewport-local point, and the point in page points.
  fn hit_page(&self, l: &Layout, local: Pos) -> Option<(usize, Pos)> {
    let cy = local.y + self.offset.1;
    let i = l.page_at(cy);
    let (w, h) = l.sizes[i];
    let x = local.x + self.offset.0 - l.page_left(i);
    let y = cy - l.tops[i];
    if x < 0.0 || y < 0.0 || x > w || y > h {
      return None;
    }
    Some((i, self.to_page(l, i, local)))
  }

  /// Converts a viewport-local point to page points of page `i` (may lie
  /// outside the page).
  fn to_page(&self, l: &Layout, i: usize, local: Pos) -> Pos {
    let x = (local.x + self.offset.0 - l.page_left(i)) / self.zoom;
    let y = (local.y + self.offset.1 - l.tops[i]) / self.zoom;
    self.geom(i).display_to_page(Pos::new(x, y))
  }

  fn link_at(&mut self, page: usize, p: Pos) -> Option<LinkTarget> {
    self
      .doc
      .links(page)
      .iter()
      .find(|l| l.rect.contains(p))
      .map(|l| l.target.clone())
  }

  fn selected_text(&self) -> Option<String> {
    let sel = self.selection?;
    let text = self.texts.get(sel.page)?.as_ref()?;
    Some(text.text_between(sel.anchor, sel.head))
  }

  fn run_search(&mut self, query: &str) {
    let needle = normalize_query(query);
    if needle.is_empty() {
      self.search = Search::default();
      return;
    }
    if needle == self.search.needle && !self.search.hits.is_empty() {
      self.search_step(true);
      return;
    }
    self.search = Search {
      needle,
      ..Default::default()
    };
    for page in 0..self.texts.len() {
      self.collect_hits(page);
    }
    self.search.awaiting_first = self.search.hits.is_empty();
    if !self.search.hits.is_empty() {
      let idx = self
        .search
        .hits
        .iter()
        .position(|h| h.page >= self.current_page)
        .unwrap_or(0);
      self.select_hit(idx);
    }
  }

  fn collect_hits(&mut self, page: usize) {
    let Some(Some(text)) = self.texts.get(page) else {
      return;
    };
    for range in text.find(&self.search.needle) {
      let rects = text.range_rects(range);
      if !rects.is_empty() {
        self.search.hits.push(Hit { page, rects });
      }
    }
  }

  fn search_step(&mut self, forward: bool) {
    let n = self.search.hits.len();
    if n == 0 {
      return;
    }
    let idx = match self.search.current {
      Some(c) if forward => (c + 1) % n,
      Some(c) => (c + n - 1) % n,
      None => 0,
    };
    self.select_hit(idx);
  }

  fn select_hit(&mut self, idx: usize) {
    self.search.current = Some(idx);
    let page = self.search.hits[idx].page;
    let r = self
      .geom(page)
      .rect_to_display(self.search.hits[idx].rects[0]);
    let l = self.layout();
    let top = l.tops[page] + r.top() * self.zoom;
    let bottom = l.tops[page] + r.bottom() * self.zoom;
    let y = self.scroll_target.map_or(self.offset.1, |t| t.1);
    let visible = top >= y + 20.0 && bottom <= y + self.view.1 - 20.0;
    if !visible {
      self.scroll_to_smooth(self.offset.0, top - self.view.1 * 0.3);
    }
    self.current_page = page;
    self.thumbs_follow = true;
  }

  /// Every texture this document holds, for releasing GPU memory.
  fn all_images(&mut self) -> Vec<Arc<RenderImage>> {
    let mut out: Vec<_> = self
      .images
      .drain()
      .flat_map(|(_, v)| v.into_iter().map(|(_, i)| i))
      .collect();
    out.extend(self.thumbs.drain().map(|(_, (_, i))| i));
    out
  }
}

pub struct Reader {
  focus: FocusHandle,
  renderer: Renderer,
  notify: Notify,
  doc: Option<DocView>,
  next_generation: u64,
  show_sidebar: bool,
  sidebar_width: f32,
  show_toolbar: bool,
  sidebar_tab: SidebarTab,
  night: bool,
  hand: bool,
  search_input: Entity<InputState>,
  page_input: Entity<InputState>,
  thumb_scroll: UniformListScrollHandle,
  recent: Vec<PathBuf>,
  title: String,
  _subscriptions: Vec<Subscription>,
  _dialog_subscription: Option<Subscription>,
}

impl Reader {
  pub fn new(path: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
    // Background threads wake the UI through this channel.
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
    let notify: Notify = Arc::new(move || {
      let _ = tx.unbounded_send(());
    });
    cx.spawn(async move |this, cx| {
      while rx.next().await.is_some() {
        while rx.try_recv().is_ok() {}
        let alive = this.update(cx, |this, cx| {
          this.poll_background(cx);
          cx.notify();
        });
        if alive.is_err() {
          break;
        }
      }
    })
    .detach();

    let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in document…"));
    let page_input = cx.new(|cx| InputState::new(window, cx));
    let subscriptions = vec![
      cx.subscribe_in(
        &search_input,
        window,
        |this, input, ev: &InputEvent, _, cx| {
          if let InputEvent::PressEnter { shift, .. } = ev {
            let query = input.read(cx).value().to_string();
            if let Some(doc) = &mut this.doc {
              if *shift {
                doc.search_step(false)
              } else {
                doc.run_search(&query)
              }
            }
            cx.notify();
          }
        },
      ),
      cx.subscribe_in(
        &page_input,
        window,
        |this, input, ev: &InputEvent, window, cx| {
          if let InputEvent::PressEnter { .. } = ev {
            let text = input.read(cx).value().to_string();
            if let (Some(doc), Ok(p)) = (&mut this.doc, text.trim().parse::<usize>()) {
              let n = doc.doc.page_count();
              doc.go_to_page(p.clamp(1, n) - 1);
            }
            this.focus.focus(window, cx);
            cx.notify();
          }
        },
      ),
    ];

    let focus = cx.focus_handle();
    focus.focus(window, cx);

    if let Some(path) = path {
      cx.defer_in(window, move |this, window, cx| {
        this.open_path(path, window, cx)
      });
    }

    Self {
      focus,
      renderer: Renderer::new(notify.clone()),
      notify,
      doc: None,
      next_generation: 1,
      show_sidebar: true,
      sidebar_width: SIDEBAR_DEFAULT_W,
      show_toolbar: true,
      sidebar_tab: SidebarTab::Pages,
      night: false,
      hand: false,
      search_input,
      page_input,
      thumb_scroll: UniformListScrollHandle::new(),
      recent: load_recent(),
      title: String::new(),
      _subscriptions: subscriptions,
      _dialog_subscription: None,
    }
  }

  // ----- document lifecycle -------------------------------------------------

  fn prompt_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
    let paths = cx.prompt_for_paths(PathPromptOptions {
      files: true,
      directories: false,
      multiple: false,
      prompt: Some("Open PDF".into()),
    });
    cx.spawn_in(window, async move |this, cx| {
      if let Ok(Ok(Some(paths))) = paths.await
        && let Some(path) = paths.into_iter().next()
      {
        this
          .update_in(cx, |this, window, cx| this.open_path(path, window, cx))
          .ok();
      }
    })
    .detach();
  }

  fn open_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
    match std::fs::read(&path) {
      Ok(data) => self.open_data(path, Arc::new(data), "", window, cx),
      Err(e) => self.show_error(
        format!("Could not read {}: {e}", path.display()),
        window,
        cx,
      ),
    }
  }

  fn open_data(
    &mut self,
    path: PathBuf,
    data: Arc<Vec<u8>>,
    password: &str,
    window: &mut Window,
    cx: &mut Context<Self>,
  ) {
    match Document::open(&path, data.clone(), password) {
      Ok(doc) => {
        self.close_document(window, cx);
        let generation = self.next_generation;
        self.next_generation += 1;
        self
          .renderer
          .set_document(generation, doc.data.clone(), doc.password.clone());
        let extractor = TextExtractor::spawn(
          generation,
          doc.data.clone(),
          doc.password.clone(),
          self.notify.clone(),
        );
        let n = doc.page_count();
        self.sidebar_tab = if doc.outline.is_empty() {
          SidebarTab::Pages
        } else {
          SidebarTab::Bookmarks
        };
        self.doc = Some(DocView {
          doc,
          generation,
          zoom: 1.0,
          fit: Fit::Width,
          rotation: 0,
          images: HashMap::new(),
          thumbs: HashMap::new(),
          in_flight: HashSet::new(),
          wanted_pages: Vec::new(),
          wanted_thumbs: Vec::new(),
          texts: (0..n).map(|_| None).collect(),
          texts_done: 0,
          extractor: Some(extractor),
          current_page: 0,
          offset: (0.0, 0.0),
          scroll_target: None,
          last_scroll_frame: None,
          kinetic: Kinetic::default(),
          view: (0.0, 0.0),
          origin: Point::default(),
          selection: None,
          search: Search::default(),
          hover_uri: None,
          cursor: CursorStyle::Arrow,
          drag: Drag::None,
          thumbs_follow: true,
          outline_open: HashSet::new(),
        });
        self.add_recent(&path);
        self.focus.focus(window, cx);
        cx.notify();
      }
      Err(OpenError::NeedsPassword) => {
        self.show_password_dialog(path, data, !password.is_empty(), window, cx)
      }
      Err(OpenError::Other(e)) => self.show_error(
        format!("Could not open {}: {e}", path.display()),
        window,
        cx,
      ),
    }
  }

  fn close_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
    if let Some(mut doc) = self.doc.take() {
      for image in doc.all_images() {
        cx.drop_image(image, Some(window));
      }
    }
    self.renderer.clear_document();
    cx.notify();
  }

  fn add_recent(&mut self, path: &Path) {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    self.recent.retain(|p| p != &path);
    self.recent.insert(0, path);
    self.recent.truncate(MAX_RECENT);
    save_recent(&self.recent);
  }

  fn show_error(&mut self, message: String, window: &mut Window, cx: &mut Context<Self>) {
    window.push_notification(Notification::error(message), cx);
  }

  fn show_password_dialog(
    &mut self,
    path: PathBuf,
    data: Arc<Vec<u8>>,
    wrong: bool,
    window: &mut Window,
    cx: &mut Context<Self>,
  ) {
    let input = cx.new(|cx| {
      InputState::new(window, cx)
        .masked(true)
        .placeholder("Password")
    });
    let name = file_name(&path);

    self._dialog_subscription = Some(cx.subscribe_in(&input, window, {
      let (path, data) = (path.clone(), data.clone());
      move |this, input, ev: &InputEvent, window, cx| {
        if let InputEvent::PressEnter { .. } = ev {
          let password = input.read(cx).value().to_string();
          window.close_dialog(cx);
          this.open_data(path.clone(), data.clone(), &password, window, cx);
        }
      }
    }));

    let entity = cx.entity();
    let first = std::cell::Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
      if first.replace(false) {
        input.focus_handle(cx).focus(window, cx);
      }
      let submit = {
        let (input, entity, path, data) =
          (input.clone(), entity.clone(), path.clone(), data.clone());
        move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut App| {
          let password = input.read(cx).value().to_string();
          window.close_dialog(cx);
          entity.update(cx, |this, cx| {
            this.open_data(path.clone(), data.clone(), &password, window, cx)
          });
        }
      };
      dialog
        .title("Password required")
        .w(px(420.0))
        .child(
          v_flex()
            .gap_3()
            .child(format!(
              "“{name}” is protected. Enter the password to open it."
            ))
            .when(wrong, |d| {
              d.child(
                div()
                  .text_color(cx.theme().danger)
                  .child("Incorrect password."),
              )
            })
            .child(Input::new(&input)),
        )
        .footer(
          h_flex()
            .w_full()
            .justify_end()
            .gap_2()
            .child(
              Button::new("pw-cancel")
                .label("Cancel")
                .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
              Button::new("pw-open")
                .primary()
                .label("Open")
                .on_click(submit),
            ),
        )
    });
  }

  fn show_properties(&mut self, window: &mut Window, cx: &mut Context<Self>) {
    let Some(doc) = &self.doc else { return };
    let mut rows: Vec<(SharedString, SharedString)> = doc
      .doc
      .properties
      .iter()
      .map(|(k, v)| {
        (
          (*k).into(),
          if v.is_empty() {
            "—".into()
          } else {
            v.clone().into()
          },
        )
      })
      .collect();
    let p = &doc.doc.pages[doc.current_page];
    rows.push((
      "Page size".into(),
      format!(
        "{:.0} × {:.0} pt ({:.1} × {:.1} in, {:.0} × {:.0} mm)",
        p.width,
        p.height,
        p.width / 72.0,
        p.height / 72.0,
        p.width / 72.0 * 25.4,
        p.height / 72.0 * 25.4
      )
      .into(),
    ));
    window.open_dialog(cx, move |dialog, _, cx| {
      let muted = cx.theme().muted_foreground;
      dialog
        .title("Document Properties")
        .w(px(600.0))
        .child(v_flex().gap_2().children(rows.iter().map(|(k, v)| {
          h_flex()
            .gap_4()
            .items_start()
            .child(
              div()
                .w(px(110.0))
                .flex_none()
                .text_color(muted)
                .child(k.clone()),
            )
            .child(div().flex_1().min_w_0().child(v.clone()))
        })))
    });
  }

  fn show_about(&mut self, window: &mut Window, cx: &mut Context<Self>) {
    window.open_dialog(cx, |dialog, _, cx| {
      dialog.title("About MyReader").w(px(380.0)).child(
        v_flex()
          .gap_2()
          .child("A fast PDF reader written in Rust.")
          .child(
            div()
              .text_color(cx.theme().muted_foreground)
              .child("Rendering by hayro · UI by GPUI and GPUI Kit"),
          ),
      )
    });
  }

  // ----- background results ---------------------------------------------

  fn poll_background(&mut self, cx: &mut Context<Self>) {
    let Some(doc) = &mut self.doc else {
      while self.renderer.try_recv().is_some() {}
      return;
    };

    while let Some(r) = self.renderer.try_recv() {
      if r.generation != doc.generation {
        continue;
      }
      doc.in_flight.remove(&r.key);
      let image = to_render_image(r.image);
      if r.key.thumbnail {
        if let Some((_, old)) = doc.thumbs.insert(r.key.page, (r.key, image)) {
          cx.drop_image(old, None);
        }
      } else {
        let entry = doc.images.entry(r.key.page).or_default();
        if let Some(pos) = entry.iter().position(|(k, _)| *k == r.key) {
          cx.drop_image(entry.remove(pos).1, None);
        }
        entry.push((r.key, image));
      }
    }

    let mut new_pages = Vec::new();
    if let Some(ex) = &doc.extractor {
      while let Ok(msg) = ex.results.try_recv() {
        if msg.generation == doc.generation && msg.page < doc.texts.len() {
          doc.texts[msg.page] = Some(msg.text);
          doc.texts_done += 1;
          new_pages.push(msg.page);
        }
      }
    }
    if !doc.search.needle.is_empty() {
      for page in new_pages {
        doc.collect_hits(page);
      }
      if doc.search.awaiting_first && !doc.search.hits.is_empty() {
        doc.search.awaiting_first = false;
        doc.select_hit(0);
      }
    }
    if doc.texts_done == doc.texts.len() {
      doc.extractor = None;
      doc.search.awaiting_first = false;
    }
  }

  fn sync_renderer(&mut self) {
    if let Some(doc) = &mut self.doc {
      let wanted: Vec<RenderKey> = doc
        .wanted_pages
        .iter()
        .chain(doc.wanted_thumbs.iter())
        .copied()
        .collect();
      self
        .renderer
        .sync(doc.generation, &wanted, &mut doc.in_flight);
    }
  }

  // ----- page canvas ------------------------------------------------------

  fn prepaint_pages(
    &mut self,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut Context<Self>,
  ) -> (Vec<Op>, CursorStyle) {
    let night = self.night;
    let Some(doc) = &mut self.doc else {
      return (Vec::new(), CursorStyle::Arrow);
    };
    doc.view = (bounds.size.width.as_f32(), bounds.size.height.as_f32());
    doc.origin = bounds.origin;
    if let Some(z) = doc.fit_zoom()
      && (z - doc.zoom).abs() > 0.002
    {
      doc.set_zoom(z, Pos::new(0.0, 0.0));
    }
    let l = doc.layout();
    doc.clamp_offset(&l);
    let now = Instant::now();
    let smooth = doc.animate_scroll(now);
    let kinetic = doc.animate_kinetic(now, &l);
    if smooth || kinetic {
      window.request_animation_frame();
    }

    let vh = doc.view.1;
    let to_window = |x: f32, y: f32, w: f32, h: f32| Bounds {
      origin: Point::new(bounds.origin.x + px(x), bounds.origin.y + px(y)),
      size: gpui_kit::size(px(w), px(h)),
    };

    let first = l.page_at(doc.offset.1);
    let mut last = first;
    let mut visible = Vec::new();
    for i in first..doc.doc.page_count() {
      if l.tops[i] > doc.offset.1 + vh {
        break;
      }
      last = i;
      visible.push(i);
    }
    // Render visible pages first (nearest to the middle first), then neighbours.
    let mid = doc.offset.1 + vh / 2.0;
    let mut order = visible.clone();
    order.sort_by(|a, b| {
      let da = (l.tops[*a] + l.sizes[*a].1 / 2.0 - mid).abs();
      let db = (l.tops[*b] + l.sizes[*b].1 / 2.0 - mid).abs();
      da.total_cmp(&db)
    });
    if last + 1 < doc.doc.page_count() {
      order.push(last + 1);
    }
    if first > 0 {
      order.push(first - 1);
    }

    let scale = window.scale_factor();
    let mut ops = Vec::new();
    let mut desired: HashMap<usize, RenderKey> = HashMap::new();
    doc.wanted_pages.clear();
    for &i in &order {
      let (dw, dh) = doc.geom(i).display_size();
      let s = (doc.zoom * scale).min(8192.0 / dw.max(dh));
      let key = RenderKey {
        page: i,
        scale_milli: (s * 1000.0).round() as u32,
        rotation: doc.rotation,
        invert: night,
        thumbnail: false,
      };
      desired.insert(i, key);
      if !doc
        .images
        .get(&i)
        .is_some_and(|v| v.iter().any(|(k, _)| *k == key))
      {
        doc.wanted_pages.push(key);
      }
      if !visible.contains(&i) {
        continue;
      }

      let (w, h) = l.sizes[i];
      let x = l.page_left(i) - doc.offset.0;
      let y = l.tops[i] - doc.offset.1;
      ops.push(Op::Quad(
        to_window(x + 2.0, y + 3.0, w, h),
        hsla(0.0, 0.0, 0.0, 0.3),
      ));
      let page_bounds = to_window(x, y, w, h);
      // Exact texture, else the closest one with the same orientation
      // (stretched until the sharp one arrives).
      let image = doc.images.get(&i).and_then(|v| {
        v.iter().find(|(k, _)| *k == key).or_else(|| {
          v.iter()
            .filter(|(k, _)| k.rotation == key.rotation && k.invert == key.invert)
            .min_by_key(|(k, _)| k.scale_milli.abs_diff(key.scale_milli))
        })
      });
      match image {
        Some((_, img)) => ops.push(Op::Image(page_bounds, img.clone())),
        None => ops.push(Op::Quad(
          page_bounds,
          if night {
            hsla(0.0, 0.0, 0.1, 1.0)
          } else {
            hsla(0.0, 0.0, 1.0, 1.0)
          },
        )),
      }

      let geom = doc.geom(i);
      let zoom = doc.zoom;
      let rect_to_window = |r: Rect| {
        let d = geom.rect_to_display(r);
        to_window(
          x + d.left() * zoom,
          y + d.top() * zoom,
          d.width() * zoom,
          d.height() * zoom,
        )
      };
      for (h, hit) in doc
        .search
        .hits
        .iter()
        .enumerate()
        .filter(|(_, h)| h.page == i)
      {
        let color = if doc.search.current == Some(h) {
          hsla(25.0 / 360.0, 1.0, 0.5, 0.55)
        } else {
          hsla(50.0 / 360.0, 1.0, 0.5, 0.4)
        };
        for r in &hit.rects {
          ops.push(Op::Quad(rect_to_window(*r), color));
        }
      }
      if let Some(sel) = doc.selection.filter(|s| s.page == i)
        && let Some(Some(text)) = doc.texts.get(i)
      {
        for r in text.range_rects(sel.range()) {
          ops.push(Op::Quad(
            rect_to_window(r),
            hsla(210.0 / 360.0, 0.9, 0.5, 0.3),
          ));
        }
      }
    }

    // Scrollbars.
    let (vbar, hbar) = doc.scrollbars(&l);
    let dragging_v = matches!(doc.drag, Drag::ScrollV { .. });
    let dragging_h = matches!(doc.drag, Drag::ScrollH { .. });
    for (bar, active) in [(vbar, dragging_v), (hbar, dragging_h)] {
      if let Some(bar) = bar {
        let t = bar.thumb;
        let alpha = if active { 0.75 } else { 0.5 };
        ops.push(Op::Quad(
          to_window(t.left(), t.top(), t.width(), t.height()),
          hsla(0.0, 0.0, 0.85, alpha),
        ));
      }
    }

    // Release textures far from the viewport, and stale resolutions once the
    // sharp texture for the current zoom has arrived.
    let keep = first.saturating_sub(4)..last + 5;
    let mut released = Vec::new();
    doc.images.retain(|p, v| {
      let k = keep.contains(p);
      if !k {
        released.extend(v.drain(..).map(|(_, i)| i));
      }
      k
    });
    for (p, key) in &desired {
      if let Some(v) = doc.images.get_mut(p)
        && v.iter().any(|(k, _)| k == key)
      {
        v.retain(|(k, img)| {
          let k = k == key;
          if !k {
            released.push(img.clone());
          }
          k
        });
      }
    }
    for image in released {
      cx.drop_image(image, Some(window));
    }

    // Track the current page.
    let probe = doc.offset.1 + vh * 0.35;
    let page = l.page_at(probe);
    if page != doc.current_page {
      doc.current_page = page;
      doc.thumbs_follow = true;
      cx.notify();
    }

    let cursor = doc.cursor;
    self.sync_renderer();
    (ops, cursor)
  }

  fn local(doc: &DocView, p: Point<Pixels>) -> Pos {
    Pos::new((p.x - doc.origin.x).as_f32(), (p.y - doc.origin.y).as_f32())
  }

  fn on_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
    self.focus.focus(window, cx);
    let hand = self.hand;
    let Some(doc) = &mut self.doc else { return };
    doc.stop_scroll();
    let local = Self::local(doc, ev.position);
    let l = doc.layout();

    if ev.button == MouseButton::Left {
      let (vbar, hbar) = doc.scrollbars(&l);
      if let Some(bar) = vbar.filter(|b| b.track.contains(local)) {
        let grab = if bar.thumb.contains(local) {
          local.y - bar.thumb.top()
        } else {
          bar.thumb.height() / 2.0
        };
        doc.drag = Drag::ScrollV { grab };
        drag_scrollbar(doc, &l, local, true, grab);
        cx.notify();
        return;
      }
      if let Some(bar) = hbar.filter(|b| b.track.contains(local)) {
        let grab = if bar.thumb.contains(local) {
          local.x - bar.thumb.left()
        } else {
          bar.thumb.width() / 2.0
        };
        doc.drag = Drag::ScrollH { grab };
        drag_scrollbar(doc, &l, local, false, grab);
        cx.notify();
        return;
      }
    }

    if ev.button == MouseButton::Middle || (hand && ev.button == MouseButton::Left) {
      doc.drag = Drag::Pan { last: local };
      doc.cursor = CursorStyle::ClosedHand;
      cx.notify();
      return;
    }
    if ev.button != MouseButton::Left {
      return;
    }

    match doc.hit_page(&l, local) {
      Some((i, p)) => {
        if let Some(target) = doc.link_at(i, p) {
          doc.drag = Drag::Link {
            start: local,
            target,
          };
          return;
        }
        let Some(Some(text)) = doc.texts.get(i) else {
          doc.selection = None;
          cx.notify();
          return;
        };
        if ev.click_count >= 2 {
          if let Some(g) = text.glyph_near(p, 4.0) {
            let w = text.word_at(g);
            doc.selection = Some(Selection {
              page: i,
              anchor: w.start,
              head: w.end - 1,
            });
          }
        } else {
          doc.selection = text.glyph_near(p, 40.0).map(|g| Selection {
            page: i,
            anchor: g,
            head: g,
          });
          doc.drag = Drag::Select;
        }
      }
      None => doc.selection = None,
    }
    cx.notify();
  }

  fn on_mouse_move(&mut self, ev: &MouseMoveEvent, hovered: bool, cx: &mut Context<Self>) {
    let hand = self.hand;
    let Some(doc) = &mut self.doc else { return };
    let local = Self::local(doc, ev.position);
    let l = doc.layout();

    match doc.drag.clone() {
      Drag::Select => {
        if let Some(sel) = doc.selection {
          let p = doc.to_page(&l, sel.page, local);
          if let Some(Some(text)) = doc.texts.get(sel.page)
            && let Some(g) = text.glyph_near(p, f32::INFINITY)
            && let Some(sel) = doc.selection.as_mut()
          {
            sel.head = g;
          }
        }
        // Auto-scroll when dragging past the top/bottom edge.
        if local.y < 0.0 {
          doc.offset.1 += local.y * 0.5;
        } else if local.y > doc.view.1 {
          doc.offset.1 += (local.y - doc.view.1) * 0.5;
        }
        doc.clamp_offset(&l);
        cx.notify();
      }
      Drag::Pan { last } => {
        doc.offset.0 -= local.x - last.x;
        doc.offset.1 -= local.y - last.y;
        doc.clamp_offset(&l);
        doc.drag = Drag::Pan { last: local };
        cx.notify();
      }
      Drag::ScrollV { grab } => {
        drag_scrollbar(doc, &l, local, true, grab);
        cx.notify();
      }
      Drag::ScrollH { grab } => {
        drag_scrollbar(doc, &l, local, false, grab);
        cx.notify();
      }
      Drag::Link { start, .. } => {
        if (local.x - start.x).abs() + (local.y - start.y).abs() > 6.0 {
          doc.drag = Drag::None;
        }
      }
      Drag::None => {
        // Hover feedback: cursor shape and link preview in the status bar.
        let (mut cursor, mut uri) = (CursorStyle::Arrow, None);
        if hovered && let Some((i, p)) = doc.hit_page(&l, local) {
          if let Some(target) = doc.link_at(i, p) {
            cursor = CursorStyle::PointingHand;
            uri = Some(match target {
              LinkTarget::Uri(u) => u,
              LinkTarget::Page { page, .. } => format!("Go to page {}", page + 1),
            });
          } else if hand {
            cursor = CursorStyle::OpenHand;
          } else if doc
            .texts
            .get(i)
            .and_then(|t| t.as_ref())
            .is_some_and(|t| t.glyph_near(p, 2.0).is_some())
          {
            cursor = CursorStyle::IBeam;
          }
        } else if hovered && hand {
          cursor = CursorStyle::OpenHand;
        }
        if cursor != doc.cursor || uri != doc.hover_uri {
          doc.cursor = cursor;
          doc.hover_uri = uri;
          cx.notify();
        }
      }
    }
  }

  fn on_mouse_up(&mut self, ev: &MouseUpEvent, cx: &mut Context<Self>) {
    let Some(doc) = &mut self.doc else { return };
    let drag = std::mem::replace(&mut doc.drag, Drag::None);
    if matches!(drag, Drag::None) {
      return;
    }
    if doc.cursor == CursorStyle::ClosedHand {
      doc.cursor = CursorStyle::OpenHand;
    }
    if let Drag::Link { target, .. } = drag
      && ev.button == MouseButton::Left
    {
      self.follow(target, cx);
    }
    cx.notify();
  }

  fn on_scroll(&mut self, ev: &ScrollEvent, cx: &mut Context<Self>) {
    let Some(doc) = &mut self.doc else { return };
    // Mouse wheels report lines (animate); touchpads report exact pixels
    // that track the fingers 1:1, and coast on after the fingers lift.
    let smooth = matches!(ev.delta, ScrollDelta::Lines(_));
    let delta = ev.delta.pixel_delta(px(WHEEL_LINE));
    let (mut dx, mut dy) = (delta.x.as_f32(), delta.y.as_f32());
    if ev.modifiers.control {
      let local = Self::local(doc, ev.position);
      doc.fit = Fit::None;
      doc.set_zoom(doc.zoom * (dy * 0.003).exp(), local);
    } else {
      if ev.modifiers.shift && dx == 0.0 {
        (dx, dy) = (dy, 0.0);
      }
      if smooth {
        doc.scroll_by_smooth(-dx, -dy);
      } else {
        doc.scroll_target = None;
        doc.kinetic.record(Instant::now(), -dx, -dy);
        doc.offset.0 -= dx;
        doc.offset.1 -= dy;
        let l = doc.layout();
        doc.clamp_offset(&l);
      }
    }
    cx.notify();
  }

  fn follow(&mut self, target: LinkTarget, cx: &mut Context<Self>) {
    match target {
      LinkTarget::Page { page, y } => {
        if let Some(doc) = &mut self.doc {
          doc.go_to(page, y);
        }
      }
      LinkTarget::Uri(uri) => {
        if is_safe_uri(&uri) {
          cx.open_url(&uri);
        }
      }
    }
    cx.notify();
  }

  // ----- commands ---------------------------------------------------------

  fn with_doc(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut DocView)) {
    if let Some(doc) = &mut self.doc {
      f(doc);
      cx.notify();
    }
  }

  fn zoom_by_step(&mut self, up: bool, cx: &mut Context<Self>) {
    self.with_doc(cx, |doc| {
      let z = if up {
        ZOOM_STEPS
          .iter()
          .copied()
          .find(|s| *s > doc.zoom + 0.005)
          .unwrap_or(MAX_ZOOM)
      } else {
        ZOOM_STEPS
          .iter()
          .rev()
          .copied()
          .find(|s| *s < doc.zoom - 0.005)
          .unwrap_or(MIN_ZOOM)
      };
      doc.fit = Fit::None;
      doc.set_zoom(z, Pos::new(doc.view.0 / 2.0, 0.0));
    });
  }

  fn set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
    self.with_doc(cx, |doc| {
      doc.fit = Fit::None;
      doc.set_zoom(zoom, Pos::new(doc.view.0 / 2.0, 0.0));
    });
  }

  fn set_fit(&mut self, fit: Fit, cx: &mut Context<Self>) {
    self.with_doc(cx, |doc| doc.fit = fit);
  }

  fn rotate(&mut self, dir: i8, cx: &mut Context<Self>) {
    self.with_doc(cx, |doc| {
      let page = doc.current_page;
      doc.rotation = (doc.rotation as i8 + dir).rem_euclid(4) as u8;
      doc.go_to_page(page);
      doc.finish_scroll();
    });
  }

  fn scroll_by(&mut self, dy: f32, screens: f32, cx: &mut Context<Self>) {
    self.with_doc(cx, |doc| {
      doc.scroll_by_smooth(0.0, dy + doc.view.1 * screens);
    });
  }

  fn copy_selection(&mut self, cx: &mut Context<Self>) {
    if let Some(text) = self.doc.as_ref().and_then(|d| d.selected_text()) {
      cx.write_to_clipboard(ClipboardItem::new_string(text));
    }
  }

  fn select_all(&mut self, cx: &mut Context<Self>) {
    self.with_doc(cx, |doc| {
      let page = doc.current_page;
      if let Some(Some(text)) = doc.texts.get(page)
        && !text.glyphs.is_empty()
      {
        doc.selection = Some(Selection {
          page,
          anchor: 0,
          head: text.glyphs.len() - 1,
        });
      }
    });
  }

  fn search_step(&mut self, forward: bool, cx: &mut Context<Self>) {
    let query = self.search_input.read(cx).value().to_string();
    self.with_doc(cx, |doc| {
      if doc.search.needle.is_empty() {
        doc.run_search(&query);
      } else {
        doc.search_step(forward);
      }
    });
  }

  // ----- rendering --------------------------------------------------------

  fn sync_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
    let Some(doc) = &self.doc else { return };
    let want = (doc.current_page + 1).to_string();
    let focused = self.page_input.focus_handle(cx).is_focused(window);
    if !focused && self.page_input.read(cx).value().as_ref() != want {
      self
        .page_input
        .update(cx, |s, cx| s.set_value(want, window, cx));
    }
  }

  fn update_title(&mut self, window: &mut Window) {
    let title = match &self.doc {
      Some(d) => match d.doc.title() {
        Some(t) => format!("{t} — {} — MyReader", d.doc.file_name()),
        None => format!("{} — MyReader", d.doc.file_name()),
      },
      None => "MyReader".to_string(),
    };
    if title != self.title {
      window.set_window_title(&title);
      self.title = title;
    }
  }

  fn render_title_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
    let has_doc = self.doc.is_some();
    let focus = self.focus.clone();
    let entity = cx.entity();
    let recent = self.recent.clone();
    let (sidebar, toolbar, night, hand) =
      (self.show_sidebar, self.show_toolbar, self.night, self.hand);
    let fullscreen = window.is_fullscreen();
    let title = self.title.clone();

    let menu =
      |id: &'static str, label: &'static str| Button::new(id).label(label).ghost().xsmall();

    TitleBar::new().child(
      h_flex()
        .w_full()
        .gap_1()
        .child(
          div()
            .pr_2()
            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
            .child("MyReader"),
        )
        .child(menu("menu-file", "File").dropdown_menu({
          let focus = focus.clone();
          move |m, window, cx| {
            let recent = recent.clone();
            let entity = entity.clone();
            m.action_context(focus.clone())
              .menu("Open…", Box::new(Open))
              .submenu("Open Recent", window, cx, move |mut m, window, _| {
                if recent.is_empty() {
                  m = m.item(PopupMenuItem::new("No recent files").disabled(true));
                }
                for path in &recent {
                  let p = path.clone();
                  m = m.item(PopupMenuItem::new(file_name(path)).on_click(
                    window.listener_for(&entity, move |this, _, window, cx| {
                      this.open_path(p.clone(), window, cx)
                    }),
                  ));
                }
                m
              })
              .menu_with_disabled("Close", Box::new(CloseDocument), !has_doc)
              .separator()
              .menu_with_disabled("Document Properties…", Box::new(Properties), !has_doc)
              .separator()
              .menu("Quit", Box::new(Quit))
          }
        }))
        .child(menu("menu-edit", "Edit").dropdown_menu({
          let focus = focus.clone();
          move |m, _, _| {
            m.action_context(focus.clone())
              .menu_with_disabled("Copy", Box::new(CopySelection), !has_doc)
              .menu_with_disabled("Select All (Page)", Box::new(SelectAll), !has_doc)
              .separator()
              .menu_with_disabled("Find…", Box::new(Find), !has_doc)
              .menu_with_disabled("Find Next", Box::new(FindNext), !has_doc)
              .menu_with_disabled("Find Previous", Box::new(FindPrevious), !has_doc)
          }
        }))
        .child(menu("menu-view", "View").dropdown_menu({
          let focus = focus.clone();
          move |m, _, _| {
            m.action_context(focus.clone())
              .menu_with_disabled("Zoom In", Box::new(ZoomIn), !has_doc)
              .menu_with_disabled("Zoom Out", Box::new(ZoomOut), !has_doc)
              .menu_with_disabled("Actual Size", Box::new(ActualSize), !has_doc)
              .menu_with_disabled("Fit Page", Box::new(FitPage), !has_doc)
              .menu_with_disabled("Fit Width", Box::new(FitWidth), !has_doc)
              .separator()
              .menu_with_disabled("Rotate Clockwise", Box::new(RotateClockwise), !has_doc)
              .menu_with_disabled(
                "Rotate Counterclockwise",
                Box::new(RotateCounterclockwise),
                !has_doc,
              )
              .separator()
              .menu_with_check("Toolbar", toolbar, Box::new(ToggleToolbar))
              .menu_with_check("Sidebar", sidebar, Box::new(ToggleSidebar))
              .menu_with_check("Night Mode", night, Box::new(ToggleNightMode))
              .menu_with_check("Hand Tool", hand, Box::new(ToggleHandTool))
              .menu_with_check("Full Screen", fullscreen, Box::new(ToggleFullscreen))
          }
        }))
        .child(menu("menu-go", "Go").dropdown_menu({
          let focus = focus.clone();
          move |m, _, _| {
            m.action_context(focus.clone())
              .menu_with_disabled("First Page", Box::new(FirstPage), !has_doc)
              .menu_with_disabled("Previous Page", Box::new(PrevPage), !has_doc)
              .menu_with_disabled("Next Page", Box::new(NextPage), !has_doc)
              .menu_with_disabled("Last Page", Box::new(LastPage), !has_doc)
              .separator()
              .menu_with_disabled("Go to Page…", Box::new(GoToPage), !has_doc)
          }
        }))
        .child(menu("menu-help", "Help").dropdown_menu({
          let focus = focus.clone();
          move |m, _, _| {
            m.action_context(focus.clone())
              .menu("About MyReader", Box::new(About))
          }
        }))
        .child(
          div()
            .flex_1()
            .min_w_0()
            .text_center()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .truncate()
            .child(title),
        ),
    )
  }

  fn render_toolbar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
    let theme = cx.theme();
    let (border, muted) = (theme.border, theme.muted_foreground);
    let has_doc = self.doc.is_some();
    let (current, n, zoom, fit) = match &self.doc {
      Some(d) => (d.current_page, d.doc.page_count(), d.zoom, d.fit),
      None => (0, 0, 1.0, Fit::None),
    };
    let search_status = self
      .doc
      .as_ref()
      .filter(|d| !d.search.needle.is_empty())
      .map(|d| match d.search.current {
        Some(c) => format!("{} of {}", c + 1, d.search.hits.len()),
        None if d.extractor.is_some() => "searching…".into(),
        None => "no matches".into(),
      });
    let entity = cx.entity();
    let focus = self.focus.clone();

    let icon_button = |id: &'static str, icon: IconName| Button::new(id).icon(icon).ghost().small();
    let zoom_label = match fit {
      Fit::Width => format!("Fit Width · {:.0}%", zoom * 100.0),
      Fit::Page => format!("Fit Page · {:.0}%", zoom * 100.0),
      Fit::None => format!("{:.0}%", zoom * 100.0),
    };

    h_flex()
      .w_full()
      .px_2()
      .py_1()
      .gap_1()
      .border_b_1()
      .border_color(border)
      .child(
        icon_button("open", IconName::FolderOpen)
          .tooltip_with_action("Open…", &Open, None)
          .on_click(cx.listener(|this, _, window, cx| this.prompt_open(window, cx))),
      )
      .child(
        icon_button("sidebar", IconName::PanelLeft)
          .selected(self.show_sidebar)
          .tooltip_with_action("Sidebar", &ToggleSidebar, None)
          .on_click(cx.listener(|this, _, _, cx| {
            this.show_sidebar = !this.show_sidebar;
            cx.notify();
          })),
      )
      .child(separator(border))
      .child(
        icon_button("prev", IconName::ChevronUp)
          .disabled(!has_doc || current == 0)
          .tooltip_with_action("Previous page", &PrevPage, Some(PAGE_CONTEXT))
          .on_click(cx.listener(|this, _, _, cx| {
            this.with_doc(cx, |d| d.go_to_page(d.current_page.saturating_sub(1)))
          })),
      )
      .child(
        icon_button("next", IconName::ChevronDown)
          .disabled(!has_doc || current + 1 >= n)
          .tooltip_with_action("Next page", &NextPage, Some(PAGE_CONTEXT))
          .on_click(
            cx.listener(|this, _, _, cx| this.with_doc(cx, |d| d.go_to_page(d.current_page + 1))),
          ),
      )
      .child(
        div()
          .w(px(56.0))
          .child(Input::new(&self.page_input).small().disabled(!has_doc)),
      )
      .child(div().text_sm().text_color(muted).child(format!("/ {n}")))
      .child(separator(border))
      .child(
        icon_button("zoom-out", IconName::ZoomOut)
          .disabled(!has_doc)
          .tooltip_with_action("Zoom out", &ZoomOut, None)
          .on_click(cx.listener(|this, _, _, cx| this.zoom_by_step(false, cx))),
      )
      .child(
        Button::new("zoom-menu")
          .label(zoom_label)
          .ghost()
          .small()
          .disabled(!has_doc)
          .dropdown_menu(move |mut m, window, _| {
            m = m
              .action_context(focus.clone())
              .menu_with_check("Fit Width", fit == Fit::Width, Box::new(FitWidth))
              .menu_with_check("Fit Page", fit == Fit::Page, Box::new(FitPage))
              .separator();
            for z in ZOOM_STEPS.iter().copied().filter(|z| *z >= 0.25) {
              let checked = fit == Fit::None && (zoom - z).abs() < 0.001;
              m = m.item(
                PopupMenuItem::new(format!("{:.0}%", z * 100.0))
                  .checked(checked)
                  .on_click(
                    window.listener_for(&entity, move |this, _, _, cx| this.set_zoom(z, cx)),
                  ),
              );
            }
            m
          }),
      )
      .child(
        icon_button("zoom-in", IconName::ZoomIn)
          .disabled(!has_doc)
          .tooltip_with_action("Zoom in", &ZoomIn, None)
          .on_click(cx.listener(|this, _, _, cx| this.zoom_by_step(true, cx))),
      )
      .child(separator(border))
      .child(
        icon_button("rotate-ccw", IconName::RotateCcw)
          .disabled(!has_doc)
          .tooltip_with_action("Rotate counterclockwise", &RotateCounterclockwise, None)
          .on_click(cx.listener(|this, _, _, cx| this.rotate(-1, cx))),
      )
      .child(
        icon_button("rotate-cw", IconName::RotateCw)
          .disabled(!has_doc)
          .tooltip_with_action("Rotate clockwise", &RotateClockwise, None)
          .on_click(cx.listener(|this, _, _, cx| this.rotate(1, cx))),
      )
      .child(separator(border))
      .child(
        icon_button("tool-select", IconName::TextCursor)
          .selected(!self.hand)
          .tooltip("Text selection tool")
          .on_click(cx.listener(|this, _, _, cx| {
            this.hand = false;
            cx.notify();
          })),
      )
      .child(
        icon_button("tool-hand", IconName::Hand)
          .selected(self.hand)
          .tooltip_with_action("Hand tool (drag to scroll)", &ToggleHandTool, None)
          .on_click(cx.listener(|this, _, _, cx| {
            this.hand = true;
            cx.notify();
          })),
      )
      .child(
        icon_button("night", IconName::Moon)
          .selected(self.night)
          .tooltip_with_action("Night mode", &ToggleNightMode, None)
          .on_click(cx.listener(|this, _, _, cx| {
            this.night = !this.night;
            cx.notify();
          })),
      )
      .child(div().flex_1())
      .when_some(search_status, |d, s| {
        d.child(div().text_sm().text_color(muted).child(s))
      })
      .child(
        div().w(px(240.0)).child(
          Input::new(&self.search_input)
            .small()
            .prefix(Icon::new(IconName::Search).small())
            .disabled(!has_doc),
        ),
      )
      .child(
        icon_button("find-prev", IconName::ChevronUp)
          .disabled(!has_doc)
          .tooltip_with_action("Previous match", &FindPrevious, None)
          .on_click(cx.listener(|this, _, _, cx| this.search_step(false, cx))),
      )
      .child(
        icon_button("find-next", IconName::ChevronDown)
          .disabled(!has_doc)
          .tooltip_with_action("Next match", &FindNext, None)
          .on_click(cx.listener(|this, _, _, cx| this.search_step(true, cx))),
      )
  }

  fn render_sidebar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
    let theme = cx.theme();
    let (border, bg, muted) = (theme.sidebar_border, theme.sidebar, theme.muted_foreground);
    let tab = self.sidebar_tab;
    let tab_button = |id: &'static str, label: &'static str, t: SidebarTab| {
      Button::new(id)
        .label(label)
        .ghost()
        .xsmall()
        .selected(tab == t)
    };

    let body: AnyElement = match tab {
      SidebarTab::Pages => {
        let Some(doc) = &mut self.doc else {
          return div();
        };
        if std::mem::take(&mut doc.thumbs_follow) {
          self
            .thumb_scroll
            .scroll_to_item(doc.current_page, ScrollStrategy::Center);
        }
        uniform_list(
          "thumbs",
          doc.doc.page_count(),
          cx.processor(|this, range: Range<usize>, window, cx| {
            this.render_thumbs(range, window, cx)
          }),
        )
        .track_scroll(&self.thumb_scroll)
        .size_full()
        .into_any_element()
      }
      SidebarTab::Bookmarks => {
        let Some(doc) = &self.doc else { return div() };
        if doc.doc.outline.is_empty() {
          div()
            .p_3()
            .text_sm()
            .text_color(muted)
            .child("This document has no bookmarks.")
            .into_any_element()
        } else {
          let mut rows = Vec::new();
          collect_outline_rows(
            &doc.doc.outline,
            &mut Vec::new(),
            &doc.outline_open,
            &mut rows,
          );
          let elements: Vec<AnyElement> = rows
            .into_iter()
            .map(|(path, depth, item)| {
              self.render_outline_row(path, depth, item, &doc.outline_open, cx)
            })
            .collect();
          div()
            .id("outline")
            .size_full()
            .overflow_y_scroll()
            .p_1()
            .children(elements)
            .into_any_element()
        }
      }
    };

    v_flex()
      .w(px(self.sidebar_width))
      .h_full()
      .flex_none()
      .bg(bg)
      .child(
        h_flex()
          .p_1()
          .gap_1()
          .border_b_1()
          .border_color(border)
          .child(
            tab_button("tab-pages", "Pages", SidebarTab::Pages).on_click(cx.listener(
              |this, _, _, cx| {
                this.sidebar_tab = SidebarTab::Pages;
                if let Some(d) = &mut this.doc {
                  d.thumbs_follow = true;
                }
                cx.notify();
              },
            )),
          )
          .child(
            tab_button("tab-bookmarks", "Bookmarks", SidebarTab::Bookmarks).on_click(cx.listener(
              |this, _, _, cx| {
                this.sidebar_tab = SidebarTab::Bookmarks;
                cx.notify();
              },
            )),
          ),
      )
      .child(div().flex_1().min_h_0().child(body))
  }

  fn render_outline_row(
    &self,
    path: Vec<usize>,
    depth: usize,
    item: &OutlineItem,
    open: &HashSet<Vec<usize>>,
    cx: &mut Context<Self>,
  ) -> AnyElement {
    let hover = cx.theme().list_hover;
    let id: SharedString = format!("ol-{path:?}").into();
    let has_children = !item.children.is_empty();
    let is_open = open.contains(&path);
    let target = item.target.clone();
    let title: SharedString = if item.title.is_empty() {
      "(untitled)".into()
    } else {
      item.title.clone().into()
    };

    let toggle = {
      let path = path.clone();
      div()
        .id(SharedString::from(format!("olt-{path:?}")))
        .w(px(16.0))
        .flex_none()
        .when(has_children, |d| {
          d.child(
            Icon::new(if is_open {
              IconName::ChevronDown
            } else {
              IconName::ChevronRight
            })
            .xsmall(),
          )
          .on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            if let Some(doc) = &mut this.doc
              && !doc.outline_open.remove(&path)
            {
              doc.outline_open.insert(path.clone());
            }
            cx.notify();
          }))
        })
    };

    h_flex()
      .id(id)
      .w_full()
      .pl(px(4.0 + depth as f32 * 14.0))
      .pr_1()
      .py(px(3.0))
      .gap_1()
      .rounded_sm()
      .text_sm()
      .cursor_pointer()
      .hover(move |s| s.bg(hover))
      .child(toggle)
      .child(div().flex_1().min_w_0().truncate().child(title))
      .on_click(cx.listener(move |this, _, _, cx| {
        if let Some(target) = target.clone() {
          this.follow(target, cx);
        }
      }))
      .into_any_element()
  }

  /// Thumbnail box size; thumbnails grow with the sidebar.
  fn thumb_size(&self) -> (f32, f32) {
    let w = (self.sidebar_width - THUMB_PADDING).max(60.0);
    (w, w * 1.25)
  }

  /// The drag handle on the sidebar's right edge.
  fn render_sidebar_handle(&self, cx: &mut Context<Self>) -> impl IntoElement {
    let theme = cx.theme();
    let (border, hover) = (theme.sidebar_border, theme.primary);
    div()
      .id("sidebar-resize")
      .w(px(4.0))
      .h_full()
      .flex_none()
      .bg(border)
      .cursor(CursorStyle::ResizeLeftRight)
      .hover(move |s| s.bg(hover.opacity(0.6)))
      .on_drag(SidebarResize, |_, _, _, cx| cx.new(|_| EmptyView))
      .on_click(cx.listener(|this, ev: &ClickEvent, _, cx| {
        // Double-click restores the default width.
        if ev.click_count() >= 2 {
          this.sidebar_width = SIDEBAR_DEFAULT_W;
          cx.notify();
        }
      }))
  }

  fn render_thumbs(
    &mut self,
    range: Range<usize>,
    window: &mut Window,
    cx: &mut Context<Self>,
  ) -> Vec<AnyElement> {
    let night = self.night;
    let (thumb_w, thumb_h) = self.thumb_size();
    let scale = window.scale_factor();
    let theme = cx.theme();
    let (active, hover, muted) = (theme.list_active, theme.list_hover, theme.muted_foreground);
    let Some(doc) = &mut self.doc else {
      return Vec::new();
    };

    doc.wanted_thumbs.clear();
    let mut items = Vec::new();
    for i in range.clone() {
      let (dw, dh) = doc.geom(i).display_size();
      let s = (thumb_w / dw).min(thumb_h / dh);
      let key = RenderKey {
        page: i,
        scale_milli: (s * scale * 1000.0).round() as u32,
        rotation: doc.rotation,
        invert: night,
        thumbnail: true,
      };
      let image = match doc.thumbs.get(&i) {
        Some((k, img)) => {
          if *k != key {
            doc.wanted_thumbs.push(key);
          }
          Some(img.clone())
        }
        None => {
          doc.wanted_thumbs.push(key);
          None
        }
      };

      let page = div()
        .w(px(dw * s))
        .h(px(dh * s))
        .bg(if night { rgb(0x1a1a1a) } else { rgb(0xffffff) })
        .shadow_sm()
        .when_some(image, |d, data| d.child(img(data).size_full()));
      items.push(
        v_flex()
          .id(("thumb", i))
          .w_full()
          .h(px(thumb_h + THUMB_LABEL))
          .items_center()
          .justify_center()
          .gap_1()
          .rounded_md()
          .when(i == doc.current_page, |d| d.bg(active))
          .hover(move |s| s.bg(hover))
          .cursor_pointer()
          .on_click(cx.listener(move |this, _, _, cx| this.with_doc(cx, |d| d.go_to_page(i))))
          .child(page)
          .child(div().text_xs().text_color(muted).child((i + 1).to_string()))
          .into_any_element(),
      );
    }

    // Free thumbnails far outside the visible range.
    let keep = range.start.saturating_sub(40)..range.end + 40;
    let mut released = Vec::new();
    doc.thumbs.retain(|p, (_, img)| {
      let k = keep.contains(p);
      if !k {
        released.push(img.clone());
      }
      k
    });
    for image in released {
      cx.drop_image(image, Some(window));
    }
    self.sync_renderer();
    items
  }

  fn render_pages(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
    let night = self.night;
    let bg: Hsla = if night {
      rgb(0x1b1b1b).into()
    } else {
      rgb(0x525659).into()
    };
    let focus = self.focus.clone();

    let content: AnyElement = if self.doc.is_some() {
      let entity = cx.entity();
      let paint_entity = entity.clone();
      canvas(
        move |bounds, window, cx| {
          let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
          let (ops, cursor) = entity.update(cx, |this, cx| this.prepaint_pages(bounds, window, cx));
          (ops, cursor, hitbox)
        },
        move |bounds, (ops, cursor, hitbox): (Vec<Op>, CursorStyle, Hitbox), window, _cx| {
          window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for op in ops {
              match op {
                Op::Quad(b, color) => window.paint_quad(fill(b, color)),
                Op::Image(b, image) => {
                  let _ = window.paint_image(b, b, Corners::default(), image, 0, false);
                }
              }
            }
          });
          window.set_cursor_style(cursor, &hitbox);
          register_mouse_handlers(&paint_entity, hitbox, window);
        },
      )
      .size_full()
      .into_any_element()
    } else {
      self.render_welcome(cx).into_any_element()
    };

    div()
      .id("pages")
      .key_context(PAGE_CONTEXT)
      .track_focus(&self.focus)
      .flex_1()
      .min_w_0()
      .h_full()
      .relative()
      .overflow_hidden()
      .bg(bg)
      .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
        if let Some(path) = paths.paths().first() {
          this.open_path(path.clone(), window, cx);
        }
      }))
      .child(content)
      .context_menu(move |m, _, _| {
        m.action_context(focus.clone())
          .menu("Copy", Box::new(CopySelection))
          .menu("Select All on Page", Box::new(SelectAll))
          .separator()
          .menu("Rotate Clockwise", Box::new(RotateClockwise))
          .menu("Rotate Counterclockwise", Box::new(RotateCounterclockwise))
          .separator()
          .menu("Document Properties…", Box::new(Properties))
      })
  }

  fn render_welcome(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
    let theme = cx.theme();
    let (fg, card, border, muted, hover) = (
      theme.foreground,
      theme.background,
      theme.border,
      theme.muted_foreground,
      theme.list_hover,
    );
    let recent: Vec<(usize, PathBuf)> = self.recent.iter().cloned().enumerate().collect();
    v_flex().size_full().items_center().justify_center().child(
      v_flex()
        .w(px(420.0))
        .p_6()
        .gap_3()
        .items_center()
        .rounded_lg()
        .bg(card)
        .text_color(fg)
        .border_1()
        .border_color(border)
        .shadow_lg()
        .child(
          div()
            .text_2xl()
            .font_weight(gpui_kit::FontWeight::BOLD)
            .child("MyReader"),
        )
        .child(
          div()
            .text_sm()
            .text_color(muted)
            .child("Open a PDF with Ctrl+O, or drop a file here."),
        )
        .child(
          Button::new("welcome-open")
            .primary()
            .icon(IconName::FolderOpen)
            .label("Open PDF…")
            .on_click(cx.listener(|this, _, window, cx| this.prompt_open(window, cx))),
        )
        .when(!recent.is_empty(), |d| {
          d.child(
            div()
              .pt_2()
              .text_sm()
              .font_weight(gpui_kit::FontWeight::SEMIBOLD)
              .child("Recent files"),
          )
          .children(recent.into_iter().map(|(i, path)| {
            // A wrapping row rather than a Button, so long file names break
            // onto several lines instead of overflowing the card.
            let full_path = path.display().to_string();
            div()
              .id(("recent", i))
              .w_full()
              .min_w_0()
              .px_3()
              .py_1()
              .rounded_md()
              .text_sm()
              .text_center()
              .cursor_pointer()
              .hover(move |s| s.bg(hover))
              .child(file_name(&path))
              .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(full_path.clone()).build(window, cx)
              })
              .on_click(
                cx.listener(move |this, _, window, cx| this.open_path(path.clone(), window, cx)),
              )
          }))
        }),
    )
  }

  fn render_status_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
    let theme = cx.theme();
    let (border, muted, link) = (theme.border, theme.muted_foreground, theme.link);
    let bar = h_flex()
      .w_full()
      .px_3()
      .py_1()
      .gap_3()
      .text_xs()
      .text_color(muted)
      .border_t_1()
      .border_color(border);
    let Some(doc) = &self.doc else {
      return bar.child("No document");
    };
    let p = &doc.doc.pages[doc.current_page];
    let right = if doc.extractor.is_some() {
      Some(format!(
        "Indexing text {}/{}",
        doc.texts_done,
        doc.texts.len()
      ))
    } else if doc.texts.iter().flatten().all(|t| t.glyphs.is_empty()) {
      Some("No text layer (scanned document?)".to_string())
    } else {
      None
    };
    bar
      .child(format!(
        "Page {} of {}",
        doc.current_page + 1,
        doc.doc.page_count()
      ))
      .child(format!("{:.0}%", doc.zoom * 100.0))
      .child(format!(
        "{:.0} × {:.0} mm",
        p.width / 72.0 * 25.4,
        p.height / 72.0 * 25.4
      ))
      .when_some(doc.hover_uri.clone(), |d, uri| {
        d.child(div().text_color(link).truncate().child(uri))
      })
      .child(div().flex_1())
      .when_some(right, |d, s| d.child(s))
  }
}

impl Render for Reader {
  fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
    self.sync_inputs(window, cx);
    self.update_title(window);
    let theme = cx.theme();
    let (bg, fg) = (theme.background, theme.foreground);

    v_flex()
      .size_full()
      .bg(bg)
      .text_color(fg)
      .key_context("Reader")
      .on_action(cx.listener(|this, _: &Open, window, cx| this.prompt_open(window, cx)))
      .on_action(cx.listener(|this, _: &CloseDocument, window, cx| this.close_document(window, cx)))
      .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom_by_step(true, cx)))
      .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom_by_step(false, cx)))
      .on_action(cx.listener(|this, _: &ActualSize, _, cx| this.set_zoom(1.0, cx)))
      .on_action(cx.listener(|this, _: &FitPage, _, cx| this.set_fit(Fit::Page, cx)))
      .on_action(cx.listener(|this, _: &FitWidth, _, cx| this.set_fit(Fit::Width, cx)))
      .on_action(cx.listener(|this, _: &RotateClockwise, _, cx| this.rotate(1, cx)))
      .on_action(cx.listener(|this, _: &RotateCounterclockwise, _, cx| this.rotate(-1, cx)))
      .on_action(cx.listener(|this, _: &NextPage, _, cx| {
        this.with_doc(cx, |d| d.go_to_page(d.current_page + 1))
      }))
      .on_action(cx.listener(|this, _: &PrevPage, _, cx| {
        this.with_doc(cx, |d| d.go_to_page(d.current_page.saturating_sub(1)))
      }))
      .on_action(cx.listener(|this, _: &FirstPage, _, cx| this.with_doc(cx, |d| d.go_to_page(0))))
      .on_action(
        cx.listener(|this, _: &LastPage, _, cx| this.with_doc(cx, |d| d.go_to_page(usize::MAX))),
      )
      .on_action(cx.listener(|this, _: &ScrollUp, _, cx| this.scroll_by(-60.0, 0.0, cx)))
      .on_action(cx.listener(|this, _: &ScrollDown, _, cx| this.scroll_by(60.0, 0.0, cx)))
      .on_action(cx.listener(|this, _: &ScreenUp, _, cx| this.scroll_by(0.0, -0.9, cx)))
      .on_action(cx.listener(|this, _: &ScreenDown, _, cx| this.scroll_by(0.0, 0.9, cx)))
      .on_action(cx.listener(|this, _: &Find, window, cx| {
        this.show_toolbar = true;
        cx.notify();
        this.search_input.update(cx, |s, cx| s.focus(window, cx));
      }))
      .on_action(cx.listener(|this, _: &FindNext, _, cx| this.search_step(true, cx)))
      .on_action(cx.listener(|this, _: &FindPrevious, _, cx| this.search_step(false, cx)))
      .on_action(cx.listener(|this, _: &GoToPage, window, cx| {
        this.show_toolbar = true;
        cx.notify();
        this.page_input.update(cx, |s, cx| s.focus(window, cx));
      }))
      .on_action(cx.listener(|this, _: &ToggleToolbar, _, cx| {
        this.show_toolbar = !this.show_toolbar;
        cx.notify();
      }))
      .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
        this.show_sidebar = !this.show_sidebar;
        cx.notify();
      }))
      .on_action(cx.listener(|this, _: &ToggleNightMode, _, cx| {
        this.night = !this.night;
        cx.notify();
      }))
      .on_action(cx.listener(|this, _: &ToggleHandTool, _, cx| {
        this.hand = !this.hand;
        cx.notify();
      }))
      .on_action(cx.listener(|_, _: &ToggleFullscreen, window, _| window.toggle_fullscreen()))
      .on_action(cx.listener(|this, _: &Properties, window, cx| this.show_properties(window, cx)))
      .on_action(cx.listener(|this, _: &About, window, cx| this.show_about(window, cx)))
      .on_action(cx.listener(|this, _: &CopySelection, _, cx| this.copy_selection(cx)))
      .on_action(cx.listener(|this, _: &SelectAll, _, cx| this.select_all(cx)))
      .on_action(cx.listener(|this, _: &Cancel, window, cx| {
        let had_selection = this.doc.as_mut().and_then(|d| d.selection.take()).is_some();
        if !had_selection && window.is_fullscreen() {
          window.toggle_fullscreen();
        }
        cx.notify();
      }))
      .child(self.render_title_bar(window, cx))
      .when(self.show_toolbar, |d| d.child(self.render_toolbar(cx)))
      .child(
        h_flex()
          .flex_1()
          .min_h_0()
          .w_full()
          .on_drag_move(
            cx.listener(|this, e: &DragMoveEvent<SidebarResize>, _, cx| {
              // Keep at least some room for the pages.
              let max = (e.bounds.size.width.as_f32() - 200.0).clamp(SIDEBAR_MIN_W, SIDEBAR_MAX_W);
              let width = (e.event.position.x - e.bounds.origin.x).as_f32();
              this.sidebar_width = width.clamp(SIDEBAR_MIN_W, max);
              cx.notify();
            }),
          )
          .when(self.show_sidebar && self.doc.is_some(), |d| {
            d.child(self.render_sidebar(cx))
              .child(self.render_sidebar_handle(cx))
          })
          .child(self.render_pages(cx)),
      )
      .child(self.render_status_bar(cx))
  }
}

/// Registers the page canvas's mouse listeners for the next frame.
fn register_mouse_handlers(entity: &Entity<Reader>, hitbox: Hitbox, window: &mut Window) {
  window.on_mouse_event({
    let (entity, hitbox) = (entity.clone(), hitbox.clone());
    move |ev: &MouseDownEvent, phase, window, cx| {
      if phase == DispatchPhase::Bubble && hitbox.is_hovered(window) {
        entity.update(cx, |this, cx| this.on_mouse_down(ev, window, cx));
      }
    }
  });
  window.on_mouse_event({
    let (entity, hitbox) = (entity.clone(), hitbox.clone());
    move |ev: &MouseMoveEvent, phase, window, cx| {
      if phase == DispatchPhase::Bubble {
        let hovered = hitbox.is_hovered(window);
        entity.update(cx, |this, cx| this.on_mouse_move(ev, hovered, cx));
      }
    }
  });
  window.on_mouse_event({
    let entity = entity.clone();
    move |ev: &MouseUpEvent, phase, _, cx| {
      if phase == DispatchPhase::Bubble {
        entity.update(cx, |this, cx| this.on_mouse_up(ev, cx));
      }
    }
  });
  window.on_mouse_event({
    let entity = entity.clone();
    move |ev: &ScrollEvent, phase, window, cx| {
      if phase == DispatchPhase::Bubble && hitbox.should_handle_scroll(window) {
        entity.update(cx, |this, cx| this.on_scroll(ev, cx));
        cx.stop_propagation();
      }
    }
  });
}

fn drag_scrollbar(doc: &mut DocView, l: &Layout, local: Pos, vertical: bool, grab: f32) {
  let (vbar, hbar) = doc.scrollbars(l);
  if vertical && let Some(bar) = vbar {
    let room = (doc.view.1 - bar.thumb.height()).max(1.0);
    doc.offset.1 = (local.y - grab) / room * (l.content_h - doc.view.1);
  } else if !vertical && let Some(bar) = hbar {
    let room = (doc.view.0 - bar.thumb.width()).max(1.0);
    doc.offset.0 = (local.x - grab) / room * (l.content_w - doc.view.0);
  }
  doc.clamp_offset(l);
}

fn collect_outline_rows<'a>(
  items: &'a [OutlineItem],
  path: &mut Vec<usize>,
  open: &HashSet<Vec<usize>>,
  out: &mut Vec<(Vec<usize>, usize, &'a OutlineItem)>,
) {
  for (i, item) in items.iter().enumerate() {
    path.push(i);
    out.push((path.clone(), path.len() - 1, item));
    if !item.children.is_empty() && open.contains(path) {
      collect_outline_rows(&item.children, path, open, out);
    }
    path.pop();
  }
}

fn separator(color: Hsla) -> impl IntoElement {
  div().w(px(1.0)).h(px(18.0)).mx_1().bg(color)
}

fn to_render_image(image: PageImage) -> Arc<RenderImage> {
  let buffer = image::RgbaImage::from_raw(image.width, image.height, image.bgra)
    .expect("bitmap size matches its dimensions");
  Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]))
}

fn file_name(path: &Path) -> String {
  path
    .file_name()
    .map(|n| n.to_string_lossy().into_owned())
    .unwrap_or_default()
}

/// Only follow links with schemes that are safe to hand to the OS.
fn is_safe_uri(uri: &str) -> bool {
  let lower = uri.to_ascii_lowercase();
  ["http://", "https://", "mailto:"]
    .iter()
    .any(|s| lower.starts_with(s))
}

fn recent_file() -> Option<PathBuf> {
  let base = std::env::var_os("XDG_CONFIG_HOME")
    .map(PathBuf::from)
    .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
  Some(base.join("myreader").join("recent.txt"))
}

fn load_recent() -> Vec<PathBuf> {
  let Some(file) = recent_file() else {
    return Vec::new();
  };
  std::fs::read_to_string(file)
    .map(|s| {
      s.lines()
        .filter(|l| !l.trim().is_empty())
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .take(MAX_RECENT)
        .collect()
    })
    .unwrap_or_default()
}

fn save_recent(recent: &[PathBuf]) {
  let Some(file) = recent_file() else { return };
  if let Some(dir) = file.parent() {
    let _ = std::fs::create_dir_all(dir);
  }
  let body: String = recent
    .iter()
    .map(|p| format!("{}\n", p.display()))
    .collect();
  let _ = std::fs::write(file, body);
}
