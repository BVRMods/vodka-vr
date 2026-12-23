//! Pictures in place of key caps that would only spell out a name: a mouse
//! with the button to press lit or with an arrow to move it, the signs of
//! Space, Shift, Enter, Backspace and the arrow keys, and the keys of a
//! stick's or pad's directions laid out as on a keyboard. The looks follow
//! PengVIn's prompts (GPL-3.0-or-later). Original vector drawings by @xafters (PR #17).

use std::collections::HashMap;

use larp_core::pad::PadControl;
use larp_formats::gfx::{Contour, Edge, Point};

use super::Glyph;

const GREY: [u8; 4] = [104, 104, 104, 0xFF];

/// A picture in the icon cell, in two shapes as a key cap is: a black
/// silhouette behind, and over it the parts inside the outline by colour,
/// none overlapping another.
pub(super) struct Picture {
    pub(super) back: Vec<Contour>,
    pub(super) front: Vec<([u8; 4], Vec<Contour>)>,
}

/// The picture for a key cap's label, when the label has one.
pub(super) fn picture(label: &str) -> Option<Picture> {
    Some(match label {
        "LMB" => buttons([super::WHITE, GREY, GREY]),
        "RMB" => buttons([GREY, super::WHITE, GREY]),
        "MMB" => buttons([GREY, GREY, super::WHITE]),
        "Space" => wide(vec![space_sign()]),
        "Shift" => wide(shift_sign(None)),
        "LShift" => wide(shift_sign(Some(Side::Left))),
        "RShift" => wide(shift_sign(Some(Side::Right))),
        "\u{21B5}" => wide(vec![enter_sign()]),
        "\u{232B}" => wide(vec![backspace_sign()]),
        "Mouse" => still(),
        "M\u{2191}" => moving([0, -1]),
        "M\u{2193}" => moving([0, 1]),
        "M\u{2190}" => moving([-1, 0]),
        "M\u{2192}" => moving([1, 0]),
        _ => arrow_key(arrow_direction(label)?),
    })
}

fn arrow_direction(key: &str) -> Option<[i32; 2]> {
    Some(match key {
        "\u{2191}" => [0, -1],
        "\u{2193}" => [0, 1],
        "\u{2190}" => [-1, 0],
        "\u{2192}" => [1, 0],
        _ => return None,
    })
}

fn point(x: i32, y: i32) -> Point {
    Point { x, y }
}

fn line(x: i32, y: i32) -> Edge {
    Edge::Line(point(x, y))
}

fn curve(cx: i32, cy: i32, x: i32, y: i32) -> Edge {
    Edge::Curve {
        control: point(cx, cy),
        to: point(x, y),
    }
}

/// The black outline of the whole mouse, clockwise.
fn silhouette() -> Contour {
    Contour {
        start: point(256, 406),
        edges: vec![
            curve(256, 255, 368, 147),
            curve(481, 40, 640, 40),
            curve(799, 40, 912, 147),
            curve(1024, 255, 1024, 406),
            line(1024, 880),
            curve(1024, 1032, 912, 1139),
            curve(799, 1246, 640, 1246),
            curve(481, 1246, 368, 1139),
            curve(256, 1032, 256, 880),
            line(256, 406),
        ],
    }
}

/// The left button, around the wheel, clockwise.
fn left_button() -> Contour {
    Contour {
        start: point(308, 406),
        edges: vec![
            curve(308, 276, 405, 184),
            curve(493, 101, 616, 93),
            line(616, 170),
            curve(546, 186, 546, 262),
            line(546, 372),
            curve(546, 448, 616, 464),
            line(616, 522),
            line(308, 522),
            line(308, 406),
        ],
    }
}

/// The right button, the left one mirrored and still clockwise.
fn right_button() -> Contour {
    Contour {
        start: point(972, 406),
        edges: vec![
            line(972, 522),
            line(664, 522),
            line(664, 464),
            curve(734, 448, 734, 372),
            line(734, 262),
            curve(734, 186, 664, 170),
            line(664, 93),
            curve(787, 101, 875, 184),
            curve(972, 276, 972, 406),
        ],
    }
}

