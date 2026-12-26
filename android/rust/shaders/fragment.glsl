#version 450

layout(location = 0) out vec4 fragColor;

void main() {
    vec2 uv = gl_FragCoord.xy / vec2(1024.0, 768.0);
    vec3 color = mix(vec3(0.05, 0.07, 0.12), vec3(0.95, 0.45, 0.15), uv.x);
    color = mix(color, vec3(0.15, 0.55, 0.95), uv.y);
    fragColor = vec4(color, 1.0);
}