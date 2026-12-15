//! The notes of Echo's releases, as GitHub has them: fetching and reading them, the list
//! that draws them, and the page the settings open, which holds every release's. The box
//! shown once after an update (`whats_new.rs`) draws the one release's with the same list.

use std::time::Instant;

use gpui::{
    Context, Entity, EventEmitter, FocusHandle, FontWeight, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, ScrollHandle, SharedString, Task, Window, div, point,
    prelude::*, px,
};

use crate::update::{VersionKey, parse_version};
use crate::widgets::{
    Autoscroll, ScrollDrag, Scrollbar, autoscroll_ending, button, icon_by_words, redrawn_when_moved,
};
use crate::{format, theme, web};

/// Where GitHub lists Echo's releases. ⚠️ Asked without a token, so it answers only while
/// the repository is public.
const RELEASES: &str = "https://api.github.com/repos/epochzx/Echo/releases?per_page=100";
/// The most taken of its answer: a release is about 8 KB of it.
const MOST: usize = 8 * 1024 * 1024;

/// How wide the page's notes are at the most, as the settings are.
const PAGE_WIDTH: f32 = 820.;
/// Windows' arrow back.
const BACK: &str = "\u{e72b}";

/// A release with notes.
#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub version: VersionKey,
    /// The day it was published, worded.
    day: SharedString,
    lines: Vec<Line>,
}

/// One line of a release's notes.
#[derive(Debug, Clone, PartialEq)]
enum Line {
    Heading(SharedString),
    Point(SharedString),
    Words(SharedString),
}

/// A version as it is shown: `v0.9.2`.
pub fn named((major, minor, patch, _): VersionKey) -> String {
    format!("v{major}.{minor}.{patch}")
}

/// Every release with notes, the newest first. Goes online, and blocks while it does.
pub fn fetch() -> Result<Vec<Release>, String> {
    let answer = web::get(RELEASES, None, MOST)?;
    if answer.status != 200 {
        return Err(format!("GitHub answered {}", answer.status));
    }
    releases(&String::from_utf8_lossy(&answer.body))
        .ok_or_else(|| "GitHub's answer could not be read".to_owned())
}

/// The releases in GitHub's list, the newest version first. One with no notes is left
/// out: they are written by hand after it is published, and may not be there yet.
fn releases(json: &str) -> Option<Vec<Release>> {
    let listed: Vec<serde_json::Value> = serde_json::from_str(json).ok()?;
    let mut releases: Vec<Release> = listed
        .iter()
        .filter(|release| release["draft"] != true && release["prerelease"] != true)
        .filter_map(|release| {
            let lines = lines(release["body"].as_str()?);
            (!lines.is_empty()).then_some(Release {
                version: parse_version(release["tag_name"].as_str()?)?,
                day: release["published_at"]
                    .as_str()
                    .and_then(format::published)
                    .unwrap_or_default()
                    .into(),
                lines,
            })
        })
        .collect();
    releases.sort_by_key(|release| std::cmp::Reverse(release.version));
    Some(releases)
}

/// A release's notes as lines. They are bullets; a heading and a plain line are told apart
/// too, and nothing else of Markdown is.
fn lines(body: &str) -> Vec<Line> {
    body.lines()
        .map(str::trim)
        .filter_map(|line| {
            let point = ["* ", "- ", "+ "]
                .iter()
                .find_map(|mark| line.strip_prefix(mark));
            let heading = line
                .strip_prefix('#')
                .map(|rest| rest.trim_start_matches('#'))
                .filter(|rest| rest.starts_with(' '));
            let (kind, words): (fn(SharedString) -> Line, &str) = match (point, heading) {
                (Some(words), _) => (Line::Point, words),
                (None, Some(words)) => (Line::Heading, words),
                (None, None) => (Line::Words, line),
            };
            let words = plain(words);
            (!words.is_empty()).then(|| kind(words.into()))
        })
        .collect()
}

