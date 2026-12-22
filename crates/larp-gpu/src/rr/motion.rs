//! Camera motion of the virtual image seen in a local planar mirror.
use std::sync::OnceLock;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use crate::host::HostList;
use super::{Guides, View, convert, hit, water};

pub(super) const SOURCE: &str = include_str!("motion.hlsl");

pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| crate::enabled_by_default("LARP_RR_SPECULAR_MOTION")) && hit::enabled()
}

/// Owned by the context's RR feature. Recreating it discards history,
/// even when the dispatch index is continuous across the recreation.
#[derive(Default)]
pub(crate) struct History {
    previous: Option<(u64, View)>,
    pool: hit::Pool,
}

pub(crate) struct Inputs<'a> {
    pub dispatch: u64,
    pub reset: bool,
    pub render: [u32; 2],
    pub projection: Option<[[f32; 4]; 4]>,
    pub scale: [f32; 2],
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    pub glass: Option<(&'a ID3D12Resource, DXGI_FORMAT)>,
}

// Each row gives one previous camera coordinate from current view xyz1.
// Subtract the eyes before projecting to preserve small translations.
fn relative(current: View, previous: View) -> [[f32; 4]; 3] {
    std::array::from_fn(|i| {
        let axis = previous.view_to_world[i];
        std::array::from_fn(|j| {
            (0..3).map(|k| {
                let x = if j == 3 { current.position[k] - previous.position[k] } else { current.view_to_world[j][k] };
                axis[k] * x
            }).sum()
        })
    })
}

fn previous(history: Option<(u64, View)>, dispatch: u64, reset: bool) -> Option<View> {
    let (last, view) = history?;
    (!reset && last.checked_add(1) == Some(dispatch)).then_some(view)
}

