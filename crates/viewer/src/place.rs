use std::fs;
use std::path::PathBuf;

use echo_core::config::Config;
use gpui::{App, Bounds, DisplayId, Pixels, Size, Window, WindowBounds, point, px, size};
use serde_json::{Value, json};

// default window size
pub const FIRST_SIZE: (f32, f32) = (1280., 820.);
// minimum window size
pub const SMALLEST: (f32, f32) = (760., 480.);

// saved window bounds in logical pixels when unmaximized
#[derive(Clone, Debug, PartialEq)]
struct Place {
    display: Option<String>,
    bounds: Bounds<Pixels>,
    maximized: bool,
}

#[derive(Debug, PartialEq)]
enum Opening {
    // index into display list
    There(usize, Bounds<Pixels>),
    Centred(Option<usize>, Size<Pixels>),
}

fn path() -> PathBuf {
    Config::folder().join("window.json")
}

// preview windows skip reading and writing saved placement
fn kept() -> bool {
    std::env::var_os("ECHO_SHOW").is_none()
}

pub fn opening(cx: &App) -> (Option<DisplayId>, WindowBounds) {
    let first = || {
        let bounds = Bounds::centered(None, size(px(FIRST_SIZE.0), px(FIRST_SIZE.1)), cx);
        (None, WindowBounds::Windowed(bounds))
    };
    if !kept() {
        return first();
    }
    let Some(place) = fs::read_to_string(path()).ok().and_then(|text| read(&text)) else {
        return first();
    };
    let displays = cx.displays();
    let screens: Vec<(String, Bounds<Pixels>)> = displays
        .iter()
        .filter_map(|display| Some((display.uuid().ok()?.to_string(), display.bounds())))
        .collect();
    let id = |index: usize| {
        let uuid = &screens[index].0;
        displays
            .iter()
            .find(|display| display.uuid().is_ok_and(|u| u.to_string() == *uuid))
            .map(|display| display.id())
    };
    let (display, bounds) = match choose(&place, &screens) {
        Opening::There(index, bounds) => (id(index), bounds),
        Opening::Centred(index, size) => {
            let display = index.and_then(id);
            (display, Bounds::centered(display, size, cx))
        }
    };
    let bounds = if place.maximized {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    };
    (display, bounds)
}

pub fn keep(window: &Window, cx: &App) {
    if !kept() {
        return;
    }
    let (bounds, maximized) = match window.window_bounds() {
        WindowBounds::Windowed(bounds) | WindowBounds::Fullscreen(bounds) => (bounds, false),
        WindowBounds::Maximized(bounds) => (bounds, true),
    };
    // find display containing center since gpui tracks initial display only
    let display = cx
        .displays()
        .iter()
        .find(|display| display.bounds().contains(&bounds.center()))
        .and_then(|display| display.uuid().ok())
        .map(|uuid| uuid.to_string());
    let place = Place {
        display,
        bounds,
        maximized,
    };
    if let Err(e) = write(&place) {
        eprintln!("where the window was could not be kept: {e}");
    }
}

pub fn keep_all(cx: &mut App) {
    for window in cx.windows() {
        let _ = window.update(cx, |_, window, cx| keep(window, cx));
    }
}

fn write(place: &Place) -> std::io::Result<()> {
    let file = path();
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    // write temp then rename for atomic update
    let aside = file.with_extension("json.new");
    fs::write(&aside, text(place))?;
    fs::rename(&aside, &file)
}

fn text(place: &Place) -> String {
    let value = json!({
        "display": place.display,
        "x": f32::from(place.bounds.origin.x),
        "y": f32::from(place.bounds.origin.y),
        "width": f32::from(place.bounds.size.width),
        "height": f32::from(place.bounds.size.height),
        "maximized": place.maximized,
    });
    serde_json::to_string_pretty(&value).unwrap_or_default()
}

fn read(text: &str) -> Option<Place> {
    let value: Value = serde_json::from_str(text).ok()?;
    let number = |key: &str| {
        value
            .get(key)?
            .as_f64()
            .map(|n| n as f32)
            .filter(|n| n.is_finite())
    };
    let (width, height) = (number("width")?, number("height")?);
    if width <= 0. || height <= 0. {
        return None;
    }
    Some(Place {
        display: value.get("display")?.as_str().map(str::to_owned),
        bounds: Bounds::new(
            point(px(number("x")?), px(number("y")?)),
            size(px(width), px(height)),
        ),
        maximized: value.get("maximized")?.as_bool()?,
    })
}

// restore exact position if display exists and center stays on it, else center with saved size
fn choose(place: &Place, screens: &[(String, Bounds<Pixels>)]) -> Opening {
    let size = size(
        place.bounds.size.width.max(px(SMALLEST.0)),
        place.bounds.size.height.max(px(SMALLEST.1)),
    );
    let screen = place
        .display
        .as_ref()
        .and_then(|uuid| screens.iter().position(|(id, _)| id == uuid));
    match screen {
        Some(index) if screens[index].1.contains(&place.bounds.center()) => {
            Opening::There(index, Bounds::new(place.bounds.origin, size))
        }
        _ => Opening::Centred(screen, size),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
    }

    fn screens() -> Vec<(String, Bounds<Pixels>)> {
        vec![
            ("main".to_owned(), bounds(0., 0., 2560., 1440.)),
            ("left".to_owned(), bounds(-1920., 0., 1920., 1080.)),
        ]
    }

    fn place(display: &str, bounds: Bounds<Pixels>) -> Place {
        Place {
            display: Some(display.to_owned()),
            bounds,
            maximized: false,
        }
    }

    #[test]
    fn the_file_reads_back_what_was_written() {
        let maximized = Place {
            display: Some("left".to_owned()),
            bounds: bounds(-1700., 120.5, 1500., 900.),
            maximized: true,
        };
        assert_eq!(read(&text(&maximized)), Some(maximized));
        let nowhere = Place {
            display: None,
            ..place("x", bounds(10., 20., 800., 600.))
        };
        assert_eq!(read(&text(&nowhere)), Some(nowhere));
    }

    #[test]
    fn a_file_that_is_not_whole_is_not_read() {
        assert_eq!(read(""), None);
        assert_eq!(read("{\"width\": 800}"), None);
        let flat = text(&place("main", bounds(0., 0., 800., 0.)));
        assert_eq!(read(&flat), None);
    }

    #[test]
    fn the_window_goes_back_where_it_was() {
        let was = bounds(-1800., 100., 1600., 900.);
        assert_eq!(
            choose(&place("left", was), &screens()),
            Opening::There(1, was)
        );
    }

    #[test]
    fn a_display_gone_keeps_the_size_in_the_middle_of_the_main_one() {
        let was = bounds(3000., 100., 1600., 900.);
        assert_eq!(
            choose(&place("right", was), &screens()),
            Opening::Centred(None, size(px(1600.), px(900.)))
        );
    }

    #[test]
    fn a_window_off_its_display_keeps_the_size_in_its_middle() {
        let was = bounds(-200., 100., 1600., 900.);
        assert_eq!(
            choose(&place("left", was), &screens()),
            Opening::Centred(Some(1), size(px(1600.), px(900.)))
        );
    }

    #[test]
    fn the_window_is_never_smaller_than_it_can_be_made() {
        let was = bounds(100., 100., 300., 200.);
        assert_eq!(
            choose(&place("main", was), &screens()),
            Opening::There(0, bounds(100., 100., SMALLEST.0, SMALLEST.1))
        );
    }
}
