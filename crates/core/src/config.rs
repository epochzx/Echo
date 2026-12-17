//! The settings file, `%APPDATA%\Echo\config.toml`. Every key is optional; a missing
//! file or key means the default.

use std::path::{Path, PathBuf};
use std::{env, fmt, fs, io};

use serde::{Deserialize, Serialize};

use crate::displays;
use crate::hotkey::Hotkey;

/// The most seconds of the replay buffer held in memory. A clip length past it keeps the
/// older part on the drive of the capture folder.
pub const MEMORY_SECONDS: u32 = 30;

/// The layout of the settings file this build writes: 1, and one more for each step in
/// [`UPGRADES`].
pub const LAYOUT: u32 = 1 + UPGRADES.len() as u32;

/// A step that brings a settings file of one layout up to the next, before it is read.
type Upgrade = fn(&mut toml::Table);

/// The steps that bring an older settings file up to [`LAYOUT`], the first from layout 1
/// to 2. ⚠️ A key renamed, moved or taken away needs one, with a test: the file rejects
/// keys it does not know, so without one an older file stops loading on an update.
const UPGRADES: &[Upgrade] = &[];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// The layout the file is written in ([`LAYOUT`]), so that a newer Echo can bring an
    /// older file up to date. Not a setting. A file without it is layout 1, and layout 1
    /// is written without it: a recorder from before there was a version rejects the key.
    #[serde(default = "first_layout", skip_serializing_if = "is_first_layout")]
    pub version: u32,
    /// Root of the clip library. See [`crate::library::Library`] for what goes under it.
    pub library_dir: PathBuf,
    pub capture: Capture,
    pub audio: Audio,
    pub recording: Recording,
    pub hotkeys: Hotkeys,
    pub sounds: Sounds,
    pub system: System,
    pub games: Games,
    /// Left out of the file while there is no limit, so a recorder or viewer from before
    /// there was one still reads it, and the recorder's note.
    #[serde(skip_serializing_if = "Storage::is_unlimited")]
    pub storage: Storage,
}

/// How much room the clip folder's clips may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Storage {
    /// Gigabytes (a thousand million bytes, as sizes are shown) every clip and recording
    /// may take together. Past it, the oldest are deleted for good each time one is saved
    /// (`Library::make_room`). None for no limit, which is what a file that says nothing
    /// has.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_gb: Option<u32>,
}

impl Storage {
    /// The most a limit may be: a thousand terabytes.
    pub const MOST_GB: u32 = 1_000_000;

    pub fn is_unlimited(&self) -> bool {
        self.limit_gb.is_none()
    }

    /// The limit in bytes, if there is one.
    pub fn limit_bytes(&self) -> Option<u64> {
        self.limit_gb.map(|gb| u64::from(gb) * 1_000_000_000)
    }
}

/// How the app starts and ends. Whether Windows starts it as the user signs in is not
/// here: that is Windows' own list of what it starts, which the viewer reads and writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct System {
    /// Started by Windows as the user signs in, only the recorder starts: no window opens.
    pub start_minimized: bool,
    /// Closing the viewer's window stops the recorder too.
    pub quit_on_close: bool,
    /// The viewer looks for Echo's updates and applies them on its own. Off, it never looks
    /// until asked in the settings. Left out of the file while on, so a viewer or recorder
    /// from before there was one still reads it.
    #[serde(skip_serializing_if = "is_on")]
    pub auto_update: bool,
}

impl Default for System {
    fn default() -> Self {
        Self {
            start_minimized: true,
            quit_on_close: false,
            auto_update: true,
        }
    }
}

fn is_on(on: &bool) -> bool {
    *on
}

/// Recording a whole session to one file, in the clip folder's `Recordings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Recording {
    /// Start recording a game's session when the game starts being played.
    pub auto: bool,
    /// Another game that is opened, or brought to the front, becomes the game recorded.
    /// Off, the game recorded stays the one it is until that game ends.
    pub switch: bool,
}

