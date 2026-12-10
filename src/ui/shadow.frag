#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif

varying vec2 v_coords;
uniform vec2 size;
uniform float alpha;

// (left, top, right, bottom) in logical pixels relative to the element's top-left corner.
uniform vec4 caster;
uniform vec4 cutout;
// (sigma, offset_y, opacity) for the main elevation shadow and the tighter contact shadow.
uniform vec3 key;
uniform vec3 ambient;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

// Abramowitz & Stegun 7.1.27 approximation of erf(x), accurate to ~5e-4, computed via the
// reciprocal so intermediate powers stay small even on mediump GPUs.
vec4 erf_approx(vec4 x) {
    vec4 s = sign(x);
    vec4 a = min(abs(x), 6.0);
    vec4 t = 1.0 + a * (0.278393 + a * (0.230389 + a * (0.000972 + a * 0.078108)));
    vec4 inv = 1.0 / t;
    inv *= inv;
    return s - s * (inv * inv);
}

// Analytical 2D Gaussian blur of `box` = (left, top, right, bottom) at `pos`, shifted
// downwards by `offset_y`, with standard deviation `sigma`.
float box_shadow(vec2 pos, vec4 box, float sigma, float offset_y) {
    vec2 p = pos - vec2(0.0, offset_y);
    // sqrt(2) = 1.41421356237
    vec4 d = vec4(p - box.xy, p - box.zw) / (1.41421356 * sigma);
    vec4 e = erf_approx(d);
    return 0.25 * (e.x - e.z) * (e.y - e.w);
}

void main() {
    vec2 pos = v_coords * size;

    // Leave the interior of server-side decorated windows untouched so translucent windows
    // and their backdrop blur don't darken themselves.
    if (pos.x > cutout.x && pos.x < cutout.z && pos.y > cutout.y && pos.y < cutout.w) {
        discard;
    }

    float k = box_shadow(pos, caster, key.x, key.y) * key.z;
    float a = box_shadow(pos, caster, ambient.x, ambient.y) * ambient.z;
    float s = (1.0 - (1.0 - k) * (1.0 - a)) * alpha;

    // Premultiplied black.
    vec4 color = vec4(0.0, 0.0, 0.0, s);

#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif

    gl_FragColor = color;
}
