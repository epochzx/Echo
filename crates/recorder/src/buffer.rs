//! The replay buffer: the most recent stretch of compressed frames, held in memory so a
//! clip of what just happened can be written at any moment.

use std::collections::VecDeque;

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
#[derive(Debug)]
pub struct ReplayBuffer<T> {
    frames: VecDeque<Frame<T>>,
    window: i64,
}

impl<T: Clone> ReplayBuffer<T> {
    pub fn new(window: i64) -> Self {
        Self {
            frames: VecDeque::new(),
            window,
        }
    }

    pub fn push(&mut self, time: i64, keyframe: bool, payload: T) {
        self.frames.push_back(Frame {
            time,
            keyframe,
            payload,
        });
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

    /// The time of the newest frame held.
    pub fn newest(&self) -> Option<i64> {
        self.frames.back().map(|frame| frame.time)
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
    fn empty_buffer_gives_an_empty_clip() {
        assert!(ReplayBuffer::<i64>::new(30).snapshot().is_empty());
    }
}
