//! The replay buffer: the most recent stretch of compressed frames, held in memory so a
//! clip of what just happened can be written at any moment.

use std::collections::VecDeque;
use std::sync::Arc;

/// A compressed frame as it is kept and passed about: its bytes and nothing else, shared
/// with any file being written from it. A file is given a Media Foundation sample around
/// them, made when it is written (`clip::stamped`); kept for as long as a frame is, one
/// measured about 0.4 KB a frame of sound more than the bytes alone.
pub type Bytes = Arc<[u8]>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame<T> {
    /// Presentation time in 100 ns units.
    pub time: i64,
    pub keyframe: bool,
    pub payload: T,
}

/// Holds at least `window` of frames, and always starts on a keyframe, because a video
/// cannot be cut anywhere else without re-encoding. It therefore runs up to one keyframe
/// interval longer than the window.
pub struct ReplayBuffer<T> {
    frames: VecDeque<Frame<T>>,
    window: i64,
    /// Shown every frame as it is pushed, while the session is recorded whole.
    tap: Option<Tap<T>>,
}

/// Something that is shown every frame a buffer is given, until it says it wants no more.
pub type Tap<T> = Box<dyn FnMut(&Frame<T>) -> bool + Send>;

impl<T: Clone> ReplayBuffer<T> {
    pub fn new(window: i64) -> Self {
        Self {
            frames: VecDeque::new(),
            window,
            tap: None,
        }
    }

    /// Has `tap` shown every frame pushed from now on, in place of any tap before it. It
    /// is let go the first time it answers false. Whoever holds the buffer's lock across
    /// this and a read of what the buffer holds misses no frame and sees none twice.
    pub fn tap(&mut self, tap: Tap<T>) {
        self.tap = Some(tap);
    }

    pub fn untap(&mut self) {
        self.tap = None;
    }

    /// The frames held from the newest keyframe on: the least a file can start with and
    /// still show the present. None before the first keyframe.
    pub fn since_keyframe(&self) -> Vec<Frame<T>> {
        let Some(newest) = self.frames.iter().rposition(|frame| frame.keyframe) else {
            return Vec::new();
        };
        self.frames.iter().skip(newest).cloned().collect()
    }

    pub fn push(&mut self, time: i64, keyframe: bool, payload: T) {
        let frame = Frame {
            time,
            keyframe,
            payload,
        };
        if self.tap.as_mut().is_some_and(|tap| !tap(&frame)) {
            self.tap = None;
        }
        self.frames.push_back(frame);
        // The newest keyframe that is a full window old becomes the start; everything
        // before it can no longer be part of a clip.
        let cutoff = time - self.window;
        let mut start = None;
        for (index, frame) in self.frames.iter().enumerate() {
            if frame.time > cutoff {
                break;
            }
            if frame.keyframe {
                start = Some(index);
            }
        }
        if let Some(start) = start {
            self.frames.drain(..start);
        }
    }

    /// The frames a clip saved now would hold, oldest first, starting on a keyframe.
    pub fn snapshot(&self) -> Vec<Frame<T>> {
        self.frames
            .iter()
            .skip_while(|frame| !frame.keyframe)
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pushes frames 1 apart from `from` to `to`, with a keyframe every `gop`.
    fn fill(buffer: &mut ReplayBuffer<i64>, from: i64, to: i64, gop: i64) {
        for time in from..=to {
            buffer.push(time, time % gop == 0, time);
        }
    }

    fn times(buffer: &ReplayBuffer<i64>) -> Vec<i64> {
        buffer.snapshot().iter().map(|frame| frame.time).collect()
    }

    #[test]
    fn keeps_everything_until_the_window_is_full() {
        let mut buffer = ReplayBuffer::new(30);
        fill(&mut buffer, 0, 20, 10);
        assert_eq!(times(&buffer), (0..=20).collect::<Vec<_>>());
    }

    #[test]
    fn starts_on_the_newest_keyframe_a_full_window_old() {
        let mut buffer = ReplayBuffer::new(30);
        fill(&mut buffer, 0, 65, 10);
        // 65 - 30 = 35, and the newest keyframe at or before 35 is 30.
        assert_eq!(times(&buffer), (30..=65).collect::<Vec<_>>());
    }

    #[test]
    fn never_holds_less_than_the_window_once_full() {
        let mut buffer = ReplayBuffer::new(30);
        for time in 0..=200 {
            buffer.push(time, time % 10 == 0, time);
            if time >= 30 {
                let held = times(&buffer);
                assert!(
                    time - held[0] >= 30,
                    "at {time} the buffer starts at {}",
                    held[0]
                );
                assert!(
                    time - held[0] < 40,
                    "at {time} the buffer starts at {}",
                    held[0]
                );
            }
        }
    }

    #[test]
    fn a_keyframe_exactly_a_window_old_is_the_start() {
        let mut buffer = ReplayBuffer::new(30);
        fill(&mut buffer, 0, 40, 10);
        assert_eq!(times(&buffer)[0], 10);
    }

    #[test]
    fn leading_frames_before_the_first_keyframe_are_left_out() {
        let mut buffer = ReplayBuffer::new(30);
        buffer.push(1, false, 1);
        buffer.push(2, false, 2);
        buffer.push(3, true, 3);
        buffer.push(4, false, 4);
        assert_eq!(times(&buffer), vec![3, 4]);
    }

    #[test]
    fn nothing_is_dropped_without_a_keyframe_to_start_on() {
        let mut buffer = ReplayBuffer::new(30);
        buffer.push(0, true, 0);
        for time in 1..=100 {
            buffer.push(time, false, time);
        }
        assert_eq!(times(&buffer).len(), 101);
    }

    #[test]
    fn a_tap_is_shown_every_frame_until_it_has_had_enough() {
        use std::sync::{Arc, Mutex};

        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut buffer = ReplayBuffer::new(30);
        fill(&mut buffer, 0, 4, 10);
        let record = Arc::clone(&seen);
        buffer.tap(Box::new(move |frame: &Frame<i64>| {
            record.lock().unwrap().push(frame.time);
            frame.time < 7
        }));
        fill(&mut buffer, 5, 9, 10);
        // Nothing from before it was there, and nothing after it answered false at 7.
        assert_eq!(*seen.lock().unwrap(), vec![5, 6, 7]);
        // The buffer holds every frame all the same.
        assert_eq!(times(&buffer), (0..=9).collect::<Vec<_>>());

        let record = Arc::clone(&seen);
        buffer.tap(Box::new(move |frame: &Frame<i64>| {
            record.lock().unwrap().push(frame.time);
            true
        }));
        buffer.push(10, true, 10);
        buffer.untap();
        buffer.push(11, false, 11);
        assert_eq!(*seen.lock().unwrap(), vec![5, 6, 7, 10]);
    }

    #[test]
    fn a_file_can_start_at_the_newest_keyframe() {
        let mut buffer = ReplayBuffer::new(30);
        assert!(buffer.since_keyframe().is_empty());
        buffer.push(1, false, 1);
        assert!(buffer.since_keyframe().is_empty(), "no keyframe yet");
        fill(&mut buffer, 2, 27, 10);
        let since: Vec<i64> = buffer
            .since_keyframe()
            .iter()
            .map(|frame| frame.time)
            .collect();
        assert_eq!(since, (20..=27).collect::<Vec<_>>());
    }

    #[test]
    fn empty_buffer_gives_an_empty_clip() {
        assert!(ReplayBuffer::<i64>::new(30).snapshot().is_empty());
    }
}
