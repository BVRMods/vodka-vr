//! The `immersive` mode's drawing: each eye of the headset, at its own
//! pose and field of view, made from the title's latest picture and its
//! depth, at every headset frame.
//!
//! - **Prep** (once a picture): the picture's distances, one float a
//!   pixel at the picture's size: the title's depth made linear, and where
//!   the interface covers the picture (it differs from the colour without
//!   the interface) the interface's own distance, so that it stays flat.
//! - **Panorama** (once a picture, `LARP_VR_FILL`): the colour without the
//!   interface written into an equirectangular map of directions in the
//!   title's world (by the camera's axes), where the picture sees beyond
//!   the near things around the player: what the eyes look at outside the
//!   title's picture is shown from it, dimmed, so the headset's whole field
//!   of view is filled with what was seen there last.
//! - **Nearest** (once a picture): a pyramid over the distances, each
//!   level's pixel the nearest of the 2x2 under it.
//! - **View** (each eye, each headset frame): a ray from the eye, in the
//!   frame's camera's space (the eye's place relative to where the camera
//!   stands, and its turn relative to the camera's), followed along the
//!   line it takes through the picture, pixel by pixel where a surface may
//!   be near it and across whole blocks of the pyramid where none is: the
//!   pixel where it crosses the surface the picture has there is the point
//!   seen, exactly, so that near things (the arms, a gun) keep their edges.
//!   Leaning and turning the head thus see the picture's points from where
//!   the eye is (`LARP_VR_6DOF`); what the title's one view hides behind a
//!   near object is not there: it is filled with the far surface beside
//!   it, softened.

use windows::Win32::Foundation::{CloseHandle, HANDLE, RECT};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::Interface;

use std::sync::OnceLock;

use super::{Picture, transition, transition_sub};

const SOURCE: &str = r#"
Texture2D<float4> full : register(t0);
Texture2D<float4> bare : register(t1);
Texture2D<float> depth : register(t2);
Texture2D<float> zmap : register(t3);
Texture2D<float4> pano : register(t4);
// The picture as shown, interface and all, for the panel.
Texture2D<float4> shown : register(t5);
// The interface alone, as the title blends it (premultiplied; `HAS_UI`).
Texture2D<float4> ui : register(t6);
// How much of the picture's middle the interface covers (x), and where the
// right controller's ray meets the picture (yz; w: 1 if it does).
Texture2D<float4> cover : register(t7);
// The pyramid of nearest distances, from its second level (`nearest`); for
// the pass that makes a level of it, the level before alone.
Texture2D<float> hiz : register(t8);
SamplerState smooth : register(s0);
SamplerState around : register(s1);
cbuffer Params : register(b0) {
    float4 g[15];
};
#define MODE asuint(g[0].x)
#define PAPER_WHITE g[0].y
#define USE_BARE asuint(g[0].z)
#define HUD_THRESHOLD g[0].w
#define RENDER g[1].xy
#define NEAR_Z g[1].z
#define FAR_Z g[1].w
#define INVERTED asuint(g[2].x)
#define HUD_Z g[2].y
#define SRC_TAN g[2].zw
#define EYE_TAN g[3]
#define ROT0 g[4].xyz
#define ROT1 g[5].xyz
#define ROT2 g[6].xyz
#define ORIGIN g[7].xyz
#define W_MAX g[7].w
#define AXIS_RIGHT g[8].xyz
#define AXIS_UP g[9].xyz
#define AXIS_BACK g[10].xyz
#define FILL g[11].x
// Negative: an overlay over what the eye already shows from another
// picture (`Eye::overlay`): what this picture does not truly show is left.
#define OVERLAY (FILL < 0.0)
#define PIC g[11].zw
#define FLAGS asuint(g[12].x)
// The level of the pyramid of nearest distances being made (`reduce`).
#define REDUCE_LEVEL asuint(g[12].y)
// The nearest the picture's surfaces are taken to be (`Common::nearest`).
#define NEAREST g[12].z
// The interface is drawn apart, on its panel: where the panel shows it
// (`on_panel`) the scene is the colour without it, and elsewhere (marks
// on the world, in the picture's middle) it stays on the scene, on the
// surface it marks.
#define HUD_APART ((FLAGS & 1u) != 0u)
#define HAS_UI ((FLAGS & 2u) != 0u)
// The title shows an interface over the whole picture that the coverage
// may not tell: all of it on the panel, as for a menu.
#define WHOLE_HUD ((FLAGS & 4u) != 0u)
// The right controller's ray in the camera's space (its place, scaled
// metres; its direction), while it steers the title's aim: the crosshair
// (the interface in a small square at the picture's middle) is moved to
// where it meets the picture.
#define AIM_ON (g[13].w > 0.5)
#define AIM_O g[13].xyz
#define AIM_D g[14].xyz
static const float PI = 3.14159265;

struct Corner {
    float4 at : SV_Position;
    float2 uv : TEXCOORD0;
};
Corner corner(uint i : SV_VertexID) {
    Corner c;
    c.uv = float2(float(i & 1), float(i >> 1)) * 2.0;
    c.at = float4(c.uv.x * 2.0 - 1.0, 1.0 - c.uv.y * 2.0, 0.0, 1.0);
    return c;
}
float3 srgb_to_linear(float3 c) {
    c = saturate(c);
    return lerp(c / 12.92, pow((c + 0.055) / 1.055, 2.4), step(0.04045, c));
}
float3 pq_to_linear(float3 pq) {
    float3 p = pow(max(pq, 0.0), 1.0 / 78.84375);
    float3 num = max(p - 0.8359375, 0.0);
    float3 den = max(18.8515625 - 18.6875 * p, 1e-6);
    return pow(num / den, 1.0 / 0.1593017578125) * 10000.0;
}
float3 decode(float3 rgb) {
    if (MODE == 1u) {
        return max(rgb, 0.0);
    }
    if (MODE == 2u) {
        float3 n = pq_to_linear(rgb) / PAPER_WHITE;
        return max(float3(
            1.6604910 * n.r - 0.5876411 * n.g - 0.0728499 * n.b,
           -0.1245505 * n.r + 1.1328999 * n.g - 0.0083494 * n.b,
           -0.0181508 * n.r - 0.1005789 * n.g + 1.1187297 * n.b), 0.0);
    }
    return srgb_to_linear(rgb);
}
float distance_at(float d) {
    if (INVERTED != 0u) {
        return FAR_Z > 1e6 ? NEAR_Z / max(d, 1e-7)
                           : NEAR_Z * FAR_Z / max(NEAR_Z + d * (FAR_Z - NEAR_Z), 1e-7);
    }
    return FAR_Z > 1e6 ? NEAR_Z / max(1.0 - d, 1e-7)
                       : NEAR_Z * FAR_Z / max(FAR_Z - d * (FAR_Z - NEAR_Z), 1e-7);
}

// The interface at `uv`, linear and premultiplied: the title's own
// interface texture where blending it over the colour without the
// interface makes the picture (so it is the interface there); else what
// the picture has over that colour, as the least cover that explains the
// difference (the interface taken as white where it brightens the scene,
// black where it darkens it), in the picture's own values (where the
// title blended it). Differences too small to be an interface are none.
float4 hud_at(float2 uv) {
    float3 f = shown.SampleLevel(smooth, uv, 0).rgb;
    float3 b = bare.SampleLevel(smooth, uv, 0).rgb;
    if (HAS_UI) {
        float4 u = ui.SampleLevel(smooth, uv, 0);
        float3 off = abs(u.rgb + b * (1.0 - u.a) - f);
        if (max(off.r, max(off.g, off.b)) < 4.0 / 255.0) {
            if (u.a < 1.0 / 255.0) {
                return float4(0.0, 0.0, 0.0, 0.0);
            }
            return float4(decode(u.rgb / u.a) * u.a, u.a);
        }
    }
    float3 apart = abs(f - b);
    if (max(apart.r, max(apart.g, apart.b)) < 4.0 / 255.0) {
        return float4(0.0, 0.0, 0.0, 0.0);
    }
    float3 top = max(1.0, max(f, b));
    float3 up = (f - b) / max(top - b, 0.1);
    float3 down = (b - f) / max(b, 0.1);
    float3 each = max(up, down);
    float a = saturate(max(each.r, max(each.g, each.b)));
    float3 h = b + (f - b) / max(a, 1e-3);
    return float4(decode(h) * a, a);
}

