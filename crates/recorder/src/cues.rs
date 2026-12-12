//! The sounds the recorder plays to say what it has just done: a clip was saved, a
//! recording started, a recording ended.
//!
//! Each is a short dry knock or two, made here from sine waves, so there is no sound file
//! to ship and how loud they are is decided when they are made. Windows plays them, on its
//! default playback device, from memory this module keeps for as long as the recorder runs.

use std::f32::consts::TAU;
use std::sync::Mutex;

use replay_core::config::Sounds;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FLAGS, SND_MEMORY, SND_NODEFAULT};
use windows::core::PCWSTR;

/// Samples a second, in every sound made here.
const RATE: u32 = 48_000;
const CHANNELS: u16 = 2;
/// How long a note's end takes to reach silence, in seconds. Stopping short of silence
/// clicks.
const RELEASE: f32 = 0.012;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cue {
    ClipSaved,
    RecordingStarted,
    RecordingEnded,
}

const CUES: [Cue; 3] = [Cue::ClipSaved, Cue::RecordingStarted, Cue::RecordingEnded];

/// One note: when it starts, its pitch, and how it comes and goes.
#[derive(Debug, Clone, Copy)]
struct Note {
    /// Seconds from the start of the sound.
    at: f32,
    /// Hertz. It holds its pitch: a short note whose pitch moves is a drip.
    pitch: f32,
    /// Seconds.
    length: f32,
    /// Seconds it takes to reach full level: a few thousandths for a note that is struck,
    /// many more for one that swells in.
    attack: f32,
    /// How fast it dies away: the seconds in which it falls to about a third of its level.
    ring: f32,
    /// What else sounds with it: a multiple of its pitch, above it or below, and that
    /// one's level beside the note's own.
    with: &'static [(f32, f32)],
    /// How loud it is beside the other notes of its sound.
    level: f32,
}

/// What a sound is made of.
#[derive(Debug, Clone, Copy)]
struct Sound {
    notes: &'static [Note],
}

/// A short dry knock: struck, and gone in a few hundredths of a second. What sounds with
/// it is below it and not in tune with it, which is what makes it a knock on wood and not
/// a beep.
const fn knock(at: f32, pitch: f32) -> Note {
    Note {
        at,
        pitch,
        length: 0.07,
        attack: 0.002,
        ring: 0.01,
        with: &[(0.68, 0.4), (0.59, 0.32), (0.38, 0.28)],
        level: 1.,
    }
}

