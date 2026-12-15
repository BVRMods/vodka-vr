//! The controllers in the headset, and the pointer's beam: while the
//! screen shows (`screen`, and `immersive`'s menus, map and cut scenes),
//! each tracked controller is drawn where it is, a plain stand-in, and the
//! right one's beam (`pointer`) out to where it meets the screen, with a
//! dot there, while the pointer is in use (the map).
//!
//! Drawn with depth into a swapchain of their own, both eyes side by side,
//! at each eye's pose and field of view, and shown over the screen,
//! see-through where nothing is drawn (premultiplied), as one quad to an
//! eye fixed to the head and filling that eye's view ([`eye_quad`]): a
//! runtime may put any quad or cylinder layer (the screen) over a
//! projection layer, whatever their order (SteamVR does). Every shape is a
//! box or a stretched ball ([`Piece`]).

use windows::Win32::Foundation::{CloseHandle, HANDLE, RECT};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::Interface;

use openxr as xr;

use super::{head, pointer};

const SOURCE: &str = r#"
cbuffer Piece : register(b0) {
    float4x4 mvp;
    float4 axis_x;
    float4 axis_y;
    float4 axis_z;
    float4 color;
    float4 glow;
};
static const float3 NORMALS[6] = {
    float3(1, 0, 0), float3(-1, 0, 0), float3(0, 1, 0),
    float3(0, -1, 0), float3(0, 0, 1), float3(0, 0, -1)
};
static const float2 CORNERS[6] = {
    float2(-1, -1), float2(1, -1), float2(1, 1),
    float2(-1, -1), float2(1, 1), float2(-1, 1)
};
struct Point {
    float4 at : SV_Position;
    float3 normal : NORMAL;
    float2 q : TEXCOORD0;
};
static const uint RINGS = 12;
static const uint SEGMENTS = 16;
Point box(uint i : SV_VertexID) {
    float3 n;
    float3 p;
    float2 q;
    if (glow.y > 0.5) {
        // A ball: rings from top to bottom, segments around.
        uint quad = i / 6;
        float2 c = CORNERS[i % 6] * 0.5 + 0.5;
        float theta = 3.14159265 * (float(quad / SEGMENTS) + c.y) / float(RINGS);
        float phi = 6.28318531 * (float(quad % SEGMENTS) + c.x) / float(SEGMENTS);
        n = float3(sin(theta) * cos(phi), cos(theta), sin(theta) * sin(phi));
        p = n * 0.5;
        q = float2(0.0, 0.0);
    } else {
        n = NORMALS[i / 6];
        float3 t = abs(n.x) > 0.5 ? float3(0, 1, 0) : float3(1, 0, 0);
        float3 b = cross(n, t);
        q = CORNERS[i % 6];
        p = (n + t * q.x + b * q.y) * 0.5;
    }
    Point o;
    o.at = mul(mvp, float4(p, 1.0));
    o.normal = n;
    o.q = q;
    return o;
}
float4 lit(Point p) : SV_Target {
    // The normal of the stretched shape: through its size, then turned.
    float3 size = max(float3(axis_x.w, axis_y.w, axis_z.w), 1e-4);
    float3 m = p.normal / size;
    float3 n = normalize(axis_x.xyz * m.x + axis_y.xyz * m.y + axis_z.xyz * m.z);
    float diffuse = saturate(dot(n, normalize(float3(0.3, 1.0, 0.4))));
    float edge = max(abs(p.q.x), abs(p.q.y));
    float rim = smoothstep(0.8, 1.0, edge) * 0.12;
    float3 shaded = color.rgb * (0.3 + 0.7 * diffuse) + rim;
    float3 rgb = lerp(shaded, color.rgb, glow.x);
    return float4(rgb * color.a, color.a);
}
"#;

/// One box (or ball, `round`): where it stands (its centre and turn, in
/// the room), its size (metres along its own x, y, z), its colour (linear,
/// with how opaque), and how much it glows rather than is lit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Piece {
    pub pose: xr::Posef,
    pub size: [f32; 3],
    pub color: [f32; 4],
    pub glow: f32,
    pub round: bool,
}

impl Piece {
    fn rounded(self) -> Piece {
        Piece {
            round: true,
            ..self
        }
    }

    /// The vertices it is drawn with.
    fn vertices(&self) -> u32 {
        if self.round { RINGS * SEGMENTS * 6 } else { 36 }
    }
}