/// Markdown's words without its marks for bold and code, and a link as its words alone.
fn plain(words: &str) -> String {
    let words = words.replace("**", "").replace('`', "");
    let mut plain = String::with_capacity(words.len());
    let mut rest = words.as_str();
    while let Some(open) = rest.find('[') {
        let link = rest[open..].find("](").and_then(|middle| {
            let end = rest[open + middle..].find(')')?;
            Some((open + middle, open + middle + end))
        });
        let Some((middle, end)) = link else {
            break;
        };
        plain.push_str(&rest[..open]);
        plain.push_str(&rest[open + 1..middle]);
        rest = &rest[end + 1..];
    }
    plain.push_str(rest);
    plain.trim().to_owned()
}

/// Made-up notes, for a window opened to be looked at (`ECHO_SHOW`), which goes online for
/// nothing.
pub fn made_up() -> Vec<Release> {
    (0..14)
        .rev()
        .map(|minor| Release {
            version: (9, minor, 0, true),
            day: "January 1, 2026".into(),
            lines: lines(
                "* Added something a user would notice\n* Fixed something that went wrong, with \
                 enough said about it here that the line has to run on to a second one before \
                 it ends\n* Something now works another way",
            ),
        })
        .collect()
}

/// Releases' notes, one under another, scrolling where they do not fit.
pub struct NotesList {
    releases: Vec<Release>,
    /// In the box: one release, named by the box itself, as tall as its notes up to a
    /// part of the window. Otherwise it fills what it is in, with a card a release.
    boxed: bool,
    scroll: ScrollHandle,
    /// The scrollbar's handle being dragged.
    drag: Option<ScrollDrag>,
    /// The middle button held over the notes, moving them.
    autoscroll: Option<Autoscroll>,
}

impl NotesList {
    pub fn new(releases: Vec<Release>, boxed: bool) -> Self {
        Self {
            releases,
            boxed,
            scroll: ScrollHandle::new(),
            drag: None,
            autoscroll: None,
        }
    }

    /// The bar, as the notes were last laid out. `None` when they all fit.
    fn scrollbar(&self) -> Option<Scrollbar> {
        Scrollbar::new(
            self.scroll.bounds().size.height,
            -self.scroll.offset().y,
            self.scroll.max_offset().y,
        )
    }

    /// Moves the notes with the scrollbar's handle.
    fn drag_scrollbar(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = self.drag else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            // Let go somewhere the window did not see.
            self.drag = None;
            return;
        }
        if let Some(offset) = self
            .scrollbar()
            .and_then(|bar| bar.dragged(drag, event.position.y))
        {
            self.scroll.set_offset(point(px(0.), -offset));
            cx.notify();
        }
    }

    /// Moves the notes while the middle button is held, by the time since the last frame.
    fn autoscroll(&mut self, window: &mut Window) {
        let Some(held) = self.autoscroll.as_mut() else {
            return;
        };
        let offset = -self.scroll.offset().y;
        let Some(to) = held.frame(window, offset, self.scroll.max_offset().y) else {
            self.autoscroll = None;
            return;
        };
        self.scroll.set_offset(point(px(0.), -to));
        window.request_animation_frame();
    }
}

impl Render for NotesList {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.autoscroll(window);
        let held = self.autoscroll.map(|_| {
            autoscroll_ending(cx.listener(|this, _, _, cx| {
                this.autoscroll = None;
                cx.notify();
            }))
        });
        let bar = self.scrollbar();
        let moved = redrawn_when_moved(&self.scroll);
        let boxed = self.boxed;
        let most = window.viewport_size().height * BOX_SHARE;
        div()
            .relative()
            .w_full()
            .when(!boxed, |list| list.h_full())
            .on_mouse_move(cx.listener(|this, event, _, cx| this.drag_scrollbar(event, cx)))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag = None),
            )
            .children(held)
            .child(
                div()
                    .id("release-notes")
                    .w_full()
                    .map(|page| {
                        if boxed {
                            page.max_h(most)
                        } else {
                            page.h_full()
                        }
                    })
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    // The bar follows the wheel.
                    .on_scroll(cx.listener(|_, _, _, cx| cx.notify()))
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            if this.drag.is_none() && this.scrollbar().is_some() {
                                this.autoscroll =
                                    Some(Autoscroll::new(event.position, Instant::now()));
                                cx.notify();
                            }
                        }),
                    )
                    .children(self.releases.iter().map(|release| {
                        if boxed {
                            // Clear of the bar, which lies over the right edge.
                            notes(&release.lines).pr_4()
                        } else {
                            card(release)
                        }
                    }))
                    .when(!boxed, |page| page.child(div().h_6())),
            )
            // After the scrolling box, so it is laid out by the time this looks.
            .child(moved)
            .when_some(bar, |list, bar| {
                let offset = bar.offset;
                list.child(
                    bar.draw(cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        this.drag = Some(ScrollDrag {
                            from: event.position.y,
                            offset,
                        });
                        cx.stop_propagation();
                    })),
                )
            })
    }
}

