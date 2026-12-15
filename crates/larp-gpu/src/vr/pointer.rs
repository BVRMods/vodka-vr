//! The right controller as a pointer on the screen (`LARP_VR_POINTER`,
//! default on): where its aim meets the screen the menus and the map are
//! shown on, as a place on the picture (0 to 1, from the top left), for
//! `larp-hle`'s menu mouse to put the cursor there and take the trigger as
//! its left button.
//!
//! The VR thread works it out once a headset frame ([`update`]) from the
//! screen it shows; none while it shows no screen (play in `immersive`),
//! or the controller points off it.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use openxr as xr;

use super::{head, pad};

/// The screen in the room (`local`), as the VR thread shows it.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Surface {
    /// A flat quad: its centre and facing (`pose`, facing +Z), its size.
    Quad {
        pose: xr::Posef,
        width: f32,
        height: f32,
    },
    /// A cylinder seen from inside: its centre and facing (`pose`, the
    /// screen's middle along -Z), its radius, the angle it spans, its height.
    Cylinder {
        pose: xr::Posef,
        radius: f32,
        angle: f32,
        height: f32,
    },
}

/// The last place pointed at on the screen, how far from the controller
/// (metres), and when.
static HIT: Mutex<Option<([f32; 2], f32, Instant)>> = Mutex::new(None);

/// Where `larp-hle` says whether the pointer is in use now (the map open).
static IN_USE: std::sync::OnceLock<fn() -> bool> = std::sync::OnceLock::new();

/// Where to ask whether the pointer is in use now (its beam shown).
pub fn in_use_from(f: fn() -> bool) {
    let _ = IN_USE.set(f);
}

/// Whether the pointer is in use now.
pub(crate) fn in_use() -> bool {
    IN_USE.get().is_some_and(|f| f())
}

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the controller points for the menus (`LARP_VR_POINTER`, on
/// unless `0`/`off`), with the controllers on.
pub fn wanted() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        pad::wanted()
            && !std::env::var("LARP_VR_POINTER").is_ok_and(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "0" | "off" | "false"
                )
            })
    })
}

/// Where the right controller points on the screen (0 to 1 across and
/// down), if it did at the last headset frame (within 100 ms).
pub fn hit() -> Option<[f32; 2]> {
    held(&HIT)
        .filter(|(_, _, at)| at.elapsed() < Duration::from_millis(100))
        .map(|(uv, _, _)| uv)
}

/// How far from the right controller it meets the screen (metres), if it
/// did at the last headset frame.
pub(crate) fn hit_distance() -> Option<f32> {
    held(&HIT)
        .filter(|(_, _, at)| at.elapsed() < Duration::from_millis(100))
        .map(|(_, d, _)| d)
}

/// Once a headset frame: where the right controller's aim meets `surface`
/// (none while no screen is shown).
pub(super) fn update(surface: Option<Surface>) {
    let found = surface
        .filter(|_| wanted())
        .zip(pad::aim())
        .and_then(|(surface, (aim, _))| on_surface(aim, surface));
    static TOLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if let Some((uv, _)) = found
        && !TOLD.swap(true, std::sync::atomic::Ordering::Relaxed)
    {
        tracing::info!(
            x = uv[0],
            y = uv[1],
            "VR pointer: the right controller points on the screen"
        );
    }
    *held(&HIT) = found.map(|(uv, d)| (uv, d, Instant::now()));
}

/// `pose` given against the head (the `view` space) as a pose in the room,
/// with the head at `head`.
pub(super) fn in_room(head: xr::Posef, pose: xr::Posef) -> xr::Posef {
    let p = head::rotate(
        head.orientation,
        [pose.position.x, pose.position.y, pose.position.z],
    );
    xr::Posef {
        orientation: head::mul(head.orientation, pose.orientation),
        position: xr::Vector3f {
            x: head.position.x + p[0],
            y: head.position.y + p[1],
            z: head.position.z + p[2],
        },
    }
}