/// A ball's rings and segments, as the shader has them.
const RINGS: u32 = 12;
const SEGMENTS: u32 = 16;

/// A piece at `offset` (metres along `on`'s right, up, back) and turned by
/// `turn` against `on`.
fn piece_on(
    on: xr::Posef,
    offset: [f32; 3],
    turn: xr::Quaternionf,
    size: [f32; 3],
    color: [f32; 4],
    glow: f32,
) -> Piece {
    let local = xr::Posef {
        orientation: turn,
        position: xr::Vector3f {
            x: offset[0],
            y: offset[1],
            z: offset[2],
        },
    };
    Piece {
        pose: pointer::in_room(on, local),
        size,
        color,
        glow,
        round: false,
    }
}

fn about_x(angle: f32) -> xr::Quaternionf {
    let (s, c) = ((angle * 0.5).sin(), (angle * 0.5).cos());
    xr::Quaternionf {
        x: s,
        y: 0.0,
        z: 0.0,
        w: c,
    }
}

/// A controller held at `aim` (its pointing pose): one stretched ball
/// along it, angled down a little, back from the tip, grey and
/// see-through.
pub(crate) fn controller(aim: xr::Posef) -> Vec<Piece> {
    vec![
        piece_on(
            aim,
            [0.0, -0.02, 0.045],
            about_x(0.3),
            [0.045, 0.05, 0.13],
            [0.06, 0.06, 0.065, 0.85],
            0.0,
        )
        .rounded(),
    ]
}

/// The pointer's beam from `aim`, `length` metres out (`hit`: to the
/// screen; else fainter).
pub(crate) fn beam(aim: xr::Posef, length: f32, hit: bool) -> Vec<Piece> {
    let level = xr::Quaternionf::IDENTITY;
    let color = if hit {
        [0.35, 0.75, 1.0, 0.75]
    } else {
        [0.35, 0.75, 1.0, 0.3]
    };
    let start = 0.02;
    let span = (length - start).max(0.0);
    vec![piece_on(
        aim,
        [0.0, 0.0, -start - span * 0.5],
        level,
        [0.003, 0.003, span],
        color,
        1.0,
    )]
}

type M4 = [[f32; 4]; 4];

fn mul(a: &M4, b: &M4) -> M4 {
    let mut m = [[0.0; 4]; 4];
    for (r, row) in m.iter_mut().enumerate() {
        for (c, v) in row.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[r][k] * b[k][c]).sum();
        }
    }
    m
}

/// The piece's box (a unit cube about its centre) to the room.
fn model(p: &Piece) -> M4 {
    let r = head::rows(p.pose.orientation);
    let t = p.pose.position;
    let at = [t.x, t.y, t.z];
    let mut m = [[0.0; 4]; 4];
    for i in 0..3 {
        for j in 0..3 {
            m[i][j] = r[i][j] * p.size[j];
        }
        m[i][3] = at[i];
    }
    m[3][3] = 1.0;
    m
}

/// The room to an eye at `pose`.
fn view(pose: xr::Posef) -> M4 {
    let r = head::rows(pose.orientation);
    let p = [pose.position.x, pose.position.y, pose.position.z];
    let mut m = [[0.0; 4]; 4];
    for i in 0..3 {
        for j in 0..3 {
            m[i][j] = r[j][i];
        }
        m[i][3] = -(0..3).map(|k| r[k][i] * p[k]).sum::<f32>();
    }
    m[3][3] = 1.0;
    m
}

const NEAR: f32 = 0.03;
const FAR: f32 = 100.0;

/// An eye's field of view to clip space (depth 0 near to 1 far).
fn projection(fov: xr::Fovf) -> M4 {
    let (l, r) = (fov.angle_left.tan(), fov.angle_right.tan());
    let (d, u) = (fov.angle_down.tan(), fov.angle_up.tan());
    let a = FAR / (NEAR - FAR);
    [
        [2.0 / (r - l), 0.0, (r + l) / (r - l), 0.0],
        [0.0, 2.0 / (u - d), (u + d) / (u - d), 0.0],
        [0.0, 0.0, a, a * NEAR],
        [0.0, 0.0, -1.0, 0.0],
    ]
}

