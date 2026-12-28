#version 450
layout(location=0) out vec4 outColor;
void main() {
    // High-contrast green/cyan diagnostic output; a black surface is unmistakable.
    outColor = vec4(0.05, 1.0, 0.12, 1.0);
}
