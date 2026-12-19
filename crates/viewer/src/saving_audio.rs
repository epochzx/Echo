use std::path::{Path, PathBuf};
use std::time::Duration;

use echo_core::library::ClipFile;
use echo_core::mp4::{self, Muted};
use echo_core::tracks::{self, DISCORD, GAME, MIC, PC};
use gpui::{
    Context, EventEmitter, FocusHandle, KeyDownEvent, MouseDownEvent, Rgba, SharedString, Task,
    WeakEntity, Window, div, prelude::*, px,
};

use crate::player::{self, MICROPHONE, Player, SPEAKER, controller_icon, discord_logo};
use crate::widgets::{box_frame, box_title, button, button_off, checkbox, icon_by_words};
use crate::{files, format, theme, trim};

const WIDTH: f32 = 420.;
const SOUNDS: [(u8, &str); 4] = [
    (PC, "PC audio"),
    (GAME, "Game only"),
    (MIC, "Mic"),
    (DISCORD, "Discord"),
];

pub enum Event {
    Closed,
}

#[derive(Debug, Clone, PartialEq)]
enum Stage {
    Asking,
    Saving,
    Saved(PathBuf),
    Failed(SharedString),
}

pub struct SavingAudio {
    clip: ClipFile,
    // audio track count
    count: usize,
    // per-track source bitmasks, none for single-track clips
    held: Option<Vec<u8>>,
    // selected source bitmask
    ticked: u8,
    // trim range to export, none for full clip
    part: Option<(Duration, Duration)>,
    stage: Stage,
    keys: FocusHandle,
    // player behind modal for video cutout
    under: Option<WeakEntity<Player>>,
    _work: Task<()>,
}

impl EventEmitter<Event> for SavingAudio {}

impl SavingAudio {
    // muted overrides file metadata for initial unchecked tracks
    pub fn new(
        clip: ClipFile,
        muted: Option<Muted>,
        part: Option<(Duration, Duration)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let keys = cx.focus_handle();
        window.focus(&keys, cx);
        let (count, held) = tracks_of(&clip.path);
        let all = held.as_deref().map_or(0, tracks::sounds);
        let muted = muted.unwrap_or_else(|| mp4::about(&clip.path).muted);
        let ticked = match tracks::wanted(all, muted.byte()) {
            0 => tracks::wanted(all, 0),
            ticked => ticked,
        };
        let stage = match (count, &held) {
            (0, _) => Stage::Failed("This clip has no sound.".into()),
            (2.., None) => {
                Stage::Failed("This clip does not say what its sound tracks hold.".into())
            }
            _ => Stage::Asking,
        };
        Self {
            clip,
            count,
            held,
            ticked,
            part,
            stage,
            keys,
            under: None,
            _work: Task::ready(()),
        }
    }

    pub fn stands_over(&mut self, player: Option<WeakEntity<Player>>) {
        self.under = player;
    }

