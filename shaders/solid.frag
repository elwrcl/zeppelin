#version 450

layout(push_constant) uniform Push {
    vec4 dst;
    vec4 src;
    vec4 color;
    vec2 target;
} pc;
layout(location = 0) out vec4 color;

void main() {
    color = pc.color;
}
