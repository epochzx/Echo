use std::time::{Duration, SystemTime};

use echo_core::config::{Buffer, Capture, ClipTarget, Hotkeys, PcAudio};
use echo_core::control::{OpenGame, SWITCH_DESKTOP, Saving, Status};
use echo_core::hotkey::Hotkey;
use echo_core::{games, platform};
use jiff::civil::Date;
use jiff::tz::TimeZone;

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

pub fn storage_used(clips: u64, limit_gb: Option<u32>) -> String {
    match limit_gb {
        Some(_) => format!("{} of {}", size(clips), storage_limit(limit_gb)),
        None => size(clips),
    }
}

pub fn drive_free(free: u64, total: u64, folder: &std::path::Path) -> String {
    let on = match folder.components().next() {
        Some(std::path::Component::Prefix(prefix)) => {
            format!(" on {}", prefix.as_os_str().to_string_lossy())
        }
        _ => String::new(),
    };
    format!("{} free of {}{on}", size(free), size(total))
}

pub fn length(length: Duration) -> String {
    let seconds = length.as_secs_f64().round() as u64;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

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

pub fn picture_size(width: u32, height: u32) -> String {
    format!("{width} \u{d7} {height}")
}

pub fn zoom_level(scale: f32) -> String {
    let tenths = (scale * 10.).round() as u32;
    if tenths.is_multiple_of(10) {
        format!("{}x", tenths / 10)
    } else {
        format!("{}.{}x", tenths / 10, tenths % 10)
    }
}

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

pub fn clip_length(seconds: u32) -> String {
    if seconds >= 60 && seconds.is_multiple_of(60) {
        format!("{}m", seconds / 60)
    } else {
        format!("{seconds}s")
    }
}

pub fn video(capture: &Capture) -> String {
    format!("{} {} fps", capture.height, capture.fps)
}

pub fn buffer(buffer: Buffer) -> &'static str {
    match buffer {
        Buffer::Memory => "Memory",
        Buffer::Disk => "Disk",
    }
}

pub fn clip_target(target: ClipTarget) -> &'static str {
    match target {
        ClipTarget::Game => "Game only",
        ClipTarget::Hybrid => "Hybrid",
        ClipTarget::Desktop => "Entire screen",
    }
}

// top bar status text and game name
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

enum Shown<'a> {
    Nothing,
    Game(&'a str),
    // true when always capturing desktop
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

// active session game name and stop key, none if stop key matches clip key
pub fn recorded(status: Option<&Status>) -> Option<(&str, Option<Hotkey>)> {
    let status = status.filter(|status| status.session)?;
    if matches!(shown(Some(status)), Shown::Nothing) {
        return None;
    }
    let Hotkeys { clip, record } = status.config.hotkeys;
    Some((&status.app, (record != clip).then_some(record)))
}

pub fn saving(status: Option<&Status>) -> &[Saving] {
    status.map_or(&[], |status| &status.saving)
}

pub fn how_to_stop(key: Option<Hotkey>) -> String {
    match key {
        Some(key) if key.hold => format!("Hold {} to stop recording", key.keys()),
        Some(key) => format!("Press {key} to stop recording"),
        None => "No recording hotkey is set".to_owned(),
    }
}

// candidate logo files, best first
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

// game name and steam art path when clipping game
pub fn art(status: Option<&Status>) -> Option<(&str, &str)> {
    let status = status?;
    match shown(Some(status)) {
        Shown::Game(game) => Some((game, &status.art)),
        _ => None,
    }
}

// red glow replaces game art during whole-display capture
pub fn glows(status: Option<&Status>) -> bool {
    matches!(shown(status), Shown::Display { .. })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwitchChoice<'a> {
    // process id, or desktop switch sentinel
    pub target: u32,
    pub title: &'a str,
    pub active: bool,
}

// sorted switch choices, empty when desktop mode or no alternative
pub fn switchable(status: Option<&Status>) -> Vec<SwitchChoice<'_>> {
    switchable_for(status, platform::supports_borderless_capture())
}

fn switchable_for(status: Option<&Status>, borderless_capture: bool) -> Vec<SwitchChoice<'_>> {
    let Some(status) = status else {
        return Vec::new();
    };
    if !borderless_capture {
        return Vec::new();
    }
    let hybrid = match status.config.capture.target {
        ClipTarget::Desktop => return Vec::new(),
        ClipTarget::Game => {
            if status.games.len() < 2 {
                return Vec::new();
            }
            false
        }
        ClipTarget::Hybrid => {
            if status.games.is_empty() {
                return Vec::new();
            }
            true
        }
    };
    let mut games: Vec<&OpenGame> = status.games.iter().collect();
    games.sort_by_cached_key(|game| (game.title.to_lowercase(), game.process));
    let mut choices: Vec<SwitchChoice<'_>> = games
        .into_iter()
        .map(|game| SwitchChoice {
            target: game.process,
            title: &game.title,
            active: !status.whole_display && status.game == Some(game.process),
        })
        .collect();
    if hybrid {
        choices.push(SwitchChoice {
            target: SWITCH_DESKTOP,
            title: games::DESKTOP,
            active: status.whole_display && !status.app.is_empty(),
        });
    }
    choices
}

pub fn pc_audio(pc: PcAudio) -> &'static str {
    match pc {
        PcAudio::All => "All",
        PcAudio::Game => "Game Only",
        PcAudio::Off => "Off",
    }
}

pub fn pc_audio_short(pc: PcAudio) -> &'static str {
    match pc {
        PcAudio::Game => "Game only",
        other => pc_audio(other),
    }
}

pub fn mic(on: bool) -> &'static str {
    if on { "Mic on" } else { "Mic off" }
}

