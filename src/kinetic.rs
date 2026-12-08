//! Kinetic (inertial) scrolling for touchpads.
//!
//! While the fingers move, recent scroll deltas are recorded. When the
//! movement stops (the fingers lift), scrolling continues at the release
//! velocity and decays exponentially, like a flicked sheet sliding to rest.
//!
//! GPUI's Linux backends don't report when the fingers leave the touchpad
//! (Wayland's `axis_stop` is ignored), so a short pause in touchpad events is
//! treated as the release.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// No touchpad events for this long means the fingers were lifted.
const RELEASE_DELAY: Duration = Duration::from_millis(60);
/// Only the motion just before release determines the fling velocity.
const VELOCITY_WINDOW: Duration = Duration::from_millis(100);
/// Velocity decay rate (1/s). A fling of speed `v` travels `v / FRICTION`.
const FRICTION: f32 = 3.5;
/// Slower releases don't coast at all (px/s).
const MIN_FLING_SPEED: f32 = 150.0;
/// Coasting stops below this speed (px/s).
const STOP_SPEED: f32 = 15.0;
/// Upper bound on fling speed (px/s), guarding against bogus samples.
const MAX_SPEED: f32 = 12_000.0;

#[derive(Default)]
pub struct Kinetic {
  /// (time, dx, dy) of recent touchpad scrolls, as offset changes.
  samples: VecDeque<(Instant, f32, f32)>,
  /// Current coasting velocity (px/s), if flinging.
  velocity: Option<(f32, f32)>,
  last_frame: Option<Instant>,
}

impl Kinetic {
  /// Records a touchpad scroll that moved the offset by `(dx, dy)`.
  /// Any coasting stops: the fingers are back on the touchpad.
  pub fn record(&mut self, now: Instant, dx: f32, dy: f32) {
    self.velocity = None;
    self.last_frame = None;
    while self
      .samples
      .front()
      .is_some_and(|(t, ..)| now.duration_since(*t) > VELOCITY_WINDOW)
    {
      self.samples.pop_front();
    }
    self.samples.push_back((now, dx, dy));
  }

  /// Stops tracking and coasting.
  pub fn cancel(&mut self) {
    self.samples.clear();
    self.velocity = None;
    self.last_frame = None;
  }

  /// Whether `step` needs to keep being called on new frames.
  pub fn is_active(&self) -> bool {
    self.velocity.is_some() || !self.samples.is_empty()
  }

  /// Stops coasting along an axis, e.g. after hitting the end of the document.
  pub fn stop_axis(&mut self, x: bool, y: bool) {
    if let Some(v) = &mut self.velocity {
      if x {
        v.0 = 0.0;
      }
      if y {
        v.1 = 0.0;
      }
      if v.0 == 0.0 && v.1 == 0.0 {
        self.velocity = None;
      }
    }
  }

  /// Advances to `now`, returning the offset change to apply this frame.
  pub fn step(&mut self, now: Instant) -> (f32, f32) {
    if self.velocity.is_none() {
      let Some(&(last, ..)) = self.samples.back() else {
        return (0.0, 0.0);
      };
      if now.duration_since(last) < RELEASE_DELAY {
        return (0.0, 0.0); // fingers may still be down
      }
      let v = self.release_velocity();
      self.samples.clear();
      if v.0.hypot(v.1) >= MIN_FLING_SPEED {
        self.velocity = Some(v);
        self.last_frame = Some(now);
      }
      return (0.0, 0.0);
    }

    let (vx, vy) = self.velocity.unwrap_or_default();
    let dt = self
      .last_frame
      .map_or(0.0, |t| now.duration_since(t).as_secs_f32())
      .min(0.05);
    self.last_frame = Some(now);
    // Exact integral of v·e^(−f·t) over the frame, so the result does not
    // depend on the frame rate.
    let decay = (-FRICTION * dt).exp();
    let travel = (1.0 - decay) / FRICTION;
    let (nvx, nvy) = (vx * decay, vy * decay);
    self.velocity = (nvx.hypot(nvy) >= STOP_SPEED).then_some((nvx, nvy));
    (vx * travel, vy * travel)
  }

