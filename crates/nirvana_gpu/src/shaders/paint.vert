#version 450
// One instanced quad per primitive. The quad is already snapped to whole pixels and
// clipped to the rectangular clip on the CPU; the fragment shader does the rest.

layout(location = 0) in vec4 a_quad;   // x0, y0, x1, y1 in device pixels
layout(location = 1) in vec4 a_color;  // straight RGBA, 0..255
layout(location = 2) in vec4 a_p0;
layout(location = 3) in vec4 a_p1;
layout(location = 4) in vec4 a_p2;
layout(location = 5) in vec4 a_p3;    // corner radii: top-left (x, y), top-right (x, y)
layout(location = 6) in vec4 a_p4;    // corner radii: bottom-right (x, y), bottom-left (x, y)
layout(location = 7) in uvec4 a_info;  // kind, rounded-clip start, rounded-clip count, flags

layout(push_constant) uniform Frame { vec2 inv_half_size; } frame;

layout(location = 0) flat out vec4 v_color;
layout(location = 1) flat out vec4 v_p0;
layout(location = 2) flat out vec4 v_p1;
layout(location = 3) flat out vec4 v_p2;
layout(location = 4) flat out uvec4 v_info;
layout(location = 5) flat out vec4 v_p3;
layout(location = 6) flat out vec4 v_p4;

void main() {
    int i = gl_VertexIndex;
    vec2 corner = vec2(float(i & 1), float((i >> 1) & 1));
    vec2 p = mix(a_quad.xy, a_quad.zw, corner);
    gl_Position = vec4(p * frame.inv_half_size - 1.0, 0.0, 1.0);
    v_color = a_color;
    v_p0 = a_p0;
    v_p1 = a_p1;
    v_p2 = a_p2;
    v_info = a_info;
    v_p3 = a_p3;
    v_p4 = a_p4;
}
