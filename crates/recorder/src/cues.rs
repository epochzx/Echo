//! The sounds the recorder plays to say what it has just done: a clip was saved, a
//! recording started, a recording ended.
//!
//! Each is a few soft notes made here from sine waves, so there is no sound file to ship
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
/// How long a note takes to reach full level, in seconds. Starting at full level clicks.
const ATTACK: f32 = 0.004;
/// How long a note's end takes to reach silence. Stopping short of silence clicks too.
const RELEASE: f32 = 0.012;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cue {
    ClipSaved,
    RecordingStarted,
    RecordingEnded,
}

const CUES: [Cue; 3] = [Cue::ClipSaved, Cue::RecordingStarted, Cue::RecordingEnded];

/// One note: when it starts, the pitch it slides between, and how long it rings.
#[derive(Debug, Clone, Copy)]
struct Note {
    /// Seconds from the start of the sound.
    at: f32,
    /// Hertz at its start and at its end. The same for a note that holds its pitch.
    from: f32,
    to: f32,
    /// Seconds.
    length: f32,
}

/// What a sound is made of.
#[derive(Debug, Clone, Copy)]
struct Sound {
    notes: &'static [Note],
    /// The overtones in each note: a multiple of the note's pitch, and its level beside
    /// the note's own.
    overtones: &'static [(f32, f32)],
    /// How fast a note dies away: the share of its length in which it falls to about a
    /// third of its level.
    ring: f32,
}

const fn note(at: f32, pitch: f32, length: f32) -> Note {
    Note {
        at,
        from: pitch,
        to: pitch,
        length,
    }
}

const fn slide(from: f32, to: f32, length: f32) -> Note {
    Note {
        at: 0.,
        from,
        to,
        length,
    }
}

impl Cue {
    /// A clip saved is two quick notes going up. A recording starting is one note sliding
    /// up, and one ending is the same note sliding down, so the two are told apart by
    /// which way they go and neither is taken for a clip.
    fn sound(self) -> Sound {
        const SAVED: &[Note] = &[note(0., 659.26, 0.09), note(0.08, 987.77, 0.16)];
        const STARTED: &[Note] = &[slide(440., 660., 0.18)];
        const ENDED: &[Note] = &[slide(660., 440., 0.18)];
        Sound {
            notes: match self {
                Cue::ClipSaved => SAVED,
                Cue::RecordingStarted => STARTED,
                Cue::RecordingEnded => ENDED,
            },
            overtones: &[(2., 0.1)],
            ring: 0.4,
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
            // How far round the wave the note is, in turns: its pitch moves, so this is
            // added up and not worked out from the time.
            let mut turns = 0.;
            for (index, sample) in samples[first..].iter_mut().take(count).enumerate() {
                let time = index as f32 / RATE as f32;
                let along = time / note.length;
                // Sliding evenly by ear is sliding by ratio.
                turns += note.from * (note.to / note.from).powf(along) / RATE as f32;
                let level = swell(time / ATTACK)
                    * swell((note.length - time) / RELEASE)
                    * (-along / self.ring).exp();
                let wave: f32 = (TAU * turns).sin()
                    + self
                        .overtones
                        .iter()
                        .map(|(multiple, level)| level * (TAU * turns * multiple).sin())
                        .sum::<f32>();
                *sample += level * wave;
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
            assert!((0.1..=0.4).contains(&seconds), "{cue:?} is {seconds} s");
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
        // The pitch at the start of one is the pitch at the end of the other: counted as
        // the times the wave crosses zero going up, in the first and last third.
        let crossings = |samples: &[f32]| {
            samples
                .windows(2)
                .filter(|pair| pair[0] <= 0. && pair[1] > 0.)
                .count()
        };
        let thirds = |cue: Cue| {
            let samples = cue.sound().samples();
            let third = samples.len() / 3;
            (
                crossings(&samples[..third]),
                crossings(&samples[samples.len() - third..]),
            )
        };
        let (low, high) = thirds(Cue::RecordingStarted);
        assert!(high > low + 5, "it goes up: {low} then {high}");
        let (first, last) = thirds(Cue::RecordingEnded);
        assert!(first > last + 5, "it goes down: {first} then {last}");
        assert!(first.abs_diff(high) <= 2 && last.abs_diff(low) <= 2);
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
        // B, warm: lower and rounder than the ones the recorder plays, the same shapes.
        const WARM_SAVED: &[Note] = &[note(0., 523.25, 0.11), note(0.09, 783.99, 0.2)];
        const WARM_STARTED: &[Note] = &[slide(330., 494., 0.22)];
        const WARM_ENDED: &[Note] = &[slide(494., 330., 0.22)];
        // C, bright: higher, in steps and not slides, three notes for a clip.
        const BRIGHT_SAVED: &[Note] = &[
            note(0., 1046.5, 0.07),
            note(0.06, 1318.5, 0.07),
            note(0.12, 1568., 0.16),
        ];
        const BRIGHT_STARTED: &[Note] = &[note(0., 783.99, 0.08), note(0.08, 1046.5, 0.16)];
        const BRIGHT_ENDED: &[Note] = &[note(0., 1046.5, 0.08), note(0.08, 783.99, 0.16)];
        let warm = |notes: &'static [Note]| Sound {
            notes,
            overtones: &[(2., 0.3), (3., 0.1)],
            ring: 0.35,
        };
        let bright = |notes: &'static [Note]| Sound {
            notes,
            overtones: &[(2., 0.5), (3., 0.25)],
            ring: 0.3,
        };
        let sounds: [(&str, Sound); 9] = [
            // A, soft: the ones the recorder plays.
            ("a-clip-saved", Cue::ClipSaved.sound()),
            ("a-recording-started", Cue::RecordingStarted.sound()),
            ("a-recording-ended", Cue::RecordingEnded.sound()),
            ("b-clip-saved", warm(WARM_SAVED)),
            ("b-recording-started", warm(WARM_STARTED)),
            ("b-recording-ended", warm(WARM_ENDED)),
            ("c-clip-saved", bright(BRIGHT_SAVED)),
            ("c-recording-started", bright(BRIGHT_STARTED)),
            ("c-recording-ended", bright(BRIGHT_ENDED)),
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
