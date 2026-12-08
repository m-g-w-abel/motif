//! Playing in step with another engine (listen-along, #333): it says which
//! position it hears at which moment ([`Target`], on this engine's clock),
//! and the [`Follower`] decides how this engine's audio gets there: a start
//! at the exact moment after a jump, then small speed changes (through the
//! resampler, inaudible) against drift, and a hard seek past [`HARD`].

use std::time::{Duration, Instant};

use protocol::ListenSync;

/// Where the engine followed is: `position` of its entry `entry` heard at
/// `at`, moving on in real time while `playing`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Target {
    pub entry: u64,
    pub position: Duration,
    pub at: Instant,
    pub playing: bool,
}

impl Target {
    /// The position heard there at `now`.
    pub fn at(&self, now: Instant) -> Duration {
        if !self.playing {
            return self.position;
        }
        match now.checked_duration_since(self.at) {
            Some(since) => self.position + since,
            None => self.position.saturating_sub(self.at - now),
        }
    }
}

/// Further off than this, the audio jumps rather than catching up.
pub const HARD: Duration = Duration::from_millis(200);
/// A new target this far from the last one's course is a jump (a seek).
const JUMP: Duration = Duration::from_millis(30);
/// How far ahead a start is set: time to open and decode the audio. Later
/// audio starts on time anyway, minus what was late.
pub const LEAD: Duration = Duration::from_millis(150);
/// How long after a start the audio is left alone: what is heard at first
/// is still the silence before it.
const SETTLE: Duration = Duration::from_millis(300);
/// A start that lands further off than this, once settled, starts again
/// corrected by what it missed: speed changes would take seconds to make
/// it up (60 ms at 0.5 % is 12 s).
const NEAR: Duration = Duration::from_millis(25);
/// How many times a start is tried again before steering takes what it got.
const RESTARTS: u32 = 2;
/// Speed change per second of error, and per second of error a second:
/// slow enough to stay stable behind the half second the audio buffer
/// holds (a change is heard that much later).
const KP: f64 = 0.5;
const KI: f64 = 0.1;
/// Heard within this of the target is in sync, as told ([`Follower::sync`]).
const IN_SYNC: Duration = Duration::from_millis(25);
/// The largest speed change: 0.5 % is inaudible with the sinc resampler (#328).
pub const MAX_CHANGE: f64 = 0.005;

/// What to do to keep in step.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step {
    /// Nothing yet.
    Wait,
    /// Start `position` so that it is heard at the moment given.
    Start(Duration, Instant),
    /// Play at this speed.
    Speed(f64),
}

#[derive(Debug, Default)]
pub struct Follower {
    target: Option<Target>,
    /// Sum of error over time (s·s): the steady drift between the clocks.
    integral: f64,
    /// A start is due.
    start: bool,
    /// Steering waits till then.
    settled: Option<Instant>,
    last: Option<Instant>,
    /// Added to where starts start (s): what starts were found to miss,
    /// e.g. a device that starts its audio late.
    correction: f64,
    /// The first step after a start checks where it landed.
    checking: bool,
    /// Starts tried again since the last jump.
    restarts: u32,
    /// Paused on this device: the host plays on ([`Follower::hold`]).
    held: bool,
}

impl Follower {
    /// Follows `target` from now on; jumps and resuming start again.
    pub fn retarget(&mut self, target: Target, now: Instant) {
        let jumped = match self.target {
            None => true,
            Some(old) => {
                old.entry != target.entry
                    || (target.playing && !old.playing)
                    || old.at(now).abs_diff(target.at(now)) > JUMP
            }
        };
        self.start |= jumped;
        if jumped {
            self.restarts = 0;
        }
        self.target = Some(target);
    }

    pub fn target(&self) -> Option<Target> {
        self.target
    }

    /// Paused here while the host plays on (`true`), or played again: that
    /// starts where the host is by then.
    pub fn hold(&mut self, held: bool) {
        if self.held && !held {
            self.start = true;
            self.restarts = 0;
        }
        self.held = held;
    }

    pub fn held(&self) -> bool {
        self.held
    }

    /// How in step `heard` (`None`: no audio heard yet) is with the target.
    pub fn sync(&self, heard: Option<Duration>, now: Instant) -> ListenSync {
        let Some(target) = self.target.filter(|t| t.playing) else {
            return ListenSync::InSync;
        };
        match heard {
            _ if self.held => ListenSync::PausedHere,
            None => ListenSync::Buffering,
            Some(heard) if heard.abs_diff(target.at(now)) <= IN_SYNC => ListenSync::InSync,
            Some(_) => ListenSync::CatchingUp,
        }
    }

    /// A start, if one is due: where to start and when, from now.
    pub fn start(&mut self, now: Instant) -> Option<(Duration, Instant)> {
        let target = self
            .target
            .filter(|t| t.playing && self.start && !self.held)?;
        self.start = false;
        let at = now + LEAD;
        self.settled = Some(at + SETTLE);
        self.last = None;
        self.checking = true;
        let position = target.at(at).as_secs_f64() + self.correction;
        Some((Duration::from_secs_f64(position.max(0.0)), at))
    }

