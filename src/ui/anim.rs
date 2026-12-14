use std::time::{Duration, Instant};

pub fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

pub fn ease_in_out_sine(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    (1.0 - (std::f32::consts::PI * t).cos()) / 2.0
}

#[derive(Clone, Copy, Debug)]
pub struct Glide {
    pub from: f32,
    pub to: f32,
    pub start: Instant,
    pub dur: Duration,
}

impl Glide {
    pub fn new(value: f32) -> Glide {
        Glide {
            from: value,
            to: value,
            start: Instant::now(),
            dur: Duration::from_millis(1),
        }
    }

    pub fn set(&mut self, target: f32, dur_ms: u64) {
        if (target - self.to).abs() < 0.001 {
            return;
        }
        let now = Instant::now();
        self.from = self.value_at(now);
        self.to = target;
        self.start = now;
        self.dur = Duration::from_millis(dur_ms.max(1));
    }

    pub fn snap(&mut self, value: f32) {
        self.from = value;
        self.to = value;
        self.dur = Duration::from_millis(1);
    }

    pub fn progress(&self, now: Instant) -> f32 {
        (now.saturating_duration_since(self.start).as_secs_f32() / self.dur.as_secs_f32())
            .clamp(0.0, 1.0)
    }

    pub fn value_at(&self, now: Instant) -> f32 {
        self.from + (self.to - self.from) * ease_in_out_sine(self.progress(now))
    }

    pub fn value(&self) -> f32 {
        self.value_at(Instant::now())
    }

    pub fn active(&self) -> bool {
        (self.to - self.from).abs() > 0.001 && self.progress(Instant::now()) < 1.0
    }
}

pub fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[derive(Clone, Copy, Debug)]
pub struct Tween {
    pub from: f32,
    pub to: f32,
    pub start: Instant,
    pub dur: Duration,
}

impl Tween {
    pub fn new(value: f32) -> Tween {
        Tween {
            from: value,
            to: value,
            start: Instant::now(),
            dur: Duration::from_millis(1),
        }
    }

    pub fn to(&mut self, target: f32, dur_ms: u64) {
        let now = Instant::now();
        self.from = self.value_at(now);
        self.to = target;
        self.start = now;
        self.dur = Duration::from_millis(dur_ms.max(1));
    }

    pub fn progress(&self, now: Instant) -> f32 {
        (now.saturating_duration_since(self.start).as_secs_f32() / self.dur.as_secs_f32())
            .clamp(0.0, 1.0)
    }

    pub fn value_at(&self, now: Instant) -> f32 {
        let p = ease_out_cubic(self.progress(now));
        self.from + (self.to - self.from) * p
    }

    pub fn value(&self) -> f32 {
        self.value_at(Instant::now())
    }

    pub fn active(&self) -> bool {
        self.progress(Instant::now()) < 1.0
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Smooth {
    pub current: f32,
    pub target: f32,
}

impl Smooth {
    pub fn new(v: f32) -> Smooth {
        Smooth {
            current: v,
            target: v,
        }
    }

    pub fn step(&mut self, dt: f32, rate: f32) -> bool {
        let diff = self.target - self.current;
        if diff.abs() < 0.01 {
            self.current = self.target;
            return false;
        }
        let k = 1.0 - (-dt * rate).exp();
        self.current += diff * k;
        if (self.target - self.current).abs() < 0.01 {
            self.current = self.target;
        }
        true
    }
}