/// Where the quad showing an eye's picture stands against the head, and its
/// size: `distance` metres ahead of the eye (`eye`, located against the
/// head), facing it and filling its field of view, so the picture drawn at
/// that eye's pose and field of view lies on it as it would on the eye.
pub(crate) fn eye_quad(eye: &xr::View, distance: f32) -> (xr::Posef, xr::Extent2Df) {
    let f = eye.fov;
    let (l, r) = (f.angle_left.tan(), f.angle_right.tan());
    let (d, u) = (f.angle_down.tan(), f.angle_up.tan());
    let pose = head::moved(
        eye.pose,
        [
            distance * (l + r) * 0.5,
            distance * (u + d) * 0.5,
            -distance,
        ],
    );
    let size = xr::Extent2Df {
        width: distance * (r - l),
        height: distance * (u - d),
    };
    (pose, size)
}

/// An eye's room-to-clip matrix.
pub(crate) fn eye_matrix(eye: &xr::View) -> M4 {
    mul(&projection(eye.fov), &view(eye.pose))
}

/// A piece's constants, as the shader's `Piece`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Constants {
    mvp: [f32; 16],
    axes: [[f32; 4]; 3],
    color: [f32; 4],
    glow: [f32; 4],
}
const CONSTANTS: u32 = (size_of::<Constants>() / 4) as u32;
const _: () = assert!(CONSTANTS == 36);

fn constants(eye: &M4, p: &Piece) -> Constants {
    let m = mul(eye, &model(p));
    let mut mvp = [0.0; 16];
    // The shader's matrices are column-major.
    for c in 0..4 {
        for r in 0..4 {
            mvp[c * 4 + r] = m[r][c];
        }
    }
    let rot = head::rows(p.pose.orientation);
    // Each turned axis, with the size along it (for the normals).
    let axis = |c: usize| [rot[0][c], rot[1][c], rot[2][c], p.size[c]];
    Constants {
        mvp,
        axes: [axis(0), axis(1), axis(2)],
        color: p.color,
        glow: [p.glow, if p.round { 1.0 } else { 0.0 }, 0.0, 0.0],
    }
}

const DEPTH_FORMAT: DXGI_FORMAT = DXGI_FORMAT_D32_FLOAT;

/// The drawing's D3D12 objects.
pub(crate) struct Models {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    sent: u64,
    event: HANDLE,
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
    targets: ID3D12DescriptorHeap,
    depths: ID3D12DescriptorHeap,
    depth: Option<(ID3D12Resource, (u32, u32))>,
    format: DXGI_FORMAT,
}