// The picture's edges and corners, where the title keeps its interface
// proper (map, health, money, weapon, messages, subtitles).
bool panel_region(float2 uv) {
    return uv.x < 0.2 || uv.x > 0.8 || uv.y < 0.15 || uv.y > 0.85;
}
// A menu (pause menu, map): the interface covers much of the
// picture's middle; all of it goes to the panel then.
bool menu() {
    return WHOLE_HUD || cover.Load(int3(0, 0, 0)).x > 0.3;
}
bool on_panel(float2 uv) {
    return HUD_APART && (panel_region(uv) || menu());
}
// Half the crosshair's square, in the picture's pixels: room for it as it
// spreads while shooting.
float crosshair_half() {
    return 0.08 * PIC.y;
}
// How big the crosshair is drawn where the controller points, of its size
// in the picture.
static const float CROSSHAIR_SCALE = 0.25;
// The scene's colour at `uv`.
float3 scene_at(float2 uv) {
    float3 f = full.SampleLevel(smooth, uv, 0).rgb;
    float3 b = bare.SampleLevel(smooth, uv, 0).rgb;
    if (on_panel(uv)) {
        return b;
    }
    if (AIM_ON && HUD_APART) {
        float4 aim = cover.Load(int3(0, 0, 0));
        if (aim.w > 0.5) {
            float half_ = crosshair_half();
            // The middle's square: the scene without it.
            float3 here = all(abs((uv - 0.5) * PIC) < half_) ? b : f;
            // Where the controller points: the crosshair (what the
            // interface has in the middle's square), smaller, over the
            // scene: of 4x4 points of the picture's square under this
            // pixel, those the interface covers, blended by how many.
            float2 from_aim = (uv - aim.yz) * PIC;
            if (all(abs(from_aim) < half_ * CROSSHAIR_SCALE)) {
                float2 src = 0.5 + from_aim / CROSSHAIR_SCALE / PIC;
                float step_ = 0.25 / CROSSHAIR_SCALE;
                float3 sum = float3(0.0, 0.0, 0.0);
                float n = 0.0;
                [unroll] for (uint j = 0u; j < 4u; j++) {
                    [unroll] for (uint i = 0u; i < 4u; i++) {
                        float2 at = src + (float2(i, j) - 1.5) * step_ / PIC;
                        float3 sf = full.SampleLevel(smooth, at, 0).rgb;
                        float3 apart = abs(sf - bare.SampleLevel(smooth, at, 0).rgb);
                        if (max(apart.r, max(apart.g, apart.b)) > 4.0 / 255.0) {
                            sum += sf;
                            n += 1.0;
                        }
                    }
                }
                if (n > 0.0) {
                    return lerp(here, sum / n, n / 16.0);
                }
            }
            return here;
        }
    }
    return f;
}

bool projected(float3 v, out float2 uv);

// Whether the controller's ray's point at distance `t` is at or behind the
// picture's surface there (from the title's depth).
bool aim_behind(float t, out float2 uv, out bool inside) {
    float3 p = AIM_O + normalize(AIM_D) * t;
    inside = projected(p, uv);
    if (!inside) {
        return false;
    }
    int2 at = int2(min(uv * RENDER, RENDER - 1.0));
    return -p.z >= distance_at(depth.Load(int3(at, 0)));
}

// Where the controller's ray meets the picture: its first point behind the
// surface, coming from in front of it (not behind a near thing, as the gun
// and hands are), from a metre out; else, far off, its direction.
bool aim_uv(out float2 uv) {
    uv = float2(0.5, 0.5);
    const uint STEPS = 96u;
    // In inverse distance, a metre to some kilometres.
    float last = 1.0;
    bool front = false;
    [loop] for (uint i = 0u; i < STEPS; i++) {
        float f = 1.0 - float(i) / float(STEPS);
        float w = max(f * f, 1e-4);
        float2 at;
        bool inside;
        bool behind_ = aim_behind(1.0 / w, at, inside);
        if (behind_ && front) {
            float lo = w;
            float hi = last;
            uv = at;
            [unroll] for (uint k = 0u; k < 10u; k++) {
                float mid = 0.5 * (lo + hi);
                float2 m;
                bool in_;
                if (aim_behind(1.0 / mid, m, in_)) {
                    lo = mid;
                    uv = m;
                } else {
                    hi = mid;
                }
            }
            return true;
        }
        front = inside && !behind_;
        last = w;
    }
    float3 far_ = AIM_O + normalize(AIM_D) * 1e5;
    return projected(far_, uv);
}

// Cover: how much of the picture's middle the interface covers, and where
// the controller's ray meets the picture.
float4 coverage(Corner c) : SV_Target {
    float2 aim = float2(0.5, 0.5);
    float met = 0.0;
    if (AIM_ON) {
        met = aim_uv(aim) ? 1.0 : 0.0;
    }
    uint n = 0u;
    [loop] for (uint j = 0u; j < 12u; j++) {
        [loop] for (uint i = 0u; i < 20u; i++) {
            float2 uv = float2(0.2 + 0.6 * (float(i) + 0.5) / 20.0, 0.15 + 0.7 * (float(j) + 0.5) / 12.0);
            if (hud_at(uv).a > 0.3) {
                n++;
            }
        }
    }
    return float4(float(n) / 240.0, aim, met);
}

// Whether the picture's distance `z` is farther than a near surface at
// `near_z` by more than a step of the same surface could be. Tight near
// the eyes, where a few centimetres (a gun before the hand holding it) are
// many pixels of the eyes' parallax.
bool beyond(float z, float near_z) {
    return z > near_z * 1.03 + 0.005;
}

// How far apart (picture pixels) the eye sees two points `near_z` and
// `far_z` away that the picture has side by side: their parallax from the
// eye's place beside the camera's.
float parallax(float near_z, float far_z) {
    return length(ORIGIN) * PIC.x / (2.0 * SRC_TAN.x) * (1.0 / max(near_z, 1e-4) - 1.0 / max(far_z, 1e-4));
}

// A jump in depth between `z` and `zq` that the eye sees: the two
// surfaces apart, and moved apart by half a pixel or more. Far off (a
// building before the hills) they are barely moved apart: drawn as the
// picture has them, its pixels blended across the edge, not held to whole
// pixels (jagged) nor filled from beside it.
bool seen_apart(float z, float zq) {
    float n = min(z, zq);
    float f = max(z, zq);
    return beyond(f, n) && parallax(n, f) >= 0.5;
}

// How many of the far surface's pixels beside a near thing's edge carry
// some of the near thing's colour (the title's smoothing of edges, and
// its picture made larger than it drew it): where the eyes see past the
// edge, they are not shown at the far surface's place (a line of the near
// thing's colour where the gap ends) but filled as the gap is.
static const float BAND = 3.0;
// For the band: a near thing's edge (scaled metres), where the eyes'
// parallax opens gaps wide enough to see it, against a far surface well
// behind it (not a steep floor's step).
static const float NEAR_EDGE = 3.0;

float prep_at(Corner c);

