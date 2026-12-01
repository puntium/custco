#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

precision mediump float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
// Half a pixel of the texture being read, and how many of those each tap reaches.
uniform vec2 halfpixel;
uniform float offset;
varying vec2 v_coords;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

// One step back up of a dual Kawase blur: the picture at twice the size, each pixel a
// weighted mix of eight taps in a ring around it.
void main() {
    vec4 sum = texture2D(tex, v_coords + vec2(-halfpixel.x * 2.0, 0.0) * offset);
    sum += texture2D(tex, v_coords + vec2(-halfpixel.x, halfpixel.y) * offset) * 2.0;
    sum += texture2D(tex, v_coords + vec2(0.0, halfpixel.y * 2.0) * offset);
    sum += texture2D(tex, v_coords + vec2(halfpixel.x, halfpixel.y) * offset) * 2.0;
    sum += texture2D(tex, v_coords + vec2(halfpixel.x * 2.0, 0.0) * offset);
    sum += texture2D(tex, v_coords + vec2(halfpixel.x, -halfpixel.y) * offset) * 2.0;
    sum += texture2D(tex, v_coords + vec2(0.0, -halfpixel.y * 2.0) * offset);
    sum += texture2D(tex, v_coords + vec2(-halfpixel.x, -halfpixel.y) * offset) * 2.0;
    vec4 color = sum / 12.0;

#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0);
#endif

    gl_FragColor = color * alpha;
}
