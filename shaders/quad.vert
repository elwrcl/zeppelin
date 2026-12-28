#version 450

layout(push_constant) uniform Push {
    vec4 dst;    // piksel: x, y, en, boy
    vec4 src;    // doku: x, y, en, boy (0..1)
    vec4 color;
    vec2 target; // hedefin piksel boyutu
} pc;

layout(location = 0) out vec2 uv;

void main() {
    vec2 corner = vec2(gl_VertexIndex & 1, gl_VertexIndex >> 1);
    vec2 pos = pc.dst.xy + corner * pc.dst.zw;
    gl_Position = vec4(pos / pc.target * 2.0 - 1.0, 0.0, 1.0);
    uv = pc.src.xy + corner * pc.src.zw;
}