// Prep: the picture's distance at each of its pixels (no nearer than
// `NEAREST`).
float prep(Corner c) : SV_Target {
    return max(prep_at(c), NEAREST);
}

float prep_at(Corner c) {
    if (USE_BARE != 0u && !HUD_APART) {
        float3 apart = abs(full.SampleLevel(smooth, c.uv, 0).rgb - bare.SampleLevel(smooth, c.uv, 0).rgb);
        if (max(apart.r, max(apart.g, apart.b)) > HUD_THRESHOLD) {
            return HUD_Z;
        }
    }
    // The depth's four pixels around this one (the depth is at the
    // title's render size, often half the picture's), each with the
    // picture's colour where it stands. Where they agree (one surface),
    // their distances blended, so slopes run smoothly; where they do not
    // (an edge), the distance of the one whose colour is this pixel's, so
    // that the edges in distance are where the picture's are.
    float2 r = c.uv * RENDER - 0.5;
    int2 base = int2(floor(r));
    float2 f = r - float2(base);
    float3 me = USE_BARE != 0u ? bare.SampleLevel(smooth, c.uv, 0).rgb : full.SampleLevel(smooth, c.uv, 0).rgb;
    float z[4];
    float apart[4];
    [unroll] for (uint k = 0u; k < 4u; k++) {
        int2 t = clamp(base + int2(k & 1u, k >> 1u), int2(0, 0), int2(RENDER) - 1);
        float2 tuv = (float2(t) + 0.5) / RENDER;
        float3 there = USE_BARE != 0u ? bare.SampleLevel(smooth, tuv, 0).rgb : full.SampleLevel(smooth, tuv, 0).rgb;
        float3 a = abs(there - me);
        apart[k] = a.r + a.g + a.b;
        z[k] = distance_at(depth.Load(int3(t, 0)));
    }
    float nearest = min(min(z[0], z[1]), min(z[2], z[3]));
    float farthest = max(max(z[0], z[1]), max(z[2], z[3]));
    // One surface (the distances close, whatever its texture): blended.
    // Never across a jump, even where the colours are alike, which would
    // make up distances between the two that nothing is at.
    if (!beyond(farthest, nearest)) {
        return lerp(lerp(z[0], z[1], f.x), lerp(z[2], z[3], f.x), f.y);
    }

    // The closest in colour, the nearer in place on a tie.
    float2 w = float2(1.0 - f.x, f.x);
    float2 h = float2(1.0 - f.y, f.y);
    float best = 1e30;
    float found = z[0];
    [unroll] for (uint k = 0u; k < 4u; k++) {
        float score = apart[k] + 0.02 * (1.0 - w[k & 1u] * h[k >> 1u]);
        if (score < best) {
            best = score;
            found = z[k];
        }
    }
    return found;
}


// The picture's point for a point `v` of the camera's space (x right, y
// up, z back), and whether it is in the picture.
bool projected(float3 v, out float2 uv) {
    uv = float2(0.0, 0.0);
    if (v.z > -1e-4) {
        return false;
    }
    float2 t = v.xy / -v.z;
    uv = float2(0.5 + t.x / (2.0 * SRC_TAN.x), 0.5 - t.y / (2.0 * SRC_TAN.y));
    return all(uv >= 0.0) && all(uv <= 1.0);
}

// The picture's point for a point `v` in front of the camera, in pixels,
// in or out of the picture.
float2 to_pixel(float3 v) {
    float2 t = v.xy / max(-v.z, 1e-4);
    return float2(0.5 + t.x / (2.0 * SRC_TAN.x), 0.5 - t.y / (2.0 * SRC_TAN.y)) * PIC;
}

// What to show for a ray that met the picture's surface only at a jump
// in depth (at the pixel `px`, the near surface there `near_z` away; `e`
// the way the ray's point goes through the picture as it goes farther):
// what the eye sees there, behind the near thing, the picture never saw.
// Neither the near thing's edge stretched over it nor the far surface
// mirrored into it (its detail repeated, back to front): the far surface
// beside the edge, averaged over a stretch past it as long as the ray's
// hidden point lies under the near thing (and as wide across), so that
// the gap is the far surface's colours, softer the deeper into it. The
// edge is found back along the line the ray's point takes through the
// picture (it came from there).
float3 gap_fill(float3 o, float3 d, float2 px, float2 e, float near_z) {
    float3 here = decode(scene_at(px / PIC));
    if (d.z >= -1e-4) {
        return here;
    }
    // Back along it to the far surface.
    float far_z = 0.0;
    float2 edge = px;
    [loop] for (uint k = 1u; k <= 16u; k++) {
        float2 q = px - e * float(k);
        if (any(q < 0.0) || any(q >= PIC)) {
            break;
        }
        float z = zmap.Load(int3(int2(q), 0));
        if (beyond(z, near_z)) {
            far_z = z;
            edge = q;
            break;
        }
    }
    if (far_z <= 0.0) {
        return here;
    }
    float2 hidden = to_pixel(o + d * ((far_z + o.z) / -d.z));
    float into = max(dot(hidden - edge, e), 0.0);
    float reach = clamp(into, 1.0, 48.0);
    // Past the band of the near thing's colour beside its edge, where it
    // has one (`BAND`).
    float skip = (near_z < NEAR_EDGE && near_z * 1.4 < far_z) ? BAND : 0.0;
    float2 across = float2(-e.y, e.x);
    // Eight points spread over the stretch;
    // those on the far surface (not on another near thing, nor past the
    // picture's edge).
    float3 sum = float3(0.0, 0.0, 0.0);
    float n = 0.0;
    [unroll] for (uint k = 0u; k < 8u; k++) {
        float along = skip + 0.5 + reach * (float(k) + 0.5) / 8.0;
        float side = (frac(float(k) * 0.618034) - 0.5) * reach;
        float2 q = edge - e * along + across * side;
        if (all(q >= 0.0) && all(q < PIC) && beyond(zmap.Load(int3(int2(q), 0)), near_z)) {
            // The colour without the interface (the picture's own where
            // there is none): a gap is in the scene.
            sum += decode(bare.SampleLevel(smooth, q / PIC, 0).rgb);
            n += 1.0;
        }
    }
    if (n > 0.0) {
        return sum / n;
    }
    return decode(scene_at(clamp(edge - e * (skip + 0.5), 0.0, PIC - 1.0) / PIC));
}

float2 equirect(float3 w) {
    w = normalize(w);
    return float2(atan2(w.y, w.x) / (2.0 * PI) + 0.5, 0.5 - asin(clamp(w.z, -1.0, 1.0)) / PI);
}

// How far a surface is for the panorama to keep it (scaled metres).
static const float KEEP_BEYOND = 1.5;

// Panorama: the colour without the interface, where the picture sees.
float4 panorama(Corner c) : SV_Target {
    float lon = (c.uv.x - 0.5) * 2.0 * PI;
    float lat = (0.5 - c.uv.y) * PI;
    float3 w = float3(cos(lat) * cos(lon), cos(lat) * sin(lon), sin(lat));
    float3 v = float3(dot(w, AXIS_RIGHT), dot(w, AXIS_UP), dot(w, AXIS_BACK));
    float2 uv;
    if (!projected(v, uv) || any(uv < 0.003) || any(uv > 0.997)) {
        discard;
    }
    // Not near things (the player's arms, what they hold, the car around
    // them: they go where the camera goes, and kept in the world's
    // directions they would smear over the fill), nor beside them.
    int2 at = int2(uv * RENDER);
    [unroll] for (uint k = 0u; k < 9u; k++) {
        int2 t = clamp(at + int2(int(k % 3u) - 1, int(k / 3u) - 1) * 2, int2(0, 0), int2(RENDER) - 1);
        if (distance_at(depth.Load(int3(t, 0))) < KEEP_BEYOND) {
            discard;
        }
    }
    float3 rgb = USE_BARE != 0u ? bare.SampleLevel(smooth, uv, 0).rgb : full.SampleLevel(smooth, uv, 0).rgb;
    return float4(decode(rgb), 1.0);
}

