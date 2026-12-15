mod outline;
mod rim_lighting;
mod shade;
mod uv_animation;

use crate::vrm::mtoon::material::outline::{MToonOutline, OutlineWidthMode};
use crate::vrm::mtoon::{MTOON_FRAGMENT_SHADER_HANDLE, MTOON_VERTEX_SHADER_HANDLE};
use bevy::material::OpaqueRendererMethod;
use bevy::math::Affine2;
use bevy::mesh::MeshVertexBufferLayoutRef;
use bevy::pbr::{MaterialPipeline, MaterialPipelineKey};
use bevy::prelude::*;
use bevy::render::render_asset::RenderAssets;
use bevy::render::render_resource::{
    AsBindGroup, AsBindGroupShaderType, Face, RenderPipelineDescriptor, ShaderType,
    SpecializedMeshPipelineError,
};
use bevy::render::texture::GpuImage;
use bevy::shader::ShaderRef;
use bitflags::bitflags;
pub use rim_lighting::RimLighting;
pub use shade::Shade;
pub use uv_animation::UVAnimation;

pub mod prelude {
    pub use crate::vrm::mtoon::material::{
        MToonMaterial, MToonMaterialKey,
        outline::{MToonOutline, OutlineWidthMode},
        rim_lighting::RimLighting,
        shade::Shade,
        uv_animation::UVAnimation,
    };
}

/// [VRMC_materials_mtoon-1.0](https://github.com/vrm-c/vrm-specification/blob/master/specification/VRMC_materials_mtoon-1.0/README.md)
#[derive(Asset, AsBindGroup, PartialEq, Debug, Clone, Component, Reflect)]
#[reflect(Component)]
#[data(100, MToonMaterialUniform)]
#[bind_group_data(MToonMaterialKey)]
pub struct MToonMaterial {
    /// The texture that defines the base color of the material.
    #[texture(101)]
    #[sampler(102)]
    #[dependency]
    pub base_color_texture: Option<Handle<Image>>,
    /// [VRMC_materials_mtoon-1.0](https://github.com/vrm-c/vrm-specification/blob/master/specification/VRMC_materials_mtoon-1.0/README.md#shadingshifttexture)
    #[texture(103)]
    #[sampler(104)]
    #[dependency]
    pub shading_shift_texture: Option<Handle<Image>>,
    /// [VRMC_materials_mtoon-1.0](https://github.com/vrm-c/vrm-specification/blob/master/specification/VRMC_materials_mtoon-1.0/README.md#shademultiplytexture)
    #[texture(105)]
    #[sampler(106)]
    #[dependency]
    pub shade_multiply_texture: Option<Handle<Image>>,
    /// [VRMC_materials_mtoon-1.0](https://github.com/vrm-c/vrm-specification/blob/master/specification/VRMC_materials_mtoon-1.0/README.md#rim-multiply-texture)
    #[texture(107)]
    #[sampler(108)]
    #[dependency]
    pub rim_multiply_texture: Option<Handle<Image>>,
    /// [VRMC_materials_mtoon-1.0](https://github.com/vrm-c/vrm-specification/blob/master/specification/VRMC_materials_mtoon-1.0/README.md#uv-animation-mask-texture)
    #[texture(109)]
    #[sampler(110)]
    #[dependency]
    pub uv_animation_mask_texture: Option<Handle<Image>>,
    /// [VRMC_materials_mtoon-1.0](https://github.com/vrm-c/vrm-specification/blob/master/specification/VRMC_materials_mtoon-1.0/README.md#matcaptexture)
    #[texture(111)]
    #[sampler(112)]
    #[dependency]
    pub matcap_texture: Option<Handle<Image>>,
    /// [VRMC_materials_mtoon-1.0](https://github.com/vrm-c/vrm-specification/blob/master/specification/VRMC_materials_mtoon-1.0/README.md#emission)
    #[texture(113)]
    #[sampler(114)]
    #[dependency]
    pub emissive_texture: Option<Handle<Image>>,
    #[texture(115)]
    #[sampler(116)]
    #[dependency]
    pub outline_width_multiply_texture: Option<Handle<Image>>,
    /// The glTF core normal texture, sampled with the MToon animated UV path.
    #[texture(117)]
    #[sampler(118)]
    #[dependency]
    pub normal_map_texture: Option<Handle<Image>>,
    pub base_color_uv_channel: u32,
    pub emissive_uv_channel: u32,
    pub shade_multiply_uv_channel: u32,
    pub rim_multiply_uv_channel: u32,
    pub uv_animation_mask_uv_channel: u32,
    pub outline_width_multiply_uv_channel: u32,
    pub normal_map_uv_channel: u32,
    /// UV set represented by the available tangent attribute, or `u32::MAX` when unavailable.
    pub normal_map_tangent_uv_channel: u32,
    /// Shared VRM expression transform; per-texture glTF transforms are stored separately.
    pub uv_transform: Affine2,
    pub base_color_uv_transform: Affine2,
    pub emissive_uv_transform: Affine2,
    pub shading_shift_uv_transform: Affine2,
    pub shade_multiply_uv_transform: Affine2,
    pub rim_multiply_uv_transform: Affine2,
    pub uv_animation_mask_uv_transform: Affine2,
    pub outline_width_multiply_uv_transform: Affine2,
    pub matcap_uv_transform: Affine2,
    pub normal_map_uv_transform: Affine2,
    pub normal_map_scale: f32,
    pub flip_normal_map_y: bool,
    pub uv_animation: UVAnimation,
    pub rim_lighting: RimLighting,
    pub shade: Shade,
    pub outline: MToonOutline,
    pub base_color: Color,
    /// [VRMC_materials_mtoon-1.0](https://github.com/vrm-c/vrm-specification/blob/master/specification/VRMC_materials_mtoon-1.0/README.md#emission)
    pub emissive: LinearRgba,
    /// [VRMC_materials_mtoon-1.0](https://github.com/vrm-c/vrm-specification/blob/master/specification/VRMC_materials_mtoon-1.0/README.md#giequalizationfactor)
    pub gi_equalization_factor: f32,
    pub alpha_mode: AlphaMode,
    pub double_sided: bool,
    /// [VRMC_materials_mtoon-1.0](https://github.com/vrm-c/vrm-specification/blob/master/specification/VRMC_materials_mtoon-1.0/README.md#renderqueueoffsetnumber)
    pub depth_bias: f32,
    pub opaque_renderer_method: OpaqueRendererMethod,
    pub render_queue_offset: f32,
    pub transparent_with_z_write: bool,
    #[reflect(ignore, clone)]
    pub cull_mode: Option<Face>,
}