impl Models {
    pub(crate) fn new(
        device: &ID3D12Device,
        queue: &ID3D12CommandQueue,
        format: DXGI_FORMAT,
    ) -> windows::core::Result<Models> {
        use windows::core::s;
        let params = [D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: CONSTANTS,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        }];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let vs = crate::host::compile(SOURCE, s!("box"), s!("vs_5_1"))?;
        let ps = crate::host::compile(SOURCE, s!("lit"), s!("ps_5_1"))?;
        // SAFETY: descriptions point at live data through each call; the
        // blob's bytes are used before it is dropped.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(
                blob.GetBufferPointer().cast::<u8>(),
                blob.GetBufferSize(),
            );
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytes.as_ptr().cast(),
                BytecodeLength: bytes.len(),
            };
            let mut blending = D3D12_BLEND_DESC::default();
            blending.RenderTarget[0].RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
            let mut formats = [DXGI_FORMAT_UNKNOWN; 8];
            formats[0] = format;
            let pipeline: ID3D12PipelineState =
                device.CreateGraphicsPipelineState(&D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    VS: code(&vs[..]),
                    PS: code(&ps[..]),
                    BlendState: blending,
                    SampleMask: u32::MAX,
                    RasterizerState: D3D12_RASTERIZER_DESC {
                        FillMode: D3D12_FILL_MODE_SOLID,
                        CullMode: D3D12_CULL_MODE_NONE,
                        DepthClipEnable: true.into(),
                        ..Default::default()
                    },
                    DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
                        DepthEnable: true.into(),
                        DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
                        DepthFunc: D3D12_COMPARISON_FUNC_LESS,
                        ..Default::default()
                    },
                    DSVFormat: DEPTH_FORMAT,
                    PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                    NumRenderTargets: 1,
                    RTVFormats: formats,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    ..Default::default()
                })?;
            let heap = |kind| {
                device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: 1,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                    NodeMask: 0,
                })
            };
            let targets = heap(D3D12_DESCRIPTOR_HEAP_TYPE_RTV)?;
            let depths = heap(D3D12_DESCRIPTOR_HEAP_TYPE_DSV)?;
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
            list.Close()?;
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let event = CreateEventW(None, false, false, None)?;
            Ok(Models {
                device: device.clone(),
                queue: queue.clone(),
                allocator,
                list,
                fence,
                sent: 0,
                event,
                root,
                pipeline,
                targets,
                depths,
                depth: None,
                format,
            })
        }
    }

    /// Waits until the last draw has run.
    pub(crate) fn idle(&mut self) {
        // SAFETY: our fence and event.
        unsafe {
            if self.fence.GetCompletedValue() < self.sent
                && self
                    .fence
                    .SetEventOnCompletion(self.sent, self.event)
                    .is_ok()
            {
                WaitForSingleObject(self.event, 5000);
            }
        }
    }

    fn depth_for(&mut self, size: (u32, u32)) -> windows::core::Result<ID3D12Resource> {
        if let Some((d, at)) = &self.depth
            && *at == size
        {
            return Ok(d.clone());
        }
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: u64::from(size.0),
            Height: size.1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DEPTH_FORMAT,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
        };
        let clear = D3D12_CLEAR_VALUE {
            Format: DEPTH_FORMAT,
            Anonymous: D3D12_CLEAR_VALUE_0 {
                DepthStencil: D3D12_DEPTH_STENCIL_VALUE {
                    Depth: 1.0,
                    Stencil: 0,
                },
            },
        };
        let mut texture: Option<ID3D12Resource> = None;
        // SAFETY: plain resource creation with valid descriptions; a slot
        // of our own heap.
        unsafe {
            self.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_DEPTH_WRITE,
                Some(&clear),
                &mut texture,
            )?;
            let texture = texture.ok_or_else(windows::core::Error::empty)?;
            self.device.CreateDepthStencilView(
                &texture,
                None,
                self.depths.GetCPUDescriptorHandleForHeapStart(),
            );
            self.depth = Some((texture.clone(), size));
            Ok(texture)
        }
    }

    /// Draws `pieces` for both eyes (`eyes`: each one's room-to-clip
    /// matrix, the left in the image's left half) into `image`, a swapchain
    /// image `size` big in the render target state, and submits it.
    pub(crate) fn draw(
        &mut self,
        image: &ID3D12Resource,
        size: (u32, u32),
        eyes: &[M4; 2],
        pieces: &[Piece],
    ) -> windows::core::Result<()> {
        self.idle();
        // Kept in `self.depth` while the draw runs.
        let _ = self.depth_for(size)?;
        // SAFETY: our own list, allocator, heaps and pipeline; the image in
        // the render target state; the allocator's last list has run.
        unsafe {
            self.allocator.Reset()?;
            self.list.Reset(&self.allocator, &self.pipeline)?;
            let target_view = D3D12_RENDER_TARGET_VIEW_DESC {
                Format: self.format,
                ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_RTV {
                        MipSlice: 0,
                        PlaneSlice: 0,
                    },
                },
            };
            let target = self.targets.GetCPUDescriptorHandleForHeapStart();
            self.device
                .CreateRenderTargetView(image, Some(&target_view), target);
            let dsv = self.depths.GetCPUDescriptorHandleForHeapStart();
            let list = &self.list;
            list.ClearRenderTargetView(target, &[0.0, 0.0, 0.0, 0.0], None);
            list.ClearDepthStencilView(dsv, D3D12_CLEAR_FLAG_DEPTH, 1.0, 0, None);
            list.SetGraphicsRootSignature(&self.root);
            list.OMSetRenderTargets(1, Some(&target), false, Some(&dsv));
            list.IASetPrimitiveTopology(
                windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4),
            );
            let half = size.0 / 2;
            for (e, eye) in eyes.iter().enumerate() {
                let x = e as u32 * half;
                list.RSSetViewports(&[D3D12_VIEWPORT {
                    TopLeftX: x as f32,
                    TopLeftY: 0.0,
                    Width: half as f32,
                    Height: size.1 as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                }]);
                list.RSSetScissorRects(&[RECT {
                    left: x as i32,
                    top: 0,
                    right: (x + half) as i32,
                    bottom: size.1 as i32,
                }]);
                for p in pieces {
                    let c = constants(eye, p);
                    list.SetGraphicsRoot32BitConstants(
                        0,
                        CONSTANTS,
                        std::ptr::from_ref(&c).cast(),
                        0,
                    );
                    list.DrawInstanced(p.vertices(), 1, 0, 0);
                }
            }
            list.Close()?;
            self.queue
                .ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>()?)]);
            self.sent += 1;
            self.queue.Signal(&self.fence, self.sent)?;
        }
        Ok(())
    }
}

