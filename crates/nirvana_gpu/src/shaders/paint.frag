#version 450
// Uber-shader reproducing the CPU painter (nirvana_gfx::Canvas) pixel for pixel:
// the same coverage formulas, the same 8-bit alpha rounding, straight colours in,
// premultiplied colour out (blend: ONE, ONE_MINUS_SRC_ALPHA).

layout(location = 0) flat in vec4 v_color;
layout(location = 1) flat in vec4 v_p0;
layout(location = 2) flat in vec4 v_p1;
layout(location = 3) flat in vec4 v_p2;
layout(location = 4) flat in uvec4 v_info;

layout(set = 0, binding = 0) uniform sampler2D u_glyphs;  // R8 glyph atlas
layout(set = 0, binding = 1) uniform sampler2D u_ramps;   // 1024-wide gradient LUT rows
layout(std430, set = 0, binding = 2) readonly buffer Clips { vec4 rclips[]; } clips;
layout(set = 1, binding = 0) uniform sampler2D u_image;   // image / gradient tile

layout(location = 0) out vec4 o_color;

const uint SOLID = 0u;
const uint ROUNDED_RECT = 1u;
const uint ROUNDED_BORDER = 2u;
const uint GLYPH = 3u;
const uint IMAGE = 4u;
const uint LINEAR = 5u;
const uint RADIAL = 6u;
const uint TILE = 7u;
const uint BLUR_H = 8u;
const uint BLUR_V = 9u;
const uint LAYER = 10u;
const uint SHADOW = 11u;
const uint CONIC = 12u;
const uint STYLED_BORDER = 13u;

// Rust's f32::round (half away from zero); GLSL round() leaves .5 to the driver.
float round_away(float x) {
    return sign(x) * floor(abs(x) + 0.5);
}

// effects::RoundedClip::contains_pixel
bool in_rounded_clip(vec2 p, vec4 r, float radius) {
    if (p.x < r.x || p.x > r.z || p.y < r.y || p.y > r.w) {
        return false;
    }
    if (radius <= 0.5) {
        return true;
    }
    float il = r.x + radius;
    float ir = r.z - radius;
    float it = r.y + radius;
    float ib = r.w - radius;
    float dx = 0.0;
    if (p.x < il) { dx = il - p.x; } else if (p.x > ir) { dx = p.x - ir; } else { return true; }
    float dy = 0.0;
    if (p.y < it) { dy = it - p.y; } else if (p.y > ib) { dy = p.y - ib; } else { return true; }
    return dx * dx + dy * dy <= radius * radius;
}

// nirvana_gfx::shadow: error function (Abramowitz & Stegun 7.1.26) and normal CDF.
float erf_as(float x) {
    float ax = abs(x);
    float t = 1.0 / (1.0 + 0.3275911 * ax);
    float poly = ((((1.0614054 * t - 1.4531521) * t) + 1.4214138) * t - 0.28449674) * t + 0.2548296;
    float y = 1.0 - poly * t * exp(-ax * ax);
    if (x < 0.0) { return -y; }
    return y;
}

float phi(float x) {
    return 0.5 + 0.5 * erf_as(x * 0.70710678);
}

// BlurredRoundedRect::span: blurred width of the row cut in by `inset` on both sides.
float shadow_span(vec4 s, float inset, float cx, float inv) {
    float l = s.x + inset;
    float r = s.z - inset;
    if (r <= l) { return 0.0; }
    return phi((r - cx) * inv) - phi((l - cx) * inv);
}

// shadow::rounded_rect_coverage.
float rr_coverage(vec4 b, float radius, vec2 c) {
    float cov_x = clamp(min(b.z, c.x + 0.5) - max(b.x, c.x - 0.5), 0.0, 1.0);
    float cov_y = clamp(min(b.w, c.y + 0.5) - max(b.y, c.y - 0.5), 0.0, 1.0);
    float cov = cov_x * cov_y;
    float r = min(radius, min((b.z - b.x) * 0.5, (b.w - b.y) * 0.5));
    if (cov <= 0.0 || r <= 0.5) { return cov; }
    float dx = 0.0;
    if (c.x < b.x + r) { dx = b.x + r - c.x; } else if (c.x > b.z - r) { dx = c.x - (b.z - r); }
    float dy = 0.0;
    if (c.y < b.y + r) { dy = b.y + r - c.y; } else if (c.y > b.w - r) { dy = c.y - (b.w - r); }
    if (dx <= 0.0 || dy <= 0.0) { return cov; }
    return min(cov, clamp(r + 0.5 - sqrt(dx * dx + dy * dy), 0.0, 1.0));
}