impl Cue {
    /// A clip saved is one knock. A recording starting is two, the second higher, and one
    /// ending is the same two the other way round, so the two are told apart by which way
    /// they go and neither is taken for a clip.
    fn sound(self) -> Sound {
        const SAVED: &[Note] = &[knock(0., 660.)];
        const STARTED: &[Note] = &[knock(0., 520.), knock(0.11, 700.)];
        const ENDED: &[Note] = &[knock(0., 700.), knock(0.11, 520.)];
        Sound {
            notes: match self {
                Cue::ClipSaved => SAVED,
                Cue::RecordingStarted => STARTED,
                Cue::RecordingEnded => ENDED,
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
                let level = swell(time / note.attack)
                    * swell((note.length - time) / RELEASE)
                    * (-time / note.ring).exp();
                let wave: f32 = turns.sin()
                    + note
                        .with
                        .iter()
                        .map(|(multiple, level)| level * (turns * multiple).sin())
                        .sum::<f32>();
                *sample += note.level * level * wave;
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

    /// The sound as a WAV file in memory, its loudest sample at `volume` percent.
    fn wav(&self, volume: u32) -> Vec<u8> {
        let gain = gain(volume) * f32::from(i16::MAX);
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
            assert!((0.05..=0.4).contains(&seconds), "{cue:?} is {seconds} s");
            // No click: it starts and ends where silence is.
            assert!(samples[0].abs() < 200, "{cue:?} starts at {}", samples[0]);
            let last = *samples.last().unwrap();
            assert!(last.abs() < 200, "{cue:?} ends at {last}");
            // And nothing in it is cut off at the top.
            assert_eq!(loudest(&samples), i32::from(i16::MAX), "{cue:?}");
        }
    }

    #[test]
    fn the_volume_sets_how_loud_the_loudest_sample_is() {
        let sound = Cue::ClipSaved.sound();
        let at = |volume| loudest(&samples_of(&sound.wav(volume)));
        assert_eq!(at(0), 0);
        // Half way is a quarter of the level, 12 dB down.
        assert!((at(50) - i32::from(i16::MAX) / 4).abs() <= 1, "{}", at(50));
        assert_eq!(at(100), i32::from(i16::MAX));
        assert_eq!(at(250), at(100));
    }

    #[test]
    fn a_recording_ending_is_its_starting_turned_round() {
        let pitches = |cue: Cue| -> Vec<f32> {
            let notes = cue.sound().notes;
            notes.iter().map(|note| note.pitch).collect()
        };
        let started = pitches(Cue::RecordingStarted);
        assert!(started[0] < started[1], "it goes up");
        let mut ended = pitches(Cue::RecordingEnded);
        ended.reverse();
        assert_eq!(started, ended);
        // The two fall at the same moments, and neither is as many knocks as a clip's.
        let moments = |cue: Cue| -> Vec<f32> {
            let notes = cue.sound().notes;
            notes.iter().map(|note| note.at).collect()
        };
        assert_eq!(moments(Cue::RecordingStarted), moments(Cue::RecordingEnded));
        assert_ne!(started.len(), pitches(Cue::ClipSaved).len());
    }

    #[test]
    fn a_knock_is_over_in_a_few_hundredths_of_a_second() {
        // What made the first sounds bubbly was notes that went on, sliding: a knock is
        // 20 dB down within 30 ms of its loudest.
        let samples = Cue::ClipSaved.sound().samples();
        let loudest = samples
            .iter()
            .position(|sample| sample.abs() == 1.)
            .unwrap();
        assert!(loudest < RATE as usize / 100, "struck, not swelled in");
        let after = &samples[loudest + RATE as usize * 3 / 100..];
        let left = after
            .iter()
            .fold(0f32, |most, sample| most.max(sample.abs()));
        assert!(left < 0.1, "still at {left} after 30 ms");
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
        let made = || MADE.lock().unwrap().as_ref().unwrap().wavs[0].as_ptr();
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
        let wav = &louder.as_ref().unwrap().wavs[0];
        assert!(loudest(&samples_of(wav)) > i32::from(i16::MAX) / 2);
    }

    /// The sounds to choose between, written as WAV files for the user to listen to:
    /// `cargo test -p replay-recorder the_sounds_to_choose_from -- --ignored`. Nothing is
    /// played. They go to the folder `REPLAY_CUES` names, or `target\cues`.
    #[test]
    #[ignore = "writes WAV files for listening to"]
    fn the_sounds_to_choose_from() {
        /// A soft held tone: it swells in and rings on, with nothing struck in it.
        const fn glow(at: f32, pitch: f32, length: f32, level: f32) -> Note {
            Note {
                at,
                pitch,
                length,
                attack: 0.05,
                ring: length * 0.35,
                with: &[(2., 0.05)],
                level,
            }
        }
        // Shimmer: high soft tones that come in one over another and ring on.
        const SHIMMER_SAVED: &[Note] = &[
            glow(0., 880., 0.5, 1.),
            glow(0.07, 1318.5, 0.5, 1.),
            glow(0.14, 1760., 0.5, 1.),
        ];
        const SHIMMER_STARTED: &[Note] = &[glow(0., 1318.5, 0.45, 1.), glow(0.1, 1760., 0.45, 1.)];
        const SHIMMER_ENDED: &[Note] = &[glow(0., 1760., 0.45, 1.), glow(0.1, 1318.5, 0.45, 1.)];
        // Glow: the knocks the recorder plays, each with a quiet tone left ringing after.
        const GLOW_SAVED: &[Note] = &[knock(0., 660.), glow(0.01, 1046.5, 0.45, 0.45)];
        const GLOW_STARTED: &[Note] = &[
            knock(0., 520.),
            glow(0.01, 783.99, 0.3, 0.4),
            knock(0.11, 700.),
            glow(0.12, 1046.5, 0.4, 0.4),
        ];
        const GLOW_ENDED: &[Note] = &[
            knock(0., 700.),
            glow(0.01, 1046.5, 0.3, 0.4),
            knock(0.11, 520.),
            glow(0.12, 783.99, 0.4, 0.4),
        ];
        let made = |notes: &'static [Note]| Sound { notes };
        let sounds: [(&str, Sound); 9] = [
            // Knock: the ones the recorder plays.
            ("knock-clip-saved", Cue::ClipSaved.sound()),
            ("knock-recording-started", Cue::RecordingStarted.sound()),
            ("knock-recording-ended", Cue::RecordingEnded.sound()),
            ("shimmer-clip-saved", made(SHIMMER_SAVED)),
            ("shimmer-recording-started", made(SHIMMER_STARTED)),
            ("shimmer-recording-ended", made(SHIMMER_ENDED)),
            ("glow-clip-saved", made(GLOW_SAVED)),
            ("glow-recording-started", made(GLOW_STARTED)),
            ("glow-recording-ended", made(GLOW_ENDED)),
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
