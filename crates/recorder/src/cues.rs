//! The sounds the recorder plays to say what it has just done: a clip was saved, a
//! recording started, a recording ended.
//!
//! Each is two brisk tones around one shared note, made here from sine waves, so there
//! is no sound file to ship and how loud they are is decided when they are made.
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
    /// Seconds it takes to reach full level.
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
    /// How loud its loudest sample is beside what the volume says: under 1, which leaves
    /// the middle of the volume slider where these were heard and found right.
    level: f32,
}

/// The note all three sounds share, a D, and the notes a fourth above and below it.
const HOME: f32 = 588.;
const ABOVE: f32 = 784.;
const BELOW: f32 = 441.;
/// Seconds into a sound that its second tone starts.
const SECOND: f32 = 0.1;

/// A tone with a clear start that dies away at once: what every sound here is made of.
/// Held on, a tone this high is hard on the ear, and swelled in it has no edge to it,
/// which is what the user heard in one that did both. It carries its octave and its
/// twelfth as it starts, so it is not the bare tone of a beep.
const fn pulse(at: f32, pitch: f32, level: f32) -> Note {
    Note {
        at,
        pitch,
        length: 0.24,
        // A clear start, short of a click.
        attack: 0.008,
        ring: 0.055,
        fade: 0.12,
        with: &[(2., 0.3, 0.05), (3., 0.1, 0.03)],
        level,
    }
}

/// Two tones a tenth of a second apart, the second a little the softer.
const fn pair(first: f32, second: f32) -> [Note; 2] {
    [pulse(0., first, 1.), pulse(SECOND, second, 0.85)]
}

impl Cue {
    /// Each is two brisk tones, and the three are one phrase around one note. A clip
    /// saved rises a fourth from that note. A recording ending is the same figure a
    /// fourth lower, so it rises to that note. A recording starting stays on it: the
    /// same note twice. The clip and the ending are the user's picks, as heard.
    fn sound(self) -> Sound {
        const SAVED: &[Note] = &pair(HOME, ABOVE);
        const STARTED: &[Note] = &pair(HOME, HOME);
        const ENDED: &[Note] = &pair(BELOW, HOME);
        Sound {
            notes: match self {
                Cue::ClipSaved => SAVED,
                Cue::RecordingStarted => STARTED,
                Cue::RecordingEnded => ENDED,
            },
            level: 0.5,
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
    play_if(cue, |sounds| cue.wanted(sounds));
}

/// Plays the recording started sound for a session's file that started by itself, which
/// the settings switch apart from one the record key starts.
pub fn play_started_alone() {
    play_if(Cue::RecordingStarted, started_alone_wanted);
}

/// Whether the settings have the sound for a file that started by itself on.
fn started_alone_wanted(sounds: &Sounds) -> bool {
    sounds.volume > 0 && sounds.auto_recording_started
}

fn play_if(cue: Cue, wanted: impl FnOnce(&Sounds) -> bool) {
    let made = MADE.lock().unwrap();
    let Some(made) = made.as_ref().filter(|made| wanted(&made.sounds)) else {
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
    }

    /// The pitches of a sound's two tones.
    fn pitches(cue: Cue) -> [f32; 2] {
        let [first, second] = cue.sound().notes else {
            panic!("{cue:?} is not two tones");
        };
        [first.pitch, second.pitch]
    }

    #[test]
    fn the_three_are_told_apart_by_where_they_go_from_one_note() {
        // A clip saved rises from the shared note, a recording ending rises to it from
        // below, and a recording starting stays on it.
        let [from, above] = pitches(Cue::ClipSaved);
        let [below, to] = pitches(Cue::RecordingEnded);
        assert_eq!(pitches(Cue::RecordingStarted), [from, from]);
        assert_eq!(from, to);
        assert!(below < from && from < above);
        // The ending is the clip's figure lower down: the same step, a fourth.
        assert!((above / from - from / below).abs() < 0.001);
    }

    #[test]
    fn every_sound_is_two_brisk_tones() {
        for cue in CUES {
            let sound = cue.sound();
            // Two tones heard apart: "at least two tones".
            let [first, second] = sound.notes else {
                panic!("{cue:?} is not two tones");
            };
            assert_eq!(first.at, 0.);
            assert!(second.at >= 0.08, "{cue:?}");
            // Each starts clearly and is 20 dB down within a fifth of a second: one that
            // swelled in and held was "too soft and mushy" and "harsh on the ears".
            for tone in sound.notes {
                assert!(tone.attack <= 0.01, "{cue:?} swells in");
                assert!(tone.ring * 2.3 < 0.2, "{cue:?} holds on");
                // And none goes above where the harsh one started (784 Hz, with
                // 1176 Hz over it).
                assert!(tone.pitch < 800., "{cue:?}");
            }
        }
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
        // A recording that started by itself is heard only when that is switched on,
        // whatever the switch for one the key starts says.
        assert!(!started_alone_wanted(&on));
        let alone = Sounds {
            auto_recording_started: true,
            recording_started: false,
            ..on
        };
        assert!(started_alone_wanted(&alone) && !Cue::RecordingStarted.wanted(&alone));
        assert!(!started_alone_wanted(&Sounds { volume: 0, ..alone }));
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
        // Other ways a recording starting could go, in the same two tones: the clip's
        // figure turned round, coming down to the shared note, and the clip's figure a
        // fourth higher, which goes up where a held tone was found harsh.
        const FALLING: &[Note] = &pair(ABOVE, HOME);
        const HIGHER: &[Note] = &pair(ABOVE, ABOVE * ABOVE / HOME);
        let made = |notes: &'static [Note]| Sound { notes, level: 0.5 };
        let sounds = [
            // The ones the recorder plays.
            ("clip-saved", Cue::ClipSaved.sound()),
            ("recording-started", Cue::RecordingStarted.sound()),
            ("recording-ended", Cue::RecordingEnded.sound()),
            ("recording-started-falling", made(FALLING)),
            ("recording-started-higher", made(HIGHER)),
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
