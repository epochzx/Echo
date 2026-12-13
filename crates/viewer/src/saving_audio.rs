//! The box that saves some of a clip's sounds as an audio file of their own: a tick for
//! each sound the clip holds apart, then Windows' own Save As. The sounds ticked are saved
//! together, as one file: the clip's track that holds just those, copied as it is, or the
//! tracks of each alone mixed with ffmpeg (`trim::save_sounds`). It lies over the clips or
//! the player, and the window's root owns it, as it does the box that compresses.

use std::path::{Path, PathBuf};
use std::time::Duration;

use echo_core::library::ClipFile;
use echo_core::mp4::{self, Muted};
use echo_core::tracks::{self, DISCORD, GAME, MIC};
use gpui::{
    Context, EventEmitter, FocusHandle, FontWeight, KeyDownEvent, MouseDownEvent, Rgba,
    SharedString, Task, WeakEntity, Window, div, prelude::*, px,
};

use crate::player::{self, MICROPHONE, Player, SPEAKER, discord_logo};
use crate::widgets::{button, checkbox, icon_by_words};
use crate::{files, format, theme, trim};

/// How wide the box is.
const WIDTH: f32 = 420.;
/// The sounds, in the order the box lists them, by their names.
const SOUNDS: [(u8, &str); 3] = [(GAME, "Game"), (MIC, "Mic"), (DISCORD, "Discord")];

/// What the box tells the window.
pub enum Event {
    /// The box is to go.
    Closed,
}

/// Where the box has got to.
#[derive(Debug, Clone, PartialEq)]
enum Stage {
    Asking,
    /// Windows' Save As is open, or the file is being written.
    Saving,
    Saved(PathBuf),
    Failed(SharedString),
}

pub struct SavingAudio {
    clip: ClipFile,
    /// How many sound tracks the clip has.
    count: usize,
    /// What each holds, for a clip that holds its sounds apart. `None` for a clip of one
    /// track, which is saved as it is.
    held: Option<Vec<u8>>,
    /// The sounds ticked, as `echo_core::tracks` writes them.
    ticked: u8,
    /// The part of the clip to save, as kept between the player's handles; the whole clip
    /// if `None`.
    part: Option<(Duration, Duration)>,
    stage: Stage,
    keys: FocusHandle,
    /// The player the box stands over, whose picture it cuts a hole in.
    under: Option<WeakEntity<Player>>,
    _work: Task<()>,
}

impl EventEmitter<Event> for SavingAudio {}

impl SavingAudio {
    /// `muted` is what is muted in the clip as it was being played, if it was, and opens
    /// those sounds unticked; otherwise as the clip's file says.
    pub fn new(
        clip: ClipFile,
        muted: Option<Muted>,
        part: Option<(Duration, Duration)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let keys = cx.focus_handle();
        window.focus(&keys, cx);
        let count = mp4::streams(&clip.path).map_or(0, |streams| streams.sounds);
        let held = (count > 1)
            .then(|| tracks::held(count, mp4::sounds(&clip.path)))
            .flatten();
        let all = held.as_deref().map_or(0, tracks::sounds);
        let muted = muted.unwrap_or_else(|| mp4::about(&clip.path).muted);
        let ticked = match all & !muted.byte() {
            0 => all,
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

    /// Says which player the box stands over, if one shows.
    pub fn stands_over(&mut self, player: Option<WeakEntity<Player>>) {
        self.under = player;
    }

    /// Takes the keyboard, as the box comes up.
    pub fn take_keys(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.keys, cx);
    }

    /// The clip's tracks that make the sounds ticked together, and nothing else; none with
    /// nothing ticked.
    fn tracks(&self) -> Option<Vec<usize>> {
        saved_tracks(self.held.as_deref(), self.count, self.ticked)
    }

    /// Asks Windows where the file goes, then writes it there.
    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(sounds) = self.tracks() else {
            return;
        };
        if self.stage != Stage::Asking {
            return;
        }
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
                // Save As was closed with nothing picked: the box asks again.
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

    /// Opens Explorer on the folder the file was saved in, with it selected, and closes
    /// the box.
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

    /// The box goes, but not while the file is being written.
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
                asking.child(
                    div().flex().flex_col().gap_1().children(
                        SOUNDS
                            .into_iter()
                            .filter(|(sound, _)| all & sound != 0)
                            .map(|(sound, name)| self.sound_line(sound, name, cx)),
                    ),
                )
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
                    .child(
                        button("cancel", "Cancel", false)
                            .when(!saving, |cancel| {
                                cancel.on_click(cx.listener(|this, _, _, cx| this.close(cx)))
                            })
                            .when(saving, |cancel| cancel.opacity(0.4)),
                    )
                    .child(
                        button("save", if saving { "Saving\u{2026}" } else { "Save" }, true)
                            .when(can_save && !saving, |save| {
                                save.on_click(cx.listener(|this, _, _, cx| this.save(cx)))
                            })
                            .when(!can_save || saving, |save| save.opacity(0.4)),
                    ),
            )
    }

    /// One sound of the clip: a box ticked while it is to be saved, its icon and its
    /// name. A click ticks or unticks it.
    fn sound_line(&self, sound: u8, name: &'static str, cx: &Context<Self>) -> impl IntoElement {
        let on = self.ticked & sound != 0;
        let mark = match sound {
            GAME => sound_glyph(SPEAKER),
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
            .cursor_pointer()
            .hover(|style| style.bg(theme::hover()))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.stage == Stage::Asking {
                    this.ticked ^= sound;
                    cx.notify();
                }
            }))
            .child(checkbox(on))
            .child(mark)
            .child(name)
    }

    /// The lines once it is over: where the file went, or why it did not.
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

