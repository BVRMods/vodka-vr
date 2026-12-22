//! Which textures have a part of a member's memory on the host.

use std::sync::Arc;

use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_BUFFER;

use super::{Layout, PAGE, Place, State, state};

/// The heap tiles `place` takes.
fn tiles(place: &Place) -> impl Iterator<Item = u32> + '_ {
    let page = PAGE as u64;
    let whole = match place.tiles {
        Some(_) => 0..0,
        None => (place.offset / page) as u32..(place.offset + place.bytes).div_ceil(page) as u32,
    };
    place.tiles.iter().flat_map(|t| t.iter().copied()).chain(whole)
}

/// The addresses of the textures `layout` has over memory of `own`, that of
/// the member at `address`.
fn over(layout: &Layout, address: usize, own: &Place) -> Arc<[usize]> {
    let mut mine: Vec<u32> = tiles(own).collect();
    mine.sort_unstable();
    let others = layout.places.iter().filter(|(at, p)| {
        **at != address
            && p.heap == own.heap
            && p.desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER
            && tiles(p).any(|t| mine.binary_search(&t).is_ok())
    });
    others.map(|(&at, _)| at).collect()
}

impl State {
    fn sharers(&mut self, object: usize, address: usize) -> Result<Vec<usize>, &'static str> {
        const UNKNOWN: &str = "its place in the pool is not known";
        let member = self.members.get(&address).filter(|m| m.object == object);
        let id = member.and_then(|m| m.layout).ok_or(UNKNOWN)?;
        let layout = self.layouts.iter_mut().find(|l| l.id == id).ok_or(UNKNOWN)?;
        let known = match layout.sharers.get(&address) {
            Some(known) => known.clone(),
            None => {
                let found = over(layout, address, layout.places.get(&address).ok_or(UNKNOWN)?);
                layout.sharers.insert(address, found.clone());
                found
            }
        };
        let live = |at: &usize| self.members.get(at).is_some_and(|m| m.layout == Some(id));
        let live: Vec<usize> = known.iter().copied().filter(live).collect();
        if live.is_empty() { Err("no other texture has a part of its memory") } else { Ok(live) }
    }
}

/// The addresses of the title's textures that lie over memory of its texture
/// `object` at `address`, in the layout both have now. An error says why
/// there are none. (Buffers are not looked at: no barrier says whether one is
/// in use.)
pub(crate) fn of(object: usize, address: usize) -> Result<Vec<usize>, &'static str> {
    state().as_mut().ok_or("the pool is not laid out")?.sharers(object, address)
}

#[cfg(test)]
mod tests {
    use super::super::{Member, buffer_desc};
    use super::*;
    use std::collections::{HashMap, HashSet};
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE2D;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R11G11B10_FLOAT;

    #[test]
    fn only_live_textures_with_a_heap_tile_in_common_share() {
        let page = PAGE as u64;
        let buffer = buffer_desc(page);
        let mut texture = buffer;
        texture.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
        texture.Format = DXGI_FORMAT_R11G11B10_FLOAT;
        let tiled = |tiles: &[u32]| Place { heap: 0, offset: 0, bytes: 0, desc: texture, tiles: Some(tiles.into()) };
        let placed = |heap, first: u64, pages: u64, desc| Place {
            heap, offset: first * page, bytes: pages * page, desc, tiles: None,
        };
        let places = HashMap::from([
            (1, tiled(&[9, 2, 5])),
            (2, tiled(&[5])),
            (3, tiled(&[4, 6])),
            (4, placed(0, 1, 2, texture)),
            (5, placed(0, 9, 1, buffer)),
            // The same tiles of another heap.
            (6, placed(1, 2, 8, texture)),
            (7, placed(0, 6, 3, texture)),
            // In the heap, over tiles of nobody else's, as the previous
            // scene colour is laid out.
            (8, tiled(&[20, 21])),
        ]);
        let mut s = State::default();
        let member = |object, layout| Member {
            object, placement: 1, layout, end: PAGE, desc: texture, casts: Box::default(),
        };
        s.members.extend(places.keys().map(|&at| (at, member(at + 100, Some(1)))));
        s.layouts.push(Layout {
            id: 1, placement: 1, range: (0, PAGE), heaps: Vec::new(), released: HashSet::new(), places,
            sharers: HashMap::new(),
        });
        let sorted = |s: &mut State, at: usize| {
            s.sharers(at + 100, at).map(|mut v| {
                v.sort_unstable();
                v
            })
        };
        assert_eq!(sorted(&mut s, 1), Ok(vec![2, 4]));
        assert_eq!(sorted(&mut s, 3), Ok(vec![7]));
        assert!(sorted(&mut s, 8).is_err(), "memory of its own inside the heap");
        // Another object at the address, one with no place yet, one of a
        // layout that is gone and one never made.
        assert!(s.sharers(7, 1).is_err());
        for layout in [None, Some(9)] {
            s.members.insert(1, member(101, layout));
            assert!(sorted(&mut s, 1).is_err());
        }
        assert!(sorted(&mut s, 30).is_err());
        s.members.insert(1, member(101, Some(1)));
        // A sharer the title let go, then the last one.
        s.members.remove(&2);
        assert_eq!(sorted(&mut s, 1), Ok(vec![4]));
        s.members.insert(4, member(104, None));
        assert!(sorted(&mut s, 1).is_err());
    }
}