bitflags! {
    /// The pipeline key for `StandardMaterial`, packed into 64 bits.
    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    pub struct MToonMaterialKey: u64 {
        const CULL_FRONT = 1 << 0;
        const CULL_BACK = 1 << 1;
        const TRANSPARENT_WITH_Z_WRITE = 1 << 2;
    }
}

impl Material for MToonMaterial {
    fn vertex_shader() -> ShaderRef {
        MTOON_VERTEX_SHADER_HANDLE.into()
    }

    fn fragment_shader() -> ShaderRef {
        MTOON_FRAGMENT_SHADER_HANDLE.into()
    }

    fn alpha_mode(&self) -> AlphaMode {
        self.alpha_mode
    }

    fn opaque_render_method(&self) -> OpaqueRendererMethod {
        self.opaque_renderer_method
    }

    fn depth_bias(&self) -> f32 {
        let bias = if matches!(self.alpha_mode, AlphaMode::Blend) {
            self.depth_bias + self.render_queue_offset
        } else {
            self.depth_bias
        };

        let offset = match (self.alpha_mode, self.transparent_with_z_write) {
            (AlphaMode::Opaque, _) => -10000.,
            (AlphaMode::Mask(_), _) => -1000.,
            (AlphaMode::Blend, true) => -100.,
            (AlphaMode::Blend, false) => -10.0,
            _ => 0.,
        };
        bias + offset
    }

    fn specialize(
        _pipeline: &MaterialPipeline,
        descriptor: &mut RenderPipelineDescriptor,
        _layout: &MeshVertexBufferLayoutRef,
        key: MaterialPipelineKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        descriptor.primitive.cull_mode =
            if key.bind_group_data.contains(MToonMaterialKey::CULL_FRONT) {
                Some(Face::Front)
            } else if key.bind_group_data.contains(MToonMaterialKey::CULL_BACK) {
                Some(Face::Back)
            } else {
                None
            };
        if let Some(stencil) = descriptor.depth_stencil.as_mut()
            && key
                .bind_group_data
                .intersects(MToonMaterialKey::TRANSPARENT_WITH_Z_WRITE)
        {
            stencil.depth_write_enabled = Some(true);
        }
        Ok(())
    }
}

