//! Lays one audio source's samples on the recorder's clock with no gaps.
//!
//! A device delivers packets when it has sound and nothing when it does not: a loopback of
//! the speakers goes quiet whenever nothing is playing, and a microphone can be unplugged.
//! A sound file cannot have holes, and three tracks can only be mixed and cut together if
//! sample N means the same instant in each. So every source gets a timeline that starts at
//! the clock's origin and is filled, by the device or with silence, all the way along.

use std::collections::VecDeque;

use crate::clock::SECOND;

/// Sample frames a second. Every source is delivered at this rate.
pub const RATE: i64 = 48_000;
/// Stereo. Samples are interleaved, left then right.
pub const CHANNELS: usize = 2;

/// A packet this close to where the last one ended is simply appended (5 ms).
const SOFT: i64 = RATE / 200;
/// A packet further out than this is not drifting, it is out of place (40 ms).
const HARD: i64 = RATE / 25;
/// A source that has delivered nothing for this long is treated as silent (200 ms).
const STALL: i64 = RATE / 5;
/// Silence is filled to this far short of now, leaving room for packets on their way (100 ms).
pub const LAG: i64 = RATE / 10;
/// A timestamp this far ahead is not believed (2 s).
pub const JUMP: i64 = RATE * 2;

/// The sample frame a time on the clock falls in. Times are 100 ns units from the origin.
pub fn frame_at(time: i64) -> i64 {
    (time * RATE_PER_TICK.0).div_euclid(RATE_PER_TICK.1)
}

/// The time a sample frame starts at, rounded up so that `frame_at` gives the frame back.
pub fn time_of(frame: i64) -> i64 {
    -(-frame * RATE_PER_TICK.1).div_euclid(RATE_PER_TICK.0)
}

/// `RATE / SECOND` in lowest terms, which keeps the arithmetic far from overflow.
const RATE_PER_TICK: (i64, i64) = (3, 625);
const _: () = assert!(RATE * RATE_PER_TICK.1 == SECOND * RATE_PER_TICK.0);

#[derive(Debug)]
pub struct Timeline {
    samples: VecDeque<i16>,
    /// The frame, counted from the origin, one past the last sample held.
    end: i64,
    /// Whether the next packet goes exactly where its timestamp says. True until the first
    /// packet and after any stretch of filled silence; otherwise packets are appended and
    /// only nudged, because consecutive packets belong together whatever their stamps say.
    exact: bool,
}

impl Timeline {
    pub fn new() -> Self {
        Self {
            samples: VecDeque::new(),
            end: 0,
            exact: true,
        }
    }

    /// Whole frames waiting to be taken.
    pub fn available(&self) -> usize {
        self.samples.len() / CHANNELS
    }

    /// Forgets what is held and continues from `frame`. For when the clock leaps, as it does
    /// when the PC wakes from sleep.
    pub fn restart(&mut self, frame: i64) {
        self.samples.clear();
        self.end = frame;
        self.exact = true;
    }

    /// The next packet is placed by its timestamp. For a device that was just opened.
    pub fn resync(&mut self) {
        self.exact = true;
    }

    /// Adds a packet that the device stamped with `time`, or `None` if it could not say.
    pub fn push(&mut self, time: Option<i64>, mut packet: &[i16]) {
        let gap = time.map(|time| frame_at(time) - self.end);
        if let Some(gap) = gap.filter(|gap| *gap <= JUMP) {
            let limit = if self.exact { 0 } else { HARD };
            if gap > limit {
                // A hole: the source was quiet, or we were not listening yet.
                self.silence(gap);
            } else if gap < -limit {
                // Sound for a stretch that is already filled; the overlap has to go.
                let overlap = (-gap as usize).min(packet.len() / CHANNELS);
                packet = &packet[overlap * CHANNELS..];
            } else if gap > SOFT {
                // The device's clock runs slower than ours. Repeating one frame per packet
                // lets it catch up without a sound.
                self.samples.extend(packet.iter().take(CHANNELS));
                self.end += 1;
            } else if gap < -SOFT {
                packet = packet.get(CHANNELS..).unwrap_or(&[]);
            }
            // A packet that was all overlap placed nothing, so the next still needs placing.
            self.exact = self.exact && packet.is_empty();
        }
        self.samples.extend(packet);
        self.end += (packet.len() / CHANNELS) as i64;
    }

    /// Called regularly with the frame that is now. A source that has gone quiet is given
    /// silence, so its timeline keeps up with the others.
    pub fn tick(&mut self, now: i64) {
        if now - self.end > STALL {
            self.silence(now - LAG - self.end);
            self.exact = true;
        }
    }

