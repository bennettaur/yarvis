//! What the agent sees of a diagram after each change: where every element
//! ended up and what looks wrong, so it can fix its own layout rather than
//! draw blind.
//!
//! Text sizes are estimates (`text_metrics.rs`), and Excalidraw grows a shape
//! to fit a label that doesn't.

use std::collections::{HashMap, HashSet};

use super::diagram::{Box, Diagram, Element, drawn_box, js_round};
use super::text_metrics::{DEFAULT_FONT_SIZE, text_box};

/// Past this many, the rest are counted rather than listed.
const MAX_PROBLEMS: usize = 25;

#[derive(Debug, Clone, PartialEq)]
pub struct DiagramScene {
    /// The box around everything drawn.
    pub bounds: String,
    /// One line per element, in drawing order: later ones are drawn on top.
    pub elements: Vec<String>,
    /// What looks wrong: overlaps, labels that don't fit, arrows through
    /// shapes. Names ids only.
    pub problems: Vec<String>,
}

struct Placed<'a> {
    element: &'a Element,
    at: Box,
}

fn linear_box(element: &Element) -> Option<Box> {
    let (x, y, points) = (element.num("x")?, element.num("y")?, element.points()?);
    let xs = points.iter().map(|p| x + p.0);
    let ys = points.iter().map(|p| y + p.1);
    let (left, right) = min_max(xs);
    let (top, bottom) = min_max(ys);
    Some(Box {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    })
}

fn min_max(values: impl Iterator<Item = f64>) -> (f64, f64) {
    values.fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
        (lo.min(v), hi.max(v))
    })
}

/// Each element's box, in the order a JavaScript `Map` of them iterates:
/// everything but frames in drawing order, then the frames, sized to their
/// children when they have no size of their own.
fn place(diagram: &Diagram) -> (Vec<Placed<'_>>, HashMap<&str, usize>) {
    let mut placed: Vec<Placed<'_>> = Vec::new();
    let mut index: HashMap<&str, usize> = HashMap::new();
    for element in &diagram.elements {
        let at = match element.kind() {
            "rectangle" | "ellipse" | "diamond" => Some(drawn_box(element)),
            "text" => {
                let font_size = element.num("fontSize").unwrap_or(DEFAULT_FONT_SIZE);
                let (width, height) = text_box(element.str("text").unwrap_or_default(), font_size);
                Some(Box {
                    x: element.num("x").unwrap_or_default(),
                    y: element.num("y").unwrap_or_default(),
                    width,
                    height,
                })
            }
            "arrow" | "line" => linear_box(element),
            _ => None,
        };
        if let Some(at) = at {
            index.insert(element.id(), placed.len());
            placed.push(Placed { element, at });
        }
    }
    let mut frames = Vec::new();
    for element in &diagram.elements {
        if element.kind() != "frame" {
            continue;
        }
        // Excalidraw also puts the arrows bound to a frame's children in the frame.
        let mut held: Vec<&str> = element.children();
        let mut held_set: HashSet<&str> = held.iter().copied().collect();
        for e in &diagram.elements {
            if e.kind() != "arrow" {
                continue;
            }
            let bound = [e.bound("start"), e.bound("end")];
            if bound.into_iter().flatten().any(|b| held_set.contains(b)) && held_set.insert(e.id())
            {
                held.push(e.id());
            }
        }
        let boxes: Vec<Box> = held
            .iter()
            .filter_map(|c| index.get(c).map(|&i| placed[i].at))
            .collect();
        let width = element.num("width").unwrap_or_default();
        let height = element.num("height").unwrap_or_default();
        if boxes.is_empty() && !(width != 0.0 && height != 0.0) {
            continue;
        }
        // Each of x, y, width and height is fitted to the children, padded by
        // 10px, unless the frame sets it; like Excalidraw, a 0 counts as unset.
        let (fit_x, fit_y, right, bottom) = if boxes.is_empty() {
            (0.0, 0.0, 0.0, 0.0)
        } else {
            (
                min_max(boxes.iter().map(|b| b.x)).0 - 10.0,
                min_max(boxes.iter().map(|b| b.y)).0 - 10.0,
                min_max(boxes.iter().map(|b| b.x + b.width)).1 + 10.0,
                min_max(boxes.iter().map(|b| b.y + b.height)).1 + 10.0,
            )
        };
        let or = |v: f64, fallback: f64| if v != 0.0 { v } else { fallback };
        frames.push((
            element,
            Box {
                x: or(element.num("x").unwrap_or_default(), fit_x),
                y: or(element.num("y").unwrap_or_default(), fit_y),
                width: or(width, right - fit_x),
                height: or(height, bottom - fit_y),
            },
        ));
    }
    for (element, at) in frames {
        index.insert(element.id(), placed.len());
        placed.push(Placed { element, at });
    }
    (placed, index)
}