/// Where a ray from `aim` along its -Z meets `surface`, as 0 to 1 across
/// and down, and how far along the ray; none if it misses.
pub(crate) fn on_surface(aim: xr::Posef, surface: Surface) -> Option<([f32; 2], f32)> {
    let pose = match surface {
        Surface::Quad { pose, .. } | Surface::Cylinder { pose, .. } => pose,
    };
    // The ray in the surface's own frame.
    let inv = head::conj(pose.orientation);
    let rel = [
        aim.position.x - pose.position.x,
        aim.position.y - pose.position.y,
        aim.position.z - pose.position.z,
    ];
    let p = head::rotate(inv, rel);
    let d = head::rotate(inv, head::rotate(aim.orientation, [0.0, 0.0, -1.0]));
    let (uv, t) = match surface {
        Surface::Quad { width, height, .. } => {
            // The plane z = 0, seen from +Z.
            if d[2] >= -1e-4 {
                return None;
            }
            let t = -p[2] / d[2];
            if t <= 0.0 {
                return None;
            }
            let (x, y) = (p[0] + t * d[0], p[1] + t * d[1]);
            ([x / width + 0.5, 0.5 - y / height], t)
        }
        Surface::Cylinder {
            radius,
            angle,
            height,
            ..
        } => {
            // x² + z² = r², the far root: the inside wall ahead.
            let a = d[0] * d[0] + d[2] * d[2];
            if a < 1e-8 {
                return None;
            }
            let b = 2.0 * (p[0] * d[0] + p[2] * d[2]);
            let c = p[0] * p[0] + p[2] * p[2] - radius * radius;
            let disc = b * b - 4.0 * a * c;
            if disc < 0.0 {
                return None;
            }
            let t = (-b + disc.sqrt()) / (2.0 * a);
            if t <= 0.0 {
                return None;
            }
            let (x, y, z) = (p[0] + t * d[0], p[1] + t * d[1], p[2] + t * d[2]);
            let theta = x.atan2(-z);
            ([theta / angle + 0.5, 0.5 - y / height], t)
        }
    };
    (uv.iter().all(|c| c.is_finite() && (0.0..=1.0).contains(c))).then_some((uv, t))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f32, y: f32, z: f32, q: xr::Quaternionf) -> xr::Posef {
        xr::Posef {
            orientation: q,
            position: xr::Vector3f { x, y, z },
        }
    }

    fn close(a: [f32; 2], b: [f32; 2]) -> bool {
        (a[0] - b[0]).abs() < 1e-3 && (a[1] - b[1]).abs() < 1e-3
    }

    #[test]
    fn straight_at_a_quad_is_its_middle_and_edges_are_its_corners() {
        let quad = Surface::Quad {
            pose: at(0.0, 1.5, -2.0, xr::Quaternionf::IDENTITY),
            width: 4.0,
            height: 2.25,
        };
        let ahead = at(0.0, 1.5, 0.0, xr::Quaternionf::IDENTITY);
        assert!(close(on_surface(ahead, quad).unwrap().0, [0.5, 0.5]));
        assert!((on_surface(ahead, quad).unwrap().1 - 2.0).abs() < 1e-4);
        // Aimed from 1 m right and 0.5 m up of the middle: right of and above it.
        let off = at(1.0, 2.0, 0.0, xr::Quaternionf::IDENTITY);
        assert!(close(
            on_surface(off, quad).unwrap().0,
            [0.75, 0.5 - 0.5 / 2.25]
        ));
        // Pointing away misses.
        let back = at(
            0.0,
            1.5,
            0.0,
            head::from_heading_pitch(std::f32::consts::PI, 0.0),
        );
        assert_eq!(on_surface(back, quad), None);
        // Off its side misses.
        let wide = at(3.0, 1.5, 0.0, xr::Quaternionf::IDENTITY);
        assert_eq!(on_surface(wide, quad), None);
    }

    #[test]
    fn a_turned_aim_moves_across_a_cylinder_by_its_angle() {
        let angle = 1.2_f32;
        let cyl = Surface::Cylinder {
            pose: at(0.0, 1.5, 0.0, xr::Quaternionf::IDENTITY),
            radius: 3.0,
            angle,
            height: 2.0,
        };
        let middle = at(0.0, 1.5, 0.0, xr::Quaternionf::IDENTITY);
        assert!(close(on_surface(middle, cyl).unwrap().0, [0.5, 0.5]));
        // From the centre, turned left by a quarter of the angle: a quarter left of the middle.
        let turned = at(0.0, 1.5, 0.0, head::from_heading_pitch(angle / 4.0, 0.0));
        let uv = on_surface(turned, cyl).unwrap().0;
        assert!(
            (uv[0] - 0.25).abs() < 1e-3 || (uv[0] - 0.75).abs() < 1e-3,
            "{uv:?}"
        );
        // Turned past its edge: off it.
        let past = at(0.0, 1.5, 0.0, head::from_heading_pitch(angle, 0.0));
        assert_eq!(on_surface(past, cyl), None);
    }
}