impl From<&MToonMaterial> for MToonMaterialKey {
    fn from(material: &MToonMaterial) -> Self {
        let mut key = MToonMaterialKey::empty();
        key.set(
            MToonMaterialKey::CULL_FRONT,
            material.cull_mode == Some(Face::Front),
        );
        key.set(
            MToonMaterialKey::CULL_BACK,
            material.cull_mode == Some(Face::Back),
        );
        key.set(
            MToonMaterialKey::TRANSPARENT_WITH_Z_WRITE,
            matches!(material.alpha_mode, AlphaMode::Blend) && material.transparent_with_z_write,
        );
        key
    }
}

impl Default for MToonMaterial {
    fn default() -> Self {
        Self {
            base_color_texture: None,
            shading_shift_texture: None,
            shade_multiply_texture: None,
            rim_multiply_texture: None,
            uv_animation_mask_texture: None,
            outline_width_multiply_texture: None,
            normal_map_texture: None,
            base_color_uv_channel: 0,
            emissive_uv_channel: 0,
            shade_multiply_uv_channel: 0,
            rim_multiply_uv_channel: 0,
            uv_animation_mask_uv_channel: 0,
            outline_width_multiply_uv_channel: 0,
            normal_map_uv_channel: 0,
            normal_map_tangent_uv_channel: u32::MAX,
            matcap_texture: None,
            emissive_texture: None,
            uv_animation: UVAnimation::default(),
            uv_transform: Affine2::IDENTITY,
            base_color_uv_transform: Affine2::IDENTITY,
            emissive_uv_transform: Affine2::IDENTITY,
            shading_shift_uv_transform: Affine2::IDENTITY,
            shade_multiply_uv_transform: Affine2::IDENTITY,
            rim_multiply_uv_transform: Affine2::IDENTITY,
            uv_animation_mask_uv_transform: Affine2::IDENTITY,
            outline_width_multiply_uv_transform: Affine2::IDENTITY,
            matcap_uv_transform: Affine2::IDENTITY,
            normal_map_uv_transform: Affine2::IDENTITY,
            normal_map_scale: 1.0,
            flip_normal_map_y: false,
            rim_lighting: RimLighting::default(),
            shade: Shade::default(),
            base_color: Color::WHITE,
            emissive: LinearRgba::BLACK,
            gi_equalization_factor: 0.9,
            alpha_mode: AlphaMode::default(),
            double_sided: false,
            depth_bias: 0.0,
            render_queue_offset: 0.0,
            transparent_with_z_write: false,
            opaque_renderer_method: OpaqueRendererMethod::default(),
            cull_mode: None,
            outline: MToonOutline::default(),
        }
    }
}

bitflags::bitflags! {
    #[repr(transparent)]
    pub struct MtoonFlags: u32 {
        const BASE_COLOR_TEXTURE = 1 << 0;
        const SHADING_SHIFT_TEXTURE = 1 << 1;
        const SHADE_MULTIPLY_TEXTURE = 1 << 2;
        const RIM_MAP_TEXTURE = 1 << 3;
        const UV_ANIMATION_MASK_TEXTURE = 1 << 4;
        const MATCAP_TEXTURE = 1 << 5;
        const EMISSIVE_TEXTURE = 1 << 6;
        const DOUBLE_SIDED = 1 << 7;
        const ALPHA_MODE_MASK = 1 << 8;
        const ALPHA_MODE_ALPHA_TO_COVERAGE = 1 << 9;
        const ALPHA_MODE_BLEND = 1 << 10;
        const OUTLINE_WIDTH_MULTIPLY_TEXTURE = 1 << 11;
        const NORMAL_MAP_TEXTURE = 1 << 12;
        const NORMAL_MAP_TWO_COMPONENT = 1 << 13;
        const FLIP_NORMAL_MAP_Y = 1 << 14;
    }
}

