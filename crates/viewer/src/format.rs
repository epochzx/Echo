//! How sizes, lengths and dates are worded on screen.

use std::time::{Duration, SystemTime};

use echo_core::config::{Capture, ClipTarget, Hotkeys, PcAudio};
use echo_core::control::{OpenGame, Status};
use echo_core::hotkey::Hotkey;
use jiff::civil::Date;
use jiff::tz::TimeZone;

/// A file size: `640 KB`, `129.2 MB`, `1.25 GB`, and a drive's `1.82 TB`.
pub fn size(bytes: u64) -> String {
    const KB: f64 = 1000.;
    let bytes = bytes as f64;
    if bytes < KB * KB {
        format!("{:.0} KB", bytes / KB)
    } else if bytes < KB * KB * KB {
        format!("{:.1} MB", bytes / (KB * KB))
    } else if bytes < KB * KB * KB * KB {
        format!("{:.2} GB", bytes / (KB * KB * KB))
    } else {
        format!("{:.2} TB", bytes / (KB * KB * KB * KB))
    }
}

/// A storage limit as its list names it: `No limit`, `250 GB`, `1 TB`, `1.5 TB`.
pub fn storage_limit(gb: Option<u32>) -> String {
    match gb {
        None => "No limit".to_owned(),
        Some(gb) if gb >= 1000 && gb.is_multiple_of(100) => {
            let tenths = gb / 100;
            if tenths.is_multiple_of(10) {
                format!("{} TB", tenths / 10)
            } else {
                format!("{}.{} TB", tenths / 10, tenths % 10)
            }
        }
        Some(gb) => format!("{gb} GB"),
    }
}

/// How much the clips take, over the storage bar: `182.40 GB of 500 GB`, or the size
/// alone with no limit.
pub fn storage_used(clips: u64, limit_gb: Option<u32>) -> String {
    match limit_gb {
        Some(_) => format!("{} of {}", size(clips), storage_limit(limit_gb)),
        None => size(clips),
    }
}

/// What is left on the clip folder's drive, under the storage bar: `400.12 GB free of
/// 2.00 TB on D:`. The drive is named by its letter where the folder has one.
pub fn drive_free(free: u64, total: u64, folder: &std::path::Path) -> String {
    let on = match folder.components().next() {
        Some(std::path::Component::Prefix(prefix)) => {
            format!(" on {}", prefix.as_os_str().to_string_lossy())
        }
        _ => String::new(),
    };
    format!("{} free of {}{on}", size(free), size(total))
}

/// How long a clip runs, to the nearest second: `0:30`, `2:05`, `1:02:03`.
pub fn length(length: Duration) -> String {
    let seconds = length.as_secs_f64().round() as u64;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// A moment in a clip, to the tenth of a second: `0:03.2`, `1:02.0`, and `1:02:03.0` in
/// a recording that runs for hours.
pub fn moment(seconds: f64) -> String {
    let tenths = (seconds.max(0.) * 10.).round() as u64;
    let (hours, minutes) = (tenths / 36_000, tenths / 600 % 60);
    let seconds = format!("{:02}.{}", tenths / 10 % 60, tenths % 10);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds}")
    } else {
        format!("{minutes}:{seconds}")
    }
}

/// A picture's size, as a crop would leave it: `1280 × 720`.
pub fn picture_size(width: u32, height: u32) -> String {
    format!("{width} \u{d7} {height}")
}

/// How far in the player's picture is zoomed: `1x`, `2.4x`, to a tenth at most.
pub fn zoom_level(scale: f32) -> String {
    let tenths = (scale * 10.).round() as u32;
    if tenths.is_multiple_of(10) {
        format!("{}x", tenths / 10)
    } else {
        format!("{}.{}x", tenths / 10, tenths % 10)
    }
}

