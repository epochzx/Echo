//! The sounds the recorder plays to say what it has just done: a clip was saved, a
//! recording started, a recording ended.
//!
//! Each is two tones built on one fifth, made here from sine waves, so there is no
//! sound file to ship and how loud they are is decided when they are made.
//! Windows plays them, on its default playback device, from memory this module keeps for
//! as long as the recorder runs.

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
/// note's own, and the seconds in which it falls to about a third of that.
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
    /// Seconds it takes to reach full level: a few thousandths for a note that is struck,
    /// many more for one that swells in.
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
    /// How loud its loudest sample is beside what the volume says. A tone that swells in
    /// and holds carries far more sound than a struck one of the same height, so these
    /// sit well under 1.
    level: f32,
}

/// The note every sound here is built on, the G above middle C, and how far a fifth is
/// from a note: each sound is one fifth, so the three belong together.
const ROOT: f32 = 392.;
const FIFTH: f32 = 1.5;

/// A tone with a clear start that dies away at once: what a clip saved is made of. Held
/// on, a tone this high is hard on the ear, and swelled in it has no edge to it, which
/// is what the user heard in one that did both. It carries its octave and its twelfth
/// as it starts, so it is not the bare tone of a beep.
const fn pulse(at: f32, pitch: f32, attack: f32, level: f32) -> Note {
    Note {
        at,
        pitch,
        length: 0.24,
        attack,
        ring: 0.055,
        fade: 0.12,
        with: &[(2., 0.3, 0.05), (3., 0.1, 0.03)],
        level,
    }
}

/// A soft tone that swells in and fades, nothing in it struck: what a recording starting
/// or ending is made of.
const fn bloom(at: f32, pitch: f32, length: f32, level: f32) -> Note {
    Note {
        at,
        pitch,
        length,
        attack: 0.045,
        ring: length * 0.45,
        fade: length * 0.5,
        // A little of the octave and the twelfth, for warmth, gone before the tone is.
        with: &[(2., 0.12, 0.12), (3., 0.04, 0.08)],
        level,
    }
}

