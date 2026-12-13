//! The immersive drawing on the machine's own GPU: a picture whose left
//! half is red and right half green, top quarter blue, all at one distance,
//! drawn for eyes placed and turned in known ways, read back.

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use super::super::{DepthView, Picture, transition};
use super::*;

const W: u32 = 64;
const H: u32 = 32;

struct Gpu {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
}

fn gpu() -> Option<Gpu> {
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: plain device creation on the default adapter.
    unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.ok()?;
    let device = device?;
    // SAFETY: a plain queue.
    let queue = unsafe {
        device.CreateCommandQueue::<ID3D12CommandQueue>(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            ..Default::default()
        })
    }
    .ok()?;
    Some(Gpu { device, queue })
}

/// Records `record` into a list of its own, runs it and waits.
fn run(g: &Gpu, record: impl FnOnce(&ID3D12GraphicsCommandList)) {
    // SAFETY: our own objects, waited for before they are dropped.
    unsafe {
        let allocator: ID3D12CommandAllocator = g
            .device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .unwrap();
        let list: ID3D12GraphicsCommandList = g
            .device
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
            .unwrap();
        record(&list);
        list.Close().unwrap();
        g.queue
            .ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
        let fence: ID3D12Fence = g.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        g.queue.Signal(&fence, 1).unwrap();
        let event = CreateEventW(None, false, false, None).unwrap();
        fence.SetEventOnCompletion(1, event).unwrap();
        WaitForSingleObject(event, 5000);
    }
}

fn target(g: &Gpu, format: DXGI_FORMAT) -> ID3D12Resource {
    committed(&g.device, (W, H), format).unwrap()
}