/// The body below the buttons, clockwise.
fn palm() -> Contour {
    Contour {
        start: point(308, 570),
        edges: vec![
            line(972, 570),
            line(972, 880),
            curve(972, 1009, 875, 1101),
            curve(777, 1194, 640, 1194),
            curve(503, 1194, 405, 1101),
            curve(308, 1009, 308, 880),
            line(308, 570),
        ],
    }
}

/// The wheel, clockwise.
fn wheel() -> Contour {
    Contour {
        start: point(594, 259),
        edges: vec![
            curve(594, 213, 640, 213),
            curve(686, 213, 686, 259),
            line(686, 375),
            curve(686, 421, 640, 421),
            curve(594, 421, 594, 375),
            line(594, 259),
        ],
    }
}

/// The mouse with its left button, right button and wheel in these colours.
fn buttons([left, right, middle]: [[u8; 4]; 3]) -> Picture {
    let mut front = vec![(GREY, vec![palm()])];
    for (colour, part) in [
        (left, left_button()),
        (right, right_button()),
        (middle, wheel()),
    ] {
        match front.iter_mut().find(|(known, _)| *known == colour) {
            Some((_, parts)) => parts.push(part),
            None => front.push((colour, vec![part])),
        }
    }
    Picture {
        back: vec![silhouette()],
        front,
    }
}

/// A smaller white mouse, with no button to press. The title can lay an
/// arrow's picture ([`moving`]) over this one, so both draw the mouse in the
/// same place: at different sizes they showed as two mice.
fn still() -> Picture {
    let small = |contour: Contour| {
        contour.map(|p| point(640 + (p.x - 640) * 4 / 5, 640 + (p.y - 640) * 4 / 5))
    };
    let mouse = [left_button(), right_button(), wheel(), palm()];
    Picture {
        back: vec![small(silhouette())],
        front: vec![(super::WHITE, mouse.into_iter().map(small).collect())],
    }
}

/// [`still`] with an arrow beside it, pointing `[x, y]` (one of the four
/// directions, y down).
fn moving([x, y]: [i32; 2]) -> Picture {
    let mut picture = still();
    picture.back.push(arrow([x, y], 638, 160, 495));
    if let Some((_, parts)) = picture.front.first_mut() {
        parts.push(arrow([x, y], 598, 90, 525));
    }
    picture
}

/// A rounded rectangle, clockwise.
fn rounded([left, top, right, bottom]: [i32; 4], radius: i32) -> Contour {
    let (near, far) = (left + radius, right - radius);
    let (high, low) = (top + radius, bottom - radius);
    Contour {
        start: point(near, top),
        edges: vec![
            line(far, top),
            curve(right, top, right, high),
            line(right, low),
            curve(right, bottom, far, bottom),
            line(near, bottom),
            curve(left, bottom, left, low),
            line(left, high),
            curve(left, top, near, top),
        ],
    }
}

/// The space bar's sign, counter-clockwise: a hole in the cap's white, through
/// which the black behind shows.
fn space_sign() -> Contour {
    Contour {
        start: point(259, 563),
        edges: vec![
            line(259, 783),
            curve(259, 817, 293, 817),
            line(987, 817),
            curve(1021, 817, 1021, 783),
            line(1021, 563),
            curve(1021, 530, 980, 530),
            curve(940, 530, 940, 563),
            line(940, 702),
            curve(940, 736, 906, 736),
            line(374, 736),
            curve(340, 736, 340, 702),
            line(340, 563),
            curve(340, 530, 300, 530),
            curve(259, 530, 259, 563),
        ],
    }
}

/// A wide white cap with a black rim, and a sign on it: contours running as
/// holes in the white (counter-clockwise), and any islands inside them.
fn wide(sign: Vec<Contour>) -> Picture {
    let mut white = vec![rounded([92, 243, 1188, 1037], 141)];
    white.extend(sign);
    Picture {
        back: vec![rounded([37, 188, 1243, 1092], 196)],
        front: vec![(super::WHITE, white)],
    }
}

