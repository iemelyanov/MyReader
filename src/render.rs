//! Background page rasterization on a small pool of worker threads.
//!
//! The UI thread submits the set of pages it currently wants; stale requests
//! are dropped from the queue so scrolling quickly through a long document
//! never builds up a backlog.

use std::collections::{HashSet, VecDeque};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::kurbo::Affine;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::{Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit};
use hayro::{RenderCache, RenderSettings, render_into};

use crate::document::{load_pdf, page_transform};
use crate::geom::Notify;

/// Largest bitmap edge we'll ever rasterize.
const MAX_EDGE: f64 = 12_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RenderKey {
  pub page: usize,
  /// Pixels per PDF point, times 1000.
  pub scale_milli: u32,
  /// Clockwise quarter turns (0..=3).
  pub rotation: u8,
  pub invert: bool,
  pub thumbnail: bool,
}

pub struct RenderedPage {
  pub generation: u64,
  pub key: RenderKey,
  pub image: PageImage,
}

/// A rendered page bitmap in BGRA8 (opaque).
pub struct PageImage {
  pub width: u32,
  pub height: u32,
  pub bgra: Vec<u8>,
}

struct Job {
  generation: u64,
  key: RenderKey,
}

#[derive(Clone)]
struct Source {
  generation: u64,
  data: Arc<Vec<u8>>,
  password: String,
}

#[derive(Default)]
struct State {
  source: Option<Source>,
  jobs: VecDeque<Job>,
  shutdown: bool,
}

struct Shared {
  state: Mutex<State>,
  wake: Condvar,
}

pub struct Renderer {
  shared: Arc<Shared>,
  results: Receiver<RenderedPage>,
  workers: Vec<JoinHandle<()>>,
}

impl Renderer {
  pub fn new(notify: Notify) -> Self {
    let shared = Arc::new(Shared {
      state: Mutex::new(State::default()),
      wake: Condvar::new(),
    });
    let (tx, results) = channel();
    let threads = std::thread::available_parallelism()
      .map_or(2, |n| n.get())
      .clamp(1, 4);
    let workers = (0..threads)
      .map(|i| {
        let shared = shared.clone();
        let tx = tx.clone();
        let notify = notify.clone();
        std::thread::Builder::new()
          .name(format!("render-{i}"))
          .spawn(move || worker(&shared, &tx, &notify))
          .expect("failed to spawn render thread")
      })
      .collect();
    Self {
      shared,
      results,
      workers,
    }
  }

  /// Switches to a new document; all pending work is discarded.
  pub fn set_document(&self, generation: u64, data: Arc<Vec<u8>>, password: String) {
    let mut state = self.shared.state.lock().unwrap();
    state.source = Some(Source {
      generation,
      data,
      password,
    });
    state.jobs.clear();
  }

  pub fn clear_document(&self) {
    let mut state = self.shared.state.lock().unwrap();
    state.source = None;
    state.jobs.clear();
  }

  /// Replaces the queue with `wanted` (in priority order). `in_flight`
  /// tracks keys that were requested but whose results haven't arrived yet.
  pub fn sync(&self, generation: u64, wanted: &[RenderKey], in_flight: &mut HashSet<RenderKey>) {
    let wanted_set: HashSet<RenderKey> = wanted.iter().copied().collect();
    let mut state = self.shared.state.lock().unwrap();
    // Drop queued (not yet started) jobs that are no longer wanted.
    state.jobs.retain(|job| {
      let keep = wanted_set.contains(&job.key);
      if !keep {
        in_flight.remove(&job.key);
      }
      keep
    });
    let mut added = false;
    for key in wanted {
      if in_flight.insert(*key) {
        state.jobs.push_back(Job {
          generation,
          key: *key,
        });
        added = true;
      }
    }
    // Keep the queue in the caller's priority order.
    let order = |k: &RenderKey| wanted.iter().position(|w| w == k).unwrap_or(usize::MAX);
    state.jobs.make_contiguous().sort_by_key(|j| order(&j.key));
    if added {
      self.shared.wake.notify_all();
    }
  }

  pub fn try_recv(&self) -> Option<RenderedPage> {
    self.results.try_recv().ok()
  }
}