impl Drop for Models {
    fn drop(&mut self) {
        self.idle();
        // SAFETY: our own event.
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(m: &M4, p: [f32; 3]) -> [f32; 3] {
        let v = [p[0], p[1], p[2], 1.0];
        let o: Vec<f32> = (0..4)
            .map(|r| (0..4).map(|c| m[r][c] * v[c]).sum())
            .collect();
        [o[0] / o[3], o[1] / o[3], o[2] / o[3]]
    }

    #[test]
    fn the_controllers_draws_compile() {
        use windows::core::s;
        crate::host::compile(SOURCE, s!("box"), s!("vs_5_1")).expect("vertex shader");
        crate::host::compile(SOURCE, s!("lit"), s!("ps_5_1")).expect("pixel shader");
    }

    #[test]
    fn a_point_ahead_of_an_eye_lands_in_its_middle_at_depth_between_0_and_1() {
        let fov = xr::Fovf {
            angle_left: -0.8,
            angle_right: 0.8,
            angle_up: 0.8,
            angle_down: -0.8,
        };
        let eye = xr::View {
            pose: xr::Posef {
                orientation: xr::Quaternionf::IDENTITY,
                position: xr::Vector3f {
                    x: 0.0,
                    y: 1.6,
                    z: 0.0,
                },
            },
            fov,
        };
        let m = eye_matrix(&eye);
        let ahead = apply(&m, [0.0, 1.6, -2.0]);
        assert!(ahead[0].abs() < 1e-4 && ahead[1].abs() < 1e-4, "{ahead:?}");
        assert!(ahead[2] > 0.0 && ahead[2] < 1.0, "{ahead:?}");
        // Up and right of the eye: up and right on the picture.
        let up_right = apply(&m, [0.5, 2.1, -2.0]);
        assert!(up_right[0] > 0.0 && up_right[1] > 0.0, "{up_right:?}");
        // Nearer is less deep.
        assert!(apply(&m, [0.0, 1.6, -1.0])[2] < ahead[2]);
    }

    #[test]
    fn an_eyes_quad_fills_its_view() {
        let fov = xr::Fovf {
            angle_left: -0.9,
            angle_right: 0.7,
            angle_up: 0.8,
            angle_down: -0.85,
        };
        let eye = xr::View {
            pose: xr::Posef {
                orientation: xr::Quaternionf::IDENTITY,
                position: xr::Vector3f {
                    x: -0.032,
                    y: 0.0,
                    z: 0.0,
                },
            },
            fov,
        };
        let (pose, size) = eye_quad(&eye, 1.0);
        let p = pose.position;
        // Its left edge is on the eye's left edge, its top on its top.
        let left = (p.x - size.width / 2.0 - eye.pose.position.x) / -p.z;
        let top = (p.y + size.height / 2.0) / -p.z;
        assert!((left - fov.angle_left.tan()).abs() < 1e-4, "{left}");
        assert!((top - fov.angle_up.tan()).abs() < 1e-4, "{top}");
        assert!((p.z + 1.0).abs() < 1e-5);
    }

    #[test]
    fn the_beam_reaches_the_screen_and_the_controller_stays_in_hand() {
        let aim = xr::Posef {
            orientation: xr::Quaternionf::IDENTITY,
            position: xr::Vector3f {
                x: 0.2,
                y: 1.0,
                z: -0.3,
            },
        };
        let line = beam(aim, 2.0, true)[0];
        // From just ahead of the controller to 2 m out.
        let far_end = line.pose.position.z - line.size[2] / 2.0;
        assert!((far_end - (-2.3)).abs() < 1e-4 && (line.pose.position.x - 0.2).abs() < 1e-4);
        assert_eq!(beam(aim, 2.0, false).len(), 1);
        for p in controller(aim) {
            let d = p.pose.position;
            assert!(
                ((d.x - 0.2).powi(2) + (d.y - 1.0).powi(2) + (d.z + 0.3).powi(2)).sqrt() < 0.15
            );
        }
    }
}