impl From<&MToonMaterial> for MtoonFlags {
    fn from(value: &MToonMaterial) -> Self {
        let mut flags = MtoonFlags::empty();
        flags.set(
            MtoonFlags::BASE_COLOR_TEXTURE,
            value.base_color_texture.is_some(),
        );
        flags.set(MtoonFlags::DOUBLE_SIDED, value.double_sided);
        flags.set(
            MtoonFlags::SHADING_SHIFT_TEXTURE,
            value.shading_shift_texture.is_some(),
        );
        flags.set(
            MtoonFlags::SHADE_MULTIPLY_TEXTURE,
            value.shade_multiply_texture.is_some(),
        );
        flags.set(
            MtoonFlags::RIM_MAP_TEXTURE,
            value.rim_multiply_texture.is_some(),
        );
        flags.set(
            MtoonFlags::UV_ANIMATION_MASK_TEXTURE,
            value.uv_animation_mask_texture.is_some(),
        );
        flags.set(MtoonFlags::MATCAP_TEXTURE, value.matcap_texture.is_some());
        flags.set(
            MtoonFlags::EMISSIVE_TEXTURE,
            value.emissive_texture.is_some(),
        );
        flags.set(
            MtoonFlags::ALPHA_MODE_MASK,
            matches!(value.alpha_mode, AlphaMode::Mask(_)),
        );
        flags.set(
            MtoonFlags::ALPHA_MODE_ALPHA_TO_COVERAGE,
            matches!(value.alpha_mode, AlphaMode::AlphaToCoverage),
        );
        flags.set(
            MtoonFlags::ALPHA_MODE_BLEND,
            matches!(value.alpha_mode, AlphaMode::Blend),
        );
        flags.set(
            MtoonFlags::OUTLINE_WIDTH_MULTIPLY_TEXTURE,
            value.outline_width_multiply_texture.is_some(),
        );
        flags.set(
            MtoonFlags::NORMAL_MAP_TEXTURE,
            value.normal_map_texture.is_some(),
        );
        flags.set(MtoonFlags::FLIP_NORMAL_MAP_Y, value.flip_normal_map_y);
        flags
    }
}

bitflags::bitflags! {
    #[repr(transparent)]
    pub struct OutlineWidthModeFlags: u32 {
        const WORLD_COORDINATES = 1 << 0;
        const SCREEN_COORDINATES = 1 << 1;
    }
}

#[derive(Clone, Default, ShaderType)]
#[repr(align(16))]
pub struct MToonMaterialUniform {
    pub flags: u32,
    pub base_color: Vec4,
    pub shade_color: Vec4,
    pub emissive_color: Vec4,
    pub shading_shift_factor: f32,
    pub shading_shift_texture_offset: f32,
    pub shading_shift_texture_uv_channel: u32,
    pub shading_shift_texture_scale: f32,
    pub base_color_uv_channel: u32,
    pub emissive_uv_channel: u32,
    pub shade_multiply_uv_channel: u32,
    pub rim_multiply_uv_channel: u32,
    pub uv_animation_mask_uv_channel: u32,
    pub outline_width_multiply_uv_channel: u32,
    pub normal_map_uv_channel: u32,
    pub normal_map_tangent_uv_channel: u32,
    pub shading_shift_toony_factor: f32,
    pub gi_equalization_factor: f32,
    pub uv_animation_rotation_speed: f32,
    pub uv_animation_scroll_speed_x: f32,
    pub uv_animation_scroll_speed_y: f32,
    pub uv_transform: Mat3,
    pub base_color_uv_transform: Mat3,
    pub emissive_uv_transform: Mat3,
    pub shading_shift_uv_transform: Mat3,
    pub shade_multiply_uv_transform: Mat3,
    pub rim_multiply_uv_transform: Mat3,
    pub uv_animation_mask_uv_transform: Mat3,
    pub outline_width_multiply_uv_transform: Mat3,
    pub matcap_uv_transform: Mat3,
    pub normal_map_uv_transform: Mat3,
    pub normal_map_scale: f32,
    pub mat_cap_color: Vec4,
    pub parametric_rim_color: Vec4,
    pub parametric_rim_lift_factor: f32,
    pub parametric_rim_fresnel_power: f32,
    pub rim_lighting_mix_factor: f32,
    pub alpha_cutoff: f32,
    pub outline_flags: u32,
    pub outline_color: Vec4,
    pub outline_width_factor: f32,
    pub outline_lighting_mix_factor: f32,
}