impl Cue {
    /// A recording starting opens upward: the root alone, swelling in, and the fifth
    /// above joins it. One ending opens downward: the same root alone, and the fifth
    /// below joins it, so it comes out lower and darker. A clip saved is two brisk tones,
    /// that fifth and then the root an octave up, a fourth above it, where the phrase
    /// comes to rest. Started and ended are told apart by which way they open, and a
    /// clip by its clear starts and by being over in a third of a second.
    fn sound(self) -> Sound {
        /// Seconds into a recording's sound that its second note comes in.
        const JOINS: f32 = 0.13;
        /// Seconds a recording's sound lasts.
        const LASTS: f32 = 0.46;
        /// Seconds into a clip's sound that its second tone starts.
        const SECOND: f32 = 0.1;
        /// Seconds a clip's tones take to reach full level: a clear start, short of a
        /// click.
        const FIRM: f32 = 0.008;
        const SAVED: &[Note] = &[
            pulse(0., ROOT * FIFTH, FIRM, 1.),
            pulse(SECOND, ROOT * 2., FIRM, 0.85),
        ];
        const STARTED: &[Note] = &[
            bloom(0., ROOT, LASTS, 1.),
            bloom(JOINS, ROOT * FIFTH, LASTS - JOINS, 0.8),
        ];
        const ENDED: &[Note] = &[
            bloom(0., ROOT, LASTS, 1.),
            bloom(JOINS, ROOT / FIFTH, LASTS - JOINS, 0.9),
        ];
        match self {
            // It is higher, where the ear is keener, and it is heard many times in a
            // session.
            Cue::ClipSaved => Sound {
                notes: SAVED,
                level: 0.5,
            },
            Cue::RecordingStarted => Sound {
                notes: STARTED,
                level: 0.6,
            },
            // Lower, where the ear is duller, so a little louder to sound the same.
            Cue::RecordingEnded => Sound {
                notes: ENDED,
                level: 0.75,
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

    /// The sound as a WAV file in memory, as loud as `volume` percent makes it: its
    /// loudest sample is at that, taken down by the sound's own level.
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
    fn the_volume_sets_how_loud_a_sound_is() {
        for cue in CUES {
            let sound = cue.sound();
            assert!(sound.level > 0. && sound.level <= 1., "{cue:?}");
            let full = sound.level * f32::from(i16::MAX);
            let at = |volume| loudest(&samples_of(&sound.wav(volume))) as f32;
            assert_eq!(at(0), 0.);
            // Half way is a quarter of the level, 12 dB down.
            assert!((at(50) - full / 4.).abs() <= 1., "{cue:?} {}", at(50));
            assert!((at(100) - full).abs() <= 1., "{cue:?} {}", at(100));
            assert_eq!(at(250), at(100));
        }
        // A clip saved, heard many times over, is the quietest of them.
        assert!(Cue::ClipSaved.sound().level < Cue::RecordingStarted.sound().level);
    }

    /// When each note of a sound comes in, and its pitch.
    fn notes(cue: Cue) -> Vec<(f32, f32)> {
        let notes = cue.sound().notes;
        notes.iter().map(|note| (note.at, note.pitch)).collect()
    }

    #[test]
    fn a_recording_starting_opens_upward_and_one_ending_downward() {
        let started = notes(Cue::RecordingStarted);
        let ended = notes(Cue::RecordingEnded);
        // Both begin on the same note alone, so which it is shows in where it goes.
        assert_eq!(started[0], ended[0]);
        assert_eq!(started[0].0, 0.);
        assert!(started[1].0 > 0.1 && started[1].1 > started[0].1);
        assert!(ended[1].0 > 0.1 && ended[1].1 < ended[0].1);
    }

    #[test]
    fn a_clip_saved_is_two_brisk_tones_and_not_a_recording_s_sound() {
        let saved = Cue::ClipSaved.sound();
        let started = Cue::RecordingStarted.sound();
        // Two tones heard apart, the second higher: "at least two tones".
        let [first, second] = saved.notes else {
            panic!("a clip saved is two tones");
        };
        assert_eq!(first.at, 0.);
        assert!(second.at >= 0.08 && second.pitch > first.pitch);
        // Each starts clearly and is 20 dB down within a fifth of a second: one that
        // swelled in and held was "too soft and mushy" and "harsh on the ears".
        for tone in saved.notes {
            assert!(tone.attack <= 0.01, "a clip's tone swells in");
            assert!(tone.ring * 2.3 < 0.2, "a clip's tone holds on");
        }
        // Which is also what tells it from a recording starting: that one swells in,
        // and goes on after a clip's sound is over.
        assert!(started.notes.iter().all(|note| note.attack >= 0.03));
        let lasts = |sound: &Sound| {
            let ends = sound.notes.iter().map(|note| note.at + note.length);
            ends.fold(0., f32::max)
        };
        assert!(lasts(&saved) < lasts(&started) - 0.1);
        // And it tops out where the harsh one started (784 Hz, with 1176 Hz over it).
        assert!(saved.notes.iter().all(|tone| tone.pitch < 800.));
    }

    #[test]
    fn the_sounds_keep_clear_of_the_ones_turned_down() {
        for cue in CUES {
            let sound = cue.sound();
            // How these differ from the first set ("too arcade-y, too bubbly"), which was
            // bare tones, a quick fifth up for a clip: a note with a clear start carries
            // overtones, and no two notes are a fifth apart unless they swell in. That
            // is a difference, not proof the ear hears one: only the user can say.
            for note in sound.notes.iter().filter(|note| note.attack < 0.03) {
                let overtones: f32 = note.with.iter().map(|(_, level, _)| level).sum();
                assert!(overtones >= 0.3, "{cue:?} has a bare tone in it");
            }
            for (index, note) in sound.notes.iter().enumerate() {
                for other in &sound.notes[index + 1..] {
                    let apart = (note.pitch / other.pitch).log2().abs();
                    // Not Medal's, two notes an octave apart: no two notes here are.
                    assert!((apart - 1.).abs() > 0.05, "{cue:?} holds an octave");
                    let struck = note.attack < 0.03 || other.attack < 0.03;
                    let fifth = (apart - 1.5f32.log2()).abs() < 0.03;
                    assert!(!(struck && fifth), "{cue:?} is a quick fifth");
                }
            }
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
        let made = || MADE.lock().unwrap().as_ref().unwrap().wavs[0].as_ptr();
        let first = made();
        let before = loudest(&samples_of(&MADE.lock().unwrap().as_ref().unwrap().wavs[0]));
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
        assert!(loudest(&samples_of(wav)) > before * 2);
    }

    /// The sounds to choose between, written as WAV files for the user to listen to:
    /// `cargo test -p replay-recorder the_sounds_to_choose_from -- --ignored`. Nothing is
    /// played. They go to the folder `REPLAY_CUES` names, or `target\cues`.
    #[test]
    #[ignore = "writes WAV files for listening to"]
    fn the_sounds_to_choose_from() {
        /// A small bell: struck once and left to ring, its overtones out of tune with it
        /// as a bell's are.
        const fn bell(pitch: f32, ring: f32, level: f32) -> Note {
            Note {
                at: 0.,
                pitch,
                length: 0.48,
                attack: 0.002,
                ring,
                fade: 0.24,
                with: &[(2.76, 0.35, 0.06), (5.4, 0.2, 0.03), (8.93, 0.08, 0.015)],
                level,
            }
        }
        /// A tine of a thumb piano: plucked, warm, with a tick at its start.
        const fn tine(at: f32, pitch: f32, length: f32, level: f32) -> Note {
            Note {
                at,
                pitch,
                length,
                attack: 0.003,
                ring: length * 0.28,
                fade: length * 0.55,
                with: &[(2., 0.3, 0.07), (3., 0.12, 0.04), (5.4, 0.5, 0.012)],
                level,
            }
        }
        // Bell: one strike each. A clip is two bells at once, a recording starting one
        // bell left to ring, a recording ending a lower one with a hand on it.
        const BELL_SAVED: &[Note] = &[bell(880., 0.13, 1.), bell(1320., 0.11, 0.5)];
        const BELL_STARTED: &[Note] = &[bell(660., 0.16, 1.)];
        const BELL_ENDED: &[Note] = &[Note {
            at: 0.,
            pitch: 495.,
            length: 0.2,
            attack: 0.002,
            ring: 0.045,
            fade: 0.1,
            with: &[(2.76, 0.45, 0.03), (5.4, 0.2, 0.012)],
            level: 1.,
        }];
        // Wood: a thumb piano, one pluck each. A clip is two tines a third apart strummed
        // as one, a recording starting a lower two a fifth apart, a recording ending one
        // low tine alone.
        const WOOD_SAVED: &[Note] = &[tine(0., 523.25, 0.36, 1.), tine(0.015, 659.26, 0.345, 0.7)];
        const WOOD_STARTED: &[Note] = &[tine(0., 392., 0.36, 1.), tine(0.015, 588., 0.345, 0.7)];
        const WOOD_ENDED: &[Note] = &[tine(0., 293.66, 0.42, 1.)];
        const SAVED_LOWER: &[Note] = &[
            pulse(0., ROOT * FIFTH * 0.75, 0.008, 1.),
            pulse(0.1, ROOT * FIFTH, 0.008, 0.85),
        ];
        const SAVED_FIRMER: &[Note] = &[
            pulse(0., ROOT * FIFTH, 0.002, 1.),
            pulse(0.1, ROOT * 2., 0.002, 0.85),
        ];
        /// A clip's tone with overtones out of tune with it, as glass or a bell has.
        const fn glass(at: f32, pitch: f32, level: f32) -> Note {
            Note {
                with: &[(2.76, 0.4, 0.05), (5.4, 0.2, 0.025)],
                ..pulse(at, pitch, 0.008, level)
            }
        }
        const SAVED_GLASS: &[Note] = &[glass(0., ROOT * FIFTH, 1.), glass(0.1, ROOT * 2., 0.85)];
        let made = |notes: &'static [Note], level: f32| Sound { notes, level };
        let sounds = [
            // Bloom: the ones the recorder plays.
            ("bloom-clip-saved", Cue::ClipSaved.sound()),
            // The same clip sound with one thing changed: a fourth lower, with a harder
            // start, and with a bell's overtones in place of its octave.
            ("bloom-clip-saved-lower", made(SAVED_LOWER, 0.5)),
            ("bloom-clip-saved-firmer", made(SAVED_FIRMER, 0.5)),
            ("bloom-clip-saved-glass", made(SAVED_GLASS, 0.5)),
            ("bloom-recording-started", Cue::RecordingStarted.sound()),
            ("bloom-recording-ended", Cue::RecordingEnded.sound()),
            // Each at the level that makes it about as loud as the recorder's own.
            ("bell-clip-saved", made(BELL_SAVED, 0.7)),
            ("bell-recording-started", made(BELL_STARTED, 0.65)),
            ("bell-recording-ended", made(BELL_ENDED, 0.85)),
            ("wood-clip-saved", made(WOOD_SAVED, 0.65)),
            ("wood-recording-started", made(WOOD_STARTED, 0.8)),
            ("wood-recording-ended", made(WOOD_ENDED, 1.)),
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
