#import bevy_pbr::{
    mesh_bindings::mesh,
    mesh_functions,
    mesh_functions::{
        mesh_normal_local_to_world,
    },
    skinning,
    morph::{morph_position, morph_normal, morph_tangent},
    forward_io::{Vertex, VertexOutput},
    view_transformations::position_world_to_clip,
    mesh_view_bindings::{
        globals,
        view,
    },
}
#import mtoon::types::{
    MToonMaterialUniform,
    material,
    outline_width_multiply_texture,
    outline_width_multiply_sampler,
    OUTLINE_WIDTH_MULTIPLY_TEXTURE,
    OUTLINE_WORLD_COORDINATES,
    OUTLINE_SCREEN_COORDINATES,
    uv_animation_mask_texture,
    uv_animation_mask_sampler,
    UV_ANIMATION_MASK_TEXTURE,
}

@vertex
fn vertex(vertex_no_morph: Vertex) -> VertexOutput {
    var out: VertexOutput;

#ifdef MORPH_TARGETS
    var vertex = morph_vertex(vertex_no_morph, vertex_no_morph.instance_index);
#else
    var vertex = vertex_no_morph;
#endif

    let mesh_world_from_local = mesh_functions::get_world_from_local(vertex_no_morph.instance_index);

#ifdef SKINNED
    var world_from_local = skinning::skin_model(
        vertex.joint_indices,
        vertex.joint_weights,
        vertex_no_morph.instance_index
    );
#else
    var world_from_local = mesh_world_from_local;
#endif

#ifdef VERTEX_NORMALS
#ifdef SKINNED
    out.world_normal = skinning::skin_normals(world_from_local, vertex.normal);
#else
    out.world_normal = mesh_functions::mesh_normal_local_to_world(
        vertex.normal,
        vertex_no_morph.instance_index
    );
#endif
#endif

#ifdef VERTEX_POSITIONS
    out.world_position = mesh_functions::mesh_position_local_to_world(world_from_local, vec4<f32>(vertex.position, 1.0));
#ifdef OUTLINE_PASS
    let uv0 = vertex.uv;
#ifdef VERTEX_UVS_B
    let uv1 = vertex.uv_b;
#else
    let uv1 = uv0;
#endif
    let mask_source_uv = select(uv0, uv1, material.uv_animation_mask_uv_channel == 1u);
    let mask_uv = unanimated_texture_uv(mask_source_uv, material.uv_animation_mask_uv_transform);
    let uv_animation_time = calc_uv_time(mask_uv);
    let outline_source_uv = select(uv0, uv1, material.outline_width_multiply_uv_channel == 1u);
    let animated_uv = animated_texture_uv(
        outline_source_uv,
        material.outline_width_multiply_uv_transform,
        uv_animation_time,
    );
    let outline_width = outline_width(animated_uv);
    let outline_normal = normalize(out.world_normal.xyz);
    if ((material.outline_flags & OUTLINE_WORLD_COORDINATES) != 0u) {
        out.world_position = vec4(out.world_position.xyz + outline_normal * outline_width, 1.0);
        out.position = position_world_to_clip(out.world_position.xyz);
    } else if ((material.outline_flags & OUTLINE_SCREEN_COORDINATES) != 0u) {
        let clip_position = position_world_to_clip(out.world_position.xyz);
        let clip_normal = view.clip_from_world * vec4<f32>(outline_normal, 0.0);
        let viewport_size = view.viewport.zw;
        if (abs(clip_position.w) > 1e-6 && all(viewport_size > vec2<f32>(0.0))) {
            // Differentiate clip.xy / clip.w along the world-space normal.
            // This avoids a fixed-size world-space finite difference, which
            // distorts the outline direction for close perspective views.
            let inverse_clip_w_squared = 1.0 / (clip_position.w * clip_position.w);
            let ndc_normal = (clip_normal.xy * clip_position.w - clip_position.xy * clip_normal.w)
                * inverse_clip_w_squared;
            let pixel_normal = ndc_normal * viewport_size;
            let pixel_normal_length = length(pixel_normal);
            if (pixel_normal_length > 1e-6) {
                let pixel_direction = pixel_normal / pixel_normal_length;
                let outline_width_pixels = outline_width * viewport_size.y;
                let ndc_offset = pixel_direction * (2.0 * outline_width_pixels) / viewport_size;
                out.position = clip_position + vec4<f32>(ndc_offset * clip_position.w, 0.0, 0.0);
            } else {
                out.position = clip_position;
            }
        } else {
            out.position = clip_position;
        }
    } else {
        out.position = position_world_to_clip(out.world_position.xyz);
    }
#else
    out.position = position_world_to_clip(out.world_position.xyz);
#endif
#endif

#ifdef VERTEX_UVS_A
    out.uv = vertex.uv;
#endif
#ifdef VERTEX_UVS_B
    out.uv_b = vertex.uv_b;
#endif

#ifdef VERTEX_TANGENTS
    out.world_tangent = mesh_functions::mesh_tangent_local_to_world(
        world_from_local,
        vertex.tangent,
        vertex_no_morph.instance_index
    );
#endif

#ifdef VERTEX_COLORS
    out.color = vertex.color;
#endif

#ifdef VERTEX_OUTPUT_INSTANCE_INDEX
    out.instance_index = vertex_no_morph.instance_index;
#endif

#ifdef VISIBILITY_RANGE_DITHER
    out.visibility_range_dither = mesh_functions::get_visibility_range_dither_level(
        vertex_no_morph.instance_index, mesh_world_from_local[3]);
#endif

    return out;
}