/// A rounded coordinate as JavaScript prints `Math.round(v)`.
fn n(v: f64) -> String {
    format!("{}", js_round(v) as i64)
}

fn quote(s: &str) -> String {
    let shown = if s.chars().count() > 60 {
        format!("{}...", s.chars().take(57).collect::<String>())
    } else {
        s.to_string()
    };
    serde_json::to_string(&shown).unwrap_or_default()
}

fn describe(element: &Element, at: Option<&Box>) -> String {
    let where_ = at
        .map(|b| {
            format!(
                " at ({}, {}) {}x{}",
                n(b.x),
                n(b.y),
                n(b.width),
                n(b.height)
            )
        })
        .unwrap_or_default();
    let id = element.id();
    let label = || {
        element
            .label_text()
            .filter(|t| !t.is_empty())
            .map(|t| format!(" label {}", quote(t)))
            .unwrap_or_default()
    };
    match element.kind() {
        "text" => format!(
            "{id}: text{where_} {}",
            quote(element.str("text").unwrap_or_default())
        ),
        kind @ ("arrow" | "line") => {
            let (ends, label) = if kind == "arrow" {
                let ends = match (element.bound("start"), element.bound("end")) {
                    (Some(s), Some(e)) => format!(" {s} -> {e}"),
                    (Some(s), None) => format!(" from {s}"),
                    (None, Some(e)) => format!(" to {e}"),
                    (None, None) => String::new(),
                };
                (ends, label())
            } else {
                (String::new(), String::new())
            };
            format!("{id}: {kind}{ends}{where_}{label}")
        }
        "frame" => {
            let name = element
                .str("name")
                .filter(|n| !n.is_empty())
                .map(|n| format!(" {}", quote(n)))
                .unwrap_or_default();
            let children = element.children().join(", ");
            let holding = if children.is_empty() {
                "nothing".to_string()
            } else {
                children
            };
            format!("{id}: frame{name}{where_} holding {holding}")
        }
        kind => {
            let stored = element.num("height").unwrap_or_default();
            let grown = match at {
                Some(b) if b.height > stored => {
                    format!(" (grown from {} to fit its label)", n(stored))
                }
                _ => String::new(),
            };
            format!("{id}: {kind}{where_}{}{grown}", label())
        }
    }
}

fn intersects(a: &Box, b: &Box) -> bool {
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
}

fn contains(outer: &Box, inner: &Box) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && inner.x + inner.width <= outer.x + outer.width
        && inner.y + inner.height <= outer.y + outer.height
}

/// Whether the segment from `p` to `q` passes through the box (Liang-Barsky clipping).
fn segment_hits(p: (f64, f64), q: (f64, f64), b: &Box) -> bool {
    let dx = q.0 - p.0;
    let dy = q.1 - p.1;
    let mut t0: f64 = 0.0;
    let mut t1: f64 = 1.0;
    let checks = [
        (-dx, p.0 - b.x),
        (dx, b.x + b.width - p.0),
        (-dy, p.1 - b.y),
        (dy, b.y + b.height - p.1),
    ];
    for (pk, qk) in checks {
        if pk == 0.0 {
            if qk < 0.0 {
                return false;
            }
            continue;
        }
        let t = qk / pk;
        if pk < 0.0 {
            t0 = t0.max(t);
        } else {
            t1 = t1.min(t);
        }
        if t0 > t1 {
            return false;
        }
    }
    true
}

/// Shrinks a box on every side, so an arrow ending on an outline doesn't
/// count as crossing it.
fn inset(b: &Box, by: f64) -> Box {
    Box {
        x: b.x + by,
        y: b.y + by,
        width: (b.width - by * 2.0).max(0.0),
        height: (b.height - by * 2.0).max(0.0),
    }
}