    pub fn take_keys(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.keys, cx);
    }

    fn tracks(&self) -> Option<Vec<usize>> {
        saved_tracks(self.held.as_deref(), self.count, self.ticked)
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.tracks().is_none() || self.stage != Stage::Asking {
            return;
        }
        let (count, ticked) = (self.count, self.ticked);
        self.stage = Stage::Saving;
        cx.notify();
        let stem = self
            .clip
            .path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let name = suggested_name(&stem, self.held.is_some().then_some(self.ticked));
        let folder = downloads();
        let asked = cx.prompt_for_new_path(&folder, Some(&name));
        let clip = self.clip.path.clone();
        let (start, end) = match self.part {
            Some((start, end)) => (start, Some(end)),
            None => (Duration::ZERO, None),
        };
        self._work = cx.spawn(async move |this, cx| {
            let into = match asked.await {
                Ok(Ok(Some(into))) => audio_file(into),
                // dialog cancelled, return to selection
                Ok(Ok(None)) | Err(_) => {
                    let _ = this.update(cx, |this, cx| {
                        this.stage = Stage::Asking;
                        cx.notify();
                    });
                    return;
                }
                Ok(Err(e)) => {
                    let _ = this.update(cx, |this, cx| {
                        this.stage = Stage::Failed(format!("Save As did not open: {e}").into());
                        cx.notify();
                    });
                    return;
                }
            };
            if is_the_clip(&into, &clip) {
                let _ = this.update(cx, |this, cx| {
                    this.stage = Stage::Failed("The audio cannot take the clip's place.".into());
                    cx.notify();
                });
                return;
            }
            let written = into.clone();
            let saved = cx
                .background_spawn(async move {
                    // re-read layout in case tracks reordered since dialog opened
                    let sounds = saved_tracks(tracks_of(&clip).1.as_deref(), count, ticked)
                        .ok_or("the clip no longer says what its sound tracks hold")?;
                    trim::save_sounds(&clip, &written, &sounds, start, end)
                        .map_err(|e| e.to_string())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.stage = match saved {
                    Ok(_) => Stage::Saved(into),
                    Err(e) => Stage::Failed(format!("The audio was not saved: {e}").into()),
                };
                cx.notify();
            });
        });
    }

    fn show_in_folder(&mut self, saved: &Path, cx: &mut Context<Self>) {
        let saved = saved.to_owned();
        cx.background_spawn(async move {
            if let Err(e) = files::show_in_folder(&saved) {
                eprintln!("the folder of {} could not be opened: {e}", saved.display());
            }
        })
        .detach();
        self.close(cx);
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        if self.stage != Stage::Saving {
            cx.emit(Event::Closed);
        }
    }

    fn asking(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let all = self.held.as_deref().map_or(0, tracks::sounds);
        let can_save = self.tracks().is_some();
        let saving = self.stage == Stage::Saving;
        div()
            .flex()
            .flex_col()
            .gap_4()
            .when(self.held.is_some(), |asking| {
                let has_pc = all & PC != 0;
                let has_game = all & GAME != 0;
                let has_voices = all & (MIC | DISCORD) != 0;
                let mut rows: Vec<gpui::AnyElement> = Vec::new();
                if has_pc {
                    rows.push(self.sound_line(PC, "PC audio", true, cx).into_any_element());
                    rows.push(
                        self.sound_line(GAME, "Game only", has_game, cx)
                            .into_any_element(),
                    );
                    if has_voices {
                        rows.push(
                            div()
                                .h(px(1.))
                                .mx_2()
                                .my_1()
                                .bg(theme::border())
                                .into_any_element(),
                        );
                    }
                } else if has_game {
                    rows.push(
                        self.sound_line(GAME, "Game only", true, cx)
                            .into_any_element(),
                    );
                }
                for (sound, name) in [(MIC, "Mic"), (DISCORD, "Discord")] {
                    if all & sound != 0 {
                        rows.push(self.sound_line(sound, name, true, cx).into_any_element());
                    }
                }
                asking.child(div().flex().flex_col().gap_1().children(rows))
            })
            .child(note(match (self.held.is_some(), self.part) {
                (true, Some((start, end))) => format!(
                    "Multiple tracks are saved as one file. From {} to {} of the clip, as \
                     kept between the handles.",
                    format::moment(start.as_secs_f64()),
                    format::moment(end.as_secs_f64())
                ),
                (true, None) => "Multiple tracks are saved as one file.".into(),
                (false, Some((start, end))) => format!(
                    "The clip's sound is saved as an audio file, from {} to {}, as kept \
                     between the handles.",
                    format::moment(start.as_secs_f64()),
                    format::moment(end.as_secs_f64())
                ),
                (false, None) => "The clip's sound is saved as an audio file.".into(),
            }))
            .child(
                buttons()
                    .child(if saving {
                        button_off("cancel", "Cancel", false)
                    } else {
                        button("cancel", "Cancel", false)
                            .on_click(cx.listener(|this, _, _, cx| this.close(cx)))
                    })
                    .child(if saving {
                        button_off("save", "Saving\u{2026}", true)
                    } else if can_save {
                        button("save", "Save", true)
                            .on_click(cx.listener(|this, _, _, cx| this.save(cx)))
                    } else {
                        button_off("save", "Save", true)
                    }),
            )
    }

    fn sound_line(
        &self,
        sound: u8,
        name: &'static str,
        available: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let on = available && self.ticked & sound != 0;
        let mark = match sound {
            PC => sound_glyph(SPEAKER),
            GAME => controller_icon(15., theme::muted()).into_any_element(),
            MIC => sound_glyph(MICROPHONE),
            _ => discord_logo(14., theme::muted()).into_any_element(),
        };
        div()
            .id(name)
            .h(px(32.))
            .px_2()
            .flex()
            .items_center()
            .gap_3()
            .rounded_sm()
            .text_sm()
            .when(!available, |row| row.opacity(0.4).cursor_default())
            .when(available, |row| {
                row.cursor_pointer()
                    .hover(|style| style.bg(theme::hover()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.stage == Stage::Asking {
                            this.ticked = toggle_sound(this.ticked, sound);
                            cx.notify();
                        }
                    }))
            })
            .child(checkbox(on))
            .child(mark)
            .child(name)
    }

    fn over(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (said, colour, saved) = match &self.stage {
            Stage::Saved(into) => (
                SharedString::from(format!("Saved to {}", into.display())),
                theme::text(),
                Some(into.clone()),
            ),
            Stage::Failed(why) => (why.clone(), theme::problem(), None),
            _ => (SharedString::default(), theme::text(), None),
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(div().text_sm().text_color(colour).child(said))
            .child(
                buttons()
                    .when_some(saved, |row, saved| {
                        row.child(button("show", "Show in folder", false).on_click(
                            cx.listener(move |this, _, _, cx| this.show_in_folder(&saved, cx)),
                        ))
                    })
                    .child(
                        button("close", "Close", true)
                            .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    ),
            )
    }
}

