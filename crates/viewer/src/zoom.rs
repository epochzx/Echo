//! Zooming in on a clip's picture as it plays: how far in the wheel has taken it, which
//! part of the picture then shows, and how dragging moves that part.
//!
//! Nothing of it is written into the clip. The engine is told to show only that part of
//! each frame (`Video::show_part`), so the picture is drawn by the graphics card as ever.

/// How far in the picture can be zoomed: this many times its size.
const MOST: f32 = 8.;
/// How much one notch of the wheel zooms in or out.
const STEP: f32 = 1.25;

/// How far in the picture is zoomed, and where.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Zoom {
    /// How many times its size the picture is shown: 1 is all of it.
    scale: f32,
    /// The middle of the part shown, across and down, each from 0 to 1 of the picture.
    centre: (f32, f32),
}

impl Default for Zoom {
    /// All of the picture.
    fn default() -> Self {
        Self {
            scale: 1.,
            centre: (0.5, 0.5),
        }
    }
}

impl Zoom {
    /// Whether all of the picture shows: no zoom at all.
    pub fn is_whole(self) -> bool {
        self.scale <= 1.
    }

    /// How many times its size the picture is shown: 1 is all of it.
    pub fn scale(self) -> f32 {
        self.scale
    }

    /// The part of the picture shown: left, top, right and bottom, each from 0 to 1.
    pub fn part(self) -> (f32, f32, f32, f32) {
        let half = 0.5 / self.scale;
        let (x, y) = self.centre;
        (x - half, y - half, x + half, y + half)
    }

    /// Zoomed a notch in, or out, about the middle of what shows: before any drag that is
    /// the middle of the picture, where a game's crosshair is. All of the picture is as
    /// far out as it goes.
    pub fn stepped(self, inward: bool) -> Self {
        self.stepped_about(inward, self.centre)
    }

    /// Zoomed a notch in or out, with the point `at` of the picture (each from 0 to 1)
    /// staying where it is on the screen.
    fn stepped_about(self, inward: bool, at: (f32, f32)) -> Self {
        let scale = if inward {
            (self.scale * STEP).min(MOST)
        } else {
            self.scale / STEP
        };
        // A few steps out land a hair off whole, which would leave it zoomed.
        let scale = if scale < 1.01 { 1. } else { scale };
        let kept = self.scale / scale;
        Self {
            scale,
            centre: (
                at.0 - (at.0 - self.centre.0) * kept,
                at.1 - (at.1 - self.centre.1) * kept,
            ),
        }
        .kept_inside()
    }

    /// `self` moved with the mouse: dragged `by` across and down, as shares of the width
    /// and height the picture has on the screen. The picture follows the mouse, so what
    /// lay to the left comes into view as it is dragged right.
    pub fn panned(self, by: (f32, f32)) -> Self {
        Self {
            centre: (
                self.centre.0 - by.0 / self.scale,
                self.centre.1 - by.1 / self.scale,
            ),
            ..self
        }
        .kept_inside()
    }

    /// With the part shown inside the picture: it stops at the picture's edges.
    fn kept_inside(self) -> Self {
        let half = 0.5 / self.scale;
        Self {
            centre: (
                self.centre.0.clamp(half, 1. - half),
                self.centre.1.clamp(half, 1. - half),
            ),
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)) -> bool {
        [a.0 - b.0, a.1 - b.1, a.2 - b.2, a.3 - b.3]
            .iter()
            .all(|d| d.abs() < 1e-4)
    }

    #[test]
    fn unzoomed_all_of_the_picture_shows() {
        let whole = Zoom::default();
        assert!(whole.is_whole());
        assert_eq!(whole.part(), (0., 0., 1., 1.));
        // Out from whole stays whole, and a drag moves nothing.
        assert_eq!(whole.stepped(false), whole);
        assert_eq!(whole.panned((0.3, -0.2)), whole);
    }

    #[test]
    fn the_wheel_zooms_in_on_the_middle_of_the_picture() {
        let zoomed = Zoom::default().stepped(true);
        assert!(!zoomed.is_whole());
        assert!(near(zoomed.part(), (0.1, 0.1, 0.9, 0.9)));
        // Each notch keeps the middle where it is.
        let twice = zoomed.stepped(true);
        assert!(near(twice.part(), (0.18, 0.18, 0.82, 0.82)));
    }

    #[test]
    fn it_stops_at_eight_times_and_comes_back_out_to_whole() {
        let mut zoom = Zoom::default();
        for _ in 0..40 {
            zoom = zoom.stepped(true);
        }
        assert_eq!(zoom.scale, MOST);
        for _ in 0..40 {
            zoom = zoom.stepped(false);
        }
        assert_eq!(zoom, Zoom::default());
        // In and straight out again is whole, not a hair off it.
        let back = (0..5)
            .fold(Zoom::default(), |zoom, _| zoom.stepped(true))
            .stepped(false)
            .stepped(false)
            .stepped(false)
            .stepped(false)
            .stepped(false);
        assert!(back.is_whole());
    }

    #[test]
    fn a_drag_moves_the_picture_with_the_mouse_and_stops_at_its_edges() {
        let zoomed = Zoom::default().stepped(true).stepped(true).stepped(true);
        let shown = 1. / zoomed.scale;
        // Dragged left a tenth of the screen's picture: a tenth of what shows further right.
        let moved = zoomed.panned((-0.1, 0.));
        assert!((moved.centre.0 - (0.5 + 0.1 * shown)).abs() < 1e-4);
        assert_eq!(moved.centre.1, 0.5);
        // Dragged far right and down: the picture's top left corner, and no further.
        let cornered = zoomed.panned((5., 5.));
        let part = cornered.part();
        assert!(near(part, (0., 0., shown, shown)));
    }

    #[test]
    fn zooming_out_after_a_drag_keeps_the_part_inside_the_picture() {
        let cornered = Zoom::default().stepped(true).stepped(true).panned((5., 5.));
        let out = cornered.stepped(false);
        let (left, top, right, bottom) = out.part();
        assert!(left >= 0. && top >= 0. && right <= 1. && bottom <= 1.);
        assert!(near(out.part(), (0., 0., 0.8, 0.8)));
    }

    #[test]
    fn a_notch_about_a_point_keeps_that_point_where_it_is() {
        let zoom = Zoom::default().stepped(true).panned((0.2, 0.1));
        let at = (0.4, 0.45);
        // Where on the screen `at` lies, as a share of the picture shown.
        let on_screen = |zoom: Zoom| {
            let (left, top, right, bottom) = zoom.part();
            (
                (at.0 - left) / (right - left),
                (at.1 - top) / (bottom - top),
            )
        };
        let before = on_screen(zoom);
        let after = on_screen(zoom.stepped_about(true, at));
        assert!((before.0 - after.0).abs() < 1e-4 && (before.1 - after.1).abs() < 1e-4);
    }
}