// The interface's panel: the interface where the panel shows it.
float4 hud(Corner c) : SV_Target {
    if (!(panel_region(c.uv) || menu())) {
        return float4(0.0, 0.0, 0.0, 0.0);
    }
    return hud_at(c.uv);
}

// The pyramid's levels past the distances themselves (`hiz`'s mips).
static const int TOP = 7;

// Nearest: a level of the pyramid, each pixel the nearest of the 2x2 of
// the level before (the first from the distances; past the picture's edge
// nothing, endlessly far).
float reduce(Corner c) : SV_Target {
    int2 p = int2(c.at.xy) * 2;
    float m = 1e30;
    [unroll] for (uint k = 0u; k < 4u; k++) {
        int2 q = p + int2(k & 1u, k >> 1u);
        if (REDUCE_LEVEL == 0u) {
            if (all(q < int2(PIC))) {
                m = min(m, zmap.Load(int3(q, 0)));
            }
        } else {
            m = min(m, hiz.Load(int3(q, 0)));
        }
    }
    return m;
}

// The nearest distance of the block `cell` of the pyramid's `level`
// (2^level pixels square).
float nearest_at(int level, int2 cell) {
    if (level == 0) {
        return zmap.Load(int3(clamp(cell, int2(0, 0), int2(PIC) - 1), 0));
    }
    return hiz.Load(int3(cell, level - 1));
}

// Where to sample the colour for the point `px` (pixels) of the picture's
// surface: there, smoothly between its pixels, but not toward a pixel
// across a jump in depth (a near thing's edge), whose colour is of
// another thing: the edges stay as sharp as the picture has them.
float2 crisp(float2 px) {
    float2 mid = floor(px) + 0.5;
    float2 off = px - mid;
    float z = zmap.Load(int3(int2(mid), 0));
    int2 toward = int2(clamp(mid + sign(off), float2(0.0, 0.0), PIC - 1.0));
    float zx = zmap.Load(int3(toward.x, int(mid.y), 0));
    float zy = zmap.Load(int3(int(mid.x), toward.y, 0));
    if (seen_apart(zx, z)) {
        off.x = 0.0;
    }
    if (seen_apart(zy, z)) {
        off.y = 0.0;
    }
    return (mid + off) / PIC;
}

// The most a ray is followed for, in blocks.
static const uint MARCH_LIMIT = 128u;

// An eye pixel covering more of the picture's pixels than this (each way)
// takes its colour from several points across them (`footprint_colour`).
static const float FOOTPRINT_MIN = 1.25;

// The colour for the point `px` (pixels) of the picture's surface, seen
// by an eye pixel that covers `footprint` of the picture's pixels each
// way. About one: the colour there. More (the picture drawn wider than
// the eye sees it, at the eye's edges most): the average of 2x2 to 4x4
// points spread evenly over the footprint, so that no pixel of the
// picture is skipped, which shimmers as the view moves.
float3 footprint_colour(float2 px, float2 footprint) {
    float m = max(footprint.x, footprint.y);
    if (!(m > FOOTPRINT_MIN)) {
        return decode(scene_at(crisp(px)));
    }
    uint n = uint(clamp(ceil(m), 2.0, 4.0));
    float inv = 1.0 / float(n);
    float3 sum = float3(0.0, 0.0, 0.0);
    [loop] for (uint j = 0u; j < n; j++) {
        [loop] for (uint i = 0u; i < n; i++) {
            float2 off = ((float2(i, j) + 0.5) * inv - 0.5) * footprint;
            sum += decode(scene_at(crisp(clamp(px + off, float2(0.0, 0.0), PIC - 1e-3))));
        }
    }
    return sum * (inv * inv);
}

float4 view(Corner c) : SV_Target {
    float3 de = float3(lerp(EYE_TAN.x, EYE_TAN.y, c.uv.x), lerp(EYE_TAN.z, EYE_TAN.w, c.uv.y), -1.0);
    float3 d = float3(dot(ROT0, de), dot(ROT1, de), dot(ROT2, de));
    float3 o = ORIGIN;
    // How many of the picture's pixels this eye pixel covers each way: how
    // far its ray's direction moves through the picture to the next eye
    // pixel's (taken here, before any branch, where the neighbours' are
    // known). No more than 4: past that (a direction far off the
    // picture) it is not used.
    float2 dp = to_pixel(d);
    float2 footprint = min(max(abs(ddx(dp)), abs(ddy(dp))), float2(4.0, 4.0));

    // The ray from 0.1 m out to a hundred kilometres, the part of it in
    // front of the camera.
    const float CLIP = 1e-3;
    float3 a = o + d / W_MAX;
    float3 b = o + d / 1e-5;
    bool from_start = true;
    bool inside = (-a.z >= CLIP) || (-b.z >= CLIP);
    if (-a.z < CLIP) {
        a = lerp(a, b, (CLIP + a.z) / (a.z - b.z));
        from_start = false;
    } else if (-b.z < CLIP) {
        b = lerp(a, b, (CLIP + a.z) / (a.z - b.z));
    }
    // Its line through the picture, in pixels; the inverse of the ray's
    // distance runs evenly along it.
    float2 sa = to_pixel(a);
    float2 sb = to_pixel(b);
    float ka = 1.0 / max(-a.z, CLIP);
    float kb = 1.0 / max(-b.z, CLIP);
    float len = length(sb - sa);
    float2 dir = len > 1e-4 ? (sb - sa) / len : float2(1.0, 0.0);
    len = max(len, 1e-4);
    float dk = (kb - ka) / len;
    // The part of the line in the picture.
    float t0 = 0.0;
    float t1 = len;
    [unroll] for (uint ax = 0u; ax < 2u; ax++) {
        if (abs(dir[ax]) < 1e-8) {
            if (sa[ax] < 0.0 || sa[ax] >= PIC[ax]) {
                inside = false;
            }
        } else {
            float lo = (0.0 - sa[ax]) / dir[ax];
            float hi = (PIC[ax] - 1e-3 - sa[ax]) / dir[ax];
            t0 = max(t0, min(lo, hi));
            t1 = min(t1, max(lo, hi));
        }
    }
    inside = inside && t0 <= t1;
    if (t0 > 0.0) {
        from_start = false;
    }
    // From where the line comes into the picture.
    sa += dir * t0;
    ka += dk * t0;
    t1 -= t0;
    float2 safe = dir >= 0.0 ? max(dir, 1e-6) : min(dir, -1e-6);

    // 0: the ray meets nothing; 1: it meets the surface at `at_px`; 2: it
    // goes behind a near thing's edge at `at_px` (its surface `near_z`).
    uint outcome = 0u;
    float2 at_px = sa;
    float near_z = 0.0;
    if (inside) {
        int level = 0;
        float t = 0.0;
        bool first = true;
        uint i = 0u;
        [loop] for (; i < MARCH_LIMIT; i++) {
            if (t > t1) {
                break;
            }
            float2 p = sa + dir * t;
            float size = float(1u << uint(level));
            float2 cell = floor(p / size);
            float z = nearest_at(level, int2(cell));
            // Where the line leaves the block.
            float2 edge = (cell + step(0.0, dir)) * size;
            float2 out_ = (edge - p) / safe;
            float te = min(t + min(out_.x, out_.y), t1);
            float k_in = ka + dk * t;
            // In front of every surface in the block all the way across:
            // past it, and on in bigger blocks.
            if (min(k_in, ka + dk * te) * z > 1.0) {
                t = max(te, t) + max(0.01, te * 1e-6);
                level = min(level + 1, TOP);
                first = false;
                continue;
            }
            if (level > 0) {
                level--;
                continue;
            }
            // A pixel whose surface the ray reaches.
            if (k_in * z > 1.0) {
                // In front of it coming in: it crosses the surface here.
                float th = abs(dk) > 1e-12 ? clamp((1.0 / z - ka) / dk, t, te) : t;
                at_px = sa + dir * th;
                outcome = 1u;
                // A pixel of the far surface's band before a near thing's
                // edge that the ray would go behind: part of the gap.
                if (len > 2.0 * BAND) {
                    [unroll] for (uint j = 1u; j <= uint(BAND); j++) {
                        float2 q = at_px + dir * float(j);
                        if (all(q >= 0.0) && all(q < PIC)) {
                            float zq = zmap.Load(int3(int2(q), 0));
                            if (zq < NEAR_EDGE && zq * 1.4 < z && (ka + dk * (th + float(j))) * zq < 1.0) {
                                outcome = 2u;
                                at_px = q;
                                near_z = zq;
                                break;
                            }
                        }
                    }
                }
            } else if (first) {
                // Behind it from the first: in front of everything nearer
                // than 0.1 m, a hit; coming into the picture behind its
                // surface (behind something the picture does not show),
                // none.
                outcome = from_start ? 1u : 0u;
                at_px = p;
            } else {
                // Behind it coming in, in front of the pixel before: the
                // step of one surface, a hit; a jump in depth, the near
                // thing's edge, with what the ray sees behind it not in
                // the picture.
                float before = nearest_at(0, int2(floor(p - dir * 0.5)));
                outcome = seen_apart(before, z) ? 2u : 1u;
                at_px = p;
                near_z = z;
            }
            break;
        }
        if (i == MARCH_LIMIT && t <= t1) {
            // Followed for long enough: where it got to.
            outcome = 1u;
            at_px = sa + dir * t;
        }
    }
    if (outcome == 1u) {
        return float4(footprint_colour(at_px, footprint), 1.0);
    }
    if (outcome == 2u && !OVERLAY) {
        // Alone: filled (`gap_fill`). Over another picture, that one
        // shows it.
        return float4(gap_fill(o, d, at_px, dir, near_z), 1.0);
    }
    if (outcome == 0u) {
        // Farther than everything: the sky (the far plane, endlessly
        // far), the same from wherever along the ray's direction it is
        // seen.
        float2 sky;
        if (projected(d, sky) && zmap.Load(int3(int2(min(sky * PIC, PIC - 1.0)), 0)) >= 1e4) {
            return float4(decode(scene_at(sky)), 1.0);
        }
    }
    if (OVERLAY) {
        discard;
    }
    // Outside the picture: what was seen there last, dimmed.
    if (FILL > 0.0) {
        float3 w = d.x * AXIS_RIGHT + d.y * AXIS_UP + d.z * AXIS_BACK;
        float4 seen = pano.SampleLevel(around, equirect(w), 0);
        if (seen.a > 0.5) {
            return float4(seen.rgb * FILL, 1.0);
        }
    }
    return float4(0.0, 0.0, 0.0, 1.0);
}
"#;

