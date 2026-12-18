//! The notes of Echo's releases, as GitHub has them: fetching and reading them, and the box
//! over the window that shows them. Opened from the settings it holds every release's; once
//! after an update, that release's and those of the ones it passed over.

use std::time::Instant;

use gpui::{
    Context, Entity, EventEmitter, FocusHandle, FontWeight, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, Rgba, ScrollHandle, SharedString, Task, Window, div, point,
    prelude::*, px,
};

use crate::update::{VersionKey, parse_version};
use crate::whats_new::News;
use crate::widgets::{
    Autoscroll, ScrollDrag, Scrollbar, autoscroll_ending, box_frame, box_title, button, icon,
    redrawn_when_moved,
};
use crate::{format, theme, web};

/// Where GitHub lists Echo's releases. ⚠️ Asked without a token, so it answers only while
/// the repository is public.
const RELEASES: &str = "https://api.github.com/repos/epochzx/Echo/releases?per_page=100";
/// The most taken of its answer: a release is about 8 KB of it.
const MOST: usize = 8 * 1024 * 1024;

/// How wide the box is.
const WIDTH: f32 = 460.;
/// How much of the window's height the notes in it take: every release's always, one
/// release's at the most.
const SHARE: f32 = 0.6;
/// Windows' cross.
const CLOSE: &str = "\u{e8bb}";
/// The heading of the box that holds every release's notes.
const EVERY: &str = "Release notes";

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

#[cfg(test)]
impl Release {
    /// A release of `version` with one line of notes.
    pub fn for_test(version: VersionKey) -> Self {
        Self {
            version,
            day: "January 1, 2026".into(),
            lines: lines("* Something"),
        }
    }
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
/// out: a release can be published before its notes are there.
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
struct NotesList {
    releases: Vec<Release>,
    /// Every release, filling what it is in. Otherwise What's new's, as tall as their
    /// notes up to [`SHARE`]. Each is under its version but for What's new's one alone,
    /// which the box's heading names.
    every: bool,
    scroll: ScrollHandle,
    /// The scrollbar's handle being dragged.
    drag: Option<ScrollDrag>,
    /// The middle button held over the notes, moving them.
    autoscroll: Option<Autoscroll>,
}

impl NotesList {
    fn new(releases: Vec<Release>, every: bool) -> Self {
        Self {
            releases,
            every,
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
        let every = self.every;
        let versioned = every || self.releases.len() > 1;
        let most = window.viewport_size().height * SHARE;
        div()
            .relative()
            .w_full()
            .when(every, |list| list.h_full())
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
                        if every {
                            page.h_full()
                        } else {
                            page.max_h(most)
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
                    .children(self.releases.iter().enumerate().map(|(place, release)| {
                        let notes = if versioned {
                            under_its_version(release, place == 0)
                        } else {
                            notes(&release.lines)
                        };
                        // Clear of the bar, which lies over the right edge.
                        div().pr_5().child(notes)
                    })),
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

/// A release among the others: its version, its day and its notes, under a line that sets
/// it off from the one before it.
fn under_its_version(release: &Release, first: bool) -> gpui::Div {
    div()
        .pb_4()
        .flex()
        .flex_col()
        .gap_3()
        .when(!first, |release| {
            release.pt_4().border_t_1().border_color(theme::border())
        })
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
        .child(notes(&release.lines))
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

/// The box is to go.
pub struct Closed;

/// What the box holds.
enum Holds {
    Loading,
    Failed(SharedString),
    Every(Entity<NotesList>),
    One(Entity<NotesList>),
}

/// The box over the window that shows notes.
pub struct NotesBox {
    heading: SharedString,
    holds: Holds,
    keys: FocusHandle,
    _fetching: Task<()>,
}

impl EventEmitter<Closed> for NotesBox {}

impl NotesBox {
    /// Every release's notes, fetched as the box opens.
    pub fn every(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut every = Self::holding(EVERY.into(), Holds::Loading, window, cx);
        every.fetch(cx);
        every
    }

    /// What's new: the notes of the release Echo was updated to, and of those it passed
    /// over, each under its version where there are several.
    pub fn whats_new(news: News, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let heading = match news.releases.as_slice() {
            [release] => format!("What's new in {}", named(release.version)),
            _ => format!("What's new since {}", named(news.since)),
        };
        let list = cx.new(|_| NotesList::new(news.releases, false));
        Self::holding(heading.into(), Holds::One(list), window, cx)
    }

    fn holding(
        heading: SharedString,
        holds: Holds,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let keys = cx.focus_handle();
        window.focus(&keys, cx);
        Self {
            heading,
            holds,
            keys,
            _fetching: Task::ready(()),
        }
    }

    /// Turns the box into the one of every release's notes, where it is.
    fn show_every(&mut self, cx: &mut Context<Self>) {
        self.heading = EVERY.into();
        self.fetch(cx);
    }

    fn fetch(&mut self, cx: &mut Context<Self>) {
        self.holds = Holds::Loading;
        cx.notify();
        let looked_at = std::env::var_os("ECHO_SHOW").is_some();
        self._fetching = cx.spawn(async move |this, cx| {
            let fetched = cx
                .background_spawn(async move { if looked_at { Ok(made_up()) } else { fetch() } })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.holds = match fetched {
                    Ok(releases) => Holds::Every(cx.new(|_| NotesList::new(releases, true))),
                    Err(e) => {
                        Holds::Failed(format!("The release notes could not be loaded: {e}").into())
                    }
                };
                cx.notify();
            });
        });
    }
}

impl Render for NotesBox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // As tall before the notes come as with them, so the box does not jump.
        let tall = div().h(window.viewport_size().height * SHARE);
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
        let held = match &self.holds {
            Holds::One(list) => list.clone().into_any_element(),
            Holds::Every(list) => tall.child(list.clone()).into_any_element(),
            Holds::Loading => tall
                .child(middle().child("Loading\u{2026}"))
                .into_any_element(),
            Holds::Failed(why) => tall
                .child(
                    middle()
                        .child(div().text_center().child(why.clone()))
                        .child(
                            button("notes-again", "Try again", false)
                                .on_click(cx.listener(|this, _, _, cx| this.fetch(cx))),
                        ),
                )
                .into_any_element(),
        };
        // Under one release's notes, a link that turns the box into every release's.
        let foot = matches!(self.holds, Holds::One(_)).then(|| {
            div().flex().child(
                div()
                    .id("notes-every")
                    .text_xs()
                    .text_color(theme::faint())
                    .cursor_pointer()
                    .hover(|style| style.text_color(theme::text()))
                    .on_click(cx.listener(|this, _, _, cx| this.show_every(cx)))
                    .child("Full release notes"),
            )
        });
        // Everything under the box is dimmed and out of the mouse's reach.
        div()
            .id("notes-box")
            .occlude()
            .track_focus(&self.keys)
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.emit(Closed);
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
                    // A press anywhere else in the window closes the box.
                    .on_mouse_down_out(cx.listener(|_, _: &MouseDownEvent, _, cx| cx.emit(Closed)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(box_title(self.heading.clone()))
                            .child(
                                div()
                                    .id("notes-close")
                                    .flex_none()
                                    .size(px(28.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .text_color(theme::muted())
                                    .cursor_pointer()
                                    .hover(|style| {
                                        style.bg(theme::hover()).text_color(theme::text())
                                    })
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(Closed)))
                                    .child(icon(CLOSE).text_size(px(11.))),
                            ),
                    )
                    .child(held)
                    .children(foot),
            )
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
