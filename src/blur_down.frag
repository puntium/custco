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

// One step down of a dual Kawase blur: the picture at half the size, each pixel a weighted
// mix of five taps around it.
void main() {
    vec4 sum = texture2D(tex, v_coords) * 4.0;
    sum += texture2D(tex, v_coords - halfpixel * offset);
    sum += texture2D(tex, v_coords + halfpixel * offset);
    sum += texture2D(tex, v_coords + vec2(halfpixel.x, -halfpixel.y) * offset);
    sum += texture2D(tex, v_coords - vec2(halfpixel.x, -halfpixel.y) * offset);
    vec4 color = sum / 8.0;

#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0);
#endif

    gl_FragColor = color * alpha;
}
