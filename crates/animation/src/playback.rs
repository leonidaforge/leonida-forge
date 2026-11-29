//! Monotonic, UI-independent playback clock.
//!
//! The controller knows nothing about GPUI, a renderer or a window. Every
//! method that observes time takes it as a parameter, so a test drives a whole
//! playback session with explicit numbers instead of sleeping.
//!
//! The logical relationship inside one playback segment is
//! `position = anchor_position + (now - anchor_time) * speed`. The position is
//! derived from the anchor on every call rather than accumulated per frame, so
//! a late or skipped render callback cannot change the playback rate, and a
//! pause/resume pair does not drift.
//!
//! The native clip binding rate is not part of this clock. The sampler applies
//! it when it maps clip-local time onto the source timeline, so multiplying it
//! here would apply it twice.

/// Where a playback session is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    /// No clip is loaded.
    Empty,
    /// A clip is loaded and the playhead is at rest.
    Ready,
    /// The clock advances.
    Playing,
    /// A clip is loaded, the playhead is at rest where it stopped.
    Paused,
    /// A non-looping clip reached its endpoint. The final pose stays displayed
    /// and the clock no longer advances.
    Ended,
}

impl PlaybackState {
    pub fn name(self) -> &'static str {
        match self {
            PlaybackState::Empty => "no clip",
            PlaybackState::Ready => "ready",
            PlaybackState::Playing => "playing",
            PlaybackState::Paused => "paused",
            PlaybackState::Ended => "ended",
        }
    }

    pub fn is_playing(self) -> bool {
        self == PlaybackState::Playing
    }
}

/// The slowest and fastest user playback speed the controller accepts.
pub const MIN_SPEED: f32 = 0.05;
pub const MAX_SPEED: f32 = 8.0;

/// One clip-local playhead.
#[derive(Debug, Clone)]
pub struct PlaybackController {
    state: PlaybackState,
    duration: f32,
    position: f32,
    speed: f32,
    looping: bool,
    anchor_time: f64,
    anchor_position: f32,
}

impl Default for PlaybackController {
    fn default() -> Self {
        Self::new()
    }
}

impl PlaybackController {
    pub fn new() -> Self {
        Self {
            state: PlaybackState::Empty,
            duration: 0.0,
            position: 0.0,
            speed: 1.0,
            looping: false,
            anchor_time: 0.0,
            anchor_position: 0.0,
        }
    }

    pub fn state(&self) -> PlaybackState {
        self.state
    }

    pub fn is_playing(&self) -> bool {
        self.state == PlaybackState::Playing
    }

    pub fn is_loaded(&self) -> bool {
        self.state != PlaybackState::Empty
    }

    /// The clip-local playhead, in seconds.
    pub fn position(&self) -> f32 {
        self.position
    }

    /// The clip-local duration, in seconds.
    pub fn duration(&self) -> f32 {
        self.duration
    }

    pub fn speed(&self) -> f32 {
        self.speed
    }

    pub fn looping(&self) -> bool {
        self.looping
    }

    /// Loads a clip duration and puts the playhead at its start.
    ///
    /// A non-finite or negative duration is stored as zero rather than
    /// rejected: the viewer must still show the clip and explain why it cannot
    /// play it.
    pub fn load(&mut self, duration: f32) {
        self.duration = if duration.is_finite() {
            duration.max(0.0)
        } else {
            0.0
        };
        self.position = 0.0;
        self.anchor_position = 0.0;
        self.anchor_time = 0.0;
        self.state = PlaybackState::Ready;
    }

    /// Unloads the clip.
    pub fn clear(&mut self) {
        let speed = self.speed;
        let looping = self.looping;
        *self = Self::new();
        self.speed = speed;
        self.looping = looping;
    }

    pub fn set_looping(&mut self, looping: bool) {
        self.looping = looping;
    }

    /// Starts or resumes playback at `now`, in monotonic seconds.
    ///
    /// At a completed endpoint playback starts again from the clip start, so a
    /// finished clip can be replayed without a separate seek.
    pub fn play(&mut self, now: f64) {
        match self.state {
            PlaybackState::Empty => return,
            PlaybackState::Playing => return,
            _ => {}
        }
        if self.duration <= 0.0 {
            // Nothing to advance through. Stay at the only position and let the
            // viewer explain that the clip cannot be played.
            self.position = 0.0;
            self.state = PlaybackState::Ended;
            return;
        }
        if self.position >= self.duration {
            self.position = 0.0;
        }
        self.anchor(now);
        self.state = PlaybackState::Playing;
    }

    /// Stops advancing and keeps the playhead where it is.
    pub fn pause(&mut self, now: f64) {
        if self.state != PlaybackState::Playing {
            return;
        }
        self.advance(now);
        if self.state == PlaybackState::Playing {
            self.state = PlaybackState::Paused;
        }
    }

    /// Stops playback and returns to the clip start.
    pub fn stop(&mut self) {
        if self.state == PlaybackState::Empty {
            return;
        }
        self.position = 0.0;
        self.anchor_position = 0.0;
        self.anchor_time = 0.0;
        self.state = PlaybackState::Ready;
    }

    /// Moves the playhead to `clip_time`, in clip-local seconds.
    ///
    /// While playing the anchor moves with the playhead, so the requested time
    /// is the position playback continues from.
    pub fn seek(&mut self, now: f64, clip_time: f32) {
        if self.state == PlaybackState::Empty {
            return;
        }
        let target = if clip_time.is_finite() {
            clip_time.clamp(0.0, self.duration)
        } else {
            0.0
        };
        match self.state {
            PlaybackState::Playing => {
                self.position = target;
                self.anchor(now);
            }
            PlaybackState::Ended if target < self.duration => {
                self.position = target;
                self.state = PlaybackState::Paused;
            }
            _ => self.position = target,
        }
    }

    /// Changes the user playback speed, keeping the logical position.
    pub fn set_speed(&mut self, now: f64, speed: f32) {
        let speed = if speed.is_finite() {
            speed.clamp(MIN_SPEED, MAX_SPEED)
        } else {
            1.0
        };
        if self.state == PlaybackState::Playing {
            self.advance(now);
        }
        if self.speed != speed {
            self.speed = speed;
            if self.state == PlaybackState::Playing {
                self.anchor(now);
            }
        }
    }

    /// Re-evaluates the playhead for `now`.
    ///
    /// Returns whether the position changed. Calling it twice with the same
    /// `now` yields the same position, so it is safe to call on every render.
    pub fn advance(&mut self, now: f64) -> bool {
        if self.state != PlaybackState::Playing {
            return false;
        }
        if !now.is_finite() {
            return false;
        }
        let elapsed = (now - self.anchor_time).max(0.0) as f32;
        let raw = self.anchor_position + elapsed * self.speed;
        if !raw.is_finite() {
            return false;
        }
        if raw > self.duration {
            if self.looping && self.duration > 0.0 {
                // One rem_euclid covers every complete loop the elapsed time
                // spans, so a long stall cannot walk the playhead loop by loop.
                let wrapped = raw.rem_euclid(self.duration);
                let changed = (wrapped - self.position).abs() > f32::EPSILON;
                self.position = wrapped;
                self.anchor(now);
                return changed;
            }
            let changed = self.position != self.duration;
            self.position = self.duration;
            self.state = PlaybackState::Ended;
            return changed;
        }
        let changed = raw != self.position;
        self.position = raw;
        changed
    }

    fn anchor(&mut self, now: f64) {
        self.anchor_time = if now.is_finite() { now } else { 0.0 };
        self.anchor_position = self.position;
    }
}

#[cfg(test)]
mod tests;
