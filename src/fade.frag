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
// How faded the window is, from 0 (as it is) to 1 (fully faded).
uniform float fade;
varying vec2 v_coords;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

// What a fully faded window loses: most of its colour, some of its brightness, and most of
// its opacity, so the chosen window stands out from see-through neighbours.
const float SATURATION_LOSS = 0.85;
const float DIMMING = 0.25;
const float TRANSPARENCY = 0.65;

void main() {
    vec4 color = texture2D(tex, v_coords);

#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0);
#endif

    // The colour is premultiplied by its alpha, and so is its luminance, so mixing the two
    // keeps it that way.
    float luma = dot(color.rgb, vec3(0.2126, 0.7152, 0.0722));
    vec3 faded = mix(color.rgb, vec3(luma), SATURATION_LOSS * fade) * (1.0 - DIMMING * fade);
    // Premultiplied, so scaling the whole colour makes it see-through.
    color = vec4(faded, color.a) * alpha * (1.0 - TRANSPARENCY * fade);

#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif

    gl_FragColor = color;
}
