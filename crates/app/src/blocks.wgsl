// One instance per block. Positions are pixels within the treemap.

struct View {
    // Treemap pixels to screen pixels: position * scale + offset.
    scale: vec2<f32>,
    offset: vec2<f32>,
    screen: vec2<f32>,
    opacity: f32,
    pixel: f32,
}

@group(0) @binding(0) var<uniform> view: View;
override linear_target: bool = false;

struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) from_centre: vec2<f32>,
    @location(2) @interpolate(flat) half_size: vec2<f32>,
    // Corner radius, and 1 for hatched blocks.
    @location(3) @interpolate(flat) style: vec2<f32>,
}

@vertex
fn vertex(
    @builtin(vertex_index) index: u32,
    @location(0) rect: vec4<f32>,
    @location(1) color: vec4<f32>,
    @location(2) style: vec2<f32>,
) -> Vertex {
    let corner = vec2<f32>(f32(index & 1u), f32(index >> 1u));
    let size = rect.zw * view.scale;
    let at = rect.xy * view.scale + view.offset + corner * size;
    var out: Vertex;
    out.position = vec4<f32>(at.x / view.screen.x * 2.0 - 1.0, 1.0 - at.y / view.screen.y * 2.0, 0.0, 1.0);
    out.color = color;
    out.from_centre = (corner - 0.5) * size;
    out.half_size = size * 0.5;
    out.style = style;
    return out;
}

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

@fragment
fn fragment(in: Vertex) -> @location(0) vec4<f32> {
    let radius = in.style.x;
    var cover = 1.0;
    if radius > 0.0 {
        let q = abs(in.from_centre) - in.half_size + radius;
        cover = clamp(0.5 - (length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius), 0.0, 1.0);
    }
    var color = in.color.rgb;
    if in.style.y > 0.0 {
        // Diagonal stripes, 7 pixels apart.
        let period = 7.0 * view.pixel;
        let d = abs(fract((in.position.x + in.position.y) / period) - 0.5) * period;
        color = mix(color * 0.72, color, smoothstep(0.4, 1.4, d * 0.7071 / view.pixel));
    }
    if linear_target {
        color = to_linear(color);
    }
    let alpha = in.color.a * cover * view.opacity;
    return vec4<f32>(color * alpha, alpha);
}