/// Clears rectangles of `texture` (common state before and after).
fn paint(g: &Gpu, texture: &ID3D12Resource, format: DXGI_FORMAT, rects: &[([f32; 4], RECT)]) {
    // SAFETY: our heap and a live texture.
    unsafe {
        let heap: ID3D12DescriptorHeap = g
            .device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 1,
                ..Default::default()
            })
            .unwrap();
        let rtv = heap.GetCPUDescriptorHandleForHeapStart();
        let view = D3D12_RENDER_TARGET_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        g.device.CreateRenderTargetView(texture, Some(&view), rtv);
        run(g, |list| {
            list.ResourceBarrier(&[transition(
                texture,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            )]);
            for (colour, rect) in rects {
                list.ClearRenderTargetView(rtv, colour, Some(&[*rect]));
            }
            list.ResourceBarrier(&[transition(
                texture,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        });
    }
}

/// The RGBA8 pixels of `texture` (common state).
fn read(g: &Gpu, texture: &ID3D12Resource) -> Vec<[u8; 4]> {
    read_sized(g, texture, W, H, DXGI_FORMAT_R8G8B8A8_UNORM)
}

/// The RGBA8 pixels of `texture`, `w` (a multiple of 64) by `h`.
fn read_sized(
    g: &Gpu,
    texture: &ID3D12Resource,
    w: u32,
    h: u32,
    format: DXGI_FORMAT,
) -> Vec<[u8; 4]> {
    let pitch = w * 4;

    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: u64::from(pitch * h),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut buffer: Option<ID3D12Resource> = None;
    // SAFETY: plain creation, copy, map.
    unsafe {
        g.device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
            .unwrap();
        let buffer = buffer.unwrap();
        run(g, |list| {
            list.ResourceBarrier(&[transition(
                texture,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: format,
                            Width: w,
                            Height: h,
                            Depth: 1,
                            RowPitch: pitch,
                        },
                    },
                },
            };
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            list.ResourceBarrier(&[transition(
                texture,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        });
        let mut at = std::ptr::null_mut();
        buffer.Map(0, None, Some(&mut at)).unwrap();
        let pixels = std::slice::from_raw_parts(at.cast::<[u8; 4]>(), (w * h) as usize).to_vec();
        buffer.Unmap(0, None);
        pixels
    }
}

fn rect(l: u32, t: u32, r: u32, b: u32) -> RECT {
    RECT {
        left: l as i32,
        top: t as i32,
        right: r as i32,
        bottom: b as i32,
    }
}

/// What a pixel is: r(ed), g(reen), b(lue), k (black), ? otherwise.
fn what(p: [u8; 4]) -> char {
    match (
        p[0] > 200,
        p[1] > 200,
        p[2] > 200,
        p[0] < 30 && p[1] < 30 && p[2] < 30,
    ) {
        (true, false, false, _) => 'r',
        (false, true, false, _) => 'g',
        (false, false, true, _) => 'b',
        (_, _, _, true) => 'k',
        _ => '?',
    }
}

fn row(pixels: &[[u8; 4]], y: u32) -> String {
    (0..W).map(|x| what(pixels[(y * W + x) as usize])).collect()
}

#[test]
#[ignore = "requires a D3D12 GPU"]
fn the_eyes_see_the_picture_from_where_they_are() {
    let Some(g) = gpu() else { return };
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    // The picture: red | green, a blue band over the top quarter.
    let picture_texture = target(&g, format);
    paint(
        &g,
        &picture_texture,
        format,
        &[
            ([1.0, 0.0, 0.0, 1.0], rect(0, 0, W / 2, H)),
            ([0.0, 1.0, 0.0, 1.0], rect(W / 2, 0, W, H)),
            ([0.0, 0.0, 1.0, 1.0], rect(0, 0, W, H / 4)),
        ],
    );
    // Everything 10 m off: inverted depth with an endless far plane, near 0.1.
    let depth_texture = target(&g, DXGI_FORMAT_R32_FLOAT);
    paint(
        &g,
        &depth_texture,
        DXGI_FORMAT_R32_FLOAT,
        &[([0.01, 0.0, 0.0, 0.0], rect(0, 0, W, H))],
    );
    let picture = Picture {
        texture: picture_texture,
        width: W,
        height: H,
        format,
        bare: None,
        interface: None,
        depth: Some(DepthView {
            texture: depth_texture,
            view_format: DXGI_FORMAT_R32_FLOAT,
        }),
        frame: None,
        serial: 1,
    };
    let src_tan = [1.0, 0.5];
    let common = Common {
        mode: 0,
        paper_white: 200.0,
        use_bare: false,
        hud_threshold: 0.03,
        render: [W as f32, H as f32],
        near: 0.1,
        far: 1e9,
        inverted: true,
        hud_z: 2.5,
        src_tan,
        axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        fill: 0.0,
        picture: [W as f32, H as f32],
        hud_apart: false,
        has_ui: false,
        whole_hud: false,
        nearest: 0.0,
        crosshair: None,
    };
    let identity = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let eye = |rows, origin| Eye {
        rect: [0, 0, W, H],
        tan: [-src_tan[0], src_tan[0], src_tan[1], -src_tan[1]],
        rows,
        origin,
        overlay: false,
    };
    let mut view = View::new(&g.device, &g.queue, format).unwrap();
    let mut draw = |e: Eye| {
        let out = target(&g, format);
        view.draw(&picture, &common, &out, &[e], 0, None).unwrap();
        view.idle();
        read(&g, &out)
    };

    // Where the camera was, looking where it looked: the picture itself.
    let same = draw(eye(identity, [0.0, 0.0, 0.0]));
    let mid = row(&same, H / 2);
    assert_eq!(&mid[..30], "r".repeat(30), "left half: {mid}");
    assert_eq!(&mid[34..], "g".repeat(30), "right half: {mid}");
    assert!(
        row(&same, 2).chars().all(|c| c == 'b'),
        "the top is blue: {}",
        row(&same, 2)
    );
    assert_eq!(
        &row(&same, H - 2)[..30],
        "r".repeat(30),
        "the bottom is not"
    );

    // An eye 2 m to the right of the camera: the 10 m points move left by
    // 2/10 of a unit of tangent, a tenth of the width (6.4 px).
    let right = draw(eye(identity, [2.0, 0.0, 0.0]));
    let edge = row(&right, H / 2).find('g').unwrap();
    assert!(
        (24..=27).contains(&edge),
        "the edge moved left: {}",
        row(&right, H / 2)
    );
    // And 2 m up: the points move down by a fifth of the height (6.4 px):
    // the blue band's lower edge from row 8 to about 14, black above it.
    let up = draw(eye(identity, [0.0, 2.0, 0.0]));
    let column: String = (0..H).map(|y| what(up[(y * W + 5) as usize])).collect();
    let last_blue = column.rfind('b').unwrap();
    assert!((13..=15).contains(&last_blue), "column {column}");
    assert!(column.starts_with("kkkk"), "above the picture: {column}");

    // Turned to look straight back: nothing of the picture.
    let back = [[-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]];
    let behind = draw(eye(back, [0.0, 0.0, 0.0]));
    assert!(
        row(&behind, H / 2).chars().all(|c| c == 'k'),
        "{}",
        row(&behind, H / 2)
    );

    // Turned a little left (about +Y): the picture moves right in the eye.
    let a: f32 = 0.2;
    let left_turn = [
        [a.cos(), 0.0, a.sin()],
        [0.0, 1.0, 0.0],
        [-a.sin(), 0.0, a.cos()],
    ];
    let turned = draw(eye(left_turn, [0.0, 0.0, 0.0]));
    let edge = row(&turned, H / 2).find('g').unwrap();
    assert!(
        edge > 34,
        "turned left, the edge moves right: {}",
        row(&turned, H / 2)
    );
}

#[test]
#[ignore = "requires a D3D12 GPU"]
fn what_was_seen_fills_where_the_picture_does_not_reach() {
    let Some(g) = gpu() else { return };
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let picture_texture = target(&g, format);
    paint(
        &g,
        &picture_texture,
        format,
        &[
            ([1.0, 0.0, 0.0, 1.0], rect(0, 0, W / 2, H)),
            ([0.0, 1.0, 0.0, 1.0], rect(W / 2, 0, W, H)),
        ],
    );
    let depth_texture = target(&g, DXGI_FORMAT_R32_FLOAT);
    paint(
        &g,
        &depth_texture,
        DXGI_FORMAT_R32_FLOAT,
        &[([0.01, 0.0, 0.0, 0.0], rect(0, 0, W, H))],
    );
    let picture = |serial| Picture {
        texture: picture_texture.clone(),
        width: W,
        height: H,
        format,
        bare: None,
        interface: None,
        depth: Some(DepthView {
            texture: depth_texture.clone(),
            view_format: DXGI_FORMAT_R32_FLOAT,
        }),
        frame: None,
        serial,
    };
    let src_tan = [1.0, 0.5];
    let common = |axes| Common {
        mode: 0,
        paper_white: 200.0,
        use_bare: false,
        hud_threshold: 0.03,
        render: [W as f32, H as f32],
        near: 0.1,
        far: 1e9,
        inverted: true,
        hud_z: 2.5,
        src_tan,
        axes,
        fill: 0.6,
        picture: [W as f32, H as f32],
        hud_apart: false,
        has_ui: false,
        whole_hud: false,
        nearest: 0.0,
        crosshair: None,
    };
    let identity = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let eye = |rows| Eye {
        rect: [0, 0, W, H],
        tan: [-src_tan[0], src_tan[0], src_tan[1], -src_tan[1]],
        rows,
        origin: [0.0; 3],
        overlay: false,
    };
    let mut view = View::new(&g.device, &g.queue, format).unwrap();
    let mut draw = |p: &Picture, c: &Common, e: Eye| {
        let out = target(&g, format);
        view.draw(p, c, &out, &[e], 0, None).unwrap();
        view.idle();
        read(&g, &out)
    };
    // The camera looks along the world's -Z: seen, and kept.
    draw(&picture(10), &common(identity), eye(identity));
    // Then turned 90 degrees left about the world's Y (its forward -X).
    let turned = [[0.0, 0.0, -1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]];
    // The eye turned 90 degrees right of that camera: back along -Z, where
    // nothing is drawn now, but the first picture was seen: dimmed.
    let right_turn = [[0.0, 0.0, -1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]];
    let seen = draw(&picture(11), &common(turned), eye(right_turn));
    let left = seen[(H / 2 * W + 16) as usize];
    let right = seen[(H / 2 * W + 48) as usize];
    // 0.6 of full red / green, linear in a UNORM target: about 153.
    assert!(
        (140..=165).contains(&left[0]) && left[1] < 20,
        "left {left:?}"
    );
    assert!(
        (140..=165).contains(&right[1]) && right[0] < 20,
        "right {right:?}"
    );
    // Straight up was never seen: black.
    let up = [[1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, 1.0, 0.0]];
    let sky = draw(&picture(11), &common(turned), eye(up));
    assert_eq!(what(sky[(H / 2 * W + W / 2) as usize]), 'k');
}

#[test]
#[ignore = "requires a D3D12 GPU"]
fn an_overlay_leaves_what_its_picture_does_not_truly_show() {
    let Some(g) = gpu() else { return };
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    // Red 2 m off on the left, green 20 m off on the right.
    let picture_texture = target(&g, format);
    paint(
        &g,
        &picture_texture,
        format,
        &[
            ([1.0, 0.0, 0.0, 1.0], rect(0, 0, W / 2, H)),
            ([0.0, 1.0, 0.0, 1.0], rect(W / 2, 0, W, H)),
        ],
    );
    let depth_texture = target(&g, DXGI_FORMAT_R32_FLOAT);
    paint(
        &g,
        &depth_texture,
        DXGI_FORMAT_R32_FLOAT,
        &[
            ([0.05, 0.0, 0.0, 0.0], rect(0, 0, W / 2, H)),
            ([0.005, 0.0, 0.0, 0.0], rect(W / 2, 0, W, H)),
        ],
    );
    let picture = Picture {
        texture: picture_texture,
        width: W,
        height: H,
        format,
        bare: None,
        interface: None,
        depth: Some(DepthView {
            texture: depth_texture,
            view_format: DXGI_FORMAT_R32_FLOAT,
        }),
        frame: None,
        serial: 1,
    };
    let src_tan = [1.0, 0.5];
    let common = Common {
        mode: 0,
        paper_white: 200.0,
        use_bare: false,
        hud_threshold: 0.03,
        render: [W as f32, H as f32],
        near: 0.1,
        far: 1e9,
        inverted: true,
        hud_z: 2.5,
        src_tan,
        axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        fill: 0.0,
        picture: [W as f32, H as f32],
        hud_apart: false,
        has_ui: false,
        whole_hud: false,
        nearest: 0.0,
        crosshair: None,
    };
    // An eye half a metre right of the camera: the near red moves left
    // 8 px, the far green under 1, and between them is what the picture
    // has behind the red.
    let eye = |overlay| Eye {
        rect: [0, 0, W, H],
        tan: [-src_tan[0], src_tan[0], src_tan[1], -src_tan[1]],
        rows: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        origin: [0.5, 0.0, 0.0],
        overlay,
    };
    let mut view = View::new(&g.device, &g.queue, format).unwrap();
    let mut draw = |overlay: bool| {
        let out = target(&g, format);
        // What the eye showed already: blue.
        paint(
            &g,
            &out,
            format,
            &[([0.0, 0.0, 1.0, 1.0], rect(0, 0, W, H))],
        );
        view.draw(&picture, &common, &out, &[eye(overlay)], 0, None)
            .unwrap();
        view.idle();
        read(&g, &out)
    };
    // On its own the gap is filled from the edge.
    let alone = row(&draw(false), H / 2);
    assert!(!alone.contains('b'), "{alone}");
    // Over another picture the gap keeps what that one shows.
    let over = row(&draw(true), H / 2);
    let kept = over.chars().filter(|&c| c == 'b').count();
    // (With the red's colour in the green's pixels beside its edge,
    // `BAND`, which this picture does not truly show either.)
    assert!((4..=13).contains(&kept), "{over}");
    assert!(over.starts_with("rrrrrrrrrrrrrrrrrrrr"), "{over}");
    // (The last column looks past the picture's edge: kept too.)
    assert!(
        over[..W as usize - 1].ends_with("gggggggggggggggggggggggggggg"),
        "{over}"
    );
    let gap = over.find('b').unwrap();
    assert!((20..=28).contains(&gap), "{over}");
}

/// A floor 1.5 m below the camera running off to a wall 20 m away, its
/// depth at half the picture's size (as the title's upscaler has it), a
/// fine checker on it; an eye a few centimetres from the camera sees each
/// point where it truly is, with no seams where the march's steps land.
#[test]
#[ignore = "requires a D3D12 GPU"]
fn a_floor_seen_from_beside_the_camera_has_no_seams() {
    let Some(g) = gpu() else { return };
    const PW: u32 = 960;
    const PH: u32 = 544;
    const RW: u32 = PW / 2;
    const RH: u32 = PH / 2;
    const CELL: u32 = 3;
    let src_tan = [1.0264f32, 0.5774];
    let (floor, wall, near) = (-1.5f32, 20.0f32, 0.1f32);
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let picture_texture = committed(&g.device, (PW, PH), format).unwrap();
    let mut cells = vec![([1.0, 0.0, 0.0, 1.0], rect(0, 0, PW, PH))];
    for cy in 0..PH.div_ceil(CELL) {
        for cx in 0..PW / CELL {
            if (cx + cy) % 2 == 1 {
                let (x, y) = (cx * CELL, cy * CELL);
                cells.push((
                    [0.0, 1.0, 0.0, 1.0],
                    rect(x, y, x + CELL, (y + CELL).min(PH)),
                ));
            }
        }
    }
    paint(&g, &picture_texture, format, &cells);
    // The view depth along a ray of the camera with tangents `ty` (up).
    let depth_of = |ty: f32| {
        if ty < 0.0 {
            (floor / ty).min(wall)
        } else {
            wall
        }
    };
    let depth_texture = committed(&g.device, (RW, RH), DXGI_FORMAT_R32_FLOAT).unwrap();
    let rows: Vec<([f32; 4], RECT)> = (0..RH)
        .map(|y| {
            let ty = (1.0 - 2.0 * (y as f32 + 0.5) / RH as f32) * src_tan[1];
            // Inverted, endless far plane: near / distance.
            ([near / depth_of(ty), 0.0, 0.0, 0.0], rect(0, y, RW, y + 1))
        })
        .collect();
    paint(&g, &depth_texture, DXGI_FORMAT_R32_FLOAT, &rows);
    let picture = Picture {
        texture: picture_texture,
        width: PW,
        height: PH,
        format,
        bare: None,
        interface: None,
        depth: Some(DepthView {
            texture: depth_texture,
            view_format: DXGI_FORMAT_R32_FLOAT,
        }),
        frame: None,
        serial: 1,
    };
    let common = Common {
        mode: 0,
        paper_white: 200.0,
        use_bare: false,
        hud_threshold: 0.03,
        render: [RW as f32, RH as f32],
        near,
        far: 1e9,
        inverted: true,
        hud_z: 2.5,
        src_tan,
        axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        fill: 0.0,
        picture: [PW as f32, PH as f32],
        hud_apart: false,
        has_ui: false,
        whole_hud: false,
        nearest: 0.0,
        crosshair: None,
    };
    let origin = [0.032f32, 0.01, 0.01];
    let eye = Eye {
        rect: [0, 0, PW, PH],
        tan: [-src_tan[0], src_tan[0], src_tan[1], -src_tan[1]],
        rows: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        origin,
        overlay: false,
    };
    let mut view = View::new(&g.device, &g.queue, format).unwrap();
    let out = committed(&g.device, (PW, PH), format).unwrap();
    view.draw(&picture, &common, &out, &[eye], 0, None).unwrap();
    view.idle();
    let seen = read_sized(&g, &out, PW, PH, format);
    // Each pixel against where its ray truly lands on the floor or wall.
    let mut wrong = vec![0u32; PH as usize];
    let mut checked = 0u32;
    for y in 0..PH {
        for x in 0..PW {
            let d = [
                (2.0 * (x as f32 + 0.5) / PW as f32 - 1.0) * src_tan[0],
                (1.0 - 2.0 * (y as f32 + 0.5) / PH as f32) * src_tan[1],
                -1.0,
            ];
            let mut t = (wall - (-origin[2])) / 1.0;
            if d[1] < 0.0 {
                t = t.min((floor - origin[1]) / d[1]);
            }
            let p = [origin[0] + d[0] * t, origin[1] + d[1] * t, origin[2] - t];
            let u = (0.5 + p[0] / -p[2] / (2.0 * src_tan[0])) * PW as f32;
            let v = (0.5 - p[1] / -p[2] / (2.0 * src_tan[1])) * PH as f32;
            if !(2.0..PW as f32 - 2.0).contains(&u) || !(2.0..PH as f32 - 2.0).contains(&v) {
                continue;
            }
            // Away from the cells' edges, where filtering blends them.
            let near_edge = |c: f32| {
                let f = c / CELL as f32;
                (f - f.round()).abs() * CELL as f32 <= 0.75
            };
            if near_edge(u) || near_edge(v) {
                continue;
            }
            let green = ((u / CELL as f32) as u32 + (v / CELL as f32) as u32) % 2 == 1;
            let want = if green { 'g' } else { 'r' };
            checked += 1;
            if what(seen[(y * PW + x) as usize]) != want {
                wrong[y as usize] += 1;
            }
        }
    }
    let total: u32 = wrong.iter().sum();
    let worst: Vec<(usize, u32)> = {
        let mut rows: Vec<(usize, u32)> = wrong
            .iter()
            .copied()
            .enumerate()
            .filter(|r| r.1 > 0)
            .collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.1));
        rows.truncate(12);
        rows
    };
    println!("checked {checked}, wrong {total}; worst rows (row, count): {worst:?}");
    assert!(
        total * 1000 <= checked,
        "{total} of {checked} pixels show the wrong point; worst rows {worst:?}"
    );
}

/// A post half a metre away in front of a wall 10 m off (red to its left,
/// green to its right): an eye 10 cm to the right sees past the post's
/// right edge, where the picture has only the post. That gap is the wall
/// beside it, not the post stretched over it.
#[test]
#[ignore = "requires a D3D12 GPU"]
fn the_gap_beside_a_near_post_shows_what_is_behind_it() {
    let Some(g) = gpu() else { return };
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let picture_texture = target(&g, format);
    let post = (28, 36);
    paint(
        &g,
        &picture_texture,
        format,
        &[
            ([1.0, 0.0, 0.0, 1.0], rect(0, 0, W / 2, H)),
            ([0.0, 1.0, 0.0, 1.0], rect(W / 2, 0, W, H)),
            ([0.0, 0.0, 1.0, 1.0], rect(post.0, 0, post.1, H)),
        ],
    );
    let near = 0.1f32;
    let depth_texture = target(&g, DXGI_FORMAT_R32_FLOAT);
    paint(
        &g,
        &depth_texture,
        DXGI_FORMAT_R32_FLOAT,
        &[
            ([near / 10.0, 0.0, 0.0, 0.0], rect(0, 0, W, H)),
            ([near / 0.5, 0.0, 0.0, 0.0], rect(post.0, 0, post.1, H)),
        ],
    );
    let picture = Picture {
        texture: picture_texture,
        width: W,
        height: H,
        format,
        bare: None,
        interface: None,
        depth: Some(DepthView {
            texture: depth_texture,
            view_format: DXGI_FORMAT_R32_FLOAT,
        }),
        frame: None,
        serial: 1,
    };
    let src_tan = [1.0, 0.5];
    let common = Common {
        mode: 0,
        paper_white: 200.0,
        use_bare: false,
        hud_threshold: 0.03,
        render: [W as f32, H as f32],
        near,
        far: 1e9,
        inverted: true,
        hud_z: 2.5,
        src_tan,
        axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        fill: 0.0,
        picture: [W as f32, H as f32],
        hud_apart: false,
        has_ui: false,
        whole_hud: false,
        nearest: 0.0,
        crosshair: None,
    };
    let mut view = View::new(&g.device, &g.queue, format).unwrap();
    let out = target(&g, format);
    let eye = Eye {
        rect: [0, 0, W, H],
        tan: [-src_tan[0], src_tan[0], src_tan[1], -src_tan[1]],
        rows: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        origin: [0.1, 0.0, 0.0],
        overlay: false,
    };
    view.draw(&picture, &common, &out, &[eye], 0, None).unwrap();
    view.idle();
    let seen = row(&read(&g, &out), H / 2);
    // The post moves left by 0.1 / 0.5 of a unit of tangent (6.4 px), the
    // wall by a fiftieth of that: about 22..30 is the post, and right of
    // it the gap, green.
    let blue = seen.chars().filter(|&c| c == 'b').count();
    assert!(blue <= 9, "the post is no wider than it is: {seen}");
    // Past the post's edge (a pixel of it blended with the wall).
    let after = seen.rfind('b').unwrap() + 1;
    assert!(
        seen[after + 1..].chars().all(|c| c == 'g'),
        "right of the post, the wall: {seen}"
    );

    assert!(
        seen[..20].chars().all(|c| c == 'r'),
        "left of it too: {seen}"
    );
}

/// Things far off against the sky (red 300 m away left, the sky right,
/// with a thin green wire 60 m off across it): an eye a few centimetres
/// from the camera sees them where they are, no copy of an edge beside it.
#[test]
#[ignore = "requires a D3D12 GPU"]
fn far_edges_against_the_sky_stay_where_they_are() {
    let Some(g) = gpu() else { return };
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let picture_texture = target(&g, format);
    let wire = (W / 2 + 8, W / 2 + 10);
    paint(
        &g,
        &picture_texture,
        format,
        &[
            ([1.0, 0.0, 0.0, 1.0], rect(0, 0, W / 2, H)),
            ([0.0, 0.0, 1.0, 1.0], rect(W / 2, 0, W, H)),
            ([0.0, 1.0, 0.0, 1.0], rect(wire.0, 0, wire.1, H)),
        ],
    );
    let near = 0.1f32;
    let depth_texture = target(&g, DXGI_FORMAT_R32_FLOAT);
    paint(
        &g,
        &depth_texture,
        DXGI_FORMAT_R32_FLOAT,
        &[
            ([near / 300.0, 0.0, 0.0, 0.0], rect(0, 0, W / 2, H)),
            // The sky: the far plane, endlessly far.
            ([0.0, 0.0, 0.0, 0.0], rect(W / 2, 0, W, H)),
            ([near / 60.0, 0.0, 0.0, 0.0], rect(wire.0, 0, wire.1, H)),
        ],
    );
    let picture = Picture {
        texture: picture_texture,
        width: W,
        height: H,
        format,
        bare: None,
        interface: None,
        depth: Some(DepthView {
            texture: depth_texture,
            view_format: DXGI_FORMAT_R32_FLOAT,
        }),
        frame: None,
        serial: 1,
    };
    let src_tan = [1.0, 0.5];
    let common = Common {
        mode: 0,
        paper_white: 200.0,
        use_bare: false,
        hud_threshold: 0.03,
        render: [W as f32, H as f32],
        near,
        far: 1e9,
        inverted: true,
        hud_z: 2.5,
        src_tan,
        axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        fill: 0.0,
        picture: [W as f32, H as f32],
        hud_apart: false,
        has_ui: false,
        whole_hud: false,
        nearest: 0.0,
        crosshair: None,
    };
    let mut view = View::new(&g.device, &g.queue, format).unwrap();
    for origin in [[0.032, 0.0, 0.0], [-0.032, 0.01, 0.0], [0.05, 0.02, 0.03]] {
        let out = target(&g, format);
        let eye = Eye {
            rect: [0, 0, W, H],
            tan: [-src_tan[0], src_tan[0], src_tan[1], -src_tan[1]],
            rows: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            origin,
            overlay: false,
        };
        view.draw(&picture, &common, &out, &[eye], 0, None).unwrap();
        view.idle();
        let pixels = read(&g, &out);
        let want = format!(
            "{}{}{}{}",
            "r".repeat(32),
            "b".repeat(8),
            "g".repeat(2),
            "b".repeat(22)
        );
        for y in [4, H / 2, H - 4] {
            let seen = row(&pixels, y);
            let off = seen
                .chars()
                .zip(want.chars())
                .filter(|(a, b)| a != b)
                .count();
            assert!(off <= 1, "eye at {origin:?}, row {y}:\n{seen}\n{want}");
        }
    }
}

/// The title's depth at half the picture's size, its edges off the
/// picture's by a pixel: the picture's distances follow the colour's edges
/// (a pixel of the wall beside a post is the wall's distance, a pixel of
/// the post the post's), and a surface's distance runs smoothly between
/// the depth's pixels.
#[test]
#[ignore = "requires a D3D12 GPU"]
fn the_distances_follow_the_pictures_edges() {
    let Some(g) = gpu() else { return };
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let (rw, rh) = (W / 2, H / 2);
    let picture_texture = target(&g, format);
    // Wall: red left, green right; post, blue, over 29..=36.
    paint(
        &g,
        &picture_texture,
        format,
        &[
            ([1.0, 0.0, 0.0, 1.0], rect(0, 0, W / 2, H)),
            ([0.0, 1.0, 0.0, 1.0], rect(W / 2, 0, W, H)),
            ([0.0, 0.0, 1.0, 1.0], rect(29, 0, 37, H)),
        ],
    );
    let near = 0.1f32;
    let depth_texture = committed(&g.device, (rw, rh), DXGI_FORMAT_R32_FLOAT).unwrap();
    // The post's depth over the depth's pixels 14..=17: the picture's
    // 28..=35, a pixel left of the colour's.
    paint(
        &g,
        &depth_texture,
        DXGI_FORMAT_R32_FLOAT,
        &[
            ([near / 10.0, 0.0, 0.0, 0.0], rect(0, 0, rw, rh)),
            ([near / 0.5, 0.0, 0.0, 0.0], rect(14, 0, 18, rh)),
        ],
    );
    let picture = Picture {
        texture: picture_texture,
        width: W,
        height: H,
        format,
        bare: None,
        interface: None,
        depth: Some(DepthView {
            texture: depth_texture,
            view_format: DXGI_FORMAT_R32_FLOAT,
        }),
        frame: None,
        serial: 1,
    };
    let src_tan = [1.0, 0.5];
    let common = Common {
        mode: 0,
        paper_white: 200.0,
        use_bare: false,
        hud_threshold: 0.03,
        render: [rw as f32, rh as f32],
        near,
        far: 1e9,
        inverted: true,
        hud_z: 2.5,
        src_tan,
        axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        fill: 0.0,
        picture: [W as f32, H as f32],
        hud_apart: false,
        has_ui: false,
        whole_hud: false,
        nearest: 0.0,
        crosshair: None,
    };
    let mut view = View::new(&g.device, &g.queue, format).unwrap();
    let out = target(&g, format);
    let eye = Eye {
        rect: [0, 0, W, H],
        tan: [-src_tan[0], src_tan[0], src_tan[1], -src_tan[1]],
        rows: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        origin: [0.0; 3],
        overlay: false,
    };
    view.draw(&picture, &common, &out, &[eye], 0, None).unwrap();
    view.idle();
    let zmap = view.zmap[0].clone().unwrap().0;
    let distances: Vec<f32> = read_sized(&g, &zmap, W, H, DXGI_FORMAT_R32_FLOAT)
        .into_iter()
        .map(f32::from_le_bytes)
        .collect();
    let at = |x: u32| distances[((H / 2) * W + x) as usize];
    let shown: Vec<String> = (24..42).map(|x| format!("{x}:{:.2}", at(x))).collect();
    let shown = shown.join(" ");
    assert!(
        (at(28) - 10.0).abs() < 0.5,
        "the wall beside the post: {shown}"
    );
    for x in 29..=36 {
        assert!((at(x) - 0.5).abs() < 0.05, "the post at {x}: {shown}");
    }
    assert!((at(37) - 10.0).abs() < 0.5, "the wall right of it: {shown}");
    assert!(
        (at(20) - 10.0).abs() < 0.5 && (at(45) - 10.0).abs() < 0.5,
        "{shown}"
    );
}

/// A picture over a grey scene (`bare_rects` painted over it first, then
/// `rects` for the picture), with the title's interface texture if
/// `ui_rects` is some, drawn with the interface apart: the panel and the
/// scene, as an eye where the camera was sees it.
fn panel_and_scene(
    bare_rects: &[([f32; 4], RECT)],
    rects: &[([f32; 4], RECT)],
    ui_rects: Option<&[([f32; 4], RECT)]>,
) -> Option<(Vec<[u8; 4]>, Vec<[u8; 4]>)> {
    panel_and_scene_aimed(bare_rects, rects, ui_rects, None)
}

/// As [`panel_and_scene`], with the controller's ray (`crosshair`).
fn panel_and_scene_aimed(
    bare_rects: &[([f32; 4], RECT)],
    rects: &[([f32; 4], RECT)],
    ui_rects: Option<&[([f32; 4], RECT)]>,
    crosshair: Option<([f32; 3], [f32; 3])>,
) -> Option<(Vec<[u8; 4]>, Vec<[u8; 4]>)> {
    let g = gpu()?;
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let grey = ([0.5, 0.5, 0.5, 1.0], rect(0, 0, W, H));
    let bare_texture = target(&g, format);
    let mut under = vec![grey];
    under.extend_from_slice(bare_rects);
    paint(&g, &bare_texture, format, &under);
    let picture_texture = target(&g, format);
    let mut over = under.clone();
    over.extend_from_slice(rects);
    paint(&g, &picture_texture, format, &over);
    let interface = ui_rects.map(|ui_rects| {
        let texture = target(&g, format);
        let mut all = vec![([0.0, 0.0, 0.0, 0.0], rect(0, 0, W, H))];
        all.extend_from_slice(ui_rects);
        paint(&g, &texture, format, &all);
        (texture, format)
    });
    let depth_texture = target(&g, DXGI_FORMAT_R32_FLOAT);
    paint(
        &g,
        &depth_texture,
        DXGI_FORMAT_R32_FLOAT,
        &[([0.01, 0.0, 0.0, 0.0], rect(0, 0, W, H))],
    );
    let picture = Picture {
        texture: picture_texture,
        width: W,
        height: H,
        format,
        bare: Some(bare_texture),
        interface,
        depth: Some(DepthView {
            texture: depth_texture,
            view_format: DXGI_FORMAT_R32_FLOAT,
        }),
        frame: None,
        serial: 1,
    };
    let src_tan = [1.0, 0.5];
    let common = Common {
        mode: 0,
        paper_white: 200.0,
        use_bare: true,
        hud_threshold: 0.03,
        render: [W as f32, H as f32],
        near: 0.1,
        far: 1e9,
        inverted: true,
        hud_z: 2.5,
        src_tan,
        axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        fill: 0.0,
        picture: [W as f32, H as f32],
        hud_apart: true,
        has_ui: false,
        whole_hud: false,
        nearest: 0.0,
        crosshair,
    };
    let eye = Eye {
        rect: [0, 0, W, H],
        tan: [-src_tan[0], src_tan[0], src_tan[1], -src_tan[1]],
        rows: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        origin: [0.0, 0.0, 0.0],
        overlay: false,
    };
    let mut view = View::new(&g.device, &g.queue, format).unwrap();
    let out = target(&g, format);
    let panel = target(&g, format);
    view.draw(&picture, &common, &out, &[eye], 0, Some((&panel, (W, H))))
        .unwrap();
    view.idle();
    Some((read(&g, &panel), read(&g, &out)))
}

fn near(p: [u8; 4], want: [u8; 4]) -> bool {
    p.iter().zip(want).all(|(&a, b)| a.abs_diff(b) <= 4)
}

fn pixel(pixels: &[[u8; 4]], x: u32, y: u32) -> [u8; 4] {
    pixels[(y * W + x) as usize]
}

/// Grey, linear 0.5 in sRGB.
const GREY: [u8; 4] = [55, 55, 55, 255];
const CLEAR: [u8; 4] = [0, 0, 0, 0];

#[test]
#[ignore = "requires a D3D12 GPU"]
fn the_corners_go_to_the_panel_and_marks_on_the_world_stay() {
    // Opaque white in the top left corner, half-clear black in the bottom
    // left, a white mark in the middle.
    let Some((hud, scene)) = panel_and_scene(
        &[],
        &[
            ([1.0, 1.0, 1.0, 1.0], rect(0, 0, 8, 4)),
            ([0.25, 0.25, 0.25, 1.0], rect(0, 28, 10, 32)),
            ([1.0, 1.0, 1.0, 1.0], rect(28, 12, 36, 20)),
        ],
        None,
    ) else {
        return;
    };
    for (x, y, want) in [
        (4, 2, [255, 255, 255, 255]),
        (5, 30, [0, 0, 0, 128]),
        (32, 16, CLEAR),
        (20, 16, CLEAR),
    ] {
        let p = pixel(&hud, x, y);
        assert!(near(p, want), "panel at {x},{y}: {p:?}, not {want:?}");
    }
    for (x, y, want) in [
        (4, 2, GREY),
        (5, 30, GREY),
        (32, 16, [255, 255, 255, 255]),
        (20, 16, GREY),
    ] {
        let p = pixel(&scene, x, y);
        assert!(near(p, want), "scene at {x},{y}: {p:?}, not {want:?}");
    }
}

#[test]
#[ignore = "requires a D3D12 GPU"]
fn the_crosshair_goes_where_the_controller_points() {
    // A white crosshair in the picture's middle; the controller, at the
    // camera, points at the pixel (48, 8) of the wall 10 m off: there,
    // drawn a quarter of its size (one pixel).
    let (x, y) = (48.5 / W as f32, 8.5 / H as f32);
    let along = [(x - 0.5) * 2.0 * 1.0, (0.5 - y) * 2.0 * 0.5, -1.0];
    let Some((_, scene)) = panel_and_scene_aimed(
        &[],
        &[([1.0, 1.0, 1.0, 1.0], rect(30, 14, 34, 18))],
        None,
        Some(([0.0, 0.0, 0.0], along)),
    ) else {
        return;
    };
    for (x, y, want) in [
        (48, 8, [255, 255, 255, 255]),
        (49, 8, GREY),
        (32, 16, GREY),
        (31, 15, GREY),
        (40, 8, GREY),
    ] {
        let p = pixel(&scene, x, y);
        assert!(near(p, want), "scene at {x},{y}: {p:?}, not {want:?}");
    }
    // Without the controller steering, it stays in the middle.
    let Some((_, scene)) =
        panel_and_scene(&[], &[([1.0, 1.0, 1.0, 1.0], rect(31, 15, 33, 17))], None)
    else {
        return;
    };
    let p = pixel(&scene, 32, 16);
    assert!(near(p, [255, 255, 255, 255]), "unsteered: {p:?}");
    let p = pixel(&scene, 48, 8);
    assert!(near(p, GREY), "unsteered at 48,8: {p:?}");
}

#[test]
#[ignore = "requires a D3D12 GPU"]
fn a_menu_over_the_middle_goes_to_the_panel_whole() {
    let Some((hud, scene)) =
        panel_and_scene(&[], &[([0.25, 0.25, 0.25, 1.0], rect(8, 4, 56, 28))], None)
    else {
        return;
    };
    let p = pixel(&hud, 32, 16);
    assert!(near(p, [0, 0, 0, 128]), "panel: {p:?}");
    let p = pixel(&scene, 32, 16);
    assert!(near(p, GREY), "scene: {p:?}");
}

#[test]
#[ignore = "requires a D3D12 GPU"]
fn the_titles_interface_texture_fills_what_the_picture_cannot_show() {
    // White text over white sky at the left edge: the picture is the same
    // with and without it, but the title's interface texture has it. At the
    // right edge, something white the interface texture lacks: from the
    // picture.
    let Some((hud, _)) = panel_and_scene(
        &[([1.0, 1.0, 1.0, 1.0], rect(0, 0, 8, H))],
        &[([1.0, 1.0, 1.0, 1.0], rect(56, 0, 64, 8))],
        Some(&[([1.0, 1.0, 1.0, 1.0], rect(0, 8, 8, 16))]),
    ) else {
        return;
    };
    for (x, y, want) in [
        (4, 12, [255, 255, 255, 255]),
        (4, 24, CLEAR),
        (60, 4, [255, 255, 255, 255]),
        (60, 20, CLEAR),
    ] {
        let p = pixel(&hud, x, y);
        assert!(near(p, want), "panel at {x},{y}: {p:?}, not {want:?}");
    }
}

/// One picture of [`pictures_seen`]: its number, and rectangles across
/// its whole height (left, width, distance, colour; later ones over
/// earlier ones).
type Strips<'a> = (u64, &'a [(u32, u32, f32, [f32; 4])]);