impl Default for Recording {
    fn default() -> Self {
        Self {
            auto: false,
            switch: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Audio {
    /// Which of the PC's sound is recorded: `"all"`, `"game"` or `"off"`.
    pub pc: PcAudio,
    /// The playback device whose sound is recorded: Windows' own id for it, or nothing for
    /// whichever is Windows' default.
    pub output_device: String,
    /// Record the microphone.
    pub mic: bool,
    /// The microphone recorded: Windows' own id for it, or nothing for Windows' default.
    pub input_device: String,
    /// How loud the microphone is in every track that holds it, its own too, in percent
    /// of what the device delivers.
    pub mic_volume: u32,
}

/// Which of the PC's sound goes into a clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PcAudio {
    /// Everything played through the default output device.
    All,
    /// Only what the game being recorded plays.
    Game,
    Off,
}

impl<'de> Deserialize<'de> for PcAudio {
    /// Read as one of the three words. `true` and `false` are read as well, as "all" and
    /// "off": the key was an on/off switch before it had three settings.
    fn deserialize<D: serde::Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "lowercase")]
        enum Word {
            All,
            Game,
            Off,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Written {
            Switch(bool),
            Word(Word),
        }
        Ok(match Written::deserialize(from)? {
            Written::Switch(true) | Written::Word(Word::All) => PcAudio::All,
            Written::Word(Word::Game) => PcAudio::Game,
            Written::Switch(false) | Written::Word(Word::Off) => PcAudio::Off,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Hotkeys {
    /// Saves the last [`Capture::clip_seconds`] as a clip.
    pub clip: Hotkey,
    /// Starts recording the whole session to a file, and stops it. Not listened for while
    /// it is the same key as `clip`.
    pub record: Hotkey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Capture {
    /// The picture's height: `"source"`, what is recorded at its own size, or a number of
    /// lines (720, 1080 or 1440) it is scaled down to, the width following its shape.
    /// What has fewer lines than that is recorded at its own size, never enlarged.
    pub height: Height,
    pub fps: u32,
    pub bitrate_mbps: u32,
    pub codec: Codec,
    /// Seconds of gameplay the clip hotkey saves.
    pub clip_seconds: u32,
    /// Where those seconds are kept until they are saved: `"memory"` or `"disk"`. Left out
    /// of the file at memory, so that an Echo from before the key still reads it.
    #[serde(skip_serializing_if = "Buffer::is_memory")]
    pub buffer: Buffer,
    /// What is recorded: `"game"`, `"hybrid"` or `"desktop"`.
    pub target: ClipTarget,
    /// Which display is recorded when it is a display and not a game's window: Windows'
    /// number for it, or 0 for the primary one, whichever that is.
    pub monitor: u32,
}

/// Where the replay buffer is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Buffer {
    /// The newest [`MEMORY_SECONDS`] in memory, and the rest of a longer clip length on
    /// the drive of the capture folder.
    Memory,
    /// All of it on the drive of the capture folder, but for the moment being recorded.
    Disk,
}

impl Buffer {
    fn is_memory(&self) -> bool {
        *self == Self::Memory
    }
}

/// What the recorder records, and so what a clip shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClipTarget {
    /// The game's own window, and only while a game is open.
    Game,
    /// The game's own window while a game is open, and the whole display while none is.
    Hybrid,
    /// The whole display at all times, game or no game.
    Desktop,
}

/// How many lines the recorded picture has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Height {
    /// As many as the window or display recorded has: it is never scaled.
    Source,
    /// That many at most.
    Lines(u32),
}

impl Serialize for Height {
    /// Written as the word `"source"` or as the number of lines.
    fn serialize<S: serde::Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        match self {
            Height::Source => to.serialize_str("source"),
            Height::Lines(lines) => to.serialize_u32(*lines),
        }
    }
}

impl<'de> Deserialize<'de> for Height {
    fn deserialize<D: serde::Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "lowercase")]
        enum Word {
            Source,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Written {
            Lines(u32),
            Word(Word),
        }
        Ok(match Written::deserialize(from)? {
            Written::Lines(lines) => Height::Lines(lines),
            Written::Word(Word::Source) => Height::Source,
        })
    }
}

impl fmt::Display for Height {
    /// As the settings name it: `Source`, `1440p`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Height::Source => f.write_str("Source"),
            Height::Lines(lines) => write!(f, "{lines}p"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    H264,
    H265,
}

/// The sounds the recorder plays to say what it has just done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Sounds {
    /// A clip was written to its file.
    pub clip_saved: bool,
    /// The record key started writing the session to a file.
    pub recording_started: bool,
    /// A session's file started by itself, as every game's does with automatic
    /// recording: the same sound, off unless asked for.
    pub auto_recording_started: bool,
    pub recording_ended: bool,
    /// How loud they are, in percent. At 0 none is played.
    pub volume: u32,
}

/// Which programs the recorder does not take for games.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Games {
    /// The games that are never the game played, each by its title or by its program's
    /// file name without `.exe`. See [`crate::games::excluded`].
    pub excluded: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: LAYOUT,
            library_dir: home_dir().join("Videos").join("Echo"),
            capture: Capture::default(),
            audio: Audio::default(),
            recording: Recording::default(),
            hotkeys: Hotkeys::default(),
            sounds: Sounds::default(),
            system: System::default(),
            games: Games::default(),
            storage: Storage::default(),
        }
    }
}

impl Default for Audio {
    fn default() -> Self {
        Self {
            pc: PcAudio::All,
            output_device: String::new(),
            mic: true,
            input_device: String::new(),
            mic_volume: 50,
        }
    }
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            clip: Hotkey::parse("F7").expect("F7 is a key"),
            record: Hotkey::parse("Alt+F7").expect("Alt+F7 is a key"),
        }
    }
}

