use std::f32::consts::TAU;
use std::sync::Mutex;
use std::time::Duration;

use echo_core::config::Sounds;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FLAGS, SND_MEMORY, SND_NODEFAULT};
use windows::core::PCWSTR;

// sample rate hz
const RATE: u32 = 48_000;
const CHANNELS: u16 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cue {
    ClipSaved,
    RecordingStarted,
    RecordingEnded,
}

const CUES: [Cue; 3] = [Cue::ClipSaved, Cue::RecordingStarted, Cue::RecordingEnded];

// overtone: harmonic multiple, relative level, decay seconds
type With = (f32, f32, f32);

#[derive(Debug, Clone, Copy)]
struct Note {
    // start offset seconds
    at: f32,
    // hz
    pitch: f32,
    // seconds
    length: f32,
    // attack seconds
    attack: f32,
    // exponential decay tau seconds
    ring: f32,
    // tail fade seconds to avoid click
    fade: f32,
    with: &'static [With],
    // relative level
    level: f32,
}

#[derive(Debug, Clone, Copy)]
struct Sound {
    notes: &'static [Note],
    // peak scale below 1 for moderate mid-slider level
    level: f32,
}

// pitches spaced by perfect fourths
const BELOW: f32 = 441.;
const HOME: f32 = 588.;
const ABOVE: f32 = 784.;
const TOP: f32 = ABOVE * ABOVE / HOME;
// second tone offset seconds
const SECOND: f32 = 0.1;

const fn pulse(at: f32, pitch: f32, level: f32) -> Note {
    Note {
        at,
        pitch,
        length: 0.24,
        attack: 0.008,
        ring: 0.055,
        fade: 0.12,
        with: &[(2., 0.3, 0.05), (3., 0.1, 0.03)],
        level,
    }
}

const fn pair(first: f32, second: f32) -> [Note; 2] {
    [pulse(0., first, 1.), pulse(SECOND, second, 0.85)]
}

