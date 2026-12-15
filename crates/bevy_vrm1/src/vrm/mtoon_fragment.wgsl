#import bevy_pbr::{
    forward_io::{
        VertexOutput,
        FragmentOutput,
    },
    pbr_fragment::pbr_input_from_vertex_output,
    pbr_functions::calculate_tbn_mikktspace,
    pbr_types::PbrInput,
    mesh_view_types::DIRECTIONAL_LIGHT_FLAGS_SHADOWS_ENABLED_BIT,
    shadows::fetch_directional_shadow,
    ambient::ambient_light,
    mesh_view_bindings::{
        view,
        lights,
        globals,
    },
}
#import mtoon::types::{
    MToonInput,
    MToonMaterialUniform,
    material,
    base_color_texture,
    base_color_sampler,
    shading_shift_texture,
    shading_shift_texture_sampler,
    shade_multiply_texture,
    shade_multiply_texture_sampler,
    rim_multiply_texture,
    rim_multiply_sampler,
    uv_animation_mask_texture,
    uv_animation_mask_sampler,
    matcap_texture,
    matcap_sampler,
    emissive_texture,
    emissive_sampler,
    normal_map_texture,
    normal_map_sampler,
    BASE_COLOR_TEXTURE,
    SHADING_SHIFT_TEXTURE,
    SHADE_MULTIPLY_TEXTURE,
    RIM_MAP_TEXTURE,
    UV_ANIMATION_MASK_TEXTURE,
    MATCAP_TEXTURE,
    EMISSIVE_TEXTURE,
    NORMAL_MAP_TEXTURE,
    NORMAL_MAP_TWO_COMPONENT,
    FLIP_NORMAL_MAP_Y,
    DOUBLE_SIDED,
    ALPHA_MODE_MASK,
    ALPHA_MODE_BLEND,
    ALPHA_MODE_ALPHA_TO_COVERAGE,
    OUTLINE_WORLD_COORDINATES,
    OUTLINE_SCREEN_COORDINATES,
}

@fragment
fn fragment(
    in: VertexOutput,
    @builtin(front_facing) is_front: bool,
) -> FragmentOutput {
#ifdef OUTLINE_PASS
    if ((material.outline_flags & (OUTLINE_WORLD_COORDINATES | OUTLINE_SCREEN_COORDINATES)) == 0u) {
        discard;
    }
#endif

    let uv0 = in.uv;
    var uv1 = uv0;
#ifdef VERTEX_UVS_B
    uv1 = in.uv_b;
#endif
    let mask_source_uv = select(uv0, uv1, material.uv_animation_mask_uv_channel == 1u);
    let mask_uv = unanimated_texture_uv(mask_source_uv, material.uv_animation_mask_uv_transform);
    let uv_animation_time = calc_uv_time(mask_uv);
    let base_source_uv = select(uv0, uv1, material.base_color_uv_channel == 1u);
    let base_uv = animated_texture_uv(
        base_source_uv,
        material.base_color_uv_transform,
        uv_animation_time,
    );
    let normal_source_uv = select(uv0, uv1, material.normal_map_uv_channel == 1u);
    let normal_uv = animated_texture_uv(
        normal_source_uv,
        material.normal_map_uv_transform,
        uv_animation_time,
    );

    var out: FragmentOutput;
    let pbr_input = make_pbr_input(in, is_front, base_uv, normal_uv);
    let mtoon_input = make_mtoon_input(in, uv0, uv1, uv_animation_time, pbr_input);
    out.color = apply_mtoon_lighting(mtoon_input);

#ifdef OUTLINE_PASS
    let outline_color = material.outline_color.rgb * mix(vec3(1.), out.color.rgb, material.outline_lighting_mix_factor);
    out.color = vec4(outline_color, mtoon_input.lit_color.a);
#endif

    return out;
}

