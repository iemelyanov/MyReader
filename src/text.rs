//! Text extraction (for search, selection and copy) and searching.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};

use crate::geom::{Notify, Pos, Rect};
use hayro::hayro_interpret::font::{Glyph, GlyphRun};
use hayro::hayro_interpret::hayro_cmap::BfString;
use hayro::hayro_interpret::{
  BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
  InterpreterCache, InterpreterSettings, SoftMask, interpret_page,
};
use hayro::kurbo::{BezPath, Point};

use crate::document::{load_pdf, page_transform};

#[derive(Clone, Debug)]
pub struct TextGlyph {
  pub text: String,
  /// Bounding box in page points (top-left origin, unrotated).
  pub rect: Rect,
}

#[derive(Default, Debug)]
pub struct PageText {
  pub glyphs: Vec<TextGlyph>,
  /// Extracted text, with synthesized spaces and newlines.
  pub chars: Vec<char>,
  /// Lowercased `chars`, with whitespace normalized to ' ', for searching.
  lower: Vec<char>,
  /// Glyph index for each char (`usize::MAX` for synthesized whitespace).
  char_glyph: Vec<usize>,
  /// Char range produced by each glyph.
  glyph_chars: Vec<Range<usize>>,
}

impl PageText {
  fn build(glyphs: Vec<TextGlyph>) -> Self {
    let mut chars = Vec::new();
    let mut char_glyph = Vec::new();
    let mut glyph_chars = Vec::with_capacity(glyphs.len());

    for (i, g) in glyphs.iter().enumerate() {
      if let Some(prev) = i.checked_sub(1).map(|p| &glyphs[p]) {
        let size = prev.rect.height().max(g.rect.height()).max(1.0);
        let new_line = (g.rect.center().y - prev.rect.center().y).abs() > size * 0.5
          || g.rect.left() < prev.rect.left() - size;
        let prev_ws = chars.last().is_some_and(|c: &char| c.is_whitespace());
        let cur_ws = g.text.starts_with(char::is_whitespace);
        if new_line {
          if prev_ws {
            chars.pop();
            char_glyph.pop();
          }
          chars.push('\n');
          char_glyph.push(usize::MAX);
        } else if !prev_ws && !cur_ws && g.rect.left() - prev.rect.right() > size * 0.15 {
          chars.push(' ');
          char_glyph.push(usize::MAX);
        }
      }
      let start = chars.len();
      for c in g.text.chars() {
        chars.push(c);
        char_glyph.push(i);
      }
      glyph_chars.push(start..chars.len());
    }

    let lower = chars
      .iter()
      .map(|c| {
        if c.is_whitespace() {
          ' '
        } else {
          c.to_lowercase().next().unwrap_or(*c)
        }
      })
      .collect();
    Self {
      glyphs,
      chars,
      lower,
      char_glyph,
      glyph_chars,
    }
  }

  /// Text between two glyphs (inclusive, in either order).
  pub fn text_between(&self, a: usize, b: usize) -> String {
    let (a, b) = (a.min(b), a.max(b));
    let (Some(start), Some(end)) = (self.glyph_chars.get(a), self.glyph_chars.get(b)) else {
      return String::new();
    };
    self.chars[start.start..end.end].iter().collect()
  }

  /// The glyph range of the word containing glyph `g`.
  pub fn word_at(&self, g: usize) -> Range<usize> {
    let is_word = |i: usize| {
      self.glyphs[i]
        .text
        .chars()
        .all(|c| c.is_alphanumeric() || c == '-' || c == '\'')
    };
    // Glyphs are adjacent when no synthesized whitespace separates them.
    let joined = |a: usize, b: usize| self.glyph_chars[a].end == self.glyph_chars[b].start;
    if !is_word(g) {
      return g..g + 1;
    }
    let (mut a, mut b) = (g, g);
    while a > 0 && joined(a - 1, a) && is_word(a - 1) {
      a -= 1;
    }
    while b + 1 < self.glyphs.len() && joined(b, b + 1) && is_word(b + 1) {
      b += 1;
    }
    a..b + 1
  }

  #[cfg(test)]
  pub fn all_text(&self) -> String {
    self.chars.iter().collect()
  }

  /// The glyph closest to `p` (page points), if any is reasonably near.
  pub fn glyph_near(&self, p: Pos, max_dist: f32) -> Option<usize> {
    self
      .glyphs
      .iter()
      .enumerate()
      .map(|(i, g)| {
        let dx = (g.rect.left() - p.x).max(p.x - g.rect.right()).max(0.0);
        let dy = (g.rect.top() - p.y).max(p.y - g.rect.bottom()).max(0.0);
        // Prefer staying on the same line.
        (i, dx + dy * 4.0)
      })
      .filter(|(_, d)| *d <= max_dist)
      .min_by(|a, b| a.1.total_cmp(&b.1))
      .map(|(i, _)| i)
  }

  /// Bounding rects of the glyph range, merged into one rect per line.
  pub fn range_rects(&self, glyphs: Range<usize>) -> Vec<Rect> {
    let mut rects: Vec<Rect> = Vec::new();
    for g in &self.glyphs[glyphs.start.min(self.glyphs.len())..glyphs.end.min(self.glyphs.len())] {
      if g.text.trim().is_empty() && g.rect.width() <= 0.0 {
        continue;
      }
      match rects.last_mut() {
        Some(last)
          if (last.center().y - g.rect.center().y).abs() < last.height().max(1.0) * 0.5
            && g.rect.left() >= last.left() - 1.0 =>
        {
          *last = last.union(g.rect);
        }
        _ => rects.push(g.rect),
      }
    }
    rects
  }