impl Cue {
    fn sound(self) -> Sound {
        const SAVED: &[Note] = &pair(HOME, ABOVE);
        const STARTED: &[Note] = &pair(ABOVE, TOP);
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
    fn lasts(&self) -> f32 {
        let ends = self.notes.iter().map(|note| note.at + note.length);
        ends.fold(0., f32::max)
    }

    // normalized mono samples in -1..1
    fn samples(&self) -> Vec<f32> {
        let mut samples = vec![0.; (self.lasts() * RATE as f32).ceil() as usize];
        for note in self.notes {
            let first = (note.at * RATE as f32) as usize;
            let count = (note.length * RATE as f32) as usize;
            for (index, sample) in samples[first..].iter_mut().take(count).enumerate() {
                let time = index as f32 / RATE as f32;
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
        wav.extend_from_slice(&1u16.to_le_bytes()); // pcm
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

// cosine ease from 0 to 1
fn swell(along: f32) -> f32 {
    let along = along.clamp(0., 1.);
    0.5 - 0.5 * (std::f32::consts::PI * along).cos()
}

// quadratic volume curve
fn gain(volume: u32) -> f32 {
    let share = volume.min(100) as f32 / 100.;
    share * share
}

struct Made {
    sounds: Sounds,
    wavs: [Vec<u8>; CUES.len()],
}

// kept alive while async playback reads wav buffers
static MADE: Mutex<Option<Made>> = Mutex::new(None);

// true if volume changed from previous settings
pub fn set(sounds: &Sounds) -> bool {
    let mut made = MADE.lock().unwrap();
    if let Some(made) = made
        .as_mut()
        .filter(|made| made.sounds.volume == sounds.volume)
    {
        made.sounds = *sounds;
        return false;
    }
    // stop playback before freeing wav memory
    hush();
    let before = made.replace(Made {
        sounds: *sounds,
        wavs: CUES.map(|cue| cue.sound().wav(sounds.volume)),
    });
    before.is_some()
}

// play first enabled cue to preview volume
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

pub fn play(cue: Cue) {
    play_if(cue, |sounds| cue.wanted(sounds));
}

// uses auto recording cue setting
pub fn play_started_alone() {
    play_if(Cue::RecordingStarted, started_alone_wanted);
}

fn started_alone_wanted(sounds: &Sounds) -> bool {
    sounds.volume > 0 && sounds.auto_recording_started
}

// extra delay after cue length for windows audio startup latency
const CLEAR: Duration = Duration::from_millis(300);

// delay before starting session file so cue stays out of recording
pub fn started_takes(alone: bool) -> Option<Duration> {
    let made = MADE.lock().unwrap();
    made.as_ref().and_then(|made| takes(&made.sounds, alone))
}

fn takes(sounds: &Sounds, alone: bool) -> Option<Duration> {
    let heard = if alone {
        started_alone_wanted(sounds)
    } else {
        Cue::RecordingStarted.wanted(sounds)
    };
    heard.then(|| Duration::from_secs_f32(Cue::RecordingStarted.sound().lasts()) + CLEAR)
}

fn play_if(cue: Cue, wanted: impl FnOnce(&Sounds) -> bool) {
    let made = MADE.lock().unwrap();
    let Some(made) = made.as_ref().filter(|made| wanted(&made.sounds)) else {
        return;
    };
    let wav = &made.wavs[cue as usize];
    // suppress windows fallback beep on failure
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

fn hush() {
    let _ = unsafe { PlaySoundW(PCWSTR::null(), None, SND_FLAGS(0)) };
}

#[cfg(test)]
mod tests {
    use super::*;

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
            assert!((at(50) - full / 4.).abs() <= 1., "{cue:?} {}", at(50));
            assert!((at(100) - full).abs() <= 1., "{cue:?} {}", at(100));
            assert_eq!(at(250), at(100));
        }
    }

    fn pitches(cue: Cue) -> [f32; 2] {
        let [first, second] = cue.sound().notes else {
            panic!("{cue:?} is not two tones");
        };
        [first.pitch, second.pitch]
    }

    #[test]
    fn the_three_are_one_figure_at_three_heights() {
        let [lowest, ended] = pitches(Cue::RecordingEnded);
        let [saved, above] = pitches(Cue::ClipSaved);
        let [started, top] = pitches(Cue::RecordingStarted);
        assert_eq!(ended, saved);
        assert_eq!(above, started);
        for [from, to] in [[lowest, ended], [saved, above], [started, top]] {
            assert!((to / from - 4. / 3.).abs() < 0.001, "{from} to {to}");
        }
    }

    #[test]
    fn every_sound_is_two_brisk_tones() {
        for cue in CUES {
            let sound = cue.sound();
            let [first, second] = sound.notes else {
                panic!("{cue:?} is not two tones");
            };
            assert_eq!(first.at, 0.);
            assert!(second.at >= 0.08, "{cue:?}");
            for tone in sound.notes {
                assert!(tone.attack <= 0.01, "{cue:?} swells in");
                assert!(tone.ring * 2.3 < 0.2, "{cue:?} holds on");
            }
        }
    }

    #[test]
    fn the_sounds_keep_clear_of_the_ones_turned_down() {
        for cue in CUES {
            let sound = cue.sound();
            for note in sound.notes.iter().filter(|note| note.attack < 0.03) {
                let overtones: f32 = note.with.iter().map(|(_, level, _)| level).sum();
                assert!(overtones >= 0.3, "{cue:?} has a bare tone in it");
            }
            for (index, note) in sound.notes.iter().enumerate() {
                for other in &sound.notes[index + 1..] {
                    let apart = (note.pitch / other.pitch).log2().abs();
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
        let silent = Sounds { volume: 0, ..on };
        assert!(CUES.iter().all(|cue| !cue.wanted(&silent)));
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
    fn a_file_holds_off_only_for_a_started_sound_that_will_be_heard() {
        let on = Sounds::default();
        let lasts = Duration::from_secs_f32(Cue::RecordingStarted.sound().lasts());
        assert!(takes(&on, false).is_some_and(|takes| takes >= lasts + CLEAR));
        assert!(takes(&on, false).unwrap() < Duration::from_secs(1));
        assert_eq!(takes(&on, true), None);
        let alone = Sounds {
            auto_recording_started: true,
            recording_started: false,
            ..on
        };
        assert_eq!(takes(&alone, true), takes(&on, false));
        assert_eq!(takes(&alone, false), None);
        assert_eq!(takes(&Sounds { volume: 0, ..on }, false), None);
    }

    #[test]
    fn the_sounds_are_made_again_only_for_another_volume() {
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

    #[test]
    #[ignore = "writes WAV files for listening to"]
    fn the_sounds_as_files() {
        let sounds = [
            ("clip-saved", Cue::ClipSaved.sound()),
            ("recording-started", Cue::RecordingStarted.sound()),
            ("recording-ended", Cue::RecordingEnded.sound()),
        ];
        let folder = std::env::var_os("ECHO_CUES").map_or_else(
            || std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..\\..\\target\\cues"),
            std::path::PathBuf::from,
        );
        std::fs::create_dir_all(&folder).unwrap();
        for (name, sound) in sounds {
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