// BlurredRoundedRect::value. s = shape (x0, y0, x1, y1); r = radius; n = slices.
float shadow_value(vec4 s, float r, float sigma, uint n, vec2 c) {
    if (s.z <= s.x || s.w <= s.y) { return 0.0; }
    if (sigma < 0.3) { return rr_coverage(s, r, c); }
    float inv = 1.0 / sigma;
    float v = shadow_span(s, 0.0, c.x, inv) * (phi((s.w - r - c.y) * inv) - phi((s.y + r - c.y) * inv));
    if (n > 0u) {
        float h = r / float(n);
        for (uint k = 0u; k < n; k++) {
            float a = float(k) * h;
            float b = float(k + 1u) * h;
            float w_top = phi((s.y + b - c.y) * inv) - phi((s.y + a - c.y) * inv);
            float w_bottom = phi((s.w - a - c.y) * inv) - phi((s.w - b - c.y) * inv);
            float w = w_top + w_bottom;
            if (w > 1e-7) {
                float d = r - (float(k) + 0.5) * h;
                float inset = r - sqrt(max(r * r - d * d, 0.0));
                v += w * shadow_span(s, inset, c.x, inv);
            }
        }
    }
    return clamp(v, 0.0, 1.0);
}

uint to8(float v) {
    return uint(floor(v * 255.0 + 0.5));
}

// nirvana_gfx::border::in_rrect, radii top-left, top-right, bottom-right, bottom-left.
bool sb_in_rrect(vec2 p, vec4 box, vec2 r0, vec2 r1, vec2 r2, vec2 r3) {
    if (p.x < box.x || p.x >= box.z || p.y < box.y || p.y >= box.w) { return false; }
    if (r0.x > 0.0 && r0.y > 0.0 && p.x < box.x + r0.x && p.y < box.y + r0.y) {
        vec2 d = (p - vec2(box.x + r0.x, box.y + r0.y)) / r0; return dot(d, d) <= 1.0;
    }
    if (r1.x > 0.0 && r1.y > 0.0 && p.x > box.z - r1.x && p.y < box.y + r1.y) {
        vec2 d = (p - vec2(box.z - r1.x, box.y + r1.y)) / r1; return dot(d, d) <= 1.0;
    }
    if (r2.x > 0.0 && r2.y > 0.0 && p.x > box.z - r2.x && p.y > box.w - r2.y) {
        vec2 d = (p - vec2(box.z - r2.x, box.w - r2.y)) / r2; return dot(d, d) <= 1.0;
    }
    if (r3.x > 0.0 && r3.y > 0.0 && p.x < box.x + r3.x && p.y > box.w - r3.y) {
        vec2 d = (p - vec2(box.x + r3.x, box.w - r3.y)) / r3; return dot(d, d) <= 1.0;
    }
    return true;
}

// nirvana_gfx::border::side_of. g = (x0, y0, x1, y1); w = (top, right, bottom, left).
uint sb_side_of(vec4 g, vec4 w, vec2 p) {
    float dx0 = p.x - g.x; float dx1 = g.z - p.x; float dy0 = p.y - g.y; float dy1 = g.w - p.y;
    uint best = 0u;
    uint best_a = 2u;
    float best_b = 1e30;
    for (uint i = 0u; i < 4u; i++) {
        bool wedge; float depth; float wid;
        if (i == 0u) {
            wedge = dx0 * w.x >= dy0 * w.w && dx1 * w.x >= dy0 * w.y; depth = dy0; wid = w.x;
        } else if (i == 1u) {
            wedge = dy0 * w.y > dx1 * w.x && dy1 * w.y > dx1 * w.z; depth = dx1; wid = w.y;
        } else if (i == 2u) {
            wedge = dx0 * w.z >= dy1 * w.w && dx1 * w.z >= dy1 * w.y; depth = dy1; wid = w.z;
        } else {
            wedge = dy0 * w.w > dx0 * w.x && dy1 * w.w > dx0 * w.z; depth = dx0; wid = w.w;
        }
        if (wid <= 0.0) { continue; }
        uint ka = wedge ? 0u : 1u;
        float kb = depth / wid;
        if (ka < best_a || (ka == best_a && kb < best_b)) { best = i; best_a = ka; best_b = kb; }
    }
    return best;
}