impl Default for Capture {
    /// What the primary display starts with, or a 1440p one where Windows names none.
    fn default() -> Self {
        Self::for_display(Self::primary_lines())
    }
}

impl Capture {
    /// The settings a display of this many lines starts with: Source, at 25 Mbps on one of
    /// up to 1080 lines and 50 Mbps on a taller one. The rest is the same for every display.
    pub fn for_display(lines: u32) -> Self {
        Self {
            height: Height::Source,
            fps: 60,
            bitrate_mbps: Self::source_bitrate(lines),
            codec: Codec::H265,
            clip_seconds: 30,
            buffer: Buffer::Memory,
            target: ClipTarget::Game,
            monitor: 0,
        }
    }

    /// The bitrate that goes with a quality, in megabits per second: 10 for 720p, 25 for
    /// 1080p, 50 for 1440p, Source's by the primary display, and none for any other
    /// height. It is what choosing that quality in the settings sets; the file's two keys
    /// stay each its own.
    pub fn bitrate_for(height: Height) -> Option<u32> {
        match height {
            Height::Source => Some(Self::source_bitrate(Self::primary_lines())),
            Height::Lines(720) => Some(10),
            Height::Lines(1080) => Some(25),
            Height::Lines(1440) => Some(50),
            Height::Lines(_) => None,
        }
    }

    /// Source's bitrate on a display of this many lines: 1080p's up to 1080 lines, and
    /// 1440p's on a taller one.
    fn source_bitrate(lines: u32) -> u32 {
        if lines > 1080 { 50 } else { 25 }
    }

    /// The primary display's lines, or 1440 where Windows names none.
    fn primary_lines() -> u32 {
        displays::primary_lines().unwrap_or(1440)
    }

    /// Changes the picture's height, and the bitrate to the one that goes with it. The
    /// height it has already changes nothing, so a bitrate set by hand stays, and a height
    /// with no bitrate of its own leaves the bitrate as it is.
    pub fn set_quality(&mut self, height: Height) {
        if height == self.height {
            return;
        }
        self.height = height;
        if let Some(bitrate) = Self::bitrate_for(height) {
            self.bitrate_mbps = bitrate;
        }
    }
}

impl Default for Sounds {
    fn default() -> Self {
        Self {
            clip_saved: true,
            recording_started: true,
            auto_recording_started: false,
            recording_ended: true,
            volume: 50,
        }
    }
}

impl fmt::Display for Codec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Codec::H264 => "H.264",
            Codec::H265 => "H.265",
        })
    }
}

impl Config {
    /// The app's own folder, where the settings file is and what else it keeps for itself.
    pub fn folder() -> PathBuf {
        let app_data = env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join("AppData").join("Roaming"));
        app_data.join("Echo")
    }

    pub fn path() -> PathBuf {
        Self::folder().join("config.toml")
    }

    /// Reads the settings file. A file that does not exist gives the defaults.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        match fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).map_err(|source| ConfigError::Parse {
                path: path.to_owned(),
                source,
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(ConfigError::Read {
                path: path.to_owned(),
                source,
            }),
        }
    }

    fn parse(text: &str) -> Result<Self, Problem> {
        Self::parse_with(text, UPGRADES)
    }

    /// Reads a settings file of any layout up to the one `upgrades` bring a file to,
    /// running the steps its own layout needs first.
    fn parse_with(text: &str, upgrades: &[Upgrade]) -> Result<Self, Problem> {
        let newest = 1 + upgrades.len() as u32;
        let mut file: toml::Table = text.parse().map_err(Problem::Syntax)?;
        let layout = match file.get("version") {
            None => first_layout(),
            Some(toml::Value::Integer(n)) if (1..=i64::from(u32::MAX)).contains(n) => *n as u32,
            Some(_) => {
                return Err(Problem::Value(
                    "version must be a whole number from 1".into(),
                ));
            }
        };
        if layout > newest {
            return Err(Problem::Value(format!(
                "it was written by a newer Echo (version {layout}; this one reads up to {newest})"
            )));
        }
        let config: Self = if layout == newest {
            // From the text, so that a mistake in it is told with where it is.
            toml::from_str(text).map_err(Problem::Syntax)?
        } else {
            for upgrade in &upgrades[layout as usize - 1..] {
                upgrade(&mut file);
            }
            file.insert("version".into(), toml::Value::Integer(i64::from(newest)));
            toml::Value::Table(file)
                .try_into()
                .map_err(Problem::Syntax)?
        };
        config.check().map_err(Problem::Value)?;
        Ok(config)
    }

    /// Refuses values the recorder cannot run with.
    fn check(&self) -> Result<(), String> {
        let within = |name: &str, value: u32, range: std::ops::RangeInclusive<u32>| {
            if range.contains(&value) {
                Ok(())
            } else {
                Err(format!(
                    "{name} is {value}; it must be from {} to {}",
                    range.start(),
                    range.end()
                ))
            }
        };
        if let Height::Lines(lines) = self.capture.height {
            within("capture.height", lines, 360..=4320)?;
        }
        within("capture.fps", self.capture.fps, 1..=240)?;
        within("capture.bitrate_mbps", self.capture.bitrate_mbps, 1..=300)?;
        within("capture.clip_seconds", self.capture.clip_seconds, 5..=1800)?;
        within("audio.mic_volume", self.audio.mic_volume, 0..=200)?;
        if let Some(limit) = self.storage.limit_gb {
            within("storage.limit_gb", limit, 1..=Storage::MOST_GB)?;
        }
        within("sounds.volume", self.sounds.volume, 0..=100)
    }

    /// Writes the settings file, creating its folder. The file is replaced in one step, so
    /// a reader never sees half of it, and only once the new one's contents are on the
    /// drive: losing power then leaves the old file or the new, never an empty one.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let text = toml::to_string(self).map_err(io::Error::other)?;
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        let unfinished = path.with_extension("toml.new");
        let mut file = fs::File::create(&unfinished)?;
        io::Write::write_all(&mut file, text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&unfinished, path)
    }
}