/// How much of the window's height the notes in the box take at the most.
const BOX_SHARE: f32 = 0.6;

/// A release on the page: its version, its day and its notes.
fn card(release: &Release) -> gpui::Div {
    div()
        .mx_auto()
        .w_full()
        .max_w(px(PAGE_WIDTH))
        .px_6()
        .pt_4()
        .child(
            div()
                .p_4()
                .flex()
                .flex_col()
                .gap_3()
                .rounded_lg()
                .border_1()
                .border_color(theme::border())
                .bg(theme::panel())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(named(release.version)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme::muted())
                                .child(release.day.clone()),
                        ),
                )
                .child(notes(&release.lines)),
        )
}

/// A release's notes, a line under another.
fn notes(lines: &[Line]) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .text_sm()
        .children(lines.iter().map(|line| {
            match line {
                Line::Heading(words) => {
                    div().font_weight(FontWeight::SEMIBOLD).child(words.clone())
                }
                Line::Words(words) => div().child(words.clone()),
                Line::Point(words) => div()
                    .flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_none()
                            .text_color(theme::muted())
                            .child("\u{2022}"),
                    )
                    .child(div().flex_1().min_w_0().child(words.clone())),
            }
        }))
}

/// Back pressed, or Escape: the settings are to show again.
pub struct Back;

/// The page of every release's notes, in the settings' place.
pub struct NotesPage {
    /// The notes, once fetched. They stay while they are fetched again.
    list: Option<Entity<NotesList>>,
    /// Why there are none.
    problem: Option<SharedString>,
    keys: FocusHandle,
    _fetching: Task<()>,
}

impl EventEmitter<Back> for NotesPage {}

impl NotesPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            list: None,
            problem: None,
            keys: cx.focus_handle(),
            _fetching: Task::ready(()),
        }
    }

    /// The page is about to be shown: at its top, with the keyboard, and fetched again, as
    /// there may be a release newer than when it last was.
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.take_keys(window, cx);
        if let Some(list) = &self.list {
            list.update(cx, |list, _| {
                list.scroll.set_offset(point(px(0.), px(0.)));
            });
        }
        self.fetch(cx);
    }

    /// Takes the keyboard, for Escape.
    pub fn take_keys(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.keys, cx);
    }

    fn fetch(&mut self, cx: &mut Context<Self>) {
        self.problem = None;
        cx.notify();
        let looked_at = std::env::var_os("ECHO_SHOW").is_some();
        self._fetching = cx.spawn(async move |this, cx| {
            let fetched = cx
                .background_spawn(async move { if looked_at { Ok(made_up()) } else { fetch() } })
                .await;
            let _ = this.update(cx, |this, cx| {
                match (fetched, &this.list) {
                    (Ok(releases), Some(list)) => list.update(cx, |list, cx| {
                        list.releases = releases;
                        cx.notify();
                    }),
                    (Ok(releases), None) => {
                        this.list = Some(cx.new(|_| NotesList::new(releases, false)));
                    }
                    // The notes fetched before are still right.
                    (Err(_), Some(_)) => {}
                    (Err(e), None) => {
                        this.problem =
                            Some(format!("The release notes could not be loaded: {e}").into());
                    }
                }
                cx.notify();
            });
        });
    }
}