float sb_band(uint code) {
    if (code == 0u) { return 0.0; }
    if (code == 1u) { return 1.0 / 3.0; }
    if (code == 2u) { return 0.5; }
    if (code == 3u) { return 2.0 / 3.0; }
    return 1.0;
}

// nirvana_gfx::border::sample. flags: side | pattern << 2 | d0 << 4 | d1 << 8.
bool sb_sample(vec4 g, vec4 w, float r, uint flags, float dash, float period, vec2 p) {
    if (!sb_in_rrect(p, g, vec2(r), vec2(r), vec2(r), vec2(r))) { return false; }
    vec4 inner = vec4(g.x + w.w, g.y + w.x, g.z - w.y, g.w - w.z);
    vec2 i0 = vec2(max(r - w.w, 0.0), max(r - w.x, 0.0));
    vec2 i1 = vec2(max(r - w.y, 0.0), max(r - w.x, 0.0));
    vec2 i2 = vec2(max(r - w.y, 0.0), max(r - w.z, 0.0));
    vec2 i3 = vec2(max(r - w.w, 0.0), max(r - w.z, 0.0));
    if (sb_in_rrect(p, inner, i0, i1, i2, i3)) { return false; }
    uint side = flags & 3u;
    if (sb_side_of(g, w, p) != side) { return false; }
    float thick; float along; float depth;
    if (side == 0u) { thick = w.x; along = p.x - g.x; depth = p.y - g.y; }
    else if (side == 1u) { thick = w.y; along = p.y - g.y; depth = g.z - p.x; }
    else if (side == 2u) { thick = w.z; along = p.x - g.x; depth = g.w - p.y; }
    else { thick = w.w; along = p.y - g.y; depth = p.x - g.x; }
    float d = depth / thick;
    float d0 = sb_band((flags >> 4) & 15u);
    float d1 = sb_band((flags >> 8) & 15u);
    if (d < d0 || d >= d1) {
        if (!(d1 >= 1.0 && d >= d0)) { return false; }
    }
    uint pat = (flags >> 2) & 3u;
    if (pat == 1u) {
        float rem = along - period * floor(along / period);
        if (rem >= period) { rem -= period; }
        if (rem < 0.0) { rem += period; }
        return rem < dash;
    }
    if (pat == 2u) {
        float c = (floor(along / period) + 0.5) * period;
        float h = thick * 0.5;
        float ex = along - c; float ey = depth - h;
        return ex * ex + ey * ey <= h * h;
    }
    return true;
}