impl History {
    pub(crate) fn record(&mut self, list: &HostList, guides: &Guides, input: Inputs<'_>) -> Option<ID3D12Resource> {
        if !enabled() || list.compute || !guides.converted || guides.specular_mv.is_some() {
            return None;
        }
        let old = previous(self.previous.take(), input.dispatch, input.reset);
        let current = guides.view.filter(|v| v.scale.iter().all(|s| s.is_finite() && *s > 0.0));
        self.previous = current.map(|view| (input.dispatch, view));
        let hit = guides.hit.as_ref()?;
        let host = crate::host::host()?;
        let made = convert::made_for_map(&host.device).ok()?;
        let pso = made.motion.as_ref().map_err(|why| super::said_once(why.clone())).ok()?;
        let [w, h] = input.render;
        // SAFETY: these are the same live inputs borrowed for NGX.
        let (depth, vectors) = unsafe { (input.depth.GetDesc(), input.vectors.GetDesc()) };
        let depth_format = water::depth_view(&depth)?;
        if [depth, vectors].iter().any(|d| d.Width < u64::from(w) || d.Height < h)
            || vectors.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || vectors.DepthOrArraySize != 1
            || vectors.SampleDesc.Count != 1 || vectors.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
        {
            return None;
        }
        let vector_format = match vectors.Format {
            DXGI_FORMAT_R16G16_TYPELESS | DXGI_FORMAT_R16G16_FLOAT => DXGI_FORMAT_R16G16_FLOAT,
            DXGI_FORMAT_R32G32_TYPELESS | DXGI_FORMAT_R32G32_FLOAT => DXGI_FORMAT_R32G32_FLOAT,
            _ => return None,
        };
        let water = guides.water.as_ref();
        let mut words = [0u32; 24];
        words[0] = w;
        words[1] = h;
        words[2] = u32::from(guides.check.hit.is_some()) | (u32::from(guides.check.water_hit.is_some()) << 1)
            | (u32::from(water.is_some()) << 2);
        words[3] = water.map_or(0, |w| w.turn);
        if let (Some(now), Some(before), Some(proj)) = (current, old, input.projection)
            && input.scale.iter().all(|s| s.is_finite() && *s != 0.0)
        {
            words[2] |= 8;
            words[4..6].copy_from_slice(&input.scale.map(f32::to_bits));
            words[6..8].copy_from_slice(&[proj[2][2].to_bits(), proj[3][2].to_bits()]);
            words[8..10].copy_from_slice(&now.scale.map(f32::to_bits));
            words[10..12].copy_from_slice(&before.scale.map(f32::to_bits));
            for (row, dst) in relative(now, before).iter().zip(words[12..].chunks_exact_mut(4)) {
                dst.copy_from_slice(&row.map(f32::to_bits));
            }
        }
        let output = self.pool.output(list, input.render)?;
        let table = convert::Table::new(list, &host.device).ok()?;
        table.srv(0, Some(&guides.normals), DXGI_FORMAT_R16G16B16A16_FLOAT);
        table.srv(1, Some(input.depth), depth_format);
        table.srv(2, Some(input.vectors), vector_format);
        table.srv(3, Some(hit), DXGI_FORMAT_R16_FLOAT);
        table.srv(4, water.map(|w| &w.surface), water::SURFACE);
        table.srv(5, water.map(|w| &w.depth), water::DEPTH);
        table.srv(6, input.glass.map(|g| g.0), input.glass.map_or(DXGI_FORMAT_R8_UNORM, |g| g.1));
        table.uav(0, Some(&output), DXGI_FORMAT_R16G16_FLOAT);
        list.keep(input.vectors);
        list.keep(input.depth);
        if let Some((glass, _)) = input.glass {
            list.keep(glass);
        }
        convert::run(list, (&made.root, pso), &table, &words, &[&output]);
        Some(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eye(x: f32, yaw: f32) -> View {
        let (s, c) = yaw.sin_cos();
        let axes = [[c, 0., -s, 0.], [0., 1., 0., 0.], [s, 0., c, 0.], [x, 0., 0., 1.]];
        View { view_to_world: axes, world_to_view: [[0.; 4]; 4], position: [x, 0., 0.], scale: [1., 1.] }
    }

    // Centre pixel on a 200 px wide sensor. Mirror at z=-2, object
    // reflected behind it, so the projection is at z=-(2+travel).
    fn shift(now: View, before: View, travel: f32) -> f32 {
        let p = if travel == 65504. { [0., 0., -1., 0.] } else { [0., 0., -2. - travel, 1.] };
        let [x, _, z] = relative(now, before).map(|row| row.iter().zip(p).map(|(a, b)| a * b).sum::<f32>());
        100. * x / -z
    }

    #[test]
    fn flat_mirror_and_sideways_translation() {
        let fixed = eye(0., 0.);
        assert_eq!(shift(fixed, fixed, 3.), 0.);
        assert_eq!(shift(eye(1., 0.), fixed, 3.), 20.);
        assert_eq!(shift(eye(1., 0.), fixed, 0.), 50.);
    }

    #[test]
    fn pure_turn_is_independent_of_distance_and_sky_ignores_translation() {
        let old = eye(0., 0.);
        let turn = eye(0., std::f32::consts::FRAC_PI_4);
        for d in [0., 10., 65504.] {
            assert!((shift(turn, old, d) + 100.).abs() < 0.001);
        }
        assert_eq!(shift(eye(1., 0.), old, 65504.), 0.);
    }

    #[test]
    fn no_history_after_cut_or_gap() {
        let first = Some((4, eye(0., 0.)));
        assert!(previous(None, 1, false).is_none());
        assert!(previous(first, 5, true).is_none());
        assert!(previous(first, 6, false).is_none());
        assert!(previous(first, 5, false).is_some());
    }

    #[test]
    fn motion_shader_compiles() {
        crate::host::compile(SOURCE, windows::core::s!("main"), windows::core::s!("cs_5_1")).unwrap();
    }
}