/// The draws' constants, as the shader's thirteen `float4`s.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Params(
    // Read by the GPU, through a pointer to the whole.
    #[allow(dead_code)] pub [[f32; 4]; 15],
);
const PARAMS: u32 = 60;
const _: () = assert!(size_of::<Params>() == PARAMS as usize * 4);

/// What the drawing of a picture takes, the same for both eyes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Common {
    pub mode: u32,
    pub paper_white: f32,
    pub use_bare: bool,
    pub hud_threshold: f32,
    pub render: [f32; 2],
    pub near: f32,
    pub far: f32,
    pub inverted: bool,
    /// The interface's distance, in the picture's (scaled) metres.
    pub hud_z: f32,
    /// Tangents of half the picture's horizontal and vertical field of view.
    pub src_tan: [f32; 2],
    /// The camera's right, up and back in the title's world (Z up).
    pub axes: [[f32; 3]; 3],
    /// How bright what was seen last is shown (0: not at all).
    pub fill: f32,
    /// The picture's size.
    pub picture: [f32; 2],
    /// The interface is drawn apart, on its panel: the scene is made from
    /// the colour without it where the panel shows it (the picture must
    /// have that colour).
    pub hud_apart: bool,
    /// The picture has the interface alone (set by [`View::draw`]).
    pub has_ui: bool,
    /// The title shows an interface over the whole picture that the
    /// coverage may not tell: all of it on the panel.
    pub whole_hud: bool,
    /// The right controller's ray in the camera's space (its place, scaled
    /// metres, and direction), while it steers the title's aim: the
    /// crosshair is moved to where it meets the picture (with `hud_apart`).
    pub crosshair: Option<([f32; 3], [f32; 3])>,
    /// The nearest the picture's surfaces are taken to be, in its (scaled)
    /// metres: nearer ones as if there (`screen`'s limit on how far in
    /// front of the screen a point comes; 0: none).
    pub nearest: f32,
}

/// One eye: its rectangle in the swapchain image, the tangents of its
/// field of view (left, right, up, down), its turn relative to the
/// camera's (the rows of a matrix taking the eye's directions to the
/// camera's) and its place in the camera's space (scaled metres).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Eye {
    pub rect: [u32; 4],
    pub tan: [f32; 4],
    pub rows: [[f32; 3]; 3],
    pub origin: [f32; 3],
    /// Drawn over what the eye shows already (from its own, older picture):
    /// only where this picture truly shows what the eye sees.
    pub overlay: bool,
}

/// Where the views of each of the pyramid's levels alone start, in the
/// heap of shader views (as the source of the next level's pass, at the
/// pyramid's register: the table is bound that many further on) and in
/// that of targets.
const SRV_LEVELS: u32 = 9;
const RTV_LEVELS: u32 = 5;

/// Inverse of the nearest distance a ray looks for a point at (0.1 m).
const W_MAX: f32 = 10.0;

fn params(c: &Common, eye: Option<&Eye>) -> Params {
    let mut g = [[0f32; 4]; 15];
    let bits = |v: u32| f32::from_bits(v);
    g[0] = [
        bits(c.mode),
        c.paper_white,
        bits(u32::from(c.use_bare)),
        c.hud_threshold,
    ];
    g[1] = [c.render[0], c.render[1], c.near, c.far];
    g[2] = [
        bits(u32::from(c.inverted)),
        c.hud_z,
        c.src_tan[0],
        c.src_tan[1],
    ];
    if let Some(eye) = eye {
        g[3] = eye.tan;
        for (row, r) in g[4..7].iter_mut().zip(eye.rows) {
            *row = [r[0], r[1], r[2], 0.0];
        }
        g[7] = [eye.origin[0], eye.origin[1], eye.origin[2], W_MAX];
    }
    for (row, a) in g[8..11].iter_mut().zip(c.axes) {
        *row = [a[0], a[1], a[2], 0.0];
    }
    let fill = if eye.is_some_and(|e| e.overlay) {
        -1.0
    } else {
        c.fill
    };
    g[11] = [fill, 0.0, c.picture[0], c.picture[1]];
    g[12] = [
        bits(u32::from(c.hud_apart) | u32::from(c.has_ui) << 1 | u32::from(c.whole_hud) << 2),
        0.0,
        c.nearest,
        0.0,
    ];
    if let Some((o, d)) = c.crosshair {
        g[13] = [o[0], o[1], o[2], 1.0];
        g[14] = [d[0], d[1], d[2], 0.0];
    }
    Params(g)
}

/// The cover's format: its coverage and where the controller's ray meets
/// the picture.
const COVER_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R32G32B32A32_FLOAT;