void main() {
    vec2 p = gl_FragCoord.xy;
    uint kind = v_info.x;
    for (uint i = 0u; i < v_info.z; i++) {
        uint k = (v_info.y + i) * 2u;
        if (!in_rounded_clip(p, clips.rclips[k], clips.rclips[k + 1u].x)) {
            discard;
        }
    }
    vec3 rgb = v_color.rgb;
    float a = v_color.a;

    if (kind == LAYER) {
        // Offscreen PushLayer/PopLayer composite (u_image holds premultiplied RGBA in 0..1).
        uint lflags = v_info.w;
        vec4 s = vec4(0.0);
        if (lflags == 2u) {
            float nw = v_p2.x * p.x + v_p2.y * p.y + v_p2.z;
            if (nw <= 1e-6) {
                discard;
            }
            float sx = (v_p0.x * p.x + v_p0.y * p.y + v_p0.z) / nw - 0.5;
            float sy = (v_p1.x * p.x + v_p1.y * p.y + v_p1.z) / nw - 0.5;
            float fx0 = floor(sx);
            float fy0 = floor(sy);
            float fx = sx - fx0;
            float fy = sy - fy0;
            int ix0 = int(fx0);
            int iy0 = int(fy0);
            int lw = int(v_p0.w);
            int lh = int(v_p1.w);
            for (int dy = 0; dy <= 1; dy++) {
                float wy = (dy == 0) ? (1.0 - fy) : fy;
                int syi = iy0 + dy;
                if (syi >= 0 && syi < lh) {
                    for (int dx = 0; dx <= 1; dx++) {
                        int sxi = ix0 + dx;
                        if (sxi >= 0 && sxi < lw) {
                            float wx = (dx == 0) ? (1.0 - fx) : fx;
                            s += texelFetch(u_image, ivec2(sxi, syi), 0) * (wx * wy);
                        }
                    }
                }
            }
        } else {
            s = texelFetch(u_image, ivec2(int(floor(p.x)), int(floor(p.y))), 0);
            if (lflags == 1u) {
                if (s.a > 0.0001) {
                    vec3 straight = clamp(s.rgb / s.a, 0.0, 1.0);
                    vec3 mapped = vec3(
                        clamp(dot(v_p0.xyz, straight) + v_p0.w, 0.0, 1.0),
                        clamp(dot(v_p1.xyz, straight) + v_p1.w, 0.0, 1.0),
                        clamp(dot(v_p2.xyz, straight) + v_p2.w, 0.0, 1.0)
                    );
                    s = vec4(mapped * s.a, s.a);
                }
            }
        }
        float sa = s.a * v_color.a;
        if (sa <= 0.0005) {
            discard;
        }
        o_color = vec4(s.rgb * v_color.a, sa);
    } else {
        if (kind == ROUNDED_RECT) {
        // Canvas::fill_rounded_rect. p0 = inner edges (l, t, r, b); p1 = (radius, il_u, ir_u).
        float dy = 0.0;
        if (p.y < v_p0.y) { dy = v_p0.y - p.y; } else if (p.y > v_p0.w) { dy = p.y - v_p0.w; }
        float x = floor(p.x);
        if (dy > 0.0 && (x < v_p1.y || x >= v_p1.z)) {
            float dx = 0.0;
            if (p.x < v_p0.x) { dx = v_p0.x - p.x; } else if (p.x > v_p0.z) { dx = p.x - v_p0.z; }
            float dist = sqrt(dx * dx + dy * dy);
            float cov = clamp(v_p1.x + 0.5 - dist, 0.0, 1.0);
            if (cov <= 0.0) { discard; }
            a = round_away(a * cov);
        }
    } else if (kind == ROUNDED_BORDER) {
        // Canvas::draw_rounded_borders. p0 = (cx, cy, bx, by); p1 = (radius, stroke); flags = sides.
        float cx = v_p0.x;
        float cy = v_p0.y;
        float bx = v_p0.z;
        float by = v_p0.w;
        float r = v_p1.x;
        float stroke = v_p1.y;
        float qy = abs(p.y - cy) - by;
        float qx = abs(p.x - cx) - bx;
        uint sides = v_info.w;
        if (sides != 15u) {
            bool on_top = p.y < cy && qy >= -stroke - 1.0 && abs(p.x - cx) <= bx;
            bool on_bottom = p.y >= cy && qy >= -stroke - 1.0 && abs(p.x - cx) <= bx;
            bool on_left = p.x < cx && qx >= -stroke - 1.0 && abs(p.y - cy) <= by;
            bool on_right = p.x >= cx && qx >= -stroke - 1.0 && abs(p.y - cy) <= by;
            if ((on_top && (sides & 1u) == 0u) || (on_right && (sides & 2u) == 0u)
                || (on_bottom && (sides & 4u) == 0u) || (on_left && (sides & 8u) == 0u)) {
                discard;
            }
        }
        float sdf = 0.0;
        if (qx > 0.0 && qy > 0.0) {
            sdf = sqrt(qx * qx + qy * qy) - r;
        } else {
            sdf = max(qx, qy) - r;
        }
        if (sdf > 0.5 || sdf < -stroke - 0.5) { discard; }
        float cov = min(clamp(0.5 - sdf, 0.0, 1.0), clamp(sdf + stroke + 0.5, 0.0, 1.0));
        if (cov <= 0.0) { discard; }
        a = round_away(a * cov);
    } else if (kind == STYLED_BORDER) {
        // Canvas::draw_styled_border. p0 = box; p1 = widths; p2 = (radius, dash, period).
        vec2 px = floor(p);
        uint n = 0u;
        for (int j = 0; j < 4; j++) {
            for (int i = 0; i < 4; i++) {
                vec2 sp = px + vec2((float(i) + 0.5) * 0.25, (float(j) + 0.5) * 0.25);
                if (sb_sample(v_p0, v_p1, v_p2.x, v_info.w, v_p2.y, v_p2.z, sp)) { n++; }
            }
        }
        if (n == 0u) { discard; }
        a = round_away(a * (float(n) / 16.0));
    } else if (kind == GLYPH) {
        // Canvas::draw_text. p0 = (gx_base, gy_base, w, h); p1 = (atlas x, atlas y, baseline, shear).
        int x = int(floor(p.x));
        int y = int(floor(p.y));
        int shear_dx = 0;
        if (v_p1.w > 0.0) {
            shear_dx = int(round_away((v_p1.z - float(y)) * v_p1.w));
        }
        int gx = x - int(v_p0.x) - shear_dx;
        int gy = y - int(v_p0.y);
        if (gx < 0 || gy < 0 || gx >= int(v_p0.z) || gy >= int(v_p0.w)) { discard; }
        uint cov = to8(texelFetch(u_glyphs, ivec2(int(v_p1.x) + gx, int(v_p1.y) + gy), 0).r);
        if (cov == 0u) { discard; }
        uint ca = uint(a);
        uint eff = cov;
        if (ca != 255u) {
            uint t = ca * cov + 128u;
            eff = (t + (t >> 8u)) >> 8u;
        }
        a = float(eff);
    } else if (kind == IMAGE) {
        // Canvas::draw_image fixed-point bilinear. p0 = (x, y, inv_w, inv_h); p1 = (max_sx, max_sy).
        float fx = clamp((p.x - v_p0.x) * v_p0.z - 0.5, 0.0, v_p1.x);
        float fy = clamp((p.y - v_p0.y) * v_p0.w - 0.5, 0.0, v_p1.y);
        int x_lo = int(floor(fx));
        int y_lo = int(floor(fy));
        int x_hi = min(x_lo + 1, int(v_p1.x));
        int y_hi = min(y_lo + 1, int(v_p1.y));
        uint wx = uint(floor((fx - float(x_lo)) * 256.0 + 0.5));
        uint wy = uint(floor((fy - float(y_lo)) * 256.0 + 0.5));
        uint w00 = (256u - wx) * (256u - wy);
        uint w10 = wx * (256u - wy);
        uint w01 = (256u - wx) * wy;
        uint w11 = wx * wy;
        vec4 t00 = floor(texelFetch(u_image, ivec2(x_lo, y_lo), 0) * 255.0 + 0.5);
        vec4 t10 = floor(texelFetch(u_image, ivec2(x_hi, y_lo), 0) * 255.0 + 0.5);
        vec4 t01 = floor(texelFetch(u_image, ivec2(x_lo, y_hi), 0) * 255.0 + 0.5);
        vec4 t11 = floor(texelFetch(u_image, ivec2(x_hi, y_hi), 0) * 255.0 + 0.5);
        uvec4 s = uvec4(t00) * w00 + uvec4(t10) * w10 + uvec4(t01) * w01 + uvec4(t11) * w11;
        uvec4 c = (s + 32768u) >> 16u;
        rgb = vec3(c.rgb);
        a = float(c.a);
    } else if (kind == LINEAR || kind == RADIAL || kind == CONIC) {
        // nirvana_gfx::gradient::Resolved. p0 = geometry (centre, then direction / inverse
        // radii / from-turns); p1 = (t_off, inv, 0, ramp row); flags bit 0 = repeating.
        vec2 d = p - v_p0.xy;
        float t = 0.0;
        if (kind == LINEAR) {
            t = d.x * v_p0.z + d.y * v_p0.w;
        } else if (kind == RADIAL) {
            vec2 e = d * v_p0.zw;
            t = sqrt(e.x * e.x + e.y * e.y);
        } else {
            float turns = atan(d.x, -d.y) * 0.15915494 - v_p0.z;
            t = turns - floor(turns);
        }
        float u = (t + v_p1.x) * v_p1.y;
        if ((v_info.w & 1u) != 0u) {
            u = u - floor(u);
        } else {
            u = clamp(u, 0.0, 1.0);
        }
        int idx = min(int(u * 1023.0 + 0.5), 1023);
        vec4 c = floor(texelFetch(u_ramps, ivec2(idx, int(v_p1.w)), 0) * 255.0 + 0.5);
        rgb = c.rgb;
        a = c.a;
    } else if (kind == BLUR_H) {
        // Horizontal box blur pass over [ix0..ix1] x [iy0..iy1], rad = v_p1.x.
        int ix0 = int(v_p0.x);
        int ix1 = int(v_p0.z);
        int rad = int(v_p1.x);
        int px = int(floor(p.x));
        int py = int(floor(p.y));
        int lo = max(ix0, px - rad);
        int hi = min(ix1, px + rad);
        uvec3 sum = uvec3(0u);
        uint count = 0u;
        for (int sx = lo; sx <= hi; sx++) {
            sum += uvec3(floor(texelFetch(u_image, ivec2(sx, py), 0).rgb * 255.0 + 0.5));
            count++;
        }
        rgb = vec3(sum / max(count, 1u));
        a = 255.0;
    } else if (kind == BLUR_V) {
        // Vertical box blur pass over [ix0..ix1] x [iy0..iy1], rad = v_p1.x.
        int iy0 = int(v_p0.y);
        int iy1 = int(v_p0.w);
        int rad = int(v_p1.x);
        int px = int(floor(p.x));
        int py = int(floor(p.y));
        int lo = max(iy0, py - rad);
        int hi = min(iy1, py + rad);
        uvec3 sum = uvec3(0u);
        uint count = 0u;
        for (int sy = lo; sy <= hi; sy++) {
            sum += uvec3(floor(texelFetch(u_image, ivec2(px, sy), 0).rgb * 255.0 + 0.5));
            count++;
        }
        rgb = vec3(sum / max(count, 1u));
        a = 255.0;
    } else if (kind == SHADOW) {
        // Canvas::draw_box_shadow. p0 = blurred shape; p1 = (radius, sigma, clip radius,
        // slices); p2 = clip box; flags bit 0 = inset, bit 1 = inset with an empty hole.
        float cov = rr_coverage(v_p2, v_p1.z, p);
        float alpha = 0.0;
        if ((v_info.w & 1u) != 0u) {
            if ((v_info.w & 2u) != 0u) {
                alpha = cov;
            } else {
                alpha = cov * (1.0 - shadow_value(v_p0, v_p1.x, v_p1.y, uint(v_p1.w), p));
            }
        } else {
            if (cov >= 1.0) { discard; }
            alpha = (1.0 - cov) * shadow_value(v_p0, v_p1.x, v_p1.y, uint(v_p1.w), p);
        }
        a = round_away(a * alpha);
    } else if (kind == TILE) {
        // Canvas::fill_tiled_gradient. p0 = (origin x, origin y, tile w, tile h).
        int tw = int(v_p0.z);
        int th = int(v_p0.w);
        int tx = (int(floor(p.x)) - int(v_p0.x)) % tw;
        int ty = (int(floor(p.y)) - int(v_p0.y)) % th;
        if (tx < 0) { tx += tw; }
        if (ty < 0) { ty += th; }
        vec4 c = floor(texelFetch(u_image, ivec2(tx, ty), 0) * 255.0 + 0.5);
        rgb = c.rgb;
        a = c.a;
        }

        if (a < 0.5) {
            discard;
        }
        float af = a / 255.0;
        o_color = vec4(rgb * (af / 255.0), af);
    }
}