/// How long ago something happened: `just now`, `20 minutes ago`, `3 days ago`.
pub fn age(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    let (count, unit) = match seconds {
        0..60 => return "just now".to_owned(),
        60..3600 => (seconds / 60, "minute"),
        3600..86_400 => (seconds / 3600, "hour"),
        86_400..604_800 => (seconds / 86_400, "day"),
        604_800..2_629_800 => (seconds / 604_800, "week"),
        2_629_800..31_557_600 => (seconds / 2_629_800, "month"),
        _ => (seconds / 31_557_600, "year"),
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural} ago")
}

/// The clip length setting as the top bar and the settings say it: `30s`, `2m`.
pub fn clip_length(seconds: u32) -> String {
    if seconds >= 60 && seconds.is_multiple_of(60) {
        format!("{}m", seconds / 60)
    } else {
        format!("{seconds}s")
    }
}

/// The picture settings as the top bar says them: `1440p 60 fps`, `Source 60 fps`.
pub fn video(capture: &Capture) -> String {
    format!("{} {} fps", capture.height, capture.fps)
}

/// What is recorded, as the settings name the choice.
pub fn clip_target(target: ClipTarget) -> &'static str {
    match target {
        ClipTarget::Game => "Game only",
        ClipTarget::Hybrid => "Hybrid",
        ClipTarget::Desktop => "Entire screen",
    }
}

/// What the top bar says a press of the hotkey would clip, from what the recorder says
/// about itself: the words, and the game's name to follow them when it is a game's window.
/// While the session is being written to a file whole, it says that is recorded instead.
pub fn clipping(status: Option<&Status>) -> (&'static str, Option<&str>) {
    let whole = status.is_some_and(|status| status.session);
    match (shown(status), whole) {
        (Shown::Nothing, _) => ("Nothing to clip", None),
        (Shown::Game(game), false) => ("Clipping", Some(game)),
        (Shown::Display { always: true }, false) => ("Clipping entire screen", None),
        (Shown::Display { always: false }, false) => ("Clipping desktop", None),
        (Shown::Game(game), true) => ("Recording", Some(game)),
        (Shown::Display { always: true }, true) => ("Recording entire screen", None),
        (Shown::Display { always: false }, true) => ("Recording desktop", None),
    }
}

/// What the recorder is recording, as its note says it. The note's own way of saying each
/// is read here and nowhere else in the viewer.
enum Shown<'a> {
    /// No recorder, or one with nothing to record: its note names no app.
    Nothing,
    /// A game's window, by the game's name.
    Game(&'a str),
    /// A whole display: `always`, by the settings, or only while no game is open.
    Display { always: bool },
}

fn shown(status: Option<&Status>) -> Shown<'_> {
    match status {
        Some(status) if status.app.is_empty() => Shown::Nothing,
        Some(status) if status.whole_display => Shown::Display {
            always: status.config.capture.target == ClipTarget::Desktop,
        },
        Some(status) => Shown::Game(&status.app),
        None => Shown::Nothing,
    }
}

/// The game being played, by name, when the recorder says one is: what compressing a clip
/// waits for the end of. A game recorded with the whole display is not named.
pub fn played(status: Option<&Status>) -> Option<&str> {
    let status = status.filter(|status| status.game.is_some())?;
    Some(match shown(Some(status)) {
        Shown::Game(game) => game,
        _ => "A game",
    })
}

/// The session being recorded whole, as its card among the clips says it: what its file
/// is filed under, which is the game's title or "Desktop", and the key that ends it. No
/// key does while the record key is the clip key too. The clip key's own keys, one
/// pressed and the other held, are two keys.
pub fn recorded(status: Option<&Status>) -> Option<(&str, Option<Hotkey>)> {
    let status = status.filter(|status| status.session)?;
    if matches!(shown(Some(status)), Shown::Nothing) {
        return None;
    }
    let Hotkeys { clip, record } = status.config.hotkeys;
    Some((&status.app, (record != clip).then_some(record)))
}

/// What the card of a session being recorded says ends it: its key, pressed or held.
pub fn how_to_stop(key: Option<Hotkey>) -> String {
    match key {
        Some(key) if key.hold => format!("Hold {} to stop recording", key.keys()),
        Some(key) => format!("Press {key} to stop recording"),
        None => "No recording hotkey is set".to_owned(),
    }
}