impl Render for NotesPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let middle = || {
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .text_sm()
                .text_color(theme::muted())
        };
        let notes = match (&self.list, &self.problem) {
            (Some(list), _) => list.clone().into_any_element(),
            (None, Some(problem)) => middle()
                .child(problem.clone())
                .child(
                    button("notes-again", "Try again", false)
                        .on_click(cx.listener(|this, _, _, cx| this.fetch(cx))),
                )
                .into_any_element(),
            (None, None) => middle().child("Loading\u{2026}").into_any_element(),
        };
        div()
            .id("notes-page")
            .track_focus(&self.keys)
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.emit(Back);
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .mx_auto()
                    .w_full()
                    .max_w(px(PAGE_WIDTH))
                    .px_6()
                    .pt_4()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("notes-back")
                            .size(px(30.))
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .rounded_md()
                            .text_color(theme::muted())
                            .cursor_pointer()
                            .hover(|style| style.bg(theme::hover()).text_color(theme::text()))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Back)))
                            .child(icon_by_words(BACK).text_size(px(14.))),
                    )
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Release notes"),
                    ),
            )
            .child(div().flex_1().min_h_0().child(notes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(words: &'static str) -> Line {
        Line::Point(words.into())
    }

    /// Notes as they have been written: either bullet, either line ending.
    #[test]
    fn notes_read_as_bullets() {
        assert_eq!(
            lines("- Fixed automatic updates\r\n- Fixed incorrect settings on Windows 10"),
            [
                point("Fixed automatic updates"),
                point("Fixed incorrect settings on Windows 10")
            ]
        );
        assert_eq!(
            lines("* Added favourite clips\n\n* Added 24, 120, and 144 FPS options\r\n"),
            [
                point("Added favourite clips"),
                point("Added 24, 120, and 144 FPS options")
            ]
        );
        assert!(lines("").is_empty());
        assert!(lines(" \r\n\r\n").is_empty());
    }

    #[test]
    fn notes_show_none_of_markdowns_marks() {
        assert_eq!(
            lines("## New\nSome **bold** words\n- See [the page](https://example.com) and `this`"),
            [
                Line::Heading("New".into()),
                Line::Words("Some bold words".into()),
                point("See the page and this")
            ]
        );
        // What only looks like a mark is left as it was written.
        assert_eq!(plain("a [note] on (this"), "a [note] on (this");
        assert_eq!(lines("#1 fix"), [Line::Words("#1 fix".into())]);
    }

    #[test]
    fn releases_are_listed_newest_first_without_the_ones_with_no_notes() {
        let json = r#"[
            {"tag_name": "v0.9.2", "draft": false, "prerelease": false,
             "published_at": "2026-12-14T12:00:00Z", "body": "- Two"},
            {"tag_name": "v0.10.0", "draft": false, "prerelease": false,
             "published_at": "2026-12-15T12:00:00Z", "body": "- Ten"},
            {"tag_name": "v0.11.0", "draft": false, "prerelease": false,
             "published_at": "2026-12-16T12:00:00Z", "body": null},
            {"tag_name": "v0.12.0", "draft": false, "prerelease": false,
             "published_at": "2026-12-16T12:00:00Z", "body": " "},
            {"tag_name": "v0.13.0", "draft": true, "prerelease": false,
             "published_at": null, "body": "- Draft"},
            {"tag_name": "v0.13.0", "draft": false, "prerelease": true,
             "published_at": null, "body": "- Early"},
            {"tag_name": "nightly", "draft": false, "prerelease": false,
             "published_at": null, "body": "- No version"}
        ]"#;
        let releases = releases(json).unwrap();
        let versions: Vec<String> = releases.iter().map(|it| named(it.version)).collect();
        assert_eq!(versions, ["v0.10.0", "v0.9.2"]);
        assert_eq!(releases[0].lines, [point("Ten")]);
        assert!(super::releases("{\"message\": \"Not Found\"}").is_none());
    }

    /// The real list, with no key and nothing of the user's: prints each release.
    #[test]
    #[ignore = "goes online"]
    fn fetches_the_real_notes() {
        let releases = fetch().expect("the releases");
        assert!(!releases.is_empty());
        for release in releases {
            println!("{} ({})", named(release.version), release.day);
            for line in release.lines {
                println!("  {line:?}");
            }
        }
    }
}