// pc audio and game-only are mutually exclusive
fn toggle_sound(ticked: u8, sound: u8) -> u8 {
    if ticked & sound != 0 {
        ticked & !sound
    } else if sound == PC {
        (ticked & !GAME) | PC
    } else if sound == GAME {
        (ticked & !PC) | GAME
    } else {
        ticked | sound
    }
}

fn tracks_of(clip: &Path) -> (usize, Option<Vec<u8>>) {
    let count = mp4::streams(clip).map_or(0, |streams| streams.sounds);
    let held = (count > 1)
        .then(|| tracks::held(count, mp4::sounds(clip)))
        .flatten();
    (count, held)
}

// returns single mixed track if available, else individual tracks
fn saved_tracks(held: Option<&[u8]>, count: usize, ticked: u8) -> Option<Vec<usize>> {
    match held {
        Some(held) if ticked != 0 => tracks::tracks_for(held, ticked),
        Some(_) => None,
        None => (count == 1).then(|| vec![0]),
    }
}

fn suggested_name(stem: &str, ticked: Option<u8>) -> String {
    let named: Vec<&str> = SOUNDS
        .into_iter()
        .filter(|(sound, _)| ticked.is_some_and(|ticked| ticked & sound != 0))
        .map(|(_, name)| name)
        .collect();
    if named.is_empty() {
        format!("{stem}.m4a")
    } else {
        format!("{stem} ({}).m4a", named.join(" + "))
    }
}

// force .m4a extension, replacing media extensions, never .mp4
fn audio_file(picked: PathBuf) -> PathBuf {
    let ending = picked
        .extension()
        .map(|ending| ending.to_string_lossy().to_ascii_lowercase());
    match ending.as_deref() {
        Some("m4a") => picked,
        None | Some("mp4" | "m4v" | "mp3" | "wav" | "aac" | "ogg" | "flac") => {
            picked.with_extension("m4a")
        }
        Some(_) => PathBuf::from(format!("{}.m4a", picked.display())),
    }
}

fn is_the_clip(into: &Path, clip: &Path) -> bool {
    match (into.canonicalize(), clip.canonicalize()) {
        (Ok(into), Ok(clip)) => into == clip,
        _ => into == clip,
    }
}

fn downloads() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
    match home {
        Some(home) if home.join("Downloads").is_dir() => home.join("Downloads"),
        Some(home) => home,
        None => Path::new("").to_owned(),
    }
}

fn sound_glyph(glyph: &'static str) -> gpui::AnyElement {
    icon_by_words(glyph)
        .text_size(px(14.))
        .text_color(theme::muted())
        .into_any_element()
}

fn note(words: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_xs()
        .text_color(theme::muted())
        .child(words.into())
}

fn buttons() -> gpui::Div {
    div().flex().justify_end().gap_2()
}

