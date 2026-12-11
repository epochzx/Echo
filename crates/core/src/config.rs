//! The settings file, `%APPDATA%\Replay\config.toml`. Every key is optional; a missing
//! file or key means the default.

use std::path::{Path, PathBuf};
use std::{env, fmt, fs, io};

use serde::{Deserialize, Serialize};

use crate::hotkey::Hotkey;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Root of the clip library. See [`crate::library::Library`] for what goes under it.
    pub library_dir: PathBuf,
    pub capture: Capture,
    pub audio: Audio,
    pub hotkeys: Hotkeys,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Audio {
    /// Record what the PC plays through the default output device.
    pub pc: bool,
    /// Record the default microphone.
    pub mic: bool,
    /// How loud the microphone is in the mixed track, in percent of what the device
    /// delivers. The microphone's own track is always at full level.
    pub mic_volume: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Hotkeys {
    /// Saves the last [`Capture::clip_seconds`] as a clip.
    pub clip: Hotkey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Capture {
    pub fps: u32,
    pub bitrate_mbps: u32,
    pub codec: Codec,
    /// Seconds of gameplay the clip hotkey saves.
    pub clip_seconds: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    H264,
    H265,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            library_dir: home_dir().join("Videos").join("Replay"),
            capture: Capture::default(),
            audio: Audio::default(),
            hotkeys: Hotkeys::default(),
        }
    }
}

impl Default for Audio {
    fn default() -> Self {
        Self {
            pc: true,
            mic: true,
            // Where Medal puts the microphone in its mix, measured from the user's clips.
            mic_volume: 32,
        }
    }
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            clip: Hotkey::parse("F7").expect("F7 is a key"),
        }
    }
}

impl Default for Capture {
    fn default() -> Self {
        Self {
            fps: 60,
            bitrate_mbps: 50,
            codec: Codec::H265,
            clip_seconds: 30,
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
    pub fn path() -> PathBuf {
        let app_data = env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join("AppData").join("Roaming"));
        app_data.join("Replay").join("config.toml")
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

    fn parse(text: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(text)
    }
}

#[derive(Debug)]
pub enum ConfigError {
    Read {
        path: PathBuf,
        source: io::Error,
    },
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
}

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

fn home_dir() -> PathBuf {
    env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn audio_sources_can_be_turned_off() {
        let config = Config::parse("[audio]\nmic = false\n").unwrap();
        assert!(!config.audio.mic);
        assert!(config.audio.pc);
        assert_eq!(config.audio.mic_volume, Audio::default().mic_volume);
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
    fn missing_file_gives_defaults() {
        let path = Path::new("definitely").join("not").join("here.toml");
        assert_eq!(Config::load(&path).unwrap(), Config::default());
    }
}