fn make_pbr_input(
    vertex_input: VertexOutput,
    is_front: bool,
    base_uv: vec2<f32>,
    normal_uv: vec2<f32>,
) -> PbrInput{
    let double_sided = (material.flags & DOUBLE_SIDED) != 0;
    var pbr_input = pbr_input_from_vertex_output(vertex_input, is_front, double_sided);
    pbr_input.material.metallic = 0.0;
    pbr_input.material.emissive = material.emissive_color;
    if ((material.flags & NORMAL_MAP_TEXTURE) != 0u) {
        let sampled_normal = textureSampleBias(
            normal_map_texture,
            normal_map_sampler,
            normal_uv,
            view.mip_bias,
        ).rgb;
        var tangent_normal = sampled_normal * 2.0 - vec3(1.0);
        if ((material.flags & NORMAL_MAP_TWO_COMPONENT) != 0u) {
            tangent_normal = vec3(sampled_normal.rg * 2.0 - vec2(1.0), 0.0);
            tangent_normal.z = sqrt(max(1.0 - dot(tangent_normal.xy, tangent_normal.xy), 0.0));
        }
        tangent_normal.x *= material.normal_map_scale;
        tangent_normal.y *= material.normal_map_scale;
        let tangent_normal_length_squared = dot(tangent_normal, tangent_normal);
        // WGSL has no `isFinite` builtin. Bound components before normalize;
        // this ceiling also keeps the squared length finite.
        let tangent_normal_components_bounded = all(abs(tangent_normal) < vec3<f32>(1e19));
        if tangent_normal_components_bounded && tangent_normal_length_squared > 1e-12 {
            tangent_normal *= inverseSqrt(tangent_normal_length_squared);
        } else {
            // A zero or non-finite decoded normal should leave the geometric normal flat.
            tangent_normal = vec3(0.0, 0.0, 1.0);
        }
        if ((material.flags & FLIP_NORMAL_MAP_Y) != 0u) {
            tangent_normal.y = -tangent_normal.y;
        }
        if (double_sided && !is_front) {
            tangent_normal = -tangent_normal;
        }

        let can_use_mikk_frame =
            material.normal_map_tangent_uv_channel == material.normal_map_uv_channel
            && affine_is_identity(material.uv_transform)
            && affine_is_identity(material.normal_map_uv_transform)
            && material.uv_animation_scroll_speed_x == 0.0
            && material.uv_animation_scroll_speed_y == 0.0
            && material.uv_animation_rotation_speed == 0.0;
#ifdef VERTEX_TANGENTS
        if (can_use_mikk_frame) {
            let tbn = calculate_tbn_mikktspace(pbr_input.world_normal, vertex_input.world_tangent);
            pbr_input.N = normalize(tbn * tangent_normal);
        } else
#endif
        {
            // Build the frame from the exact UVs used to sample the normal map.
            // This keeps UV1, KHR_texture_transform, and animated UV mappings in
            // the same coordinate system, including when Bevy generated tangents
            // from UV0 because the mesh had no authored TANGENT attribute.
            let position_dx = dpdx(vertex_input.world_position.xyz);
            let position_dy = dpdy(vertex_input.world_position.xyz);
            let uv_dx = dpdx(normal_uv);
            let uv_dy = dpdy(normal_uv);
            let uv_determinant = uv_dx.x * uv_dy.y - uv_dx.y * uv_dy.x;
            if abs(uv_determinant) > 1e-8 {
                let inverse_uv_determinant = 1.0 / uv_determinant;
                let dp_du = (position_dx * uv_dy.y - position_dy * uv_dx.y)
                    * inverse_uv_determinant;
                let dp_dv = (position_dy * uv_dx.x - position_dx * uv_dy.x)
                    * inverse_uv_determinant;
                let surface_normal = normalize(pbr_input.world_normal);
                let tangent_candidate = dp_du - surface_normal * dot(surface_normal, dp_du);
                let tangent_length_squared = dot(tangent_candidate, tangent_candidate);
                if tangent_length_squared > 1e-12 {
                    let tangent = tangent_candidate * inverseSqrt(tangent_length_squared);
                    let bitangent_candidate = dp_dv
                        - surface_normal * dot(surface_normal, dp_dv)
                        - tangent * dot(tangent, dp_dv);
                    let bitangent_length_squared = dot(bitangent_candidate, bitangent_candidate);
                    if bitangent_length_squared > 1e-12 {
                        let bitangent = bitangent_candidate * inverseSqrt(bitangent_length_squared);
                        let tbn = mat3x3(tangent, bitangent, surface_normal);
                        pbr_input.N = normalize(tbn * tangent_normal);
                    }
                }
            }
        }
    }
    // Keep the possible alpha discard after the derivative operations above.
    pbr_input.material.base_color = lit_color(base_uv);
    return pbr_input;
}

fn affine_is_identity(transform: mat3x3<f32>) -> bool {
    let epsilon = vec3<f32>(1e-6);
    return all(abs(transform[0] - vec3<f32>(1.0, 0.0, 0.0)) < epsilon)
        && all(abs(transform[1] - vec3<f32>(0.0, 1.0, 0.0)) < epsilon)
        && all(abs(transform[2] - vec3<f32>(0.0, 0.0, 1.0)) < epsilon);
}

// Match UniVRM MToon10's alpha blending threshold (EPSILON_FP16).
const MTOON_ALPHA_EPSILON: f32 = 0.0009765625;