fn find_problems(diagram: &Diagram, placed: &[Placed<'_>]) -> Vec<String> {
    let mut problems = Vec::new();
    let mut found = 0usize;
    // Counts past the cap without building the strings, since 600 stacked
    // boxes make 180k pairs.
    let mut report = |problem: &dyn Fn() -> String| {
        found += 1;
        if found <= MAX_PROBLEMS {
            problems.push(problem());
        }
    };
    let solid: Vec<&Placed<'_>> = placed
        .iter()
        .filter(|p| !matches!(p.element.kind(), "frame" | "arrow" | "line"))
        .collect();

    for p in &solid {
        if p.element.kind() != "text" && p.at.height > p.element.num("height").unwrap_or_default() {
            report(&|| {
                format!(
                    "{}'s label doesn't fit, so it grows to about {} tall: widen it or shorten the label",
                    p.element.id(),
                    n(p.at.height)
                )
            });
        }
    }
    for (i, a) in solid.iter().enumerate() {
        for b in &solid[i + 1..] {
            if intersects(&a.at, &b.at) && !contains(&a.at, &b.at) && !contains(&b.at, &a.at) {
                report(&|| format!("{} and {} overlap", a.element.id(), b.element.id()));
            }
        }
    }
    for element in &diagram.elements {
        let kind = element.kind();
        if kind != "arrow" && kind != "line" {
            continue;
        }
        let (Some(x), Some(y), Some(points)) =
            (element.num("x"), element.num("y"), element.points())
        else {
            continue;
        };
        let ends: Vec<&str> = if kind == "arrow" {
            [element.bound("start"), element.bound("end")]
                .into_iter()
                .flatten()
                .collect()
        } else {
            Vec::new()
        };
        let points: Vec<(f64, f64)> = points.iter().map(|p| (x + p.0, y + p.1)).collect();
        for p in &solid {
            if ends.contains(&p.element.id()) {
                continue;
            }
            let body = inset(&p.at, 2.0);
            // An arrow that starts or ends inside a shape is attached to it, not crossing it.
            let inside = points.iter().any(|&(px, py)| {
                contains(
                    &body,
                    &Box {
                        x: px,
                        y: py,
                        width: 0.0,
                        height: 0.0,
                    },
                )
            });
            if inside {
                continue;
            }
            if points.windows(2).any(|w| segment_hits(w[0], w[1], &body)) {
                report(&|| format!("{kind} {} crosses {}", element.id(), p.element.id()));
            }
        }
    }
    if found > MAX_PROBLEMS {
        problems.push(format!("...and {} more", found - MAX_PROBLEMS));
    }
    problems
}

pub fn describe_scene(diagram: &Diagram) -> DiagramScene {
    let (placed, index) = place(diagram);
    let bounds = if placed.is_empty() {
        "empty".to_string()
    } else {
        let (x, _) = min_max(placed.iter().map(|p| p.at.x));
        let (y, _) = min_max(placed.iter().map(|p| p.at.y));
        let (_, right) = min_max(placed.iter().map(|p| p.at.x + p.at.width));
        let (_, bottom) = min_max(placed.iter().map(|p| p.at.y + p.at.height));
        format!("({}, {}) to ({}, {})", n(x), n(y), n(right), n(bottom))
    };
    let elements = diagram
        .elements
        .iter()
        .map(|e| describe(e, index.get(e.id()).map(|&i| &placed[i].at)))
        .collect();
    DiagramScene {
        bounds,
        elements,
        problems: find_problems(diagram, &placed),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::features::artifacts::diagram::{check_diagram, parse_elements};

    fn scene(elements: Value) -> DiagramScene {
        let elements = parse_elements(elements.as_array().unwrap()).unwrap();
        describe_scene(&check_diagram(Diagram { elements }).unwrap())
    }

    fn rect(id: &str, x: f64, y: f64, extra: Value) -> Value {
        let mut v =
            json!({ "id": id, "type": "rectangle", "x": x, "y": y, "width": 100, "height": 50 });
        for (k, val) in extra.as_object().unwrap() {
            v[k] = val.clone();
        }
        v
    }

    #[test]
    fn says_where_each_element_is_in_drawing_order_with_the_arrows_ends() {
        let s = scene(json!([
            rect("api", 0.0, 0.0, json!({ "label": { "text": "API" } })),
            rect("db", 300.0, 0.0, json!({})),
            { "id": "api-db", "type": "arrow", "start": { "id": "api" }, "end": { "id": "db" } },
        ]));
        assert_eq!(
            s.elements,
            vec![
                "api: rectangle at (0, 0) 100x50 label \"API\"",
                "db: rectangle at (300, 0) 100x50",
                "api-db: arrow api -> db at (100, 25) 200x0",
            ]
        );
        assert_eq!(s.bounds, "(0, 0) to (400, 50)");
        assert!(s.problems.is_empty());
    }

    #[test]
    fn flags_shapes_that_overlap_but_not_one_drawn_inside_another() {
        let s = scene(json!([
            rect("a", 0.0, 0.0, json!({})),
            rect("b", 50.0, 25.0, json!({})),
            rect("zone", -50.0, -50.0, json!({ "width": 400, "height": 300 })),
        ]));
        assert_eq!(s.problems, vec!["a and b overlap"]);
    }

    #[test]
    fn flags_a_label_too_long_for_its_box_and_gives_the_height_it_grows_to() {
        let s = scene(json!([rect(
            "a",
            0.0,
            0.0,
            json!({ "label": { "text": "a long label ".repeat(8) } })
        )]));
        assert!(
            s.problems[0].starts_with("a's label doesn't fit, so it grows to about "),
            "{}",
            s.problems[0]
        );
        assert!(s.problems[0].contains(" tall"));
        assert!(s.elements[0].contains("grown from 50 to fit its label"));
    }

    #[test]
    fn flags_an_arrow_that_passes_through_a_shape_it_isnt_bound_to() {
        let s = scene(json!([
            rect("a", 0.0, 0.0, json!({})),
            rect("middle", 200.0, 0.0, json!({})),
            rect("b", 400.0, 0.0, json!({})),
            { "id": "a-b", "type": "arrow", "start": { "id": "a" }, "end": { "id": "b" } },
        ]));
        assert_eq!(s.problems, vec!["arrow a-b crosses middle"]);
    }

    #[test]
    fn sizes_a_frame_to_its_children_when_it_has_no_size_of_its_own() {
        let s = scene(json!([
            rect("a", 0.0, 0.0, json!({})),
            rect("b", 200.0, 100.0, json!({})),
            { "id": "f", "type": "frame", "name": "Backend", "children": ["a", "b"] },
        ]));
        assert_eq!(
            s.elements[2],
            "f: frame \"Backend\" at (-10, -10) 320x170 holding a, b"
        );
    }

    #[test]
    fn grows_an_ellipse_more_than_a_rectangle_for_the_same_label_since_less_of_it_holds_text() {
        let text = "a label that needs a couple of lines";
        let s = scene(json!([
            rect(
                "r",
                0.0,
                0.0,
                json!({ "width": 160, "height": 60, "label": { "text": text } })
            ),
            rect(
                "e",
                0.0,
                300.0,
                json!({ "type": "ellipse", "width": 160, "height": 60, "label": { "text": text } })
            ),
        ]));
        let height = |line: &str| -> f64 {
            let size = line
                .split(' ')
                .find(|w| w.contains('x') && w.starts_with(|c: char| c.is_ascii_digit()))
                .unwrap();
            size.split('x').nth(1).unwrap().parse().unwrap()
        };
        assert!(height(&s.elements[1]) > height(&s.elements[0]));
    }

    #[test]
    fn fits_a_frames_unset_fields_to_its_children_and_the_arrows_bound_to_them() {
        let s = scene(json!([
            rect("a", 0.0, 0.0, json!({})),
            rect("out", 400.0, 0.0, json!({})),
            { "id": "a-out", "type": "arrow", "start": { "id": "a" }, "end": { "id": "out" } },
            { "id": "f", "type": "frame", "children": ["a"], "x": -20, "y": -20 },
        ]));
        // Placed where it says, and sized to span "a" and the arrow's end at x 400, padded by 10.
        assert_eq!(s.elements[3], "f: frame at (-20, -20) 420x70 holding a");
    }

    #[test]
    fn counts_the_problems_past_the_first_25_rather_than_listing_them() {
        let stacked: Vec<Value> = (0..10)
            .map(|i| rect(&format!("n{i}"), f64::from(i) * 10.0, 0.0, json!({})))
            .collect();
        let s = scene(Value::Array(stacked));
        assert_eq!(s.problems.len(), 26);
        assert_eq!(s.problems.last().unwrap(), "...and 20 more");
    }
}
