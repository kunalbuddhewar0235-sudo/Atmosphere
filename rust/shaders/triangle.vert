#version 450
// Diagnostic guest-backed vertex stream: Maxwell-decoded attribute A0.
layout(location = 0) in vec3 inPosition;
void main() {
    gl_Position = vec4(inPosition, 1.0);
}
