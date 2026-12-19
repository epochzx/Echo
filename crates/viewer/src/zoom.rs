// max zoom multiplier
const MOST: f32 = 8.;
// zoom factor per wheel notch
const STEP: f32 = 1.25;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Zoom {
    // 1.0 = full frame
    scale: f32,
    // normalized 0..1 centre of visible region
    centre: (f32, f32),
}

impl Default for Zoom {
    fn default() -> Self {
        Self {
            scale: 1.,
            centre: (0.5, 0.5),
        }
    }
}

impl Zoom {
    pub fn is_whole(self) -> bool {
        self.scale <= 1.
    }

    pub fn scale(self) -> f32 {
        self.scale
    }

    // visible rect as normalized (left, top, right, bottom)
    pub fn part(self) -> (f32, f32, f32, f32) {
        let half = 0.5 / self.scale;
        let (x, y) = self.centre;
        (x - half, y - half, x + half, y + half)
    }

    // zoom step around current centre
    pub fn stepped(self, inward: bool) -> Self {
        self.stepped_about(inward, self.centre)
    }

    // zoom step keeping normalized point fixed on screen
    fn stepped_about(self, inward: bool, at: (f32, f32)) -> Self {
        let scale = if inward {
            (self.scale * STEP).min(MOST)
        } else {
            self.scale / STEP
        };
        // snap near-1.0 float drift back to unzoomed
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

    // drag delta as fraction of shown frame size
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
        assert_eq!(whole.stepped(false), whole);
        assert_eq!(whole.panned((0.3, -0.2)), whole);
    }

    #[test]
    fn the_wheel_zooms_in_on_the_middle_of_the_picture() {
        let zoomed = Zoom::default().stepped(true);
        assert!(!zoomed.is_whole());
        assert!(near(zoomed.part(), (0.1, 0.1, 0.9, 0.9)));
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
        let moved = zoomed.panned((-0.1, 0.));
        assert!((moved.centre.0 - (0.5 + 0.1 * shown)).abs() < 1e-4);
        assert_eq!(moved.centre.1, 0.5);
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
