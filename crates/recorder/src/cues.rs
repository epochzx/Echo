//! The sounds the recorder plays to say what it has just done: a clip was saved, a
//! recording started, a recording ended.
//!
//! Each is two plucked notes, made here from sine waves, so there is no sound file to ship
//! and how loud they are is decided when they are made. Windows plays them, on its default
//! playback device, from memory this module keeps for as long as the recorder runs.

use std::f32::consts::TAU;
use std::sync::Mutex;

use replay_core::config::Sounds;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FLAGS, SND_MEMORY, SND_NODEFAULT};
use windows::core::PCWSTR;

/// Samples a second, in every sound made here.
const RATE: u32 = 48_000;
const CHANNELS: u16 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cue {
    ClipSaved,
    RecordingStarted,
    RecordingEnded,
}

const CUES: [Cue; 3] = [Cue::ClipSaved, Cue::RecordingStarted, Cue::RecordingEnded];

/// What else sounds with a note: a multiple of its pitch, that one's level beside the
/// note's own, and the seconds in which it falls to about a third of that. One that dies
/// faster than its note is the brightness of the strike.
type With = (f32, f32, f32);

/// One note: when it starts, its pitch, and how it comes and goes.
#[derive(Debug, Clone, Copy)]
struct Note {
    /// Seconds from the start of the sound.
    at: f32,
    /// Hertz. It holds its pitch: a short note whose pitch moves is a drip.
    pitch: f32,
    /// Seconds.
    length: f32,
    /// Seconds it takes to reach full level: a few thousandths for a note that is struck.
    attack: f32,
    /// How fast it dies away: the seconds in which it falls to about a third of its level.
    ring: f32,
    /// The seconds at its end in which it is taken down to silence, on top of dying
    /// away. Stopping short of silence clicks.
    fade: f32,
    with: &'static [With],
    /// How loud it is beside the other notes of its sound.
    level: f32,
}

/// What a sound is made of.
#[derive(Debug, Clone, Copy)]
struct Sound {
    notes: &'static [Note],
    /// How loud it is beside the loudest of the sounds, which is as loud as the volume
    /// says.
    level: f32,
}

/// The lower of the two notes a recording starting or ending is made of: plucked, and
/// gone in a quarter of a second.
const fn low(at: f32) -> Note {
    Note {
        at,
        pitch: 231.,
        length: 0.24,
        attack: 0.004,
        ring: 0.058,
        fade: 0.18,
        with: &[(2., 0.33, 0.04), (3., 0.08, 0.02), (4., 0.08, 0.02)],
        level: 1.,
    }
}

/// The higher of the two, an octave up, which dies sooner.
const fn high(at: f32, level: f32) -> Note {
    Note {
        at,
        pitch: 462.,
        length: 0.2,
        attack: 0.004,
        ring: 0.039,
        fade: 0.1,
        with: &[(2., 0.4, 0.023), (3., 0.12, 0.012)],
        level,
    }
}

impl Cue {
    /// Each is two plucked notes an octave apart. A recording starting is a low note and
    /// then a high one, a quarter of a second on, and one ending is the same two the
    /// other way round. A clip saved is two octaves above them, quicker and quieter, so
    /// it is not taken for either. They follow the sounds Medal plays until told
    /// otherwise, which the user asked for, by what was measured of them (`docs/capture.md`).
    fn sound(self) -> Sound {
        /// Seconds between a recording's two notes.
        const APART: f32 = 0.24;
        /// Seconds between a clip's two.
        const SECOND: f32 = 0.146;
        const SAVED: &[Note] = &[
            // The first strike, clean.
            Note {
                at: 0.,
                pitch: 1046.5,
                length: 0.1,
                attack: 0.001,
                ring: 0.044,
                fade: 0.045,
                with: &[],
                level: 1.,
            },
            // A thin high tone left ringing until the second.
            Note {
                at: 0.,
                pitch: 4186.,
                length: SECOND,
                attack: 0.01,
                ring: 0.5,
                fade: 0.02,
                with: &[],
                level: 0.056,
            },
            // The second strike, an octave up: bright for a few thousandths of a second,
            // and softer than the first after that.
            Note {
                at: SECOND,
                pitch: 2093.,
                length: 0.062,
                attack: 0.0005,
                ring: 0.029,
                fade: 0.035,
                with: &[(2., 1., 0.003), (3., 1.6, 0.003), (3., 0.15, 0.03)],
                level: 0.28,
            },
            // What is left of it, very quietly.
            Note {
                at: SECOND,
                pitch: 2093.,
                length: 0.2,
                attack: 0.05,
                ring: 0.3,
                fade: 0.08,
                with: &[(0.5, 0.4, 0.3), (4., 0.3, 0.3)],
                level: 0.04,
            },
        ];
        const STARTED: &[Note] = &[low(0.), high(APART, 1.)];
        // The note it ends on is the louder of the two.
        const ENDED: &[Note] = &[high(0., 0.7), low(APART)];
        match self {
            // About 10 dB under the other two, as Medal's is: it is far higher, where the
            // ear is keener, and it is heard many times in a session.
            Cue::ClipSaved => Sound {
                notes: SAVED,
                level: 0.33,
            },
            Cue::RecordingStarted => Sound {
                notes: STARTED,
                level: 1.,
            },
            Cue::RecordingEnded => Sound {
                notes: ENDED,
                level: 1.,
            },
        }
    }