/// Pictures 2048 pixels across (a real one's width, 64 high), drawn in
/// turn by one view (with its panorama, `fill`), each seen by an eye
/// `half` to the camera's right: the last one's middle row, as [`what`]
/// tells each pixel.
fn pictures_seen(pictures: &[Strips], fill: f32, half: f32) -> Option<String> {
    let (w, h) = (2048u32, 64u32);
    let src_tan = [1.0f32, h as f32 / w as f32];
    let eye = Eye {
        rect: [0, 0, w, h],
        tan: [-src_tan[0], src_tan[0], src_tan[1], -src_tan[1]],
        rows: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        origin: [half, 0.0, 0.0],
        overlay: false,
    };
    strips_seen(pictures, |c| c.fill = fill, eye)
}

/// [`pictures_seen`]'s pictures, with the draw's constants as `tune` makes
/// them, seen by `eye`.
fn strips_seen(pictures: &[Strips], tune: impl Fn(&mut Common), eye: Eye) -> Option<String> {
    Some(strips_row(pictures, tune, eye)?.into_iter().map(what).collect())
}

/// [`strips_seen`]'s middle row, each pixel as it is.
fn strips_row(pictures: &[Strips], tune: impl Fn(&mut Common), eye: Eye) -> Option<Vec<[u8; 4]>> {
    let g = gpu()?;
    let (w, h) = (2048u32, 64u32);
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let near = 0.05f32;
    let src_tan = [1.0f32, h as f32 / w as f32];
    let mut common = Common {
        mode: 0,
        paper_white: 200.0,
        use_bare: false,
        hud_threshold: 0.03,
        render: [w as f32, h as f32],
        near,
        far: 1e9,
        inverted: true,
        hud_z: 2.5,
        src_tan,
        axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        fill: 0.0,
        picture: [w as f32, h as f32],
        hud_apart: false,
        has_ui: false,
        whole_hud: false,
        nearest: 0.0,
        crosshair: None,
    };
    tune(&mut common);
    let mut view = View::new(&g.device, &g.queue, format).unwrap();
    let out = committed(&g.device, (w, h), format).unwrap();
    for &(serial, strips) in pictures {
        let picture_texture = committed(&g.device, (w, h), format).unwrap();
        let depth_texture = committed(&g.device, (w, h), DXGI_FORMAT_R32_FLOAT).unwrap();
        let colours: Vec<_> = strips.iter().map(|&(l, n, _, c)| (c, rect(l, 0, l + n, h))).collect();
        let depths: Vec<_> =
            strips.iter().map(|&(l, n, z, _)| ([near / z, 0.0, 0.0, 0.0], rect(l, 0, l + n, h))).collect();
        paint(&g, &picture_texture, format, &colours);
        paint(&g, &depth_texture, DXGI_FORMAT_R32_FLOAT, &depths);
        let picture = Picture {
            texture: picture_texture,
            width: w,
            height: h,
            format,
            bare: None,
            interface: None,
            depth: Some(DepthView { texture: depth_texture, view_format: DXGI_FORMAT_R32_FLOAT }),
            frame: None,
            serial,
        };
        view.draw(&picture, &common, &out, &[eye], 0, None).unwrap();
        view.idle();
    }
    let pixels = read_sized(&g, &out, w, h, format);
    Some((0..w).map(|x| pixels[((h / 2) * w + x) as usize]).collect())
}