/// The clip's tracks that make the sounds `ticked` together and nothing else: of the
/// tracks `held` apart, the one ready mixed or else each sound's own, as the player plays
/// them; or the one track of a clip that has one. None with nothing ticked.
fn saved_tracks(held: Option<&[u8]>, count: usize, ticked: u8) -> Option<Vec<usize>> {
    match held {
        Some(held) if ticked != 0 => tracks::heard(held, tracks::sounds(held) & !ticked),
        Some(_) => None,
        None => (count == 1).then(|| vec![0]),
    }
}

/// The name Save As offers: the clip's own, and the sounds `ticked` of a clip that holds
/// them apart.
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

/// The file picked in Save As, as an audio file: Save As lists every kind of file and adds
/// no ending of its own, so the file always ends in `.m4a`. An ending of another sound or
/// video file is put right; any other is kept and `.m4a` added. Never `.mp4`, which would
/// pass for a clip.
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

/// Whether `into` is the clip itself, which the audio would take the place of.
fn is_the_clip(into: &Path, clip: &Path) -> bool {
    match (into.canonicalize(), clip.canonicalize()) {
        (Ok(into), Ok(clip)) => into == clip,
        _ => into == clip,
    }
}

/// Where Save As opens: the Downloads folder, or the user's own folder without one.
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

/// A line of small, dim words.
fn note(words: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_xs()
        .text_color(theme::muted())
        .child(words.into())
}

/// The box's buttons, at its right.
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
        // Everything under the box is dimmed and out of the mouse's reach.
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
                div()
                    .relative()
                    .w(px(WIDTH))
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::panel())
                    .shadow_lg()
                    // A press anywhere else in the window closes the box.
                    .on_mouse_down_out(
                        cx.listener(|this, _: &MouseDownEvent, _, cx| this.close(cx)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Save audio"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme::muted())
                                    .truncate()
                                    .child(name),
                            ),
                    )
                    .child(lines)
                    // The clip's picture shows around the box, not through it.
                    .child(player::box_hole(self.under.clone())),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tracks_saved_hold_just_the_sounds_ticked() {
        let held = tracks::layout(GAME | MIC | DISCORD);
        let saved = |ticked| {
            saved_tracks(Some(&held), 4, ticked)
                .map(|tracks| tracks.iter().map(|at| held[*at]).collect::<Vec<_>>())
        };
        assert_eq!(saved(DISCORD), Some(vec![DISCORD]));
        assert_eq!(saved(GAME | MIC), Some(vec![GAME, MIC]));
        assert_eq!(
            saved(GAME | MIC | DISCORD),
            Some(vec![GAME | MIC | DISCORD])
        );
        assert_eq!(saved(0), None);
        // A clip of one track is saved as it is; one of none, not at all.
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
            suggested_name("Echo 1", Some(GAME | MIC)),
            "Echo 1 (Game + Mic).m4a"
        );
        assert_eq!(suggested_name("Echo 1", None), "Echo 1.m4a");
    }

    #[test]
    fn the_file_saved_always_ends_in_m4a() {
        let saved = |picked: &str| audio_file(picked.into());
        assert_eq!(saved("C:/a/call"), PathBuf::from("C:/a/call.m4a"));
        assert_eq!(saved("C:/a/call.M4A"), PathBuf::from("C:/a/call.M4A"));
        // Never one that would pass for a clip.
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