    fn wanted(self, sounds: &Sounds) -> bool {
        sounds.volume > 0
            && match self {
                Cue::ClipSaved => sounds.clip_saved,
                Cue::RecordingStarted => sounds.recording_started,
                Cue::RecordingEnded => sounds.recording_ended,
            }
    }
}

impl Sound {
    /// The sound as samples from -1 to 1, one a sample frame, its loudest at 1.
    fn samples(&self) -> Vec<f32> {
        let end = self
            .notes
            .iter()
            .map(|note| note.at + note.length)
            .fold(0., f32::max);
        let mut samples = vec![0.; (end * RATE as f32).ceil() as usize];
        for note in self.notes {
            let first = (note.at * RATE as f32) as usize;
            let count = (note.length * RATE as f32) as usize;
            for (index, sample) in samples[first..].iter_mut().take(count).enumerate() {
                let time = index as f32 / RATE as f32;
                // How far round the wave the note is.
                let turns = TAU * note.pitch * time;
                let shape = swell(time / note.attack) * swell((note.length - time) / note.fade);
                let wave: f32 = (-time / note.ring).exp() * turns.sin()
                    + note
                        .with
                        .iter()
                        .map(|(multiple, level, ring)| {
                            level * (-time / ring).exp() * (turns * multiple).sin()
                        })
                        .sum::<f32>();
                *sample += note.level * shape * wave;
            }
        }
        let loudest = samples
            .iter()
            .fold(0f32, |most, sample| most.max(sample.abs()));
        if loudest > 0. {
            for sample in &mut samples {
                *sample /= loudest;
            }
        }
        samples
    }

    /// The sound as a WAV file in memory, as loud as `volume` percent makes it: the
    /// loudest sample of the loudest sound is at that.
    fn wav(&self, volume: u32) -> Vec<u8> {
        let gain = gain(volume) * self.level * f32::from(i16::MAX);
        let samples = self.samples();
        let bytes = samples.len() * usize::from(CHANNELS) * size_of::<i16>();
        let block = CHANNELS * size_of::<i16>() as u16;
        let mut wav = Vec::with_capacity(44 + bytes);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + bytes as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&CHANNELS.to_le_bytes());
        wav.extend_from_slice(&RATE.to_le_bytes());
        wav.extend_from_slice(&(RATE * u32::from(block)).to_le_bytes());
        wav.extend_from_slice(&block.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(bytes as u32).to_le_bytes());
        for sample in samples {
            let sample = ((sample * gain).round() as i16).to_le_bytes();
            for _ in 0..CHANNELS {
                wav.extend_from_slice(&sample);
            }
        }
        wav
    }
}

/// From 0 to 1 as `along` goes from 0 to 1, easing in and out, and 1 from there on.
fn swell(along: f32) -> f32 {
    let along = along.clamp(0., 1.);
    0.5 - 0.5 * (std::f32::consts::PI * along).cos()
}

/// How loud `volume` percent is, as a share of the loudest a sample can be. The ear hears
/// level by ratio, so half way along is a quarter of the level, not half.
fn gain(volume: u32) -> f32 {
    let share = volume.min(100) as f32 / 100.;
    share * share
}

/// The sounds as they are played now: which are on, and each one's WAV file.
struct Made {
    sounds: Sounds,
    wavs: [Vec<u8>; CUES.len()],
}

/// Windows plays a sound from this memory after `play` has returned, so it lives here,
/// not with whoever asked.
static MADE: Mutex<Option<Made>> = Mutex::new(None);

/// Has the sounds follow the settings from now on: which are played, and how loud. Called
/// when the recorder starts and whenever it reads the settings again. True if they were
/// there already and are now louder or quieter.
pub fn set(sounds: &Sounds) -> bool {
    let mut made = MADE.lock().unwrap();
    if let Some(made) = made
        .as_mut()
        .filter(|made| made.sounds.volume == sounds.volume)
    {
        made.sounds = *sounds;
        return false;
    }
    // A sound still playing is playing from the memory about to go.
    hush();
    let before = made.replace(Made {
        sounds: *sounds,
        wavs: CUES.map(|cue| cue.sound().wav(sounds.volume)),
    });
    before.is_some()
}