    /// Takes the oldest samples into `block`, if there are enough to fill it.
    pub fn pop(&mut self, block: &mut [i16]) -> bool {
        if self.samples.len() < block.len() {
            return false;
        }
        let taken = self.samples.drain(..block.len());
        for (slot, sample) in block.iter_mut().zip(taken) {
            *slot = sample;
        }
        true
    }

    /// Takes what is held into `block`, with silence after it if that does not fill it.
    /// For a source that will deliver no more.
    pub fn pop_rest(&mut self, block: &mut [i16]) {
        for slot in block {
            *slot = self.samples.pop_front().unwrap_or(0);
        }
    }

    /// The frame, counted from the origin, that what is held ends at.
    pub fn end(&self) -> i64 {
        self.end
    }

    /// Holds silence up to `frame`, if what is held does not reach it, and places the next
    /// packet by its stamp: sound from before `frame` is left out.
    pub fn silent_until(&mut self, frame: i64) {
        if frame > self.end {
            self.silence(frame - self.end);
        }
        self.exact = true;
    }

    fn silence(&mut self, frames: i64) {
        self.samples
            .extend(std::iter::repeat_n(0, frames as usize * CHANNELS));
        self.end += frames;
    }
}

/// Sources added together, each at its level, clipped where the sum is too loud.
pub fn mix(sources: &[(&[i16], f32)], out: &mut [i16]) {
    for (at, out) in out.iter_mut().enumerate() {
        let sum: f32 = sources
            .iter()
            .map(|(samples, level)| f32::from(samples[at]) * level)
            .sum();
        *out = sum.round().clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A packet of `frames` frames, every sample `value`.
    fn packet(frames: usize, value: i16) -> Vec<i16> {
        vec![value; frames * CHANNELS]
    }

    /// Everything the timeline holds, one value per frame (the left channel).
    fn drain(timeline: &mut Timeline) -> Vec<i16> {
        let mut block = vec![0; timeline.available() * CHANNELS];
        assert!(timeline.pop(&mut block));
        block.iter().step_by(CHANNELS).copied().collect()
    }

    #[test]
    fn frames_and_times_agree() {
        assert_eq!(frame_at(SECOND), RATE);
        assert_eq!(time_of(RATE), SECOND);
        assert_eq!(frame_at(time_of(1024)), 1024);
        assert_eq!(frame_at(-1), -1);
    }

    #[test]
    fn packets_in_a_row_are_joined_as_they_are() {
        let mut timeline = Timeline::new();
        timeline.push(Some(0), &packet(480, 1));
        timeline.push(Some(time_of(480)), &packet(480, 2));
        let held = drain(&mut timeline);
        assert_eq!(held.len(), 960);
        assert_eq!((held[479], held[480]), (1, 2));
    }

    #[test]
    fn the_first_packet_lands_where_its_stamp_says() {
        let mut timeline = Timeline::new();
        timeline.push(Some(time_of(100)), &packet(10, 7));
        let held = drain(&mut timeline);
        assert_eq!(held.len(), 110);
        assert_eq!((held[99], held[100]), (0, 7));
    }

    #[test]
    fn sound_from_before_the_start_is_left_out() {
        let mut timeline = Timeline::new();
        timeline.push(Some(time_of(-30)), &packet(20, 7));
        assert_eq!(timeline.available(), 0);
        // Still before the start in part: only the last 5 frames belong.
        timeline.push(Some(time_of(-10)), &packet(15, 8));
        assert_eq!(drain(&mut timeline), vec![8; 5]);
    }

    #[test]
    fn a_hole_in_the_middle_becomes_silence() {
        let mut timeline = Timeline::new();
        timeline.push(Some(0), &packet(480, 1));
        timeline.push(Some(time_of(480 + 4800)), &packet(480, 2));
        let held = drain(&mut timeline);
        assert_eq!(held.len(), 480 + 4800 + 480);
        assert_eq!((held[480], held[5279], held[5280]), (0, 0, 2));
    }

    #[test]
    fn a_small_wobble_in_the_stamps_changes_nothing() {
        let mut timeline = Timeline::new();
        timeline.push(Some(0), &packet(480, 1));
        timeline.push(Some(time_of(480 + 100)), &packet(480, 2));
        timeline.push(Some(time_of(960 - 100)), &packet(480, 3));
        assert_eq!(timeline.available(), 1440);
    }

    #[test]
    fn a_slow_device_is_caught_up_one_frame_at_a_time() {
        let mut timeline = Timeline::new();
        timeline.push(Some(0), &packet(480, 1));
        // 10 ms later than it should be: past the wobble, short of a hole.
        timeline.push(Some(time_of(480 + 480)), &packet(480, 2));
        assert_eq!(timeline.available(), 480 + 481);
    }

    #[test]
    fn a_fast_device_is_held_back_one_frame_at_a_time() {
        let mut timeline = Timeline::new();
        timeline.push(Some(0), &packet(960, 1));
        timeline.push(Some(time_of(960 - 480)), &packet(480, 2));
        assert_eq!(timeline.available(), 960 + 479);
    }

    #[test]
    fn a_packet_without_a_stamp_is_appended() {
        let mut timeline = Timeline::new();
        timeline.push(None, &packet(480, 1));
        assert_eq!(timeline.available(), 480);
    }

    #[test]
    fn a_stamp_from_the_far_future_is_not_believed() {
        let mut timeline = Timeline::new();
        timeline.push(Some(time_of(RATE * 3600)), &packet(480, 1));
        assert_eq!(timeline.available(), 480);
    }

    #[test]
    fn a_quiet_source_is_filled_with_silence() {
        let mut timeline = Timeline::new();
        timeline.push(Some(0), &packet(480, 1));
        // Not quiet for long enough yet.
        timeline.tick(480 + STALL);
        assert_eq!(timeline.available(), 480);
        timeline.tick(RATE);
        assert_eq!(timeline.available() as i64, RATE - LAG);
    }

    #[test]
    fn sound_after_silence_lands_where_its_stamp_says() {
        let mut timeline = Timeline::new();
        timeline.tick(RATE);
        // 10 ms past the end of the silence: placed there, not nudged towards it.
        timeline.push(Some(time_of(RATE - LAG + 480)), &packet(10, 5));
        let held = drain(&mut timeline);
        assert_eq!(held.len() as i64, RATE - LAG + 490);
        assert_eq!(held[(RATE - LAG + 480) as usize], 5);
    }

    #[test]
    fn restarting_drops_what_was_held() {
        let mut timeline = Timeline::new();
        timeline.push(Some(0), &packet(480, 1));
        timeline.restart(RATE * 60);
        assert_eq!(timeline.available(), 0);
        timeline.push(Some(time_of(RATE * 60 + 5)), &packet(10, 2));
        assert_eq!(timeline.available(), 15);
    }

    #[test]
    fn sound_from_before_a_silence_asked_for_is_left_out() {
        let mut timeline = Timeline::new();
        timeline.restart(1000);
        timeline.silent_until(1100);
        timeline.push(Some(time_of(1050)), &packet(100, 4));
        assert_eq!(timeline.end(), 1150);
        let held = drain(&mut timeline);
        assert_eq!((held[99], held[100], held.len()), (0, 4, 150));
    }

    #[test]
    fn the_rest_is_taken_with_silence_after_it() {
        let mut timeline = Timeline::new();
        timeline.push(Some(0), &packet(1, 9));
        let mut block = [1; 4];
        timeline.pop_rest(&mut block);
        assert_eq!(block, [9, 9, 0, 0]);
    }

    #[test]
    fn a_block_is_only_taken_whole() {
        let mut timeline = Timeline::new();
        timeline.push(Some(0), &packet(10, 1));
        let mut block = [0; 32];
        assert!(!timeline.pop(&mut block));
        assert_eq!(timeline.available(), 10);
    }

    #[test]
    fn the_mix_adds_the_microphone_at_its_level() {
        let mut out = [0; 2];
        mix(&[(&[1000, -1000], 1.0), (&[400, 400], 0.5)], &mut out);
        assert_eq!(out, [1200, -800]);
    }

    #[test]
    fn a_sound_alone_is_at_its_level_too() {
        let mut out = [0; 2];
        mix(&[(&[1000, -1000], 0.5)], &mut out);
        assert_eq!(out, [500, -500]);
        mix(&[(&[30000, -30000], 2.0)], &mut out);
        assert_eq!(out, [i16::MAX, i16::MIN]);
    }

    #[test]
    fn the_mix_takes_any_number_of_sources() {
        let mut out = [0; 2];
        mix(
            &[(&[1000, -1000], 1.0), (&[400, 400], 0.5), (&[-50, 50], 1.0)],
            &mut out,
        );
        assert_eq!(out, [1150, -750]);
    }

    #[test]
    fn the_mix_clips_and_does_not_wrap() {
        let mut out = [0; 2];
        mix(
            &[(&[30000, -30000], 1.0), (&[30000, -30000], 1.0)],
            &mut out,
        );
        assert_eq!(out, [i16::MAX, i16::MIN]);
    }
}