impl Capture {
    /// Seconds of the replay buffer held in memory, beyond the moment being recorded: no
    /// more than [`MEMORY_SECONDS`], whatever the clip length, and none with the buffer
    /// on the drive.
    pub fn memory_seconds(&self) -> u32 {
        match self.buffer {
            Buffer::Memory => self.clip_seconds.min(MEMORY_SECONDS),
            Buffer::Disk => 0,
        }
    }

    /// Whether any of the replay buffer is kept on the drive of the capture folder.
    pub fn buffers_on_drive(&self) -> bool {
        self.memory_seconds() < self.clip_seconds
    }

    /// Memory the replay buffer needs for the picture at these settings, in megabytes,
    /// beyond the moment being recorded.
    pub fn buffer_megabytes(&self) -> u32 {
        self.bitrate_mbps * self.memory_seconds() / 8
    }

    /// The size of the recorded picture for a window or display of this size: scaled down
    /// to `height` lines in its shape, or its own size at Source or when it has no more
    /// lines than that. Both numbers are even, which the encoder needs, and never under 2:
    /// a window one pixel across would otherwise be a picture of none.
    pub fn picture_size(&self, display_width: u32, display_height: u32) -> (u32, u32) {
        let even = |side: u32| (side & !1).max(2);
        let lines = match self.height {
            Height::Lines(lines) if lines < display_height => lines,
            _ => return (even(display_width), even(display_height)),
        };
        let width = u64::from(display_width) * u64::from(lines) / u64::from(display_height);
        // To the nearest even number.
        ((((width + 1) & !1) as u32).max(2), even(lines))
    }
}

#[derive(Debug)]
pub enum ConfigError {
    Read { path: PathBuf, source: io::Error },
    Parse { path: PathBuf, source: Problem },
}

/// What is wrong with a settings file that could be read.
#[derive(Debug)]
pub enum Problem {
    /// Not TOML, or a key or value of the wrong kind.
    Syntax(toml::de::Error),
    /// A number the recorder cannot run with.
    Value(String),
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Problem::Syntax(error) => error.fmt(f),
            Problem::Value(problem) => f.write_str(problem),
        }
    }
}

impl std::error::Error for Problem {}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Read { path, source } => {
                write!(f, "cannot read {}: {source}", path.display())
            }
            ConfigError::Parse { path, source } => {
                write!(f, "{} is not valid: {source}", path.display())
            }
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ConfigError::Read { source, .. } => Some(source),
            ConfigError::Parse { source, .. } => Some(source),
        }
    }
}

/// The layout of a settings file that does not say: every file written before there was
/// a version.
fn first_layout() -> u32 {
    1
}

fn is_first_layout(layout: &u32) -> bool {
    *layout == first_layout()
}