/// Plays one of the sounds that are on, for hearing how loud they are now.
pub fn sample() {
    let on = MADE
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|made| CUES.into_iter().find(|cue| cue.wanted(&made.sounds)));
    if let Some(cue) = on {
        play(cue);
    }
}

/// Plays a sound, if the settings have it on, and returns at once. A sound still playing
/// gives way to it. From any thread.
pub fn play(cue: Cue) {
    let made = MADE.lock().unwrap();
    let Some(made) = made.as_ref().filter(|made| cue.wanted(&made.sounds)) else {
        return;
    };
    let wav = &made.wavs[cue as usize];
    // Not Windows' own "ding" where the sound cannot be played: silence then.
    let played = unsafe {
        PlaySoundW(
            PCWSTR(wav.as_ptr().cast()),
            None,
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        )
    };
    if !played.as_bool() {
        eprintln!("sound not played: {cue:?}");
    }
}

/// Stops a sound that is playing.
fn hush() {
    let _ = unsafe { PlaySoundW(PCWSTR::null(), None, SND_FLAGS(0)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A WAV file's samples, one channel of them, and the other checked to be the same.
    fn samples_of(wav: &[u8]) -> Vec<i16> {
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(&wav[36..40], b"data");
        let said = u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize;
        assert_eq!(said, wav.len() - 44);
        assert_eq!(
            u32::from_le_bytes(wav[4..8].try_into().unwrap()) as usize,
            wav.len() - 8
        );
        let (frames, rest) = wav[44..].as_chunks::<4>();
        assert!(rest.is_empty());
        frames
            .iter()
            .map(|&[low, high, right_low, right_high]| {
                let left = i16::from_le_bytes([low, high]);
                assert_eq!(left, i16::from_le_bytes([right_low, right_high]));
                left
            })
            .collect()
    }

    fn loudest(samples: &[i16]) -> i32 {
        samples
            .iter()
            .map(|sample| i32::from(*sample).abs())
            .max()
            .unwrap()
    }

    #[test]
    fn every_sound_is_short_and_ends_in_silence() {
        for cue in CUES {
            let samples = samples_of(&cue.sound().wav(100));
            let seconds = samples.len() as f32 / RATE as f32;
            assert!((0.05..=0.5).contains(&seconds), "{cue:?} is {seconds} s");
            // No click: it starts and ends where silence is.
            assert!(samples[0].abs() < 200, "{cue:?} starts at {}", samples[0]);
            let last = *samples.last().unwrap();
            assert!(last.abs() < 200, "{cue:?} ends at {last}");
        }
    }

    #[test]
    fn the_volume_sets_how_loud_the_loudest_sample_is() {
        let sound = Cue::RecordingStarted.sound();
        let at = |volume| loudest(&samples_of(&sound.wav(volume)));
        assert_eq!(at(0), 0);
        // Half way is a quarter of the level, 12 dB down.
        assert!((at(50) - i32::from(i16::MAX) / 4).abs() <= 1, "{}", at(50));
        assert_eq!(at(100), i32::from(i16::MAX));
        assert_eq!(at(250), at(100));
    }

    #[test]
    fn a_clip_saved_is_quieter_than_a_recording_starting() {
        // Nothing is louder than the volume says, and one sound is as loud as that.
        let at = |cue: Cue| loudest(&samples_of(&cue.sound().wav(100)));
        assert_eq!(at(Cue::RecordingStarted), i32::from(i16::MAX));
        assert_eq!(at(Cue::RecordingEnded), i32::from(i16::MAX));
        let clip = at(Cue::ClipSaved) as f32 / f32::from(i16::MAX);
        assert!((0.25..0.4).contains(&clip), "a clip saved is at {clip}");
    }

    #[test]
    fn a_recording_ending_is_its_starting_turned_round() {
        let pitches = |cue: Cue| -> Vec<f32> {
            let notes = cue.sound().notes;
            notes.iter().map(|note| note.pitch).collect()
        };
        let started = pitches(Cue::RecordingStarted);
        assert_eq!(started[1], started[0] * 2., "it goes up an octave");
        let mut ended = pitches(Cue::RecordingEnded);
        ended.reverse();
        assert_eq!(started, ended);
        // The two fall at the same moments.
        let moments = |cue: Cue| -> Vec<f32> {
            let notes = cue.sound().notes;
            notes.iter().map(|note| note.at).collect()
        };
        assert_eq!(moments(Cue::RecordingStarted), moments(Cue::RecordingEnded));
        // And a clip saved is taken for neither: its lowest note is above their highest.
        let lowest = pitches(Cue::ClipSaved).into_iter().fold(f32::MAX, f32::min);
        assert!(lowest > started[1] * 2.);
    }

    #[test]
    fn each_note_is_struck_and_gone_before_the_next() {
        // What made the first sounds bubbly was notes that went on, sliding. These are
        // plucked: loudest within a hundredth of a second of starting, and all but gone
        // when the second one lands.
        let level = |samples: &[f32], from: f32, to: f32| {
            let from = (from * RATE as f32) as usize;
            let to = ((to * RATE as f32) as usize).min(samples.len());
            samples[from..to]
                .iter()
                .fold(0f32, |most, sample| most.max(sample.abs()))
        };
        for (cue, second) in [
            (Cue::ClipSaved, 0.146),
            (Cue::RecordingStarted, 0.24),
            (Cue::RecordingEnded, 0.24),
        ] {
            let samples = cue.sound().samples();
            let first = level(&samples, 0., 0.01);
            assert!(first > 0.5, "{cue:?} starts at {first}");
            let between = level(&samples, second - 0.02, second);
            assert!(between < 0.1, "{cue:?} is still at {between}");
            let landed = level(&samples, second, second + 0.01);
            assert!(landed > 0.7, "{cue:?} lands at {landed}");
            let end = samples.len() as f32 / RATE as f32;
            assert!(level(&samples, end - 0.02, end) < 0.02, "{cue:?}");
        }
    }

    #[test]
    fn a_sound_turned_off_is_not_wanted() {
        let on = Sounds::default();
        assert!(CUES.iter().all(|cue| cue.wanted(&on)));
        let off = Sounds {
            recording_ended: false,
            ..on
        };
        assert!(Cue::ClipSaved.wanted(&off) && Cue::RecordingStarted.wanted(&off));
        assert!(!Cue::RecordingEnded.wanted(&off));
        // Turned all the way down, none is.
        let silent = Sounds { volume: 0, ..on };
        assert!(CUES.iter().all(|cue| !cue.wanted(&silent)));
    }

    #[test]
    fn the_sounds_are_made_again_only_for_another_volume() {
        // Nothing is played here: `set` only makes the sounds.
        let on = Sounds::default();
        assert!(!set(&on), "made for the first time, not changed");
        // The second sound is the loudest of them.
        let made = || MADE.lock().unwrap().as_ref().unwrap().wavs[1].as_ptr();
        let first = made();
        let switched = set(&Sounds {
            clip_saved: false,
            ..on
        });
        assert!(!switched);
        assert_eq!(made(), first, "a switch alone keeps the sounds");
        assert!(!MADE.lock().unwrap().as_ref().unwrap().sounds.clip_saved);
        assert!(set(&Sounds { volume: 80, ..on }));
        let louder = MADE.lock().unwrap();
        let wav = &louder.as_ref().unwrap().wavs[1];
        assert!(loudest(&samples_of(wav)) > i32::from(i16::MAX) / 2);
    }

    /// The sounds written as WAV files, for the user to listen to and for measuring:
    /// `cargo test -p replay-recorder the_sounds_as_files -- --ignored`. Nothing is
    /// played. They go to the folder `REPLAY_CUES` names, or `target\cues`.
    #[test]
    #[ignore = "writes WAV files for listening to"]
    fn the_sounds_as_files() {
        let sounds = [
            ("clip-saved", Cue::ClipSaved.sound()),
            ("recording-started", Cue::RecordingStarted.sound()),
            ("recording-ended", Cue::RecordingEnded.sound()),
        ];
        let folder = std::env::var_os("REPLAY_CUES").map_or_else(
            || std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..\\..\\target\\cues"),
            std::path::PathBuf::from,
        );
        std::fs::create_dir_all(&folder).unwrap();
        for (name, sound) in sounds {
            // As loud as the recorder plays them until told otherwise.
            let wav = sound.wav(Sounds::default().volume);
            let samples = samples_of(&wav);
            println!(
                "{name}: {:.0} ms, loudest {:.1} dB, starts at {}, ends at {}",
                samples.len() as f32 * 1000. / RATE as f32,
                20. * (loudest(&samples) as f32 / f32::from(i16::MAX)).log10(),
                samples[0],
                samples.last().unwrap(),
            );
            std::fs::write(folder.join(format!("{name}.wav")), wav).unwrap();
        }
    }
}