/// The files the game's logo is taken from, the best first. None unless the top bar
/// names a game or the session is being recorded whole, which the card for it shows the
/// logo on; and none then with no game open.
pub fn logo(status: Option<&Status>) -> &[String] {
    match status {
        Some(status)
            if matches!(shown(Some(status)), Shown::Game(_))
                || recorded(Some(status)).is_some() =>
        {
            &status.logo
        }
        _ => &[],
    }
}

/// What art goes behind the game's name: the game, and the file holding Steam's picture
/// of it, which is empty for a game Steam has none of. `None` unless the top bar names a
/// game.
pub fn art(status: Option<&Status>) -> Option<(&str, &str)> {
    let status = status?;
    match shown(Some(status)) {
        Shown::Game(game) => Some((game, &status.art)),
        _ => None,
    }
}

/// Whose wordmark stands for the game's name: the game, and the file holding Steam's
/// wordmark of it, which is empty for a game Steam has none of. `None` unless the top bar
/// names a game, so that a display, "Desktop", is never looked up.
pub fn wordmark(status: Option<&Status>) -> Option<(&str, &str)> {
    let status = status?;
    match shown(Some(status)) {
        Shown::Game(game) => Some((game, &status.wordmark)),
        _ => None,
    }
}

/// Whether a red glow goes behind what the top bar says is clipped, where a game's art
/// would be: while a whole display is clipped or recorded, which has no game's art.
pub fn glows(status: Option<&Status>) -> bool {
    matches!(shown(status), Shown::Display { .. })
}

/// The open games the top bar offers to switch between, in order of title. None unless
/// more than one is open, and none while the whole screen is clipped at all times: a clip
/// is then of the screen whichever game is played.
pub fn switchable(status: Option<&Status>) -> Vec<&OpenGame> {
    let Some(status) = status else {
        return Vec::new();
    };
    if status.games.len() < 2 || status.config.capture.target == ClipTarget::Desktop {
        return Vec::new();
    }
    let mut games: Vec<&OpenGame> = status.games.iter().collect();
    games.sort_by_cached_key(|game| (game.title.to_lowercase(), game.process));
    games
}

/// Which of the PC's sound is recorded, as the settings name the choice.
pub fn pc_audio(pc: PcAudio) -> &'static str {
    match pc {
        PcAudio::All => "All",
        PcAudio::Game => "Game Only",
        PcAudio::Off => "Off",
    }
}

/// The same, as the top bar says it.
pub fn pc_audio_short(pc: PcAudio) -> &'static str {
    match pc {
        PcAudio::Game => "Game only",
        other => pc_audio(other),
    }
}

/// Whether the microphone is recorded, as the top bar says it.
pub fn mic(on: bool) -> &'static str {
    if on { "Mic on" } else { "Mic off" }
}

/// The local calendar day a moment falls on.
pub fn day_of(moment: SystemTime) -> Date {
    jiff::Timestamp::try_from(moment)
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
        .to_zoned(TimeZone::system())
        .date()
}