/// The levels of the pyramid of nearest distances past the distances
/// themselves (the shader's `TOP`): its biggest blocks 128 pixels square.
const HIZ_LEVELS: u32 = 7;

/// The size of the pyramid's first level (half the picture's, rounded up
/// so that every level halves evenly).
fn hiz_size(picture: (u32, u32)) -> (u32, u32) {
    let block = 1u32 << HIZ_LEVELS;
    let half = |n: u32| n.div_ceil(block) * (block / 2);
    (half(picture.0), half(picture.1))
}

/// The panorama's size: about 11 pixels a degree across.
const PANORAMA: (u32, u32) = (4096, 2048);
const PANORAMA_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;

/// What a slot's distances were made from: the picture, and what of the
/// draw's constants the prep reads (`screen` and `immersive` share the
/// view, each with its own).
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Prepped {
    serial: u64,
    hud_z: u32,
    nearest: u32,
    flags: u32,
}

impl Prepped {
    fn of(picture: &Picture, c: &Common) -> Prepped {
        Prepped {
            serial: picture.serial,
            hud_z: c.hud_z.to_bits(),
            nearest: c.nearest.to_bits(),
            flags: u32::from(c.use_bare) | u32::from(c.hud_apart) << 1,
        }
    }
}

pub(crate) struct View {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    sent: u64,
    event: HANDLE,
    root: ID3D12RootSignature,
    prep: ID3D12PipelineState,
    panorama: ID3D12PipelineState,
    view: ID3D12PipelineState,
    hud: ID3D12PipelineState,
    coverage: ID3D12PipelineState,
    reduce: ID3D12PipelineState,
    /// Each picture slot's coverage of its middle by the interface (1x1).
    covers: [ID3D12Resource; 2],
    views: ID3D12DescriptorHeap,
    step: u32,
    targets: ID3D12DescriptorHeap,
    rtv_step: u32,
    format: DXGI_FORMAT,
    /// The picture's distances, and the size it was made for.
    /// Each picture slot's distances (`draw`'s `slot`: one per eye when
    /// the title draws them in turn), and the picture each was made for.
    /// With each, the pyramid of its nearest distances (from its second
    /// level, [`HIZ_LEVELS`] mips).
    zmap: [Option<(ID3D12Resource, ID3D12Resource, (u32, u32))>; 2],
    /// The serial of the picture whose distances (and panorama) are made.
    prepped: [Prepped; 2],
    pano: ID3D12Resource,
    /// The panorama was cleared (at the first draw).
    pano_cleared: bool,
    reading: Vec<ID3D12Resource>,
}

fn committed(
    device: &ID3D12Device,
    size: (u32, u32),
    format: DXGI_FORMAT,
) -> windows::core::Result<ID3D12Resource> {
    committed_mips(device, size, format, 1)
}

fn committed_mips(
    device: &ID3D12Device,
    size: (u32, u32),
    format: DXGI_FORMAT,
    mips: u16,
) -> windows::core::Result<ID3D12Resource> {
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
        MipLevels: mips,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
    };
    let mut texture: Option<ID3D12Resource> = None;
    // SAFETY: plain resource creation with valid descriptions.
    unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut texture,
        )?;
    }
    texture.ok_or_else(windows::core::Error::empty)
}

/// The draws' compiled shaders.
struct Shaders {
    vs: Vec<u8>,
    prep: Vec<u8>,
    panorama: Vec<u8>,
    view: Vec<u8>,
    hud: Vec<u8>,
    coverage: Vec<u8>,
    reduce: Vec<u8>,
}

static SHADERS: OnceLock<Result<Shaders, String>> = OnceLock::new();

/// The shaders, compiled at the first call (a second or more: the view's
/// is long); a call while another compiles them waits for it.
fn shaders() -> &'static Result<Shaders, String> {
    SHADERS.get_or_init(|| {
        use windows::core::s;
        let ps = |entry| crate::host::compile(SOURCE, entry, s!("ps_5_1")).map_err(|e| e.to_string());
        Ok(Shaders {
            vs: crate::host::compile(SOURCE, s!("corner"), s!("vs_5_1")).map_err(|e| e.to_string())?,
            prep: ps(s!("prep"))?,
            panorama: ps(s!("panorama"))?,
            view: ps(s!("view"))?,
            hud: ps(s!("hud"))?,
            coverage: ps(s!("coverage"))?,
            reduce: ps(s!("reduce"))?,
        })
    })
}

/// Starts compiling the shaders on a thread of their own, once: the
/// headset's thread does not stop for them when the view is first wanted.
pub(crate) fn warm() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("larp-vr-shaders".into())
            .spawn(|| {
                let started = std::time::Instant::now();
                match shaders() {
                    Ok(_) => tracing::info!(
                        ms = started.elapsed().as_millis() as u64,
                        "VR: immersive shaders compiled"
                    ),
                    Err(e) => tracing::warn!(error = %e, "VR: immersive shaders did not compile"),
                }
            });
    });
}

/// Whether [`View::new`] can be made without waiting for the shaders (it
/// starts them compiling if they are not).
pub(crate) fn ready() -> bool {
    warm();
    SHADERS.get().is_some()
}