/// The straight-sided outline through `points`, which run clockwise.
fn polygon(points: &[[i32; 2]]) -> Contour {
    let [x, y] = points[0];
    Contour {
        start: point(x, y),
        edges: points[1..]
            .iter()
            .chain(&points[..1])
            .map(|&[x, y]| line(x, y))
            .collect(),
    }
}

/// `contour` running the other way.
fn reversed(contour: &Contour) -> Contour {
    let mut at = contour.start;
    let mut edges = Vec::with_capacity(contour.edges.len());
    for &edge in &contour.edges {
        let [_, end] = edge.points();
        edges.push(match edge {
            Edge::Line(_) => Edge::Line(at),
            Edge::Curve { control, .. } => Edge::Curve { control, to: at },
        });
        at = end;
    }
    edges.reverse();
    Contour { start: at, edges }
}

enum Side {
    Left,
    Right,
}

/// The generic binding accepts either Shift. Only a side-specific key gets a letter.
fn shift_sign(side: Option<Side>) -> Vec<Contour> {
    let x = if side.is_some() { 774 } else { 640 };
    let arrow = polygon(&[
        [x, 431],
        [x + 198, 630],
        [x + 90, 630],
        [x + 90, 849],
        [x - 90, 849],
        [x - 90, 630],
        [x - 199, 630],
    ]);
    // The island inside the arrow.
    let inside = polygon(&[
        [x, 534],
        [x + 28, 590],
        [x + 19, 590],
        [x + 19, 778],
        [x - 19, 778],
        [x - 19, 590],
        [x - 28, 590],
    ]);
    let mut sign = vec![reversed(&arrow), inside];
    match side {
        None => {}
        Some(Side::Left) => sign.push(reversed(&polygon(&[
            [285, 431],
            [375, 431],
            [375, 765],
            [515, 765],
            [515, 849],
            [285, 849],
        ]))),
        Some(Side::Right) => {
            sign.push(reversed(&polygon(&[
                [270, 431],
                [462, 431],
                [530, 499],
                [530, 628],
                [465, 693],
                [551, 849],
                [450, 849],
                [371, 702],
                [356, 702],
                [356, 849],
                [270, 849],
            ])));
            sign.push(rounded([356, 511, 445, 622], 18));
        }
    }
    sign
}

fn enter_sign() -> Contour {
    reversed(&polygon(&[
        [721, 463],
        [802, 463],
        [802, 769],
        [661, 769],
        [661, 859],
        [449, 728],
        [661, 597],
        [661, 688],
        [721, 688],
    ]))
}

fn backspace_sign() -> Contour {
    reversed(&polygon(&[
        [360, 640],
        [572, 509],
        [572, 600],
        [920, 600],
        [920, 680],
        [572, 680],
        [572, 771],
    ]))
}

/// A square cap with a black rim around `label`'s contours, which run as
/// holes in the white.
pub(super) fn text_cap(label: &[Contour]) -> Picture {
    let mut white = vec![rounded([102, 102, 1178, 1178], 170)];
    white.extend(label.iter().map(reversed));
    Picture {
        back: vec![rounded([50, 50, 1230, 1230], 220)],
        front: vec![(super::WHITE, white)],
    }
}

/// A square cap with a black rim and a triangle pointing `direction`.
fn arrow_key(direction: [i32; 2]) -> Picture {
    Picture {
        back: vec![rounded([40, 40, 1240, 1240], 246)],
        front: vec![(
            super::WHITE,
            vec![
                rounded([92, 92, 1188, 1188], 196),
                reversed(&arrow(direction, 183, 256, -166)),
            ],
        )],
    }
}