fn outline_width(uv: vec2<f32>) -> f32{
    let w = material.outline_width_factor;
    if ((material.flags & OUTLINE_WIDTH_MULTIPLY_TEXTURE) != 0) {
        let texel = textureSampleLevel(outline_width_multiply_texture, outline_width_multiply_sampler, uv, 0.0);
        return w * texel.g;
    } else {
        return w;
    }
}

fn calc_animated_uv(uv: vec2<f32>, time: f32) -> vec2<f32>{
    let translate = time * vec2(material.uv_animation_scroll_speed_x, material.uv_animation_scroll_speed_y);
    let rotate_rad = time * material.uv_animation_rotation_speed;
    let cos_rotate = cos(rotate_rad);
    let sin_rotate = sin(rotate_rad);
    let pivot = vec2<f32>(0.5, 0.5);
    let rotation = mat2x2(
        vec2<f32>(cos_rotate, sin_rotate),
        vec2<f32>(-sin_rotate, cos_rotate),
    );
    return rotation * (uv - pivot) + pivot + translate;
}

fn unanimated_texture_uv(uv: vec2<f32>, texture_transform: mat3x3<f32>) -> vec2<f32> {
    let expression_uv = (material.uv_transform * vec3(uv, 1.0)).xy;
    return (texture_transform * vec3(expression_uv, 1.0)).xy;
}

fn animated_texture_uv(
    uv: vec2<f32>,
    texture_transform: mat3x3<f32>,
    uv_animation_time: f32,
) -> vec2<f32> {
    let expression_uv = (material.uv_transform * vec3(uv, 1.0)).xy;
    let animated_uv = calc_animated_uv(expression_uv, uv_animation_time);
    return (texture_transform * vec3(animated_uv, 1.0)).xy;
}

fn calc_uv_time(uv: vec2<f32>) -> f32{
    if((material.flags & UV_ANIMATION_MASK_TEXTURE) != 0u) {
        let mask = textureSampleLevel(uv_animation_mask_texture, uv_animation_mask_sampler, uv, 0.0).b;
        return mask * globals.time;
    }else{
        return globals.time;
    }
}

#ifdef MORPH_TARGETS
fn morph_vertex(vertex_in: Vertex, instance_index: u32) -> Vertex {
    var vertex = vertex_in;
    let first_vertex = mesh[instance_index].first_vertex_index;
    let vertex_index = vertex.index - first_vertex;

    let weight_count = bevy_pbr::morph::layer_count(instance_index);
    for (var i: u32 = 0u; i < weight_count; i ++) {
        let weight = bevy_pbr::morph::weight_at(i, instance_index);
        if weight == 0.0 {
            continue;
        }
        vertex.position += weight * morph_position(vertex_index, i, instance_index);
#ifdef VERTEX_NORMALS
        vertex.normal += weight * morph_normal(vertex_index, i, instance_index);
#endif
#ifdef VERTEX_TANGENTS
        vertex.tangent += vec4(weight * morph_tangent(vertex_index, i, instance_index), 0.0);
#endif
    }
    return vertex;
}
#endif
