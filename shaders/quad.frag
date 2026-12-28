#version 450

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
    color = texture(tex, uv) * pc.color;
}