impl Drop for Renderer {
  fn drop(&mut self) {
    self.shared.state.lock().unwrap().shutdown = true;
    self.shared.wake.notify_all();
    for w in self.workers.drain(..) {
      let _ = w.join();
    }
  }
}

fn worker(shared: &Shared, tx: &Sender<RenderedPage>, notify: &Notify) {
  let settings = InterpreterSettings::default();
  let mut carried: Option<Job> = None;

  'documents: loop {
    // Wait for a job, then (re)open the document it belongs to.
    let (job, source) = {
      let mut state = shared.state.lock().unwrap();
      loop {
        if state.shutdown {
          return;
        }
        let job = carried.take().or_else(|| state.jobs.pop_front());
        match (job, &state.source) {
          (Some(job), Some(src)) if src.generation == job.generation => {
            break (job, src.clone());
          }
          (Some(_), _) => continue, // stale job, drop it
          (None, _) => state = shared.wake.wait(state).unwrap(),
        }
      }
    };

    let Ok(pdf) = load_pdf(&source.data, &source.password) else {
      continue;
    };
    let cache = RenderCache::new();
    let mut job = job;

    loop {
      if job.generation != source.generation {
        carried = Some(job);
        continue 'documents;
      }
      if let Some(image) = render_page(&pdf, &cache, &settings, job.key) {
        let _ = tx.send(RenderedPage {
          generation: job.generation,
          key: job.key,
          image,
        });
        notify();
      }

      let mut state = shared.state.lock().unwrap();
      job = loop {
        if state.shutdown {
          return;
        }
        if let Some(job) = state.jobs.pop_front() {
          break job;
        }
        state = shared.wake.wait(state).unwrap();
      };
    }
  }
}

/// Affine for rotating page points clockwise by `quarter_turns`, given the
/// unrotated page size.
pub fn rotation_affine(quarter_turns: u8, w: f64, h: f64) -> Affine {
  match quarter_turns % 4 {
    1 => Affine::new([0.0, 1.0, -1.0, 0.0, h, 0.0]),
    2 => Affine::new([-1.0, 0.0, 0.0, -1.0, w, h]),
    3 => Affine::new([0.0, -1.0, 1.0, 0.0, 0.0, w]),
    _ => Affine::IDENTITY,
  }
}

fn render_page<'a>(
  pdf: &'a Pdf,
  cache: &RenderCache<'a>,
  settings: &InterpreterSettings,
  key: RenderKey,
) -> Option<PageImage> {
  let page = pdf.pages().get(key.page)?;
  let (w, h) = page.render_dimensions();
  let (w, h) = (w as f64, h as f64);
  let (rw, rh) = if key.rotation % 2 == 1 {
    (h, w)
  } else {
    (w, h)
  };

  let mut scale = key.scale_milli as f64 / 1000.0;
  scale = scale.min(MAX_EDGE / rw.max(rh).max(1.0));
  let pw = (rw * scale).round().clamp(1.0, MAX_EDGE) as u16;
  let ph = (rh * scale).round().clamp(1.0, MAX_EDGE) as u16;

  let transform = Affine::scale(scale) * rotation_affine(key.rotation, w, h) * page_transform(page);

  let mut ctx = RenderContext::new(pw, ph);
  render_into(
    page,
    cache,
    settings,
    &RenderSettings::default(),
    &mut ctx,
    transform,
  );
  ctx.flush();

  let mut pixmap = Pixmap::new(pw, ph);
  ctx.render_with(
    &mut pixmap,
    &mut Resources::default(),
    RasterizerSettings {
      target_init: TargetInit::Clear(WHITE),
      ..Default::default()
    },
  );

  let mut bgra = pixmap.data_as_u8_slice().to_vec();
  for px in bgra.as_chunks_mut::<4>().0 {
    // RGBA -> BGRA. The background is opaque white, so premultiplied alpha
    // equals straight alpha.
    px.swap(0, 2);
    if key.invert {
      px[0] = 255 - px[0];
      px[1] = 255 - px[1];
      px[2] = 255 - px[2];
    }
  }
  Some(PageImage {
    width: pw as u32,
    height: ph as u32,
    bgra,
  })
}