/// [`pictures_seen`] of one picture: a wall 10 m away, red on its left half
/// and `right` on its right, with `things` in front.
fn near_things_seen(right: [f32; 4], things: &[(u32, u32, f32, [f32; 4])], half: f32) -> Option<String> {
    let mut strips = vec![(0u32, 1024u32, 10.0f32, [1.0, 0.0, 0.0, 1.0]), (1024, 1024, 10.0, right)];
    strips.extend_from_slice(things);
    pictures_seen(&[(1, &strips)], 0.0, half)
}

/// Where an eye `half` to the camera's right sees a point `z` away that the
/// camera sees at pixel `x` of [`near_things_seen`]'s picture.
fn parallaxed(x: f32, z: f32, half: f32) -> f32 {
    x - half / z / 2.0 * 2048.0
}

const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
const BLACK: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// Near things at a real picture's width (a gun or hand a few tenths of a
/// metre off, thin parts a few pixels wide, against a wall 10 m away), seen
/// by an eye an eye's half-spacing from the camera: each stays as wide as
/// it is, moved by its own distance's parallax, its edges where they are.
#[test]
#[ignore = "requires a D3D12 GPU"]
fn thin_near_things_stay_whole_and_in_place() {
    let things: Vec<(u32, u32, f32, [f32; 4])> =
        [(300, 2, 0.3), (500, 4, 0.3), (700, 3, 0.5), (900, 8, 0.4), (1200, 2, 0.8), (1500, 40, 0.35)]
            .iter()
            .map(|&(l, n, z)| (l, n, z, BLUE))
            .collect();
    let half = 0.0224f32;
    let Some(seen) = near_things_seen([0.0, 1.0, 0.0, 1.0], &things, half) else { return };
    for &(l, n, z, _) in &things {
        let at = parallaxed(l as f32, z, half);
        let lo = (at - 12.0).max(0.0) as usize;
        let hi = (at + n as f32 + 12.0) as usize;
        let span = &seen[lo..hi];
        let blue = span.chars().filter(|&c| c == 'b').count();
        let first = span.find('b').map(|i| (lo + i) as f32 - at);
        // As wide as it is, where its parallax puts it (to the nearest
        // pixel), its edges not blended with the wall beside them.
        assert_eq!(blue, n as usize, "{n} px at {z} m: {span}");
        assert!(first.is_some_and(|f| f.abs() <= 0.5), "{n} px at {z} m: starts {first:?} px off: {span}");
        assert!(!span.contains('?'), "{n} px at {z} m, blended edges: {span}");
    }
    let stray = seen.chars().filter(|&c| c == 'b').count();
    assert_eq!(stray, things.iter().map(|t| t.1 as usize).sum::<usize>(), "blue beyond the things' own: {seen}");
}