fn lit_color(uv: vec2<f32>) -> vec4<f32> {
    var base_color = material.base_color;
    if((material.flags & BASE_COLOR_TEXTURE) != 0u) {
        base_color *= textureSampleBias(base_color_texture, base_color_sampler, uv, view.mip_bias);
    }
    if ((material.flags & ALPHA_MODE_BLEND) != 0u) {
        if (base_color.a < MTOON_ALPHA_EPSILON) {
            discard;
        }
    }
    if((material.flags & ALPHA_MODE_MASK) != 0u || (material.flags & ALPHA_MODE_ALPHA_TO_COVERAGE) != 0u) {
        let raw = base_color.a;
        let tmpAlpha = (raw - material.alpha_cutoff) / max(fwidth(raw), 0.00001) + 0.5;
        if(tmpAlpha < material.alpha_cutoff) {
            discard;
        }else{
            base_color.a = 1.0;
        }
    }
#ifdef OUTLINE_PASS
    if((material.flags & ALPHA_MODE_BLEND) != 0u) {
        base_color.a = 1.0;
    }
#endif
    return base_color;
}

fn make_mtoon_input(
    in: VertexOutput,
    uv: vec2<f32>,
    uv_b: vec2<f32>,
    uv_animation_time: f32,
    pbr_input: PbrInput,
) -> MToonInput{
    return MToonInput(
        pbr_input,
        uv,
        uv_b,
        uv_animation_time,
        pbr_input.V,
        in.world_position,
        pbr_input.N,
        pbr_input.material.base_color,
    );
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
        let mask = textureSampleBias(uv_animation_mask_texture, uv_animation_mask_sampler, uv, view.mip_bias).b;
        return mask * globals.time;
    }else{
        return globals.time;
    }
}

fn apply_mtoon_lighting(in: MToonInput) -> vec4<f32> {
    let direct = apply_directional_lights(in);
    let in_direct = apply_global_illumination(in);
    let emissive = apply_emissive_light(in);
    let rim = apply_rim_lighting(
        in.pbr,
        in.uv,
        in.uv_b,
        in.uv_animation_time,
        direct,
        in_direct,
    );
    return vec4<f32>(direct + in_direct + emissive + rim, in.lit_color.a);
}

fn apply_directional_lights(in: MToonInput) -> vec3<f32>{
    var direct: vec3<f32> = vec3(0.);
    var shade_color: vec3<f32> = calc_shade_color(in);
    var shading: f32 = 0.0;
    for (var i: u32 = 0u; i < lights.n_directional_lights; i = i + 1u) {
        // Keep the light's direct contribution regardless of whether shadow
        // maps are enabled for it. `shadows_enabled` gates shadow-map
        // sampling only; Bevy PBR treats it the same way. Previously this
        // loop skipped the entire light when shadows were disabled, which
        // made shadow-less directional lights fail to illuminate MToon
        // characters at all.
        shading += calc_mtoon_lighting_shading(in, i);
    }
    return mix(shade_color, in.lit_color.rgb, shading);
}

fn calc_mtoon_lighting_shading(
    input: MToonInput,
    light_id: u32,
) -> f32 {
    let light = &lights.directional_lights[light_id];
    let NdotL = saturate(dot(input.world_normal, (*light).direction_to_light));
    let shade_shift = calc_mtoon_lighting_reflectance_shading_shift(input);
    let shade_input = mix(-1., 1., mtoon_linearstep(-1., 1., NdotL));
    let view_z = dot(vec4<f32>(
        view.view_from_world[0].z,
        view.view_from_world[1].z,
        view.view_from_world[2].z,
        view.view_from_world[3].z
    ), input.world_position);
    // Only sample the shadow map when this light actually casts shadows;
    // default to full illumination otherwise so the light still contributes
    // to MToon shading.
    var shadow = 1.0;
    if ((*light).flags & DIRECTIONAL_LIGHT_FLAGS_SHADOWS_ENABLED_BIT) != 0u {
        shadow = fetch_directional_shadow(
            light_id,
            input.world_position,
            input.world_normal,
            view_z,
            input.pbr.frag_coord.xy,
        );
    }
    let shading =  mtoon_linearstep(-1.0 + material.shading_toony_factor, 1.0 - material.shading_toony_factor, shade_input + shade_shift) * shadow;
   return shading;
}

fn calc_mtoon_lighting_reflectance_shading_shift(
    input: MToonInput,
) -> f32 {
    if((material.flags & SHADING_SHIFT_TEXTURE) != 0u) {
        let source_uv = select(
            input.uv,
            input.uv_b,
            material.shading_shift_texture_uv_channel == 1u,
        );
        let uv = unanimated_texture_uv(source_uv, material.shading_shift_uv_transform);
        return textureSampleBias(shading_shift_texture, shading_shift_texture_sampler, uv, view.mip_bias).r * material.shading_shift_texture_scale + material.shading_shift_factor;
    } else {
        return material.shading_shift_factor;
    }
}