/// Which way a control points, x right and y down.
fn direction(control: PadControl) -> Option<[i32; 2]> {
    use PadControl as C;
    Some(match control {
        C::Up | C::LeftStickUp | C::RightStickUp => [0, -1],
        C::Down | C::LeftStickDown | C::RightStickDown => [0, 1],
        C::Left | C::LeftStickLeft | C::RightStickLeft => [-1, 0],
        C::Right | C::LeftStickRight | C::RightStickRight => [1, 0],
        _ => return None,
    })
}

/// The keys of several directions, laid out as the arrow keys are: `keys[i]`
/// is pressed for `controls[i]`, a letter from `glyphs` or an arrow. A place
/// none of the controls has is a grey key without a sign. `None` when a
/// control has no direction or a key is neither.
pub(super) fn cluster(
    controls: &[PadControl],
    keys: &[&str],
    glyphs: &HashMap<char, Glyph>,
) -> Option<Picture> {
    /// The places: up, left, down, right, each a key's left and top.
    const PLACES: [([i32; 2], [i32; 2]); 4] = [
        ([0, -1], [440, 220]),
        ([-1, 0], [20, 640]),
        ([0, 1], [440, 640]),
        ([1, 0], [860, 640]),
    ];
    const SIDE: i32 = 400;
    if controls.len() < 2 || controls.len() != keys.len() {
        return None;
    }
    let mut signs: [Option<Vec<Contour>>; 4] = Default::default();
    for (&control, &key) in controls.iter().zip(keys) {
        let towards = direction(control)?;
        let at = PLACES.iter().position(|&(place, _)| place == towards)?;
        let [left, top] = PLACES[at].1;
        let (x, y) = (left + SIDE / 2, top + SIDE / 2);
        // The action picks the slot, the actual binding picks the sign.
        let sign: Vec<_> = match arrow_direction(key) {
            Some(bound) => {
                let arrow = arrow(bound, 75, 105, -68);
                vec![arrow.map(|p| point(p.x - 640, p.y - 640))]
            }
            None if key.len() == 1 => super::label(&[key], glyphs)?
                .iter()
                .map(|contour| contour.map(|p| point((p.x - 640) / 3, (p.y - 640) / 3)))
                .collect(),
            None => return None,
        };
        signs[at] = Some(
            sign.iter()
                .map(|contour| reversed(&contour.map(|p| point(x + p.x, y + p.y))))
                .collect(),
        );
    }
    let (mut back, mut white, mut grey) = (Vec::new(), Vec::new(), Vec::new());
    for ((_, [left, top]), sign) in PLACES.into_iter().zip(signs) {
        back.push(rounded([left, top, left + SIDE, top + SIDE], 90));
        let face = rounded([left + 40, top + 40, left + SIDE - 40, top + SIDE - 40], 60);
        match sign {
            Some(sign) => {
                white.push(face);
                white.extend(sign);
            }
            None => grey.push(face),
        }
    }
    let mut front = vec![(super::WHITE, white)];
    if !grey.is_empty() {
        front.push((GREY, grey));
    }
    Some(Picture { back, front })
}

/// A triangle pointing `[x, y]`, clockwise: its tip and the middle of its
/// base so far from the cell's middle, and half its base.
fn arrow([x, y]: [i32; 2], tip: i32, half: i32, base: i32) -> Contour {
    // `[-y, x]` is a quarter turn clockwise on screen from `[x, y]`.
    let at =
        |along: i32, across: i32| point(640 + x * along - y * across, 640 + y * along + x * across);
    Contour {
        start: at(tip, 0),
        edges: vec![
            Edge::Line(at(base, half)),
            Edge::Line(at(base, -half)),
            Edge::Line(at(tip, 0)),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_pressed_mouse_button_is_white() {
        for (key, lit) in [
            ("LMB", left_button()),
            ("RMB", right_button()),
            ("MMB", wheel()),
        ] {
            let mouse = picture(key).unwrap();
            assert_eq!(mouse.front.len(), 2);
            assert_eq!(mouse.front[1], (super::super::WHITE, vec![lit]), "{key}");
            assert_eq!(mouse.front[0].0, GREY);
            assert_eq!(mouse.front[0].1.len(), 3);
        }
    }
}