fn home_dir() -> PathBuf {
    env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_file_says_its_layout_from_the_second() {
        let saved = |version| {
            toml::to_string(&Config {
                version,
                ..Config::default()
            })
            .unwrap()
        };
        assert!(!saved(1).contains("version"), "{}", saved(1));
        assert!(saved(2).starts_with("version = 2\n"), "{}", saved(2));
        assert_eq!(Config::parse("").unwrap().version, LAYOUT);
    }

    #[test]
    fn an_older_file_is_brought_up_to_date() {
        // A made-up step 1 to 2: `capture.framerate` became `capture.fps`.
        fn renamed_framerate(file: &mut toml::Table) {
            if let Some(toml::Value::Table(capture)) = file.get_mut("capture")
                && let Some(fps) = capture.remove("framerate")
            {
                capture.insert("fps".into(), fps);
            }
        }
        let upgrades: &[Upgrade] = &[renamed_framerate];
        // Layout 1, said or not.
        for old in [
            "[capture]\nframerate = 30\n",
            "version = 1\n[capture]\nframerate = 30\n",
        ] {
            let config = Config::parse_with(old, upgrades).unwrap();
            assert_eq!((config.version, config.capture.fps), (2, 30), "{old}");
        }
        // A file of layout 2 runs no step, and the old name is unknown to it.
        let new = Config::parse_with("version = 2\n[capture]\nfps = 30\n", upgrades).unwrap();
        assert_eq!(new.capture.fps, 30);
        assert!(Config::parse_with("version = 2\n[capture]\nframerate = 30\n", upgrades).is_err());
        // What a step leaves is checked as any file is.
        assert!(Config::parse_with("[capture]\nframerate = 0\n", upgrades).is_err());
    }

    #[test]
    fn a_file_from_a_newer_echo_says_so() {
        let newer = Config::parse(&format!("version = {}\n", LAYOUT + 1)).unwrap_err();
        assert!(newer.to_string().contains("newer Echo"), "{newer}");
        assert!(Config::parse("version = 0\n").is_err());
        assert!(Config::parse("version = \"1\"\n").is_err());
    }

    #[test]
    fn empty_file_gives_defaults() {
        assert_eq!(Config::parse("").unwrap(), Config::default());
    }

    #[test]
    fn a_key_overrides_only_itself() {
        let config = Config::parse("[capture]\ncodec = \"h264\"\nclip_seconds = 60\n").unwrap();
        assert_eq!(config.capture.codec, Codec::H264);
        assert_eq!(config.capture.clip_seconds, 60);
        assert_eq!(config.capture.fps, Capture::default().fps);
        assert_eq!(config.library_dir, Config::default().library_dir);
    }

    #[test]
    fn hotkey_is_read_as_written() {
        let config = Config::parse("[hotkeys]\nclip = \"Ctrl+F9\"\n").unwrap();
        assert_eq!(config.hotkeys.clip.to_string(), "Ctrl+F9");
        assert!(Config::parse("[hotkeys]\nclip = \"F99\"\n").is_err());
    }

    #[test]
    fn a_session_is_recorded_whole_only_when_asked() {
        let config = Config::default();
        assert!(!config.recording.auto);
        assert_eq!(config.hotkeys.record.to_string(), "Alt+F7");
        // A file written before there was such a thing still reads, and says neither.
        let old = Config::parse("[hotkeys]\nclip = \"F9\"\n").unwrap();
        assert_eq!(old.hotkeys.record, config.hotkeys.record);
        assert_eq!(old.recording, config.recording);
        let set =
            Config::parse("[recording]\nauto = true\n[hotkeys]\nrecord = \"Ctrl+F8\"\n").unwrap();
        assert!(set.recording.auto);
        assert_eq!(set.hotkeys.record.to_string(), "Ctrl+F8");
        assert_eq!(set.hotkeys.clip, config.hotkeys.clip);
        assert!(Config::parse("[recording]\nautomatic = true\n").is_err());
        // Another game opened is the one recorded, unless the file says to stay.
        assert!(config.recording.switch && old.recording.switch && set.recording.switch);
        let stays = Config::parse("[recording]\nswitch = false\n").unwrap();
        assert!(!stays.recording.switch && !stays.recording.auto);
        // The same key for both is not an error: a file that has it must still read.
        assert!(Config::parse("[hotkeys]\nclip = \"F8\"\nrecord = \"F8\"\n").is_ok());
    }

    #[test]
    fn audio_sources_can_be_turned_off() {
        let config = Config::parse("[audio]\nmic = false\n").unwrap();
        assert!(!config.audio.mic);
        assert_eq!(config.audio.pc, PcAudio::All);
        assert_eq!(config.audio.mic_volume, Audio::default().mic_volume);
    }

    #[test]
    fn sound_devices_are_windows_default_until_one_is_named() {
        assert_eq!(Audio::default().output_device, "");
        assert_eq!(Audio::default().input_device, "");
        let id = "{0.0.1.00000000}.{6f3c2b1a-0000-4000-8000-123456789abc}";
        let config = Config::parse(&format!("[audio]\ninput_device = \"{id}\"\n")).unwrap();
        assert_eq!(config.audio.input_device, id);
        assert_eq!(config.audio.output_device, "");
        let text = toml::to_string(&config).unwrap();
        assert_eq!(Config::parse(&text).unwrap(), config);
    }

    #[test]
    fn pc_audio_is_one_of_three_and_reads_the_old_switch() {
        let pc = |written: &str| {
            Config::parse(&format!("[audio]\npc = {written}\n")).map(|config| config.audio.pc)
        };
        assert_eq!(pc("\"all\"").unwrap(), PcAudio::All);
        assert_eq!(pc("\"game\"").unwrap(), PcAudio::Game);
        assert_eq!(pc("\"off\"").unwrap(), PcAudio::Off);
        assert_eq!(pc("true").unwrap(), PcAudio::All);
        assert_eq!(pc("false").unwrap(), PcAudio::Off);
        assert!(pc("\"loud\"").is_err());
        let game = Config {
            audio: Audio {
                pc: PcAudio::Game,
                ..Audio::default()
            },
            ..Config::default()
        };
        let text = toml::to_string(&game).unwrap();
        assert!(text.contains("pc = \"game\""), "{text}");
        assert_eq!(Config::parse(&text).unwrap(), game);
    }

    #[test]
    fn a_number_the_recorder_cannot_use_is_an_error() {
        let error = Config::parse("[capture]\nfps = 0\n").unwrap_err();
        assert_eq!(
            error.to_string(),
            "capture.fps is 0; it must be from 1 to 240"
        );
        assert!(Config::parse("[capture]\nclip_seconds = 4\n").is_err());
        assert!(Config::parse("[capture]\nclip_seconds = 1800\n").is_ok());
        assert!(Config::parse("[capture]\nclip_seconds = 1801\n").is_err());
        assert!(Config::parse("[capture]\nbitrate_mbps = 301\n").is_err());
        assert!(Config::parse("[audio]\nmic_volume = 201\n").is_err());
        assert!(Config::parse("[audio]\nmic_volume = 0\n").is_ok());
    }

    #[test]
    fn the_picture_is_scaled_down_and_never_up() {
        let at = |lines| Capture {
            height: Height::Lines(lines),
            ..Capture::default()
        };
        assert_eq!(at(1440).picture_size(2560, 1440), (2560, 1440));
        assert_eq!(at(1080).picture_size(2560, 1440), (1920, 1080));
        assert_eq!(at(1080).picture_size(3440, 1440), (2580, 1080));
        assert_eq!(at(1440).picture_size(1920, 1080), (1920, 1080));
        assert_eq!(at(1080).picture_size(1366, 768), (1366, 768));
        assert_eq!(at(1080).picture_size(1921, 1201), (1728, 1080));
        assert_eq!(at(720).picture_size(2560, 1440), (1280, 720));
        assert_eq!(at(720).picture_size(1920, 1080), (1280, 720));
        assert_eq!(at(720).picture_size(3440, 1440), (1720, 720));
        assert!(Config::parse("[capture]\nheight = 100\n").is_err());
        // Source is whatever is recorded, at its own size.
        let source = Capture {
            height: Height::Source,
            ..Capture::default()
        };
        assert_eq!(source.picture_size(2560, 1440), (2560, 1440));
        assert_eq!(source.picture_size(3840, 2160), (3840, 2160));
        assert_eq!(source.picture_size(1279, 721), (1278, 720));
        // A window one pixel wide or high, or one that scales to nothing across, is still
        // a picture: 2 is the least either way.
        assert_eq!(source.picture_size(1, 1), (2, 2));
        assert_eq!(source.picture_size(0, 1080), (2, 1080));
        assert_eq!(at(720).picture_size(1, 1440), (2, 720));
        assert_eq!(at(720).picture_size(3, 1440), (2, 720));
    }

    #[test]
    fn height_is_a_number_of_lines_or_source() {
        let height = |written: &str| {
            Config::parse(&format!("[capture]\nheight = {written}\n"))
                .map(|config| config.capture.height)
        };
        assert_eq!(height("\"source\"").unwrap(), Height::Source);
        assert_eq!(height("1080").unwrap(), Height::Lines(1080));
        // A height written by hand is kept.
        assert_eq!(height("900").unwrap(), Height::Lines(900));
        assert!(height("\"native\"").is_err());
        assert!(height("\"1080\"").is_err());
        for kept in [Height::Source, Height::Lines(720), Height::Lines(900)] {
            let mut config = Config::default();
            config.capture.height = kept;
            let text = toml::to_string(&config).unwrap();
            assert_eq!(Config::parse(&text).unwrap(), config, "{text}");
        }
        assert_eq!(Height::Source.to_string(), "Source");
        assert_eq!(Height::Lines(1440).to_string(), "1440p");
    }

    #[test]
    fn unknown_key_is_an_error() {
        assert!(Config::parse("[capture]\nframerate = 60\n").is_err());
    }

    #[test]
    fn defaults_survive_a_round_trip() {
        let text = toml::to_string(&Config::default()).unwrap();
        assert_eq!(Config::parse(&text).unwrap(), Config::default());
    }

    #[test]
    fn saved_settings_read_back_the_same() {
        let folder = env::temp_dir().join(format!("echo-config-test-{}", std::process::id()));
        let path = folder.join("nested").join("config.toml");
        let mut config = Config {
            library_dir: PathBuf::from("D:\\Clips \u{e9}"),
            ..Config::default()
        };
        config.capture.clip_seconds = 60;
        config.audio.mic = false;
        config.hotkeys.clip = Hotkey::parse("Ctrl+F9").unwrap();

        config.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), config);
        // Saving again replaces the file that is there.
        config.capture.fps = 30;
        config.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), config);
        assert!(!path.with_extension("toml.new").exists());
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn every_sound_is_on_until_turned_off() {
        let sounds = Config::default().sounds;
        assert!(sounds.clip_saved && sounds.recording_started && sounds.recording_ended);
        assert_eq!(sounds.volume, 50);
        // All but the one for a recording that starts by itself, which is asked for.
        assert!(!sounds.auto_recording_started);
        let heard = Config::parse("[sounds]\nauto_recording_started = true\n").unwrap();
        assert!(heard.sounds.auto_recording_started && heard.sounds.recording_started);
        // A file written before there were any still reads.
        assert_eq!(
            Config::parse("[audio]\nmic = false\n").unwrap().sounds,
            sounds
        );
        let quiet = Config::parse("[sounds]\nrecording_ended = false\nvolume = 20\n").unwrap();
        assert!(quiet.sounds.clip_saved && !quiet.sounds.recording_ended);
        assert_eq!(quiet.sounds.volume, 20);
        assert_eq!(
            Config::parse("[sounds]\nvolume = 101\n")
                .unwrap_err()
                .to_string(),
            "sounds.volume is 101; it must be from 0 to 100"
        );
        assert!(Config::parse("[sounds]\nclip = true\n").is_err());
    }

    #[test]
    fn it_starts_unseen_and_outlives_its_window_until_told_otherwise() {
        let system = Config::default().system;
        assert!(system.start_minimized && !system.quit_on_close);
        // A file written before there were such settings still reads.
        assert_eq!(
            Config::parse("[audio]\nmic = false\n").unwrap().system,
            system
        );
        let set = Config::parse("[system]\nstart_minimized = false\nquit_on_close = true\n")
            .unwrap()
            .system;
        assert!(!set.start_minimized && set.quit_on_close);
        let text = toml::to_string(&Config::default()).unwrap();
        assert!(text.contains("[system]"), "{text}");
        // Starting with Windows is not the file's to say.
        assert!(Config::parse("[system]\nstartup = true\n").is_err());
    }

    #[test]
    fn it_updates_itself_until_told_not_to() {
        assert!(Config::default().system.auto_update);
        // Written only when off, so a copy from before the setting still reads the file.
        let text = toml::to_string(&Config::default()).unwrap();
        assert!(!text.contains("auto_update"), "{text}");
        let mut off = Config::default();
        off.system.auto_update = false;
        let text = toml::to_string(&off).unwrap();
        assert!(text.contains("auto_update = false"), "{text}");
        assert!(!Config::parse(&text).unwrap().system.auto_update);
    }

    #[test]
    fn no_game_is_excluded_until_one_is_named() {
        assert!(Config::default().games.excluded.is_empty());
        // A file written before games could be excluded still reads.
        let old = Config::parse("[audio]\nmic = false\n").unwrap();
        assert!(old.games.excluded.is_empty());
        let named =
            Config::parse("[games]\nexcluded = [\"Mini Metro\", \"Call of Duty: Black Ops 7\"]\n")
                .unwrap();
        assert_eq!(
            named.games.excluded,
            ["Mini Metro", "Call of Duty: Black Ops 7"]
        );
        let text = toml::to_string(&named).unwrap();
        assert_eq!(Config::parse(&text).unwrap(), named);
        assert!(Config::parse("[games]\nexclude = []\n").is_err());
    }

    #[test]
    fn there_is_no_storage_limit_until_one_is_set() {
        assert_eq!(Config::default().storage.limit_gb, None);
        assert_eq!(Config::default().storage.limit_bytes(), None);
        // No limit is not written at all, so an Echo from before there was one reads it.
        let text = toml::to_string(&Config::default()).unwrap();
        assert!(!text.contains("storage"), "{text}");
        let set = Config::parse("[storage]\nlimit_gb = 500\n").unwrap();
        assert_eq!(set.storage.limit_gb, Some(500));
        assert_eq!(set.storage.limit_bytes(), Some(500_000_000_000));
        let text = toml::to_string(&set).unwrap();
        assert!(text.contains("[storage]\nlimit_gb = 500"), "{text}");
        assert_eq!(Config::parse(&text).unwrap(), set);
        assert!(Config::parse("[storage]\nlimit_gb = 0\n").is_err());
        assert!(Config::parse("[storage]\nlimit_gb = 1000001\n").is_err());
        assert!(Config::parse("[storage]\nlimit = 5\n").is_err());
    }

    #[test]
    fn buffer_size_follows_quality_and_length() {
        assert_eq!(Capture::for_display(1440).buffer_megabytes(), 187);
        assert_eq!(Capture::for_display(1080).buffer_megabytes(), 93);
        let long = Capture {
            clip_seconds: 1800,
            ..Capture::for_display(1440)
        };
        assert_eq!(long.buffer_megabytes(), 187);
        let on_disk = Capture {
            buffer: Buffer::Disk,
            ..long
        };
        assert_eq!(on_disk.buffer_megabytes(), 0);
    }

    #[test]
    fn the_buffer_is_in_memory_until_disk_is_chosen() {
        let capture = |written: &str| {
            Config::parse(&format!("[capture]\n{written}\n")).map(|config| config.capture)
        };
        // A file written before there was such a setting still reads.
        let old = capture("clip_seconds = 30").unwrap();
        assert_eq!(old.buffer, Buffer::Memory);
        assert!(!old.buffers_on_drive());
        assert!(capture("clip_seconds = 31").unwrap().buffers_on_drive());
        for seconds in [15, 30, 60] {
            let disk = capture(&format!("buffer = \"disk\"\nclip_seconds = {seconds}")).unwrap();
            assert!(disk.buffers_on_drive());
            assert_eq!(disk.memory_seconds(), 0);
        }
        assert!(capture("buffer = \"drive\"").is_err());

        // An Echo from before the setting reads the file until disk is chosen.
        let mut config = Config::default();
        let text = toml::to_string(&config).unwrap();
        assert!(!text.contains("buffer"), "{text}");
        config.capture.buffer = Buffer::Disk;
        let text = toml::to_string(&config).unwrap();
        assert!(text.contains("buffer = \"disk\""), "{text}");
        assert_eq!(Config::parse(&text).unwrap(), config);
    }

    #[test]
    fn quality_starts_at_what_the_display_shows() {
        let starts = |lines| {
            let capture = Capture::for_display(lines);
            (capture.height, capture.bitrate_mbps)
        };
        // Every display starts at Source, at the bitrate of its own lines.
        assert_eq!(starts(1080), (Height::Source, 25));
        assert_eq!(starts(1440), (Height::Source, 50));
        assert_eq!(starts(768), (Height::Source, 25));
        assert_eq!(starts(2160), (Height::Source, 50));
        // One between the two has the taller one's.
        assert_eq!(starts(1200), (Height::Source, 50));
        // Nothing else follows the display.
        let small = Capture::for_display(1080);
        assert_eq!(
            Capture::for_display(1440),
            Capture {
                bitrate_mbps: 50,
                ..small
            }
        );
        assert_eq!((small.fps, small.clip_seconds), (60, 30));
        // A file that names neither gets this PC's, and one it names is kept.
        let here = Capture::for_display(Capture::primary_lines());
        assert_eq!(Config::parse("").unwrap().capture, here);
        let text = toml::to_string(&Config::default()).unwrap();
        assert!(text.contains("height = \"source\""), "{text}");
        let named = Config::parse("[capture]\nheight = 1080\nbitrate_mbps = 40\n").unwrap();
        assert_eq!(
            (named.capture.height, named.capture.bitrate_mbps),
            (Height::Lines(1080), 40)
        );
    }

    #[test]
    fn choosing_a_quality_sets_its_bitrate() {
        let lines = Height::Lines;
        assert_eq!(Capture::bitrate_for(lines(720)), Some(10));
        assert_eq!(Capture::bitrate_for(lines(1080)), Some(25));
        assert_eq!(Capture::bitrate_for(lines(1440)), Some(50));
        assert_eq!(Capture::bitrate_for(lines(900)), None);
        // Source's is the one this PC's display starts with.
        assert_eq!(
            Capture::bitrate_for(Height::Source),
            Some(Capture::default().bitrate_mbps)
        );
        assert_eq!(Capture::source_bitrate(1080), 25);
        assert_eq!(Capture::source_bitrate(1440), 50);

        let mut capture = Capture::for_display(1440);
        capture.set_quality(lines(1440));
        let rest = capture;
        capture.set_quality(lines(1080));
        assert_eq!((capture.height, capture.bitrate_mbps), (lines(1080), 25));
        capture.set_quality(lines(720));
        assert_eq!((capture.height, capture.bitrate_mbps), (lines(720), 10));
        capture.set_quality(lines(1440));
        // Nothing but the two changes.
        assert_eq!(capture, rest);
        // The quality it has already keeps a bitrate set by hand.
        capture.bitrate_mbps = 70;
        capture.set_quality(lines(1440));
        assert_eq!((capture.height, capture.bitrate_mbps), (lines(1440), 70));
        // And so does a height with no bitrate of its own.
        capture.set_quality(lines(900));
        assert_eq!((capture.height, capture.bitrate_mbps), (lines(900), 70));
        capture.set_quality(lines(1080));
        assert_eq!((capture.height, capture.bitrate_mbps), (lines(1080), 25));
        capture.set_quality(Height::Source);
        assert_eq!(
            (capture.height, capture.bitrate_mbps),
            (Height::Source, Capture::default().bitrate_mbps)
        );
    }

    #[test]
    fn the_microphone_starts_at_half_in_the_mix() {
        assert_eq!(Audio::default().mic_volume, 50);
    }

    #[test]
    fn missing_file_gives_defaults() {
        let path = Path::new("definitely").join("not").join("here.toml");
        assert_eq!(Config::load(&path).unwrap(), Config::default());
    }
}