// https://github.com/vrm-c/vrm-specification/blob/master/specification/VRMC_materials_mtoon-1.0/README.md#lighting
fn apply_global_illumination(
    in: MToonInput,
) -> vec3<f32> {
    let base_color = in.lit_color.rgb;
    let diffuse_color = calc_diffuse_color(
        base_color,
        in.pbr.material.diffuse_transmission,
    );
    let n_dot_v = max(dot(in.world_normal, in.world_view_dir), 0.0001);
    let raw_gi = ambient_light(
        in.world_position,
        in.world_normal,
        in.world_view_dir,
        n_dot_v,
        diffuse_color,
        vec3(0.),
        in.pbr.material.perceptual_roughness,
        in.pbr.diffuse_occlusion,
    );
    let gi_up = ambient_light(
        in.world_position,
        vec3(0., 1., 0.),
        in.world_view_dir,
        max(dot(vec3(0., 1., 0.), in.world_view_dir), 0.0001),
        diffuse_color,
        vec3(0.),
        in.pbr.material.perceptual_roughness,
        in.pbr.diffuse_occlusion,
    );
    let gi_down = ambient_light(
        in.world_position,
        vec3(0., -1., 0.),
        in.world_view_dir,
        max(dot(vec3(0., -1., 0.), in.world_view_dir), 0.0001),
        diffuse_color,
        vec3(0.),
        in.pbr.material.perceptual_roughness,
        in.pbr.diffuse_occlusion,
    );
    let uniformed_gi = (gi_up + gi_down) * 0.5;
    return view.exposure * mix(raw_gi, uniformed_gi, material.gi_equalization_factor);
}

fn calc_shade_color(in: MToonInput) -> vec3<f32>{
   let base_color = material.shade_color.rgb;
   if((material.flags & SHADE_MULTIPLY_TEXTURE) != 0u) {
       let source_uv = select(in.uv, in.uv_b, material.shade_multiply_uv_channel == 1u);
       let uv = animated_texture_uv(
           source_uv,
           material.shade_multiply_uv_transform,
           in.uv_animation_time,
       );
       return base_color * textureSampleBias(shade_multiply_texture, shade_multiply_texture_sampler, uv, view.mip_bias).rgb;
   }else{
      return base_color;
   }
}

fn apply_emissive_light(in: MToonInput) -> vec3<f32> {
    let emissive = in.pbr.material.emissive.rgb;
    if ((material.flags & EMISSIVE_TEXTURE) != 0u) {
        let source_uv = select(in.uv, in.uv_b, material.emissive_uv_channel == 1u);
        let uv = animated_texture_uv(
            source_uv,
            material.emissive_uv_transform,
            in.uv_animation_time,
        );
        return emissive * textureSampleBias(emissive_texture, emissive_sampler, uv, view.mip_bias).rgb;
    } else {
        return emissive;
    }
}

fn apply_rim_lighting(
    in: PbrInput,
    uv: vec2<f32>,
    uv_b: vec2<f32>,
    uv_animation_time: f32,
    direct_light: vec3<f32>,
    in_direct: vec3<f32>,
) -> vec3<f32>{
    var rim = vec3(0.);
    let world_view_x = normalize(vec3<f32>(in.V.z, 0.0, -in.V.x));
    let world_view_y = cross(in.V, world_view_x);
    let projected_matcap_uv = vec2<f32>(dot(world_view_x, in.N), dot(world_view_y, in.N)) * 0.495 + 0.5;
    let matcap_uv = (material.matcap_uv_transform * vec3<f32>(projected_matcap_uv, 1.0)).xy;
    let epsilon = 0.0001;
    if((material.flags & MATCAP_TEXTURE) != 0u) {
        rim = material.mat_cap_color.rgb * textureSampleBias(matcap_texture, matcap_sampler, matcap_uv, view.mip_bias).rgb;
    }

    let parametric_rim = saturate(1.0 - dot(in.N, in.V) + material.parametric_rim_lift_factor);
    rim += pow(parametric_rim, max(material.parametric_rim_fresnel_power, epsilon)) * material.parametric_rim_color.rgb;
    if((material.flags & RIM_MAP_TEXTURE) != 0u) {
        let source_uv = select(uv, uv_b, material.rim_multiply_uv_channel == 1u);
        let rim_uv = animated_texture_uv(
            source_uv,
            material.rim_multiply_uv_transform,
            uv_animation_time,
        );
        rim *= textureSampleBias(rim_multiply_texture, rim_multiply_sampler, rim_uv, view.mip_bias).rgb;
    }
    rim *= mix(vec3(1.0), direct_light + in_direct, material.rim_lighting_mix_factor);
    return rim;
}

fn mtoon_linearstep(a: f32, b: f32, t: f32) -> f32 {
    return saturate((t - a) / (b - a));
}

fn calc_diffuse_color(
    base_color: vec3<f32>,
    diffuse_transmission: f32
) -> vec3<f32> {
    return base_color * (1.0 - diffuse_transmission);
}