  /// Finds all occurrences of `needle` (already lowercased), returning glyph
  /// ranges.
  pub fn find(&self, needle: &[char]) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    if needle.is_empty() || needle.len() > self.lower.len() {
      return out;
    }
    let mut i = 0;
    while i + needle.len() <= self.lower.len() {
      if self.lower[i..i + needle.len()] == *needle {
        let glyphs = self.char_glyph[i..i + needle.len()]
          .iter()
          .filter(|&&g| g != usize::MAX);
        let first = glyphs.clone().min();
        let last = glyphs.max();
        if let (Some(&first), Some(&last)) = (first, last) {
          out.push(first..last + 1);
        }
        i += needle.len();
      } else {
        i += 1;
      }
    }
    out
  }
}

/// Lowercases and normalizes whitespace for [`PageText::find`].
pub fn normalize_query(q: &str) -> Vec<char> {
  let mut out: Vec<char> = Vec::new();
  for c in q.trim().chars() {
    if c.is_whitespace() {
      if out.last() != Some(&' ') {
        out.push(' ');
      }
    } else {
      out.push(c.to_lowercase().next().unwrap_or(c));
    }
  }
  out
}

pub struct TextMessage {
  pub generation: u64,
  pub page: usize,
  pub text: PageText,
}

/// Extracts the text of every page on a background thread.
pub struct TextExtractor {
  pub results: Receiver<TextMessage>,
  cancel: Arc<AtomicBool>,
}

impl TextExtractor {
  pub fn spawn(generation: u64, data: Arc<Vec<u8>>, password: String, notify: Notify) -> Self {
    let (tx, results) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancelled = cancel.clone();
    std::thread::Builder::new()
      .name("text-extract".into())
      .spawn(move || {
        let Ok(pdf) = load_pdf(&data, &password) else {
          return;
        };
        let cache = InterpreterCache::new();
        let settings = InterpreterSettings::default();
        for (page_idx, page) in pdf.pages().iter().enumerate() {
          if cancelled.load(Ordering::Relaxed) {
            return;
          }
          let transform = page_transform(page);
          let (w, h) = page.render_dimensions();
          let bbox = hayro::kurbo::Rect::new(0.0, 0.0, w as f64, h as f64);
          let mut state = Context::new(transform, bbox, &cache, page.xref(), settings.clone());
          let mut device = TextDevice::default();
          interpret_page(page, &mut state, &mut device);
          let text = PageText::build(device.glyphs);
          if tx
            .send(TextMessage {
              generation,
              page: page_idx,
              text,
            })
            .is_err()
          {
            return;
          }
          notify();
        }
      })
      .expect("failed to spawn text thread");
    Self { results, cancel }
  }
}

impl Drop for TextExtractor {
  fn drop(&mut self) {
    self.cancel.store(true, Ordering::Relaxed);
  }
}

#[derive(Default)]
struct TextDevice {
  glyphs: Vec<TextGlyph>,
}

impl<'a> Device<'a> for TextDevice {
  fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
  fn push_clip_path(&mut self, _: &ClipPath) {}
  fn push_transparency_group(
    &mut self,
    _: f32,
    _: Option<SoftMask<'a>>,
    _: BlendMode,
    _: bool,
    _: bool,
  ) {
  }
  fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
  fn pop_clip(&mut self) {}
  fn pop_transparency_group(&mut self) {}

  fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
    for g in run.glyphs() {
      let text = match g.as_unicode() {
        Some(BfString::Char(c)) => c.to_string(),
        Some(BfString::String(s)) => s,
        None => match char::from_u32(g.char_code()) {
          Some(c) if c.is_ascii_graphic() || c == ' ' => c.to_string(),
          _ => continue,
        },
      };
      let text: String = text
        .chars()
        .filter(|c| !c.is_control() && *c != '\u{FEFF}')
        .collect();
      if text.is_empty() {
        continue;
      }

      let advance = match &**g {
        Glyph::Outline(o) => o.advance_width(),
        Glyph::Type3(t) => t.advance_width(),
      }
      .filter(|a| a.is_finite() && *a > 0.0)
      .unwrap_or(500.0) as f64;

      // Glyph space is 1000 units per em; approximate ascent/descent.
      let t = props.transform * g.transform();
      let corners = [
        t * Point::new(0.0, -200.0),
        t * Point::new(advance, -200.0),
        t * Point::new(advance, 800.0),
        t * Point::new(0.0, 800.0),
      ];
      let mut rect = Rect::NOTHING;
      for c in corners {
        rect.extend_with(Pos::new(c.x as f32, c.y as f32));
      }
      if rect.is_finite() {
        self.glyphs.push(TextGlyph { text, rect });
      }
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn glyph(text: &str, x: f32, y: f32) -> TextGlyph {
    TextGlyph {
      text: text.into(),
      rect: Rect::from_min_size(Pos::new(x, y), 6.0, 10.0),
    }
  }

  #[test]
  fn builds_words_and_lines() {
    let t = PageText::build(vec![
      glyph("H", 0.0, 0.0),
      glyph("i", 6.0, 0.0),
      glyph("y", 20.0, 0.0),
      glyph("o", 0.0, 20.0),
    ]);
    assert_eq!(t.all_text(), "Hi y\no");
    assert_eq!(t.text_between(1, 2), "i y");
    assert_eq!(t.find(&normalize_query("I  Y")), vec![1..3]);
    assert_eq!(t.find(&normalize_query("y o")), vec![2..4]);
  }
}