impl AsBindGroupShaderType<MToonMaterialUniform> for MToonMaterial {
    fn as_bind_group_shader_type(
        &self,
        images: &RenderAssets<GpuImage>,
    ) -> MToonMaterialUniform {
        let mut outline_flags = OutlineWidthModeFlags::empty();
        outline_flags.set(
            OutlineWidthModeFlags::WORLD_COORDINATES,
            matches!(self.outline.mode, OutlineWidthMode::WorldCoordinates),
        );
        outline_flags.set(
            OutlineWidthModeFlags::SCREEN_COORDINATES,
            matches!(self.outline.mode, OutlineWidthMode::ScreenCoordinates),
        );
        let mut flags = MtoonFlags::from(self);
        if let Some(handle) = &self.normal_map_texture
            && let Some(image) = images.get(handle)
            && matches!(
                image.texture_descriptor.format,
                bevy::render::render_resource::TextureFormat::Rg8Unorm
                    | bevy::render::render_resource::TextureFormat::Rg16Unorm
                    | bevy::render::render_resource::TextureFormat::Bc5RgUnorm
                    | bevy::render::render_resource::TextureFormat::EacRg11Unorm
            )
        {
            flags |= MtoonFlags::NORMAL_MAP_TWO_COMPONENT;
        }
        MToonMaterialUniform {
            flags: flags.bits(),
            shade_color: self.shade.color.to_vec4(),
            shading_shift_factor: self.shade.shading_shift_factor,
            shading_shift_texture_offset: self.shade.texture_offset,
            shading_shift_texture_uv_channel: self.shade.texture_uv_channel,
            shading_shift_texture_scale: self.shade.texture_scale,
            base_color_uv_channel: self.base_color_uv_channel,
            emissive_uv_channel: self.emissive_uv_channel,
            shade_multiply_uv_channel: self.shade_multiply_uv_channel,
            rim_multiply_uv_channel: self.rim_multiply_uv_channel,
            uv_animation_mask_uv_channel: self.uv_animation_mask_uv_channel,
            outline_width_multiply_uv_channel: self.outline_width_multiply_uv_channel,
            normal_map_uv_channel: self.normal_map_uv_channel,
            normal_map_tangent_uv_channel: self.normal_map_tangent_uv_channel,
            shading_shift_toony_factor: self.shade.toony_factor,
            gi_equalization_factor: self.gi_equalization_factor,
            uv_animation_rotation_speed: self.uv_animation.rotation_speed,
            uv_animation_scroll_speed_x: self.uv_animation.scroll_speed.x,
            uv_animation_scroll_speed_y: self.uv_animation.scroll_speed.y,
            uv_transform: self.uv_transform.into(),
            base_color_uv_transform: self.base_color_uv_transform.into(),
            emissive_uv_transform: self.emissive_uv_transform.into(),
            shading_shift_uv_transform: self.shading_shift_uv_transform.into(),
            shade_multiply_uv_transform: self.shade_multiply_uv_transform.into(),
            rim_multiply_uv_transform: self.rim_multiply_uv_transform.into(),
            uv_animation_mask_uv_transform: self.uv_animation_mask_uv_transform.into(),
            outline_width_multiply_uv_transform: self.outline_width_multiply_uv_transform.into(),
            matcap_uv_transform: self.matcap_uv_transform.into(),
            normal_map_uv_transform: self.normal_map_uv_transform.into(),
            normal_map_scale: self.normal_map_scale,
            mat_cap_color: self.rim_lighting.mat_cap_color.to_vec4(),
            parametric_rim_color: self.rim_lighting.color.to_vec4(),
            parametric_rim_lift_factor: self.rim_lighting.lift_factor,
            parametric_rim_fresnel_power: self.rim_lighting.fresnel_power,
            rim_lighting_mix_factor: self.rim_lighting.mix_factor,
            base_color: self.base_color.to_linear().to_vec4(),
            emissive_color: self.emissive.to_vec4(),
            alpha_cutoff: match self.alpha_mode {
                AlphaMode::Mask(value) => value,
                _ => 1e-3,
            },
            outline_flags: outline_flags.bits(),
            outline_color: self.outline.color.to_vec4(),
            outline_width_factor: self.outline.width_factor,
            outline_lighting_mix_factor: self.outline.lighting_mix_factor,
        }
    }
}
