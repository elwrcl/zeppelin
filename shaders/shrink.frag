#version 450

// downscaled texture: four samples inside the target pixel. one sample skips rows below half size and
// makes the text flicker.
layout(set = 0, binding = 0) uniform sampler2D tex;
layout(push_constant) uniform Push {
    vec4 dst;
    vec4 src;
    vec4 color;
    vec2 target;
} pc;
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 color;

void main() {
    vec2 x = vec2(pc.src.z / pc.dst.z, 0.0) * 0.25;
    vec2 y = vec2(0.0, pc.src.w / pc.dst.w) * 0.25;
    vec4 sum = texture(tex, uv - x - y) + texture(tex, uv + x - y) +
               texture(tex, uv - x + y) + texture(tex, uv + x + y);
    color = sum * 0.25 * pc.color;
}
