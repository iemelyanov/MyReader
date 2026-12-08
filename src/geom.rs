//! Minimal, GUI-independent 2D geometry in page points (f32, y pointing down).

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pos {
  pub x: f32,
  pub y: f32,
}

impl Pos {
  pub const fn new(x: f32, y: f32) -> Self {
    Self { x, y }
  }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
  pub min: Pos,
  pub max: Pos,
}

impl Rect {
  /// An empty rect that becomes valid after the first `extend_with`.
  pub const NOTHING: Rect = Rect {
    min: Pos::new(f32::INFINITY, f32::INFINITY),
    max: Pos::new(f32::NEG_INFINITY, f32::NEG_INFINITY),
  };

  pub fn from_two_pos(a: Pos, b: Pos) -> Self {
    Self {
      min: Pos::new(a.x.min(b.x), a.y.min(b.y)),
      max: Pos::new(a.x.max(b.x), a.y.max(b.y)),
    }
  }

  #[cfg(test)]
  pub fn from_min_size(min: Pos, w: f32, h: f32) -> Self {
    Self {
      min,
      max: Pos::new(min.x + w, min.y + h),
    }
  }

  pub fn left(&self) -> f32 {
    self.min.x
  }
  pub fn right(&self) -> f32 {
    self.max.x
  }
  pub fn top(&self) -> f32 {
    self.min.y
  }
  pub fn bottom(&self) -> f32 {
    self.max.y
  }
  pub fn width(&self) -> f32 {
    self.max.x - self.min.x
  }
  pub fn height(&self) -> f32 {
    self.max.y - self.min.y
  }
  pub fn center(&self) -> Pos {
    Pos::new(
      (self.min.x + self.max.x) * 0.5,
      (self.min.y + self.max.y) * 0.5,
    )
  }

  pub fn contains(&self, p: Pos) -> bool {
    p.x >= self.min.x && p.x <= self.max.x && p.y >= self.min.y && p.y <= self.max.y
  }

  pub fn union(self, o: Rect) -> Rect {
    Rect {
      min: Pos::new(self.min.x.min(o.min.x), self.min.y.min(o.min.y)),
      max: Pos::new(self.max.x.max(o.max.x), self.max.y.max(o.max.y)),
    }
  }

  pub fn extend_with(&mut self, p: Pos) {
    self.min = Pos::new(self.min.x.min(p.x), self.min.y.min(p.y));
    self.max = Pos::new(self.max.x.max(p.x), self.max.y.max(p.y));
  }

  pub fn is_finite(&self) -> bool {
    self.min.x.is_finite()
      && self.min.y.is_finite()
      && self.max.x.is_finite()
      && self.max.y.is_finite()
  }
}

/// Wakes the UI thread after background work produced results.
pub type Notify = std::sync::Arc<dyn Fn() + Send + Sync>;
