mod material;
mod outline_pass;
mod setup;

use crate::error::vrm_error;
use crate::prelude::*;
use crate::vrm::gltf::materials::{KhrTextureTransform, VrmcMaterialsExtensitions};
use crate::vrm::mtoon::outline_pass::MToonOutlinePlugin;
use crate::vrm::mtoon::setup::MToonMaterialSetupPlugin;
use bevy::asset::{AssetId, load_internal_asset, uuid_handle};
use bevy::gltf::GltfMesh;
use bevy::math::Affine2;
use bevy::mesh::Mesh;
use bevy::prelude::*;
use std::collections::{HashMap, HashSet};

pub mod prelude {
    pub use crate::vrm::mtoon::{MtoonMaterialPlugin, VrmcMaterialRegistry, material::prelude::*};
}

const MTOON_FRAGMENT_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("9a96eff2-1676-1dc0-9abc-2fd5e7134443");
const MTOON_VERTEX_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("f4041db8-c464-b84c-e3c9-e618527945a1");
const MTOON_TYPES_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("5d9302a3-6498-9d2a-fadb-842d01c87697");

pub struct MtoonMaterialPlugin;

impl Plugin for MtoonMaterialPlugin {
    fn build(
        &self,
        app: &mut App,
    ) {
        app.register_type::<MToonMaterial>()
            .register_type::<MToonOutline>()
            .register_type::<VrmcMaterialRegistry>()
            .register_type::<RimLighting>()
            .register_type::<UVAnimation>()
            .register_type::<Shade>()
            .add_plugins(MaterialPlugin::<MToonMaterial>::default())
            .add_plugins((MToonMaterialSetupPlugin, MToonOutlinePlugin));
        load_internal_asset!(
            app,
            MTOON_FRAGMENT_SHADER_HANDLE,
            "mtoon_fragment.wgsl",
            Shader::from_wgsl
        );
        load_internal_asset!(
            app,
            MTOON_TYPES_SHADER_HANDLE,
            "mtoon_types.wgsl",
            Shader::from_wgsl
        );
        load_internal_asset!(
            app,
            MTOON_VERTEX_SHADER_HANDLE,
            "mtoon_vertex.wgsl",
            Shader::from_wgsl
        );
    }
}

#[derive(Component, Default, Debug, Reflect)]
#[reflect(Component)]
pub struct VrmcMaterialRegistry {
    pub images: Vec<Handle<Image>>,
    /// Per-VRM image variants keyed by source image and required sRGB state.
    /// `None` records an unsupported format so affected slots fail closed.
    texture_color_space_variants: HashMap<(AssetId<Image>, bool), Option<Handle<Image>>>,
    pub materials: HashMap<AssetId<StandardMaterial>, VrmcMaterialsExtensitions>,
    /// Core glTF texture-info UV selections/transforms keyed by glTF material index.
    pub core_texture_infos: HashMap<usize, CoreTextureInfos>,
    /// Source tangent availability and selected normal-map UV channel per glTF primitive mesh.
    pub normal_map_tangent_sources: HashMap<AssetId<Mesh>, NormalMapTangentSource>,
    /// Strong source handles retained so generated UV1 tangent copies can be
    /// refreshed or reverted after the source mesh changes.
    normal_map_tangent_source_handles: HashMap<AssetId<Mesh>, Handle<Mesh>>,
    /// Per-VRM mesh copies whose generated tangents use the selected normal-map UV set.
    pub normal_map_tangent_meshes: HashMap<AssetId<Mesh>, Handle<Mesh>>,
    /// Source meshes for which UV1 tangent generation was attempted and fell back.
    normal_map_tangent_fallbacks: HashSet<AssetId<Mesh>>,
    /// Maps generated tangent-mesh IDs back to their original glTF primitive mesh IDs.
    pub normal_map_tangent_source_meshes: HashMap<AssetId<Mesh>, AssetId<Mesh>>,
    /// glTF material indices for the standard material handles used by meshes.
    pub material_indices: HashMap<AssetId<StandardMaterial>, usize>,
    /// Per-avatar StandardMaterial clones for expression targets. The source
    /// glTF handles may be shared by multiple spawned avatars.
    pub expression_standard_materials: HashMap<usize, Handle<StandardMaterial>>,
}

#[derive(Default, Debug, Clone, Copy, Reflect)]
pub struct NormalMapTangentSource {
    pub has_authored_tangents: bool,
    pub normal_uv_channel: u32,
}

#[derive(Default, Debug, Clone, Copy, Reflect)]
pub struct CoreTextureInfos {
    pub base_color: Option<CoreTextureInfo>,
    pub emissive: Option<CoreTextureInfo>,
    pub normal: Option<CoreNormalTextureInfo>,
}

#[derive(Debug, Clone, Copy, Reflect)]
pub struct CoreTextureInfo {
    pub tex_coord: u32,
    pub uv_transform: Affine2,
}

#[derive(Debug, Clone, Copy, Reflect)]
pub struct CoreNormalTextureInfo {
    pub tex_coord: u32,
    pub uv_transform: Affine2,
    pub scale: f32,
}

impl VrmcMaterialRegistry {
    pub fn new(
        gltf: &Gltf,
        gltf_mesh_assets: &Assets<GltfMesh>,
        images: Vec<Handle<Image>>,
        asset_server: &AssetServer,
    ) -> Self {
        Self::try_new(gltf, gltf_mesh_assets, images, asset_server).unwrap_or_default()
    }