  /// Average velocity over the samples just before release.
  fn release_velocity(&self) -> (f32, f32) {
    let (Some(&(first, ..)), Some(&(last, ..))) = (self.samples.front(), self.samples.back())
    else {
      return (0.0, 0.0);
    };
    let n = self.samples.len();
    if n < 2 {
      return (0.0, 0.0);
    }
    // n samples cover n intervals of motion: the first one started one
    // event interval before it arrived.
    let span = last.duration_since(first).as_secs_f32() * n as f32 / (n - 1) as f32;
    if span <= 0.0 {
      return (0.0, 0.0);
    }
    let (sx, sy) = self
      .samples
      .iter()
      .fold((0.0, 0.0), |(x, y), &(_, dx, dy)| (x + dx, y + dy));
    let clamp = |v: f32| v.clamp(-MAX_SPEED, MAX_SPEED);
    (clamp(sx / span), clamp(sy / span))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
  }

  /// Scrolls `per_event` px every 10 ms for `events` events, starting at `t0`.
  fn swipe(k: &mut Kinetic, t0: Instant, events: u64, per_event: f32) -> Instant {
    for i in 0..events {
      k.record(t0 + ms(i * 10), 0.0, per_event);
    }
    t0 + ms((events - 1) * 10)
  }

  /// Runs frames at 60 Hz until coasting ends; returns total distance.
  fn coast(k: &mut Kinetic, mut t: Instant) -> f32 {
    let mut total = 0.0;
    for _ in 0..1000 {
      t += Duration::from_micros(16_667);
      total += k.step(t).1;
      if !k.is_active() {
        break;
      }
    }
    total
  }

  #[test]
  fn fast_swipe_coasts_proportionally_to_speed() {
    let t0 = Instant::now();
    let mut slow = Kinetic::default();
    let end = swipe(&mut slow, t0, 10, 10.0); // 1000 px/s
    let slow_dist = coast(&mut slow, end);

    let mut fast = Kinetic::default();
    let end = swipe(&mut fast, t0, 10, 30.0); // 3000 px/s
    let fast_dist = coast(&mut fast, end);

    // Ideal travel is v / FRICTION.
    assert!((slow_dist - 1000.0 / FRICTION).abs() < 30.0, "{slow_dist}");
    assert!((fast_dist - 3000.0 / FRICTION).abs() < 60.0, "{fast_dist}");
  }

  #[test]
  fn waits_for_release_before_coasting() {
    let t0 = Instant::now();
    let mut k = Kinetic::default();
    let end = swipe(&mut k, t0, 5, 20.0);
    assert_eq!(k.step(end + ms(20)), (0.0, 0.0));
    assert!(k.velocity.is_none(), "still within the release delay");
    k.step(end + RELEASE_DELAY);
    assert!(k.velocity.is_some());
  }

  #[test]
  fn slow_drag_or_single_tick_does_not_fling() {
    let t0 = Instant::now();
    let mut k = Kinetic::default();
    let end = swipe(&mut k, t0, 10, 1.0); // 100 px/s
    k.step(end + RELEASE_DELAY);
    assert!(!k.is_active());

    let mut k = Kinetic::default();
    k.record(t0, 0.0, 50.0);
    k.step(t0 + RELEASE_DELAY);
    assert!(!k.is_active());
  }

  #[test]
  fn touching_again_stops_coasting() {
    let t0 = Instant::now();
    let mut k = Kinetic::default();
    let end = swipe(&mut k, t0, 10, 30.0);
    k.step(end + RELEASE_DELAY);
    assert!(k.velocity.is_some());
    k.record(end + ms(100), 0.0, 1.0);
    assert!(k.velocity.is_none());
  }

  #[test]
  fn hitting_an_edge_stops_that_axis() {
    let t0 = Instant::now();
    let mut k = Kinetic::default();
    let end = swipe(&mut k, t0, 10, 30.0);
    k.step(end + RELEASE_DELAY);
    k.stop_axis(false, true);
    assert!(!k.is_active());
  }

  #[test]
  fn coasting_is_frame_rate_independent() {
    let t0 = Instant::now();
    let run = |frame: Duration| {
      let mut k = Kinetic::default();
      let end = swipe(&mut k, t0, 10, 20.0);
      let mut t = end + RELEASE_DELAY;
      k.step(t);
      let mut total = 0.0;
      while k.is_active() {
        t += frame;
        total += k.step(t).1;
      }
      total
    };
    let at60 = run(Duration::from_micros(16_667));
    let at144 = run(Duration::from_micros(6_944));
    assert!((at60 - at144).abs() < 5.0, "{at60} vs {at144}");
  }
}