impl Render for SavingAudio {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let name: SharedString = self
            .clip
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
            .into();
        let lines = match self.stage {
            Stage::Asking | Stage::Saving => self.asking(cx).into_any_element(),
            Stage::Saved(_) | Stage::Failed(_) => self.over(cx).into_any_element(),
        };
        div()
            .id("saving-audio")
            .occlude()
            .track_focus(&self.keys)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                match (event.keystroke.key.as_str(), &this.stage) {
                    ("enter", Stage::Asking) => this.save(cx),
                    ("escape", _) | ("enter", Stage::Saved(_) | Stage::Failed(_)) => {
                        this.close(cx);
                    }
                    _ => {}
                }
            }))
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(Rgba {
                a: 0.6,
                ..theme::background()
            })
            .child(
                box_frame(WIDTH)
                    .relative()
                    .on_mouse_down_out(
                        cx.listener(|this, _: &MouseDownEvent, _, cx| this.close(cx)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(box_title("Save audio"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme::muted())
                                    .truncate()
                                    .child(name),
                            ),
                    )
                    .child(lines)
                    // cut hole in video hwnd so modal stays visible
                    .child(player::box_hole(self.under.clone())),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tracks_saved_hold_just_the_sounds_ticked() {
        let held = tracks::layout(PC | MIC | DISCORD);
        let saved = |ticked| {
            saved_tracks(Some(&held), 4, ticked)
                .map(|tracks| tracks.iter().map(|at| held[*at]).collect::<Vec<_>>())
        };
        assert_eq!(saved(DISCORD), Some(vec![DISCORD]));
        assert_eq!(saved(PC | MIC), Some(vec![PC, MIC]));
        assert_eq!(saved(PC | MIC | DISCORD), Some(vec![PC | MIC | DISCORD]));
        assert_eq!(saved(0), None);
        let five = tracks::layout(PC | GAME | MIC | DISCORD);
        let saved_five = |ticked| {
            saved_tracks(Some(&five), 5, ticked)
                .map(|tracks| tracks.iter().map(|at| five[*at]).collect::<Vec<_>>())
        };
        assert_eq!(saved_five(GAME), Some(vec![GAME]));
        assert_eq!(saved_five(GAME | MIC), Some(vec![GAME, MIC]));
        assert_eq!(
            saved_five(PC | MIC | DISCORD),
            Some(vec![PC | MIC | DISCORD])
        );
        assert_eq!(toggle_sound(PC | MIC, GAME), GAME | MIC);
        assert_eq!(toggle_sound(GAME | MIC, GAME), MIC);
        assert_eq!(toggle_sound(GAME | MIC, PC), PC | MIC);
        assert_eq!(toggle_sound(MIC, GAME), GAME | MIC);
        assert_eq!(saved_tracks(None, 1, 0), Some(vec![0]));
        assert_eq!(saved_tracks(None, 0, 0), None);
    }

    #[test]
    fn save_as_offers_the_clips_name_and_the_sounds() {
        assert_eq!(
            suggested_name("Echo 1", Some(DISCORD)),
            "Echo 1 (Discord).m4a"
        );
        assert_eq!(
            suggested_name("Echo 1", Some(PC | MIC)),
            "Echo 1 (PC audio + Mic).m4a"
        );
        assert_eq!(
            suggested_name("Echo 1", Some(GAME | MIC)),
            "Echo 1 (Game only + Mic).m4a"
        );
        assert_eq!(suggested_name("Echo 1", None), "Echo 1.m4a");
    }

    #[test]
    fn the_file_saved_always_ends_in_m4a() {
        let saved = |picked: &str| audio_file(picked.into());
        assert_eq!(saved("C:/a/call"), PathBuf::from("C:/a/call.m4a"));
        assert_eq!(saved("C:/a/call.M4A"), PathBuf::from("C:/a/call.M4A"));
        assert_eq!(saved("C:/a/call.mp4"), PathBuf::from("C:/a/call.m4a"));
        assert_eq!(saved("C:/a/call.mp3"), PathBuf::from("C:/a/call.m4a"));
        assert_eq!(saved("C:/a/call.v2"), PathBuf::from("C:/a/call.v2.m4a"));
    }

    #[test]
    fn the_audio_never_takes_the_clips_place() {
        let clip = std::env::temp_dir().join("echo-saving-audio-clip.mp4");
        std::fs::write(&clip, b"").unwrap();
        assert!(is_the_clip(&clip, &clip));
        let spelled_otherwise = PathBuf::from(clip.to_string_lossy().to_uppercase());
        assert!(is_the_clip(&spelled_otherwise, &clip));
        assert!(!is_the_clip(&clip.with_extension("m4a"), &clip));
        let _ = std::fs::remove_file(&clip);
    }
}