pub fn day_of(moment: SystemTime) -> Date {
    jiff::Timestamp::try_from(moment)
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
        .to_zoned(TimeZone::system())
        .date()
}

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

pub fn published(when: &str) -> Option<String> {
    let day = day_of(when.parse::<jiff::Timestamp>().ok()?.into());
    Some(day.strftime("%B %-d, %Y").to_string())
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
                config,
                games: Vec::new(),
                saving: Vec::new(),
                waiting: String::new(),
            }
        };
        assert_eq!(clipping(None), ("Nothing to clip", None));
        assert!(logo(None).is_empty() && art(None).is_none());
        let idle = status("", false, ClipTarget::Game);
        assert_eq!(clipping(Some(&idle)), ("Nothing to clip", None));
        let game = status("Battlefield 6", false, ClipTarget::Hybrid);
        assert_eq!(clipping(Some(&game)), ("Clipping", Some("Battlefield 6")));
        assert_eq!(logo(Some(&game)), ["C:\\Games\\bf6.exe"]);
        assert_eq!(
            art(Some(&game)),
            Some(("Battlefield 6", "C:\\Games\\library_hero.jpg"))
        );
        let desktop = status("Desktop", true, ClipTarget::Hybrid);
        assert_eq!(clipping(Some(&desktop)), ("Clipping desktop", None));
        let screen = status("Battlefield 6", true, ClipTarget::Desktop);
        assert_eq!(clipping(Some(&screen)), ("Clipping entire screen", None));
        for nameless in [&idle, &desktop, &screen] {
            assert!(logo(Some(nameless)).is_empty());
            assert!(art(Some(nameless)).is_none());
        }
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
                config,
                games: Vec::new(),
                saving: Vec::new(),
                waiting: String::new(),
            }
        };
        let game = status("Battlefield 6", false, ClipTarget::Game);
        assert_eq!(clipping(Some(&game)), ("Recording", Some("Battlefield 6")));
        assert_eq!(logo(Some(&game)), ["C:\\Games\\bf6.exe"]);
        let desktop = status("Desktop", true, ClipTarget::Hybrid);
        assert_eq!(clipping(Some(&desktop)), ("Recording desktop", None));
        let screen = status("Battlefield 6", true, ClipTarget::Desktop);
        assert_eq!(clipping(Some(&screen)), ("Recording entire screen", None));
        assert!(glows(Some(&desktop)) && glows(Some(&screen)) && !glows(Some(&game)));
        let idle = status("", false, ClipTarget::Game);
        assert_eq!(clipping(Some(&idle)), ("Nothing to clip", None));

        let key = Some(game.config.hotkeys.record);
        assert_eq!(recorded(Some(&game)), Some(("Battlefield 6", key)));
        assert_eq!(recorded(Some(&screen)), Some(("Battlefield 6", key)));
        assert_eq!(logo(Some(&screen)), ["C:\\Games\\bf6.exe"]);
        assert_eq!(recorded(Some(&desktop)), Some(("Desktop", key)));
        let no_game = Status {
            logo: Vec::new(),
            ..desktop.clone()
        };
        assert!(logo(Some(&no_game)).is_empty());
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
        let held = one_key.config.hotkeys.clip.held();
        one_key.config.hotkeys.record = held;
        assert_eq!(
            recorded(Some(&one_key)),
            Some(("Battlefield 6", Some(held)))
        );
        assert_eq!(how_to_stop(Some(held)), "Hold F7 to stop recording");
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
                config,
                games: titles
                    .iter()
                    .zip(1..)
                    .map(|(title, process)| OpenGame {
                        process,
                        title: (*title).to_owned(),
                    })
                    .collect(),
                saving: Vec::new(),
                waiting: String::new(),
            }
        };
        let offered = |status: &Status| -> Vec<(u32, String, bool)> {
            switchable_for(Some(status), true)
                .into_iter()
                .map(|choice| (choice.target, choice.title.to_owned(), choice.active))
                .collect()
        };
        assert!(switchable_for(None, true).is_empty());
        assert!(offered(&status(&[], ClipTarget::Game)).is_empty());
        assert!(offered(&status(&["Mini Metro"], ClipTarget::Game)).is_empty());
        assert!(offered(&status(&[], ClipTarget::Hybrid)).is_empty());
        assert_eq!(
            offered(&status(&["Mini Metro"], ClipTarget::Hybrid)),
            [
                (1, "Mini Metro".to_owned(), true),
                (SWITCH_DESKTOP, "Desktop".to_owned(), false),
            ]
        );
        let mut on_desktop = status(&["Mini Metro"], ClipTarget::Hybrid);
        on_desktop.app = "Desktop".to_owned();
        on_desktop.whole_display = true;
        on_desktop.game = None;
        assert_eq!(
            offered(&on_desktop),
            [
                (1, "Mini Metro".to_owned(), false),
                (SWITCH_DESKTOP, "Desktop".to_owned(), true),
            ]
        );
        let two = ["Mini Metro", "Battlefield 6"];
        assert_eq!(
            offered(&status(&two, ClipTarget::Game)),
            [
                (2, "Battlefield 6".to_owned(), false),
                (1, "Mini Metro".to_owned(), true),
            ]
        );
        assert_eq!(
            offered(&status(&two, ClipTarget::Hybrid)),
            [
                (2, "Battlefield 6".to_owned(), false),
                (1, "Mini Metro".to_owned(), true),
                (SWITCH_DESKTOP, "Desktop".to_owned(), false),
            ]
        );
        assert!(offered(&status(&two, ClipTarget::Desktop)).is_empty());
        assert!(switchable_for(Some(&status(&two, ClipTarget::Hybrid)), false).is_empty());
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