impl View {
    pub(crate) fn new(
        device: &ID3D12Device,
        queue: &ID3D12CommandQueue,
        format: DXGI_FORMAT,
    ) -> windows::core::Result<View> {
        let range = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 9,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
        };
        let root_params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &range,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: PARAMS,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
        ];
        let clamped = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            ..Default::default()
        };
        // Around the panorama's longitude.
        let samplers = [
            clamped,
            D3D12_STATIC_SAMPLER_DESC {
                AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
                ShaderRegister: 1,
                ..clamped
            },
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: root_params.len() as u32,
            pParameters: root_params.as_ptr(),
            NumStaticSamplers: samplers.len() as u32,
            pStaticSamplers: samplers.as_ptr(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let Shaders {
            vs,
            prep: prep_ps,
            panorama: pano_ps,
            view: view_ps,
            hud: hud_ps,
            coverage: cover_ps,
            reduce: reduce_ps,
        } = shaders()
            .as_ref()
            .map_err(|e| windows::core::Error::new(windows::Win32::Foundation::E_FAIL, e.as_str()))?;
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
            let pipeline =
                |ps: &[u8], target: DXGI_FORMAT| -> windows::core::Result<ID3D12PipelineState> {
                    let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE {
                        pShaderBytecode: bytes.as_ptr().cast(),
                        BytecodeLength: bytes.len(),
                    };
                    let mut blending = D3D12_BLEND_DESC::default();
                    blending.RenderTarget[0].RenderTargetWriteMask =
                        D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
                    let mut formats = [DXGI_FORMAT_UNKNOWN; 8];
                    formats[0] = target;
                    device.CreateGraphicsPipelineState(&D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::transmute_copy(&root),
                        VS: code(&vs[..]),
                        PS: code(ps),
                        BlendState: blending,
                        SampleMask: u32::MAX,
                        RasterizerState: D3D12_RASTERIZER_DESC {
                            FillMode: D3D12_FILL_MODE_SOLID,
                            CullMode: D3D12_CULL_MODE_NONE,
                            DepthClipEnable: true.into(),
                            ..Default::default()
                        },
                        PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                        NumRenderTargets: 1,
                        RTVFormats: formats,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        ..Default::default()
                    })
                };
            let prep = pipeline(&prep_ps, DXGI_FORMAT_R32_FLOAT)?;
            let panorama = pipeline(&pano_ps, PANORAMA_FORMAT)?;
            let view = pipeline(&view_ps, format)?;
            let hud = pipeline(&hud_ps, format)?;
            let coverage = pipeline(&cover_ps, COVER_FORMAT)?;
            let reduce = pipeline(&reduce_ps, DXGI_FORMAT_R32_FLOAT)?;
            let views: ID3D12DescriptorHeap =
                device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    // The eight sources, the pyramid whole, and each of its
                    // levels but the last alone (`SRV_LEVELS`).
                    NumDescriptors: SRV_LEVELS + HIZ_LEVELS - 1,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })?;
            let targets: ID3D12DescriptorHeap =
                device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: RTV_LEVELS + HIZ_LEVELS,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                    NodeMask: 0,
                })?;
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
            list.Close()?;
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let event = CreateEventW(None, false, false, None)?;
            let pano = committed(device, PANORAMA, PANORAMA_FORMAT)?;
            let covers = [
                committed(device, (1, 1), COVER_FORMAT)?,
                committed(device, (1, 1), COVER_FORMAT)?,
            ];
            Ok(View {
                device: device.clone(),
                queue: queue.clone(),
                allocator,
                list,
                fence,
                sent: 0,
                event,
                root,
                prep,
                panorama,
                view,
                hud,
                coverage,
                reduce,
                covers,
                step: device
                    .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV),
                rtv_step: device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV),
                views,
                targets,
                format,
                zmap: [None, None],
                prepped: [Prepped::default(); 2],
                pano,
                pano_cleared: false,
                reading: Vec::new(),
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
        self.reading.clear();
    }

    /// Forgets what was seen (the panorama is cleared at the next draw).
    pub(crate) fn forget(&mut self) {
        self.pano_cleared = false;
    }

    /// Records the eyes of `picture` into `image` (a swapchain image in the
    /// render target state), with its distances and the panorama made
    /// first if the picture is new, and submits them. `picture` has depth.
    /// With `hud` (another swapchain image in the render target state, and
    /// its size), the picture's interface alone is drawn into it too
    /// (`picture` must have the colour without the interface).
    pub(crate) fn draw(
        &mut self,
        picture: &Picture,
        common: &Common,
        image: &ID3D12Resource,
        eyes: &[Eye],
        slot: usize,
        hud: Option<(&ID3D12Resource, (u32, u32))>,
    ) -> windows::core::Result<()> {
        let slot = slot.min(1);
        let Some(depth) = picture.depth.as_ref() else {
            return Ok(());
        };
        self.idle();
        let size = (picture.width, picture.height);
        if self.zmap[slot].as_ref().is_none_or(|z| z.2 != size) {
            self.zmap[slot] = Some((
                committed(&self.device, size, DXGI_FORMAT_R32_FLOAT)?,
                committed_mips(
                    &self.device,
                    hiz_size(size),
                    DXGI_FORMAT_R32_FLOAT,
                    HIZ_LEVELS as u16,
                )?,
                size,
            ));
            self.prepped[slot] = Prepped::default();
        }
        let Some((zmap, hiz, _)) = self.zmap[slot].clone() else {
            return Ok(());
        };
        let prepped = Prepped::of(picture, common);
        let fresh = self.prepped[slot] != prepped;
        let bare = picture.bare.as_ref().unwrap_or(&picture.texture);
        let srv_mips = |texture: &ID3D12Resource, format: DXGI_FORMAT, at: u32, mips: (u32, u32)| {
            let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV {
                        MostDetailedMip: mips.0,
                        MipLevels: mips.1,
                        ..Default::default()
                    },
                },
            };
            // SAFETY: a slot of our heap and a live texture.
            unsafe {
                let mut cpu = self.views.GetCPUDescriptorHandleForHeapStart();
                cpu.ptr += (at * self.step) as usize;
                self.device
                    .CreateShaderResourceView(texture, Some(&view), cpu);
            }
        };
        let srv = |texture: &ID3D12Resource, format: DXGI_FORMAT, at: u32| {
            srv_mips(texture, format, at, (0, 1));
        };
        let common = &Common {
            has_ui: picture.interface.is_some(),
            ..*common
        };
        let cover = self.covers[slot].clone();
        srv(&picture.texture, picture.format, 0);
        srv(bare, picture.format, 1);
        srv(&depth.texture, depth.view_format, 2);
        srv(&zmap, DXGI_FORMAT_R32_FLOAT, 3);
        srv(&self.pano, PANORAMA_FORMAT, 4);
        srv(&picture.texture, picture.format, 5);
        match &picture.interface {
            Some((ui, format)) => srv(ui, *format, 6),
            None => srv(bare, picture.format, 6),
        }
        srv(&cover, COVER_FORMAT, 7);
        srv_mips(&hiz, DXGI_FORMAT_R32_FLOAT, 8, (0, HIZ_LEVELS));
        for level in 0..HIZ_LEVELS - 1 {
            srv_mips(&hiz, DXGI_FORMAT_R32_FLOAT, SRV_LEVELS + level, (level, 1));
        }
        let rtv_mip = |texture: &ID3D12Resource, format: DXGI_FORMAT, at: u32, mip: u32| {
            let view = D3D12_RENDER_TARGET_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_RTV {
                        MipSlice: mip,
                        PlaneSlice: 0,
                    },
                },
            };
            // SAFETY: a slot of our heap and a live texture.
            unsafe {
                let mut cpu = self.targets.GetCPUDescriptorHandleForHeapStart();
                cpu.ptr += (at * self.rtv_step) as usize;
                self.device
                    .CreateRenderTargetView(texture, Some(&view), cpu);
                cpu
            }
        };
        let rtv = |texture: &ID3D12Resource, format: DXGI_FORMAT, at: u32| {
            rtv_mip(texture, format, at, 0)
        };
        let image_target = rtv(image, self.format, 0);
        let z_target = rtv(&zmap, DXGI_FORMAT_R32_FLOAT, 1);
        let pano_target = rtv(&self.pano, PANORAMA_FORMAT, 2);
        let hud_target = hud.map(|(texture, size)| (rtv(texture, self.format, 3), size));
        let cover_target = rtv(&cover, COVER_FORMAT, 4);
        let hiz_targets: Vec<_> = (0..HIZ_LEVELS)
            .map(|level| rtv_mip(&hiz, DXGI_FORMAT_R32_FLOAT, RTV_LEVELS + level, level))
            .collect();
        let hiz_base = hiz_size(size);

        // What the picture's passes read, once each.
        let mut sources = vec![picture.texture.clone()];
        if !sources.iter().any(|t| t.as_raw() == bare.as_raw()) {
            sources.push(bare.clone());
        }
        sources.push(depth.texture.clone());
        if let Some((ui, _)) = &picture.interface {
            sources.push(ui.clone());
        }
        let whole = |list: &ID3D12GraphicsCommandList, size: (u32, u32)| {
            // SAFETY: an open list.
            unsafe {
                list.RSSetViewports(&[D3D12_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: size.0 as f32,
                    Height: size.1 as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                }]);
                list.RSSetScissorRects(&[RECT {
                    left: 0,
                    top: 0,
                    right: size.0 as i32,
                    bottom: size.1 as i32,
                }]);
            }
        };
        let fill = common.fill > 0.0;
        // SAFETY: our own list, allocator, heaps and pipelines; live
        // resources in the states named; the allocator's last list has run.
        unsafe {
            self.allocator.Reset()?;
            self.list.Reset(&self.allocator, &self.view)?;
            let list = &self.list;
            list.SetDescriptorHeaps(&[Some(self.views.clone())]);
            list.SetGraphicsRootSignature(&self.root);
            list.SetGraphicsRootDescriptorTable(0, self.views.GetGPUDescriptorHandleForHeapStart());
            list.IASetPrimitiveTopology(
                windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4),
            );
            let to_read: Vec<_> = sources
                .iter()
                .map(|t| {
                    transition(
                        t,
                        D3D12_RESOURCE_STATE_COMMON,
                        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                    )
                })
                .collect();
            list.ResourceBarrier(&to_read);
            let constants = params(common, None);
            list.SetGraphicsRoot32BitConstants(1, PARAMS, std::ptr::from_ref(&constants).cast(), 0);
            if fresh && (common.hud_apart || common.crosshair.is_some()) {
                list.ResourceBarrier(&[transition(
                    &cover,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                )]);
                list.SetPipelineState(&self.coverage);
                list.OMSetRenderTargets(1, Some(&cover_target), false, None);
                whole(list, (1, 1));
                list.DrawInstanced(3, 1, 0, 0);
                list.ResourceBarrier(&[transition(
                    &cover,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_COMMON,
                )]);
            }
            if fresh {
                list.ResourceBarrier(&[transition(
                    &zmap,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                )]);
                list.SetPipelineState(&self.prep);
                list.OMSetRenderTargets(1, Some(&z_target), false, None);
                whole(list, size);
                list.DrawInstanced(3, 1, 0, 0);
                list.ResourceBarrier(&[transition(
                    &zmap,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_COMMON,
                )]);
            }
            if (fresh && fill) || !self.pano_cleared {
                list.ResourceBarrier(&[transition(
                    &self.pano,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                )]);
                if !self.pano_cleared {
                    list.ClearRenderTargetView(pano_target, &[0.0; 4], None);
                    self.pano_cleared = true;
                }
                if fill {
                    list.SetPipelineState(&self.panorama);
                    list.OMSetRenderTargets(1, Some(&pano_target), false, None);
                    whole(list, PANORAMA);
                    list.DrawInstanced(3, 1, 0, 0);
                }
                list.ResourceBarrier(&[transition(
                    &self.pano,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_COMMON,
                )]);
            }
            list.ResourceBarrier(&[
                transition(
                    &zmap,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                ),
                transition(
                    &self.pano,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                ),
                transition(
                    &cover,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                ),
            ]);
            if fresh {
                // The pyramid, level by level from the distances, each
                // read alone by the next.
                list.SetPipelineState(&self.reduce);
                let heap = self.views.GetGPUDescriptorHandleForHeapStart();
                for (level, target) in (0u32..).zip(&hiz_targets) {
                    list.ResourceBarrier(&[transition_sub(
                        &hiz,
                        level,
                        D3D12_RESOURCE_STATE_COMMON,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                    )]);
                    let mut table = heap;
                    if level > 0 {
                        table.ptr += u64::from((SRV_LEVELS + level - 1 - 8) * self.step);
                    }
                    list.SetGraphicsRootDescriptorTable(0, table);
                    list.SetGraphicsRoot32BitConstant(1, level, 12 * 4 + 1);
                    list.OMSetRenderTargets(1, Some(target), false, None);
                    whole(list, ((hiz_base.0 >> level).max(1), (hiz_base.1 >> level).max(1)));
                    list.DrawInstanced(3, 1, 0, 0);
                    list.ResourceBarrier(&[transition_sub(
                        &hiz,
                        level,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                    )]);
                }
                list.SetGraphicsRootDescriptorTable(0, heap);
            } else {
                list.ResourceBarrier(&[transition(
                    &hiz,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                )]);
            }
            list.SetPipelineState(&self.view);
            list.OMSetRenderTargets(1, Some(&image_target), false, None);
            for eye in eyes {
                let [x, y, w, h] = eye.rect;
                let constants = params(common, Some(eye));
                list.SetGraphicsRoot32BitConstants(
                    1,
                    PARAMS,
                    std::ptr::from_ref(&constants).cast(),
                    0,
                );
                list.RSSetViewports(&[D3D12_VIEWPORT {
                    TopLeftX: x as f32,
                    TopLeftY: y as f32,
                    Width: w as f32,
                    Height: h as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                }]);
                list.RSSetScissorRects(&[RECT {
                    left: x as i32,
                    top: y as i32,
                    right: (x + w) as i32,
                    bottom: (y + h) as i32,
                }]);
                list.DrawInstanced(3, 1, 0, 0);
            }
            if let Some((target, size)) = hud_target {
                list.SetPipelineState(&self.hud);
                list.OMSetRenderTargets(1, Some(&target), false, None);
                whole(list, size);
                list.DrawInstanced(3, 1, 0, 0);
            }
            let mut to_rest: Vec<_> = sources
                .iter()
                .map(|t| {
                    transition(
                        t,
                        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                        D3D12_RESOURCE_STATE_COMMON,
                    )
                })
                .collect();
            to_rest.push(transition(
                &zmap,
                D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            ));
            to_rest.push(transition(
                &hiz,
                D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            ));
            to_rest.push(transition(
                &self.pano,
                D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            ));
            to_rest.push(transition(
                &cover,
                D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            ));

            list.ResourceBarrier(&to_rest);
            list.Close()?;
            self.queue
                .ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>()?)]);
            self.sent += 1;
            self.queue.Signal(&self.fence, self.sent)?;
        }
        self.prepped[slot] = prepped;
        sources.push(zmap);
        sources.push(hiz);
        sources.push(self.pano.clone());
        self.reading = sources;
        Ok(())
    }
}