/// A near thing over another a few centimetres behind it (a gun held in a
/// hand): what each eye sees of the hand beside the gun, which the camera
/// did not, is not the gun's edge stretched over it; the gun stays its
/// width, in either eye.
#[test]
#[ignore = "requires a D3D12 GPU"]
fn a_near_thing_over_another_keeps_its_edges() {
    let things = [(900u32, 400u32, 0.40f32, BLACK), (1050, 100, 0.35, BLUE)];
    for half in [0.0224f32, -0.0224] {
        let Some(seen) = near_things_seen([1.0, 0.0, 0.0, 1.0], &things, half) else { return };
        let blue = seen.chars().filter(|&c| c == 'b').count();
        let gun = parallaxed(1050.0, 0.35, half);
        let hand = (parallaxed(900.0, 0.40, half), parallaxed(1300.0, 0.40, half));
        let span = &seen[(hand.0 - 4.0) as usize..(hand.1 + 4.0) as usize];
        assert_eq!(blue, 100, "eye at {half}: the gun {blue} px wide, not 100: {span}");
        let first = seen.find('b').map(|i| i as f32 - gun);
        assert!(first.is_some_and(|f| f.abs() <= 0.5), "eye at {half}: gun {first:?} px off: {span}");
        let inside = &seen[hand.0.ceil() as usize + 1..hand.1.floor() as usize - 1];
        assert!(inside.chars().all(|c| c == 'k' || c == 'b'), "eye at {half}, over the hand: {span}");
    }
}