/// The heading over a day's clips: `Today`, `Yesterday`, `Thursday, December 10`, and the
/// year too once it is not this one.
pub fn day(day: Date, today: Date) -> String {
    if day == today {
        "Today".to_owned()
    } else if today.yesterday().is_ok_and(|yesterday| yesterday == day) {
        "Yesterday".to_owned()
    } else if day.year() == today.year() {
        day.strftime("%A, %B %-d").to_string()
    } else {
        day.strftime("%B %-d, %Y").to_string()
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;

    use super::*;

    #[test]
    fn sizes_read_like_a_file_manager() {
        assert_eq!(size(640_400), "640 KB");
        assert_eq!(size(129_249_018), "129.2 MB");
        assert_eq!(size(1_250_000_000), "1.25 GB");
        assert_eq!(size(2_000_398_934_016), "2.00 TB");
    }

    #[test]
    fn storage_reads_in_gigabytes_and_terabytes() {
        assert_eq!(storage_limit(None), "No limit");
        assert_eq!(storage_limit(Some(50)), "50 GB");
        assert_eq!(storage_limit(Some(1000)), "1 TB");
        assert_eq!(storage_limit(Some(1500)), "1.5 TB");
        assert_eq!(storage_limit(Some(1234)), "1234 GB");
        assert_eq!(
            storage_used(182_400_000_000, Some(500)),
            "182.40 GB of 500 GB"
        );
        assert_eq!(storage_used(182_400_000_000, None), "182.40 GB");
        assert_eq!(
            drive_free(
                400_120_000_000,
                2_000_000_000_000,
                std::path::Path::new(r"D:\Echo")
            ),
            "400.12 GB free of 2.00 TB on D:"
        );
        assert_eq!(
            drive_free(1, 2, std::path::Path::new("Echo")),
            "0 KB free of 0 KB"
        );
    }

    #[test]
    fn lengths_round_to_the_second() {
        assert_eq!(length(Duration::from_millis(30_433)), "0:30");
        assert_eq!(length(Duration::from_millis(29_600)), "0:30");
        assert_eq!(length(Duration::from_secs(125)), "2:05");
        assert_eq!(length(Duration::from_secs(3723)), "1:02:03");
    }

    #[test]
    fn moments_are_told_to_the_tenth_of_a_second() {
        assert_eq!(moment(0.), "0:00.0");
        assert_eq!(moment(3.24), "0:03.2");
        assert_eq!(moment(59.96), "1:00.0");
        assert_eq!(moment(62.), "1:02.0");
        assert_eq!(moment(-1.), "0:00.0");
        assert_eq!(moment(3599.96), "1:00:00.0");
        assert_eq!(moment(3723.4), "1:02:03.4");
    }

    #[test]
    fn a_picture_size_is_its_width_by_its_height() {
        assert_eq!(picture_size(1280, 720), "1280 \u{d7} 720");
    }

    #[test]
    fn a_zoom_level_has_one_decimal_at_most() {
        assert_eq!(zoom_level(1.), "1x");
        assert_eq!(zoom_level(1.5625), "1.6x");
        // A hair under a whole number is that number.
        assert_eq!(zoom_level(1.953_125), "2x");
        assert_eq!(zoom_level(7.450_58), "7.5x");
        assert_eq!(zoom_level(8.), "8x");
    }

    #[test]
    fn ages_use_the_largest_whole_unit() {
        assert_eq!(age(Duration::from_secs(12)), "just now");
        assert_eq!(age(Duration::from_secs(60)), "1 minute ago");
        assert_eq!(age(Duration::from_secs(20 * 60 + 59)), "20 minutes ago");
        assert_eq!(age(Duration::from_secs(3 * 3600)), "3 hours ago");
        assert_eq!(age(Duration::from_secs(2 * 86_400)), "2 days ago");
        assert_eq!(age(Duration::from_secs(15 * 86_400)), "2 weeks ago");
        assert_eq!(age(Duration::from_secs(400 * 86_400)), "1 year ago");
    }

    #[test]
    fn days_are_named_from_today() {
        let today = date(2026, 12, 12);
        assert_eq!(day(today, today), "Today");
        assert_eq!(day(date(2026, 12, 11), today), "Yesterday");
        assert_eq!(day(date(2026, 12, 3), today), "Thursday, December 3");
        assert_eq!(day(date(2025, 12, 31), today), "December 31, 2025");
    }

    #[test]
    fn the_top_bar_says_what_a_clip_would_be_of() {
        use echo_core::config::Config;

        let status = |app: &str, whole_display, target| {
            let mut config = Config::default();
            config.capture.target = target;
            Status {
                app: app.to_owned(),
                recording: String::new(),
                whole_display,
                session: false,
                game: None,
                logo: vec!["C:\\Games\\bf6.exe".to_owned()],
                art: "C:\\Games\\library_hero.jpg".to_owned(),
                wordmark: "C:\\Games\\logo.png".to_owned(),
                config,
                games: Vec::new(),
            }
        };
        assert_eq!(clipping(None), ("Nothing to clip", None));
        assert!(logo(None).is_empty() && art(None).is_none());
        let idle = status("", false, ClipTarget::Game);
        assert_eq!(clipping(Some(&idle)), ("Nothing to clip", None));
        let game = status("Battlefield 6", false, ClipTarget::Hybrid);
        assert_eq!(clipping(Some(&game)), ("Clipping", Some("Battlefield 6")));
        // A game is being played only while the recorder names its process, and one
        // recorded with the whole display goes unnamed.
        assert_eq!(played(None), None);
        assert_eq!(played(Some(&game)), None);
        let playing = Status {
            game: Some(7),
            ..game.clone()
        };
        assert_eq!(played(Some(&playing)), Some("Battlefield 6"));
        let whole = Status {
            game: Some(7),
            ..status("Desktop", true, ClipTarget::Desktop)
        };
        assert_eq!(played(Some(&whole)), Some("A game"));
        assert_eq!(logo(Some(&game)), ["C:\\Games\\bf6.exe"]);
        assert_eq!(
            art(Some(&game)),
            Some(("Battlefield 6", "C:\\Games\\library_hero.jpg"))
        );
        assert_eq!(
            wordmark(Some(&game)),
            Some(("Battlefield 6", "C:\\Games\\logo.png"))
        );
        assert_eq!(wordmark(None), None);
        let desktop = status("Desktop", true, ClipTarget::Hybrid);
        assert_eq!(clipping(Some(&desktop)), ("Clipping desktop", None));
        let screen = status("Battlefield 6", true, ClipTarget::Desktop);
        assert_eq!(clipping(Some(&screen)), ("Clipping entire screen", None));
        // A logo and art go with a game's name, and no name is shown for these.
        for nameless in [&idle, &desktop, &screen] {
            assert!(logo(Some(nameless)).is_empty());
            assert!(art(Some(nameless)).is_none());
            assert!(wordmark(Some(nameless)).is_none());
        }
        // A red glow stands in for the art while a whole display is clipped, and only
        // then: not while nothing is, nor behind a game, which may yet have art.
        assert!(glows(Some(&desktop)) && glows(Some(&screen)));
        assert!(!glows(None) && !glows(Some(&idle)) && !glows(Some(&game)));
        assert!(!glows(Some(&status("", true, ClipTarget::Hybrid))));
        assert_eq!(clip_target(ClipTarget::Desktop), "Entire screen");
    }

    #[test]
    fn the_top_bar_says_when_the_session_is_recorded_whole() {
        use echo_core::config::Config;

        let status = |app: &str, whole_display, target| {
            let mut config = Config::default();
            config.capture.target = target;
            Status {
                app: app.to_owned(),
                recording: String::new(),
                whole_display,
                session: true,
                game: None,
                logo: vec!["C:\\Games\\bf6.exe".to_owned()],
                art: String::new(),
                wordmark: String::new(),
                config,
                games: Vec::new(),
            }
        };
        let game = status("Battlefield 6", false, ClipTarget::Game);
        assert_eq!(clipping(Some(&game)), ("Recording", Some("Battlefield 6")));
        // The game's logo still goes before its name.
        assert_eq!(logo(Some(&game)), ["C:\\Games\\bf6.exe"]);
        let desktop = status("Desktop", true, ClipTarget::Hybrid);
        assert_eq!(clipping(Some(&desktop)), ("Recording desktop", None));
        let screen = status("Battlefield 6", true, ClipTarget::Desktop);
        assert_eq!(clipping(Some(&screen)), ("Recording entire screen", None));
        assert!(glows(Some(&desktop)) && glows(Some(&screen)) && !glows(Some(&game)));
        // Nothing is recorded with nothing to record, whatever an old note says.
        let idle = status("", false, ClipTarget::Game);
        assert_eq!(clipping(Some(&idle)), ("Nothing to clip", None));

        // The card among the clips names what the file is filed under and the key that
        // ends it, and has the game's logo even where the top bar names no game.
        let key = Some(game.config.hotkeys.record);
        assert_eq!(recorded(Some(&game)), Some(("Battlefield 6", key)));
        assert_eq!(recorded(Some(&screen)), Some(("Battlefield 6", key)));
        assert_eq!(logo(Some(&screen)), ["C:\\Games\\bf6.exe"]);
        assert_eq!(recorded(Some(&desktop)), Some(("Desktop", key)));
        // With no game open the recorder names no logo, and the card has none.
        let no_game = Status {
            logo: Vec::new(),
            ..desktop.clone()
        };
        assert!(logo(Some(&no_game)).is_empty());
        // No card with nothing recorded whole, and no key that is the clip key too.
        assert_eq!(recorded(None), None);
        assert_eq!(recorded(Some(&idle)), None);
        let clipped = Status {
            session: false,
            ..game.clone()
        };
        assert_eq!(recorded(Some(&clipped)), None);
        let mut one_key = game.clone();
        one_key.config.hotkeys.record = one_key.config.hotkeys.clip;
        assert_eq!(recorded(Some(&one_key)), Some(("Battlefield 6", None)));
        // The clip key held is a key of its own, and ends the recording.
        let held = one_key.config.hotkeys.clip.held();
        one_key.config.hotkeys.record = held;
        assert_eq!(
            recorded(Some(&one_key)),
            Some(("Battlefield 6", Some(held)))
        );
        assert_eq!(how_to_stop(Some(held)), "Hold F7 to stop recording");
        // The card says how its key is used.
        let record = game.config.hotkeys.record;
        assert_eq!(how_to_stop(Some(record)), "Press Alt+F7 to stop recording");
        assert_eq!(
            how_to_stop(Some(record.held())),
            "Hold Alt+F7 to stop recording"
        );
        assert_eq!(how_to_stop(None), "No recording hotkey is set");
    }

    #[test]
    fn games_are_offered_to_switch_between_only_when_there_is_a_choice() {
        use echo_core::config::Config;

        let status = |titles: &[&str], target| {
            let mut config = Config::default();
            config.capture.target = target;
            Status {
                app: titles.first().copied().unwrap_or_default().to_owned(),
                recording: String::new(),
                whole_display: target == ClipTarget::Desktop,
                session: false,
                game: Some(1),
                logo: Vec::new(),
                art: String::new(),
                wordmark: String::new(),
                config,
                games: titles
                    .iter()
                    .zip(1..)
                    .map(|(title, process)| OpenGame {
                        process,
                        title: (*title).to_owned(),
                    })
                    .collect(),
            }
        };
        let offered = |status: &Status| -> Vec<String> {
            switchable(Some(status))
                .into_iter()
                .map(|game| game.title.clone())
                .collect()
        };
        assert!(switchable(None).is_empty());
        assert!(offered(&status(&[], ClipTarget::Game)).is_empty());
        assert!(offered(&status(&["Mini Metro"], ClipTarget::Game)).is_empty());
        // By title, whichever was in front last.
        let two = ["Mini Metro", "Battlefield 6"];
        assert_eq!(
            offered(&status(&two, ClipTarget::Game)),
            ["Battlefield 6", "Mini Metro"]
        );
        assert_eq!(offered(&status(&two, ClipTarget::Hybrid)).len(), 2);
        // The whole screen is clipped whichever game is played.
        assert!(offered(&status(&two, ClipTarget::Desktop)).is_empty());
    }

    #[test]
    fn settings_read_in_a_few_words() {
        use echo_core::config::Height;

        let capture = Capture::for_display(1440);
        assert_eq!(video(&capture), "Source 60 fps");
        let capture = Capture {
            height: Height::Lines(1080),
            fps: 30,
            ..capture
        };
        assert_eq!(video(&capture), "1080p 30 fps");
        assert_eq!(clip_length(30), "30s");
        assert_eq!(clip_length(120), "2m");
        assert_eq!(clip_length(1800), "30m");
        assert_eq!(clip_length(90), "90s");
        assert_eq!(pc_audio(PcAudio::Game), "Game Only");
        assert_eq!(pc_audio_short(PcAudio::Game), "Game only");
        assert_eq!(pc_audio_short(PcAudio::All), "All");
        assert_eq!(mic(false), "Mic off");
    }
}