impl Drop for View {
    fn drop(&mut self) {
        self.idle();
        // SAFETY: our event, no longer waited on.
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}

#[cfg(test)]
#[path = "view_hardware_test.rs"]
mod hardware_test;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_immersive_draws_compile() {
        use windows::core::s;
        for (entry, profile) in [
            (s!("corner"), s!("vs_5_1")),
            (s!("prep"), s!("ps_5_1")),
            (s!("panorama"), s!("ps_5_1")),
            (s!("view"), s!("ps_5_1")),
            (s!("reduce"), s!("ps_5_1")),
        ] {
            crate::host::compile(SOURCE, entry, profile).expect("immersive shader");
        }
    }

    #[test]
    fn constants_land_where_the_shader_reads_them() {
        let common = Common {
            mode: 2,
            paper_white: 200.0,
            use_bare: true,
            hud_threshold: 0.03,
            render: [1920.0, 1080.0],
            near: 0.1,
            far: 1e9,
            inverted: true,
            hud_z: 2.5,
            src_tan: [0.8, 0.45],
            axes: [[1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, -1.0, 0.0]],
            fill: 0.6,
            picture: [3840.0, 2160.0],
            hud_apart: false,
            has_ui: false,
            whole_hud: false,
            nearest: 0.0,
            crosshair: None,
        };
        let eye = Eye {
            rect: [0, 0, 10, 10],
            tan: [-1.0, 1.1, 1.2, -1.3],
            rows: [[1.0, 2.0, 3.0]; 3],
            origin: [0.5, 0.6, 0.7],
            overlay: false,
        };
        let Params(g) = params(&common, Some(&eye));
        assert_eq!(g[0][0].to_bits(), 2);
        assert_eq!(g[0][2].to_bits(), 1);
        assert_eq!(g[2][0].to_bits(), 1);
        assert_eq!(g[2][2..], [0.8, 0.45]);
        assert_eq!(g[3], [-1.0, 1.1, 1.2, -1.3]);
        assert_eq!(g[7], [0.5, 0.6, 0.7, W_MAX]);
        assert_eq!(g[10][..3], [0.0, -1.0, 0.0]);
        assert_eq!([g[11][0], g[11][2], g[11][3]], [0.6, 3840.0, 2160.0]);
    }

    #[test]
    fn the_pyramid_halves_evenly_to_its_top() {
        assert_eq!(hiz_size((2560, 1440)), (1280, 768));
        assert_eq!(hiz_size((2048, 64)), (1024, 64));
        let (w, h) = hiz_size((1921, 1081));
        assert!(w * 2 >= 1921 && h * 2 >= 1081);
        assert_eq!((w % 64, h % 64), (0, 0));
    }
}