    /// What to do now that `heard` (of the entry followed) is heard.
    pub fn step(&mut self, heard: Duration, now: Instant) -> Step {
        let Some(target) = self.target.filter(|t| t.playing) else {
            return Step::Wait;
        };
        if self.start {
            return self
                .start(now)
                .map_or(Step::Wait, |(p, at)| Step::Start(p, at));
        }
        if self.settled.is_some_and(|at| now < at) {
            return Step::Wait;
        }
        let want = target.at(now);
        if heard.abs_diff(want) > HARD {
            self.start = true;
            return self
                .start(now)
                .map_or(Step::Wait, |(p, at)| Step::Start(p, at));
        }
        // Ahead (positive): slow down.
        let error = heard.as_secs_f64() - want.as_secs_f64();
        if std::mem::take(&mut self.checking)
            && heard.abs_diff(want) > NEAR
            && self.restarts < RESTARTS
        {
            self.restarts += 1;
            self.correction -= error;
            self.start = true;
            return self
                .start(now)
                .map_or(Step::Wait, |(p, at)| Step::Start(p, at));
        }
        let dt = self.last.map_or(0.0, |last| (now - last).as_secs_f64());
        self.last = Some(now);
        // The integral alone may at most make up the largest change.
        let limit = MAX_CHANGE / KI;
        self.integral = (self.integral + error * dt).clamp(-limit, limit);
        let change = (KP * error + KI * self.integral).clamp(-MAX_CHANGE, MAX_CHANGE);
        Step::Speed(1.0 - change)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(entry: u64, ms: u64, at: Instant, playing: bool) -> Target {
        Target {
            entry,
            position: Duration::from_millis(ms),
            at,
            playing,
        }
    }

    #[test]
    fn a_new_entry_a_seek_or_resuming_starts_again_and_a_repeat_does_not() {
        let t0 = Instant::now();
        let mut f = Follower::default();
        f.retarget(target(1, 1000, t0, true), t0);
        let (position, at) = f.start(t0).expect("the first target starts");
        assert_eq!(at, t0 + LEAD);
        assert_eq!(position, Duration::from_millis(1000) + LEAD);
        assert_eq!(f.start(t0), None, "once");

        // The same course told again, a little later: no start.
        let later = t0 + Duration::from_secs(1);
        f.retarget(target(1, 2005, later, true), later);
        assert_eq!(f.start(later), None);
        // A seek.
        f.retarget(target(1, 30_000, later, true), later);
        assert!(f.start(later).is_some());
        // Paused: nothing to start, till it plays again.
        f.retarget(target(1, 30_000, later, false), later);
        assert_eq!(f.start(later), None);
        f.retarget(target(1, 30_000, later, true), later);
        assert!(f.start(later).is_some());
        // The next entry, even where the course goes on.
        f.retarget(target(2, 30_000, later, true), later);
        assert!(f.start(later).is_some());
    }

    #[test]
    fn far_off_audio_jumps_and_near_audio_changes_speed_towards_the_target() {
        let t0 = Instant::now();
        let mut f = Follower::default();
        f.retarget(target(1, 0, t0, true), t0);
        assert!(matches!(f.step(Duration::ZERO, t0), Step::Start(..)));
        let now = t0 + LEAD + SETTLE;
        let want = Duration::from_millis(0) + LEAD + SETTLE;
        // Ahead by 10 ms: slower; behind: faster; never past the limit.
        match f.step(want + Duration::from_millis(10), now) {
            Step::Speed(s) => assert!((1.0 - MAX_CHANGE..1.0).contains(&s), "{s}"),
            other => panic!("{other:?}"),
        }
        match f.step(want - Duration::from_millis(150), now) {
            Step::Speed(s) => assert_eq!(s, 1.0 + MAX_CHANGE),
            other => panic!("{other:?}"),
        }
        match f.step(want + HARD + Duration::from_millis(1), now) {
            Step::Start(position, at) => {
                assert_eq!(at, now + LEAD);
                assert_eq!(position, want + LEAD);
            }
            other => panic!("{other:?}"),
        }
    }

    /// A start that lands 60 ms late (a device that starts late every time)
    /// starts once more, earlier by what it missed, rather than taking
    /// seconds of speed change to catch up; the next start lands right away.
    #[test]
    fn a_start_that_lands_off_starts_again_corrected() {
        let late = Duration::from_millis(60);
        let t0 = Instant::now();
        let mut f = Follower::default();
        f.retarget(target(1, 0, t0, true), t0);
        // The device: whatever it is told to start is heard `late` behind.
        let heard = |start: (Duration, Instant), now: Instant| start.0 + (now - start.1) - late;
        let first = f.start(t0).unwrap();
        let now = first.1 + SETTLE;
        let second = match f.step(heard(first, now), now) {
            Step::Start(p, at) => (p, at),
            other => panic!("expected a start again, got {other:?}"),
        };
        let now = second.1 + SETTLE;
        let error = heard(second, now).abs_diff(f.target().unwrap().at(now));
        assert!(error < Duration::from_millis(1), "{error:?}");
        assert!(matches!(f.step(heard(second, now), now), Step::Speed(_)));
        // A seek later lands right at once: the correction is kept.
        f.retarget(target(1, 60_000, now, true), now);
        let third = f.start(now).unwrap();
        let now = third.1 + SETTLE;
        let error = heard(third, now).abs_diff(f.target().unwrap().at(now));
        assert!(error < Duration::from_millis(1), "{error:?}");
        assert!(matches!(f.step(heard(third, now), now), Step::Speed(_)));
    }

    /// A small leftover is steered, not started again (a restart is heard).
    #[test]
    fn a_start_that_lands_near_is_steered() {
        let t0 = Instant::now();
        let mut f = Follower::default();
        f.retarget(target(1, 0, t0, true), t0);
        let (p, at) = f.start(t0).unwrap();
        let now = at + SETTLE;
        let heard = p + SETTLE + Duration::from_millis(10);
        assert!(matches!(f.step(heard, now), Step::Speed(s) if s < 1.0));
    }

    /// Starts that land off at random are tried again a few times, not forever.
    #[test]
    fn restarts_are_limited() {
        let t0 = Instant::now();
        let mut f = Follower::default();
        f.retarget(target(1, 0, t0, true), t0);
        let (mut p, mut at) = f.start(t0).unwrap();
        let mut starts = 1;
        for i in 0..10 {
            let now = at + SETTLE;
            // Off by ±80 ms in turn: no correction ever lands.
            let off = Duration::from_millis(80);
            let heard = if i % 2 == 0 {
                p + SETTLE + off
            } else {
                p + SETTLE - off
            };
            if let Step::Start(p2, at2) = f.step(heard, now) {
                starts += 1;
                (p, at) = (p2, at2);
            }
        }
        assert!(starts <= 1 + RESTARTS as usize, "{starts}");
    }

    /// The audio runs 0.2 % fast (a device clock that is off): steered by
    /// its speed, it ends within a millisecond of the target and stays.
    #[test]
    fn drift_is_steered_out() {
        let t0 = Instant::now();
        let mut f = Follower::default();
        f.retarget(target(1, 0, t0, true), t0);
        let (mut heard, start) = f.start(t0).unwrap();
        let mut now = start;
        let mut speed = 1.0;
        // The audio buffer: a speed set now is heard half a second later.
        let mut pending = std::collections::VecDeque::from(vec![1.0; 5]);
        let tick = Duration::from_millis(100);
        let mut worst_late = 0.0f64;
        for i in 0..1200 {
            now += tick;
            let heard_speed = pending.pop_front().unwrap();
            heard += Duration::from_secs_f64(tick.as_secs_f64() * heard_speed * 1.002);
            if let Step::Speed(s) = f.step(heard, now) {
                speed = s;
            }
            pending.push_back(speed);
            let error = (heard.as_secs_f64() - f.target().unwrap().at(now).as_secs_f64()).abs();
            if i > 300 {
                worst_late = worst_late.max(error);
            }
        }
        assert!(worst_late < 0.001, "{worst_late}");
        assert!((speed * 1.002 - 1.0).abs() < 0.0002, "{speed}");
    }

    /// Paused here while the host plays on (#334): nothing starts, and
    /// Play starts again where the host is then, not where it paused.
    #[test]
    fn held_starts_nothing_and_release_starts_at_the_live_position() {
        let t0 = Instant::now();
        let mut f = Follower::default();
        f.retarget(target(1, 0, t0, true), t0);
        assert!(f.start(t0).is_some());
        f.hold(true);
        let later = t0 + Duration::from_secs(10);
        // Told again while held: the course goes on, nothing to start.
        f.retarget(target(1, 10_000, later, true), later);
        assert_eq!(f.start(later), None);
        assert_eq!(f.sync(None, later), ListenSync::PausedHere);
        f.hold(false);
        let (position, at) = f.start(later).expect("released, it starts again");
        assert_eq!(position, Duration::from_secs(10) + LEAD);
        assert_eq!(at, later + LEAD);
    }

    #[test]
    fn sync_says_how_far_off_what_is_heard_is() {
        let t0 = Instant::now();
        let mut f = Follower::default();
        f.retarget(target(1, 5_000, t0, true), t0);
        let want = Duration::from_secs(5);
        assert_eq!(f.sync(None, t0), ListenSync::Buffering, "nothing heard yet");
        let near = want + Duration::from_millis(10);
        assert_eq!(f.sync(Some(near), t0), ListenSync::InSync);
        let off = want + Duration::from_millis(80);
        assert_eq!(f.sync(Some(off), t0), ListenSync::CatchingUp);
        // Both paused: nothing to be off from.
        f.retarget(target(1, 5_000, t0, false), t0);
        assert_eq!(f.sync(None, t0), ListenSync::InSync);
    }
}