/// A near thing's edge as a title draws it: the far surface's pixels
/// just beside it carry some of its colour (here two, wholly). Where the
/// eye sees past the edge, they are not left as a line of the near thing's
/// colour where the gap ends: the gap and they are the far surface's.
#[test]
#[ignore = "requires a D3D12 GPU"]
fn the_near_things_colour_beside_its_edge_leaves_no_line_past_the_gap() {
    const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
    let half = 0.0224f32;
    // The post, and two pixels of its colour on the wall right of it.
    let strips = [(0u32, 2048u32, 10.0f32, GREEN), (1000, 100, 0.5, BLACK), (1100, 2, 10.0, BLACK)];
    let Some(seen) = pictures_seen(&[(1, &strips)], 0.0, half) else { return };
    let post = parallaxed(1100.0, 0.5, half).ceil() as usize + 1;
    let span = &seen[post..post + 80];
    assert!(span.chars().all(|c| c == 'g'), "right of the post, the wall alone: {span}");
    // (Short of the picture's right edge, past which the eye sees nothing.)
    let black = seen[..2000].chars().filter(|&c| c == 'k').count();
    assert!(black <= 101, "the post {black} px wide, not 100: {}", &seen[post - 120..post + 10]);
}

/// `screen` in 3D, drawn as `immersive` is: each eye a camera beside the
/// picture's with its view moved across, so that a point `z` away stands
/// `a / z - b` pixels to the side (left eye: to the right), and none more
/// than 6% of the width in front. A post 2 m away (convergence 5 m) keeps
/// its width at its place, the gap it opens beside it is the wall's, and a
/// nearer post goes no farther in front than the limit.
#[test]
#[ignore = "requires a D3D12 GPU"]
fn the_screens_eyes_move_points_by_their_depth_and_keep_edges() {
    const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
    const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
    let width = 2048.0f32;
    let convergence = 5.0;
    let (a, b, most) = super::super::screen_shifts(width, 1.0, convergence);
    let nearest = a / (most + b);
    let strips = [
        (0u32, 1024u32, 10.0f32, RED),
        (1024, 1024, 10.0, GREEN),
        (600, 100, 2.0, BLUE),
        (1400, 60, 0.4, BLACK),
    ];
    for sign in [1.0f32, -1.0] {
        let tan = [1.0f32, 64.0 / width];
        let (x, moved) = super::super::screen_eye(sign, a, b, width, tan[0]);
        let eye = Eye {
            rect: [0, 0, 2048, 64],
            tan: [-tan[0] + moved, tan[0] + moved, tan[1], -tan[1]],
            rows: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            origin: [x, 0.0, 0.0],
            overlay: false,
        };
        let Some(seen) = strips_seen(
            &[(1, &strips)],
            |c| {
                c.hud_z = convergence;
                c.nearest = nearest;
            },
            eye,
        ) else {
            return;
        };
        let shift = |z: f32| sign * (a / z.max(nearest) - b);
        // The post 2 m away: 100 px, where its shift puts it.
        let at = 600.0 + shift(2.0);
        let blue = seen.chars().filter(|&c| c == 'b').count();
        let first = seen.find('b').map(|i| i as f32 - at);
        assert_eq!(blue, 100, "eye {sign}: {}", &seen[500..800]);
        assert!(first.is_some_and(|f| f.abs() <= 0.5), "eye {sign}: post {first:?} px off: {}", &seen[500..800]);
        // Beside it, the gap it opens: the wall, red (no blue stretched
        // into it).
        let wall = 600.0 + shift(10.0);
        let gap = if sign > 0.0 { (wall as usize + 2, at as usize - 1) } else { ((at + 100.0) as usize + 1, (wall + 100.0) as usize - 2) };
        assert!(seen[gap.0..gap.1].chars().all(|c| c == 'r'), "eye {sign}, the gap: {}", &seen[500..800]);
        // The post 0.4 m away no farther in front than the limit.
        let at = 1400.0 + shift(0.4);
        assert!((at - 1400.0).abs() <= most + 0.5);
        let first = seen[1200..].find('k').map(|i| (1200 + i) as f32 - at);
        assert!(first.is_some_and(|f| f.abs() <= 0.5), "eye {sign}: near post {first:?} px off: {}", &seen[1200..1700]);
    }
}

