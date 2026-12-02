#version 450
// Large centered diagnostic triangle. Positions are in Vulkan NDC.
vec2 positions[3] = vec2[](vec2(0.0,0.82), vec2(0.82,-0.72), vec2(-0.82,-0.72));
void main() {
    gl_Position = vec4(positions[gl_VertexIndex], 0.0, 1.0);
}
