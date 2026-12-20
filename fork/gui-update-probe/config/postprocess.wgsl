struct Uniforms {
    resolution: vec2<f32>,
    age: f32,
    pad: f32,
};
@group(0) @binding(0) var<uniform> uniforms: Uniforms;
@group(0) @binding(1) var input: texture_2d<f32>;
@group(0) @binding(2) var samples: sampler;

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = array(vec2f(-1., -1.), vec2f(3., -1.), vec2f(-1., 3.));
    return vec4f(p[i], 0., 1.);
}

@fragment
fn fs_main(@builtin(position) point: vec4f) -> @location(0) vec4f {
    let pixel = textureSample(input, samples, point.xy / uniforms.resolution);
    let shade = 0.35;
    return vec4f(pixel.rgb * 0.65 + vec3f(0., shade, 0.) * pixel.a, pixel.a);
}