/// Far things against what is farther behind them (a post 100 m away
/// before a wall at 200 m): the eye sees them barely apart (a tenth of a
/// pixel), so their edges are drawn as smoothly as the picture has them,
/// moved a fraction of a pixel and blended between its pixels, not held to
/// whole pixels (jagged), nor filled from beside them.
#[test]
#[ignore = "requires a D3D12 GPU"]
fn far_edges_stay_as_smooth_as_the_picture() {
    const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
    let strips = [(0u32, 2048u32, 200.0f32, RED), (1000, 100, 100.0, BLUE)];
    let (w, h) = (2048.0f32, 64.0f32);
    let tan = [1.0f32, h / w];
    // Each eye a little to the side, and leaning: its points moved by
    // about a quarter of a pixel.
    for x in [0.0224f32, -0.0224, 0.05] {
        let eye = Eye {
            rect: [0, 0, 2048, 64],
            tan: [-tan[0], tan[0], tan[1], -tan[1]],
            rows: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            origin: [x, 0.0, 0.0],
            overlay: false,
        };
        let Some(row) = strips_row(&[(1, &strips)], |_| {}, eye) else { return };
        // Each edge: one pixel part red and part blue, as the picture's
        // pixels blended a fraction of a pixel off them.
        for edge in [1000usize, 1100] {
            let around: Vec<[u8; 4]> = row[edge - 3..edge + 3].to_vec();
            // (Light as it is, not encoded: a tenth of the way to blue is
            // a few hundredths of its light.)
            let blended = around.iter().filter(|p| p[0] > 0 && p[2] > 0).count();
            assert_eq!(blended, 1, "eye at {x}, edge at {edge}: {around:?}");
        }
    }
}