    fn try_new(
        gltf: &Gltf,
        gltf_mesh_assets: &Assets<GltfMesh>,
        images: Vec<Handle<Image>>,
        asset_server: &AssetServer,
    ) -> Option<Self> {
        // Match glTF materials to Bevy `StandardMaterial` handles by index,
        // not by name. The glTF spec does not require material names to be
        // unique, and some exporters (e.g. VRoid) produce multiple materials
        // that share a name. `Gltf::named_materials` is a `HashMap` keyed by
        // name, so duplicates collapse to a single entry and any meshes bound
        // to the overwritten materials skip the MToon conversion entirely,
        // rendering with the default `StandardMaterial` instead.
        let material_indices = gltf
            .materials
            .iter()
            .enumerate()
            .filter_map(|(index, handle)| {
                let path = handle.path()?;
                let label = format!("{}/std", path.label()?);
                let id = asset_server
                    .load::<StandardMaterial>(path.clone().with_label(label))
                    .id();
                Some((id, index))
            })
            .collect();
        let source = gltf.source.as_ref()?;
        let core_texture_infos: HashMap<usize, CoreTextureInfos> = source
            .materials()
            .filter_map(|material| {
                let index = material.index()?;
                let pbr = material.pbr_metallic_roughness();
                let base_color = pbr.base_color_texture().map(|info| {
                    let core_tex_coord = info.tex_coord();
                    match info.texture_transform() {
                        Some(transform) => CoreTextureInfo {
                            tex_coord: transform.tex_coord().unwrap_or(core_tex_coord),
                            uv_transform: Affine2::from_scale_angle_translation(
                                transform.scale().into(),
                                transform.rotation(),
                                transform.offset().into(),
                            ),
                        },
                        None => CoreTextureInfo {
                            tex_coord: core_tex_coord,
                            uv_transform: Affine2::IDENTITY,
                        },
                    }
                });
                let emissive = material.emissive_texture().map(|info| {
                    let core_tex_coord = info.tex_coord();
                    match info.texture_transform() {
                        Some(transform) => CoreTextureInfo {
                            tex_coord: transform.tex_coord().unwrap_or(core_tex_coord),
                            uv_transform: Affine2::from_scale_angle_translation(
                                transform.scale().into(),
                                transform.rotation(),
                                transform.offset().into(),
                            ),
                        },
                        None => CoreTextureInfo {
                            tex_coord: core_tex_coord,
                            uv_transform: Affine2::IDENTITY,
                        },
                    }
                });
                let normal = material.normal_texture().map(|info| {
                    let core_tex_coord = info.tex_coord();
                    let transform = info
                        .extension_value("KHR_texture_transform")
                        .and_then(|value| {
                            serde_json::from_value::<KhrTextureTransform>(value.clone()).ok()
                        })
                        .unwrap_or_default();
                    CoreNormalTextureInfo {
                        tex_coord: transform.tex_coord.unwrap_or(core_tex_coord),
                        uv_transform: transform.affine(),
                        scale: info.scale(),
                    }
                });
                Some((
                    index,
                    CoreTextureInfos {
                        base_color,
                        emissive,
                        normal,
                    },
                ))
            })
            .collect();
        let mut normal_map_tangent_sources = HashMap::new();
        let mut normal_map_tangent_source_handles = HashMap::new();
        for gltf_mesh_handle in &gltf.meshes {
            let Some(gltf_mesh) = gltf_mesh_assets.get(gltf_mesh_handle) else {
                continue;
            };
            let Some(source_mesh) = source.meshes().nth(gltf_mesh.index) else {
                continue;
            };
            for primitive in &gltf_mesh.primitives {
                let Some(source_primitive) = source_mesh.primitives().nth(primitive.index) else {
                    continue;
                };
                let Some(material_handle) = primitive.material.as_ref() else {
                    continue;
                };
                let Some(material_index) = gltf
                    .materials
                    .iter()
                    .position(|handle| handle.id() == material_handle.id())
                else {
                    continue;
                };
                let Some(normal_info) = core_texture_infos
                    .get(&material_index)
                    .and_then(|infos| infos.normal)
                else {
                    continue;
                };
                normal_map_tangent_sources.insert(
                    primitive.mesh.id(),
                    NormalMapTangentSource {
                        has_authored_tangents: source_primitive
                            .get(&gltf::mesh::Semantic::Tangents)
                            .is_some(),
                        normal_uv_channel: normal_info.tex_coord,
                    },
                );
                normal_map_tangent_source_handles
                    .insert(primitive.mesh.id(), primitive.mesh.clone());
            }
        }
        let materials = source
            .materials()
            .flat_map(|m| {
                let index = m.index()?;
                let gltf_material_path = gltf.materials.get(index)?.path()?;
                let std_label = format!("{}/std", gltf_material_path.label()?);
                let std_path = gltf_material_path.clone().with_label(std_label);
                let asset_id = asset_server.load::<StandardMaterial>(std_path).id();
                let extensions = m.extensions()?;
                match serde_json::from_value(extensions.get("VRMC_materials_mtoon")?.clone()) {
                    Ok(properties) => Some((asset_id, properties)),
                    Err(e) => {
                        vrm_error!("Failed to parse VRMC_materials_mtoon", e);
                        None
                    }
                }
            })
            .collect();
        Some(Self {
            materials,
            core_texture_infos,
            normal_map_tangent_sources,
            normal_map_tangent_source_handles,
            normal_map_tangent_meshes: HashMap::default(),
            normal_map_tangent_fallbacks: HashSet::default(),
            normal_map_tangent_source_meshes: HashMap::default(),
            texture_color_space_variants: HashMap::default(),
            images,
            material_indices,
            expression_standard_materials: HashMap::default(),
        })
    }
}
