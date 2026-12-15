#define_import_path mtoon::types

#import bevy_pbr::pbr_types::PbrInput;

struct MToonMaterialUniform {
    flags: u32,
    base_color: vec4<f32>,
    shade_color: vec4<f32>,
    emissive_color: vec4<f32>,
    shading_shift_factor: f32,
    shading_shift_texture_offset: f32,
    shading_shift_texture_uv_channel: u32,
    shading_shift_texture_scale: f32,
    base_color_uv_channel: u32,
    emissive_uv_channel: u32,
    shade_multiply_uv_channel: u32,
    rim_multiply_uv_channel: u32,
    uv_animation_mask_uv_channel: u32,
    outline_width_multiply_uv_channel: u32,
    normal_map_uv_channel: u32,
    normal_map_tangent_uv_channel: u32,
    shading_toony_factor: f32,
    gi_equalization_factor: f32,
    uv_animation_rotation_speed: f32,
    uv_animation_scroll_speed_x: f32,
    uv_animation_scroll_speed_y: f32,
    uv_transform: mat3x3<f32>,
    base_color_uv_transform: mat3x3<f32>,
    emissive_uv_transform: mat3x3<f32>,
    shading_shift_uv_transform: mat3x3<f32>,
    shade_multiply_uv_transform: mat3x3<f32>,
    rim_multiply_uv_transform: mat3x3<f32>,
    uv_animation_mask_uv_transform: mat3x3<f32>,
    outline_width_multiply_uv_transform: mat3x3<f32>,
    matcap_uv_transform: mat3x3<f32>,
    normal_map_uv_transform: mat3x3<f32>,
    normal_map_scale: f32,
    mat_cap_color: vec4<f32>,
    parametric_rim_color: vec4<f32>,
    parametric_rim_lift_factor: f32,
    parametric_rim_fresnel_power: f32,
    rim_lighting_mix_factor: f32,
    alpha_cutoff: f32,
    outline_flags: u32,
    outline_color: vec4<f32>,
    outline_width_factor: f32,
    outline_lighting_mix_factor: f32,
}

struct MToonInput{
    pbr: PbrInput,
    uv: vec2<f32>,
    uv_b: vec2<f32>,
    uv_animation_time: f32,
    world_view_dir: vec3<f32>,
    world_position: vec4<f32>,
    world_normal: vec3<f32>,
    lit_color: vec4<f32>,
};

@group(#{MATERIAL_BIND_GROUP}) @binding(100) var<uniform> material: MToonMaterialUniform;
@group(#{MATERIAL_BIND_GROUP}) @binding(101) var base_color_texture: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(102) var base_color_sampler: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(103) var shading_shift_texture: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(104) var shading_shift_texture_sampler: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(105) var shade_multiply_texture: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(106) var shade_multiply_texture_sampler: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(107) var rim_multiply_texture: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(108) var rim_multiply_sampler: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(109) var uv_animation_mask_texture: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(110) var uv_animation_mask_sampler: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(111) var matcap_texture: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(112) var matcap_sampler: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(113) var emissive_texture: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(114) var emissive_sampler: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(115) var outline_width_multiply_texture: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(116) var outline_width_multiply_sampler: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(117) var normal_map_texture: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(118) var normal_map_sampler: sampler;

const BASE_COLOR_TEXTURE: u32 = 1u;
const SHADING_SHIFT_TEXTURE: u32 = 2u;
const SHADE_MULTIPLY_TEXTURE: u32 = 4u;
const RIM_MAP_TEXTURE: u32 = 8u;
const UV_ANIMATION_MASK_TEXTURE: u32 = 16u;
const MATCAP_TEXTURE: u32 = 32u;
const EMISSIVE_TEXTURE: u32 = 64u;
const DOUBLE_SIDED: u32 = 128u;
const ALPHA_MODE_MASK: u32 = 256u;
const ALPHA_MODE_ALPHA_TO_COVERAGE: u32 = 512u;
const ALPHA_MODE_BLEND: u32 = 1024u;
const OUTLINE_WIDTH_MULTIPLY_TEXTURE: u32 = 2048u;
const NORMAL_MAP_TEXTURE: u32 = 4096u;
const NORMAL_MAP_TWO_COMPONENT: u32 = 8192u;
const FLIP_NORMAL_MAP_Y: u32 = 16384u;

// Outline flags
const OUTLINE_WORLD_COORDINATES: u32 = 1u;
const OUTLINE_SCREEN_COORDINATES: u32 = 2u;
