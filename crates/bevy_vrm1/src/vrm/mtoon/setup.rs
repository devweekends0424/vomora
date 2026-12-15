use crate::prelude::*;
use crate::system_set::VrmSystemSets;
use crate::vrm::expressions::{
    EffectiveExpressionWeight, ExpressionEntityMap, VrmExpressionRegistry,
};
use bevy::app::{App, Plugin};
use bevy::asset::{AssetEvent, AssetId, Assets, LoadState};
use bevy::math::{Affine2, Vec2};
use bevy::mesh::{Indices, PrimitiveTopology, VertexAttributeValues};
use bevy::prelude::*;
use std::collections::{HashMap, HashSet};

pub struct MToonMaterialSetupPlugin;

#[derive(Component)]
struct PendingMToonMaterialSetup;

enum TextureRoleImage {
    Pending,
    Ready(Option<Handle<Image>>),
}

fn regenerate_tangents_for_uv1(mesh: &Mesh) -> Option<Mesh> {
    if mesh.primitive_topology() != PrimitiveTopology::TriangleList {
        return None;
    }

    let base_positions = match mesh.attribute(Mesh::ATTRIBUTE_POSITION)? {
        VertexAttributeValues::Float32x3(values) => values.clone(),
        _ => return None,
    };
    let base_normals = match mesh.attribute(Mesh::ATTRIBUTE_NORMAL)? {
        VertexAttributeValues::Float32x3(values) => values.clone(),
        _ => return None,
    };
    let uv0 = mesh.attribute(Mesh::ATTRIBUTE_UV_0).cloned();
    let uv1 = mesh.attribute(Mesh::ATTRIBUTE_UV_1)?.clone();
    let uv1_len = match &uv1 {
        VertexAttributeValues::Float32x2(values) => values.len(),
        _ => return None,
    };
    let vertex_count = base_positions.len();
    if vertex_count == 0 || base_normals.len() != vertex_count || uv1_len != vertex_count {
        return None;
    }
    if let Some(uv0) = &uv0
        && !matches!(uv0, VertexAttributeValues::Float32x2(values) if values.len() == vertex_count)
    {
        return None;
    }

    // The Mikk adapter indexes POSITION, NORMAL, and UV arrays directly. Check
    // topology cardinality and index bounds first so malformed mesh data falls
    // back to the shader derivative path instead of panicking in the adapter.
    match mesh.indices() {
        Some(indices) => {
            if indices.is_empty()
                || !indices.len().is_multiple_of(3)
                || indices.iter().any(|index| index >= vertex_count)
            {
                return None;
            }
        }
        None if vertex_count < 3 || !vertex_count.is_multiple_of(3) => return None,
        None => {}
    }

    let mut morph_targets = mesh.get_morph_targets().map(|targets| targets.to_vec());
    if morph_targets
        .as_ref()
        .is_some_and(|targets| !targets.len().is_multiple_of(vertex_count))
    {
        return None;
    }

    // Bevy's public MikkTSpace generator reads UV0. On this private mesh copy,
    // temporarily present the selected UV1 data as UV0. Generate the base
    // tangent frame and, when present, each target frame from its updated
    // position/normal attributes so the same basis is used after morphing.
    let mut tangent_mesh = mesh.clone();
    tangent_mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uv1.clone());
    tangent_mesh.generate_tangents().ok()?;
    let base_tangents = match tangent_mesh.attribute(Mesh::ATTRIBUTE_TANGENT)? {
        VertexAttributeValues::Float32x4(values) if values.len() == vertex_count => values.clone(),
        _ => return None,
    };

    if let Some(targets) = &mut morph_targets {
        for target in targets.chunks_exact_mut(vertex_count) {
            let target_positions: Vec<[f32; 3]> = base_positions
                .iter()
                .zip(target.iter())
                .map(|(base, delta)| {
                    [
                        base[0] + delta.position.x,
                        base[1] + delta.position.y,
                        base[2] + delta.position.z,
                    ]
                })
                .collect();
            let target_normals: Vec<[f32; 3]> = base_normals
                .iter()
                .zip(target.iter())
                .map(|(base, delta)| {
                    let normal = Vec3::new(
                        base[0] + delta.normal.x,
                        base[1] + delta.normal.y,
                        base[2] + delta.normal.z,
                    );
                    if normal == Vec3::ZERO {
                        normal.to_array()
                    } else {
                        normal.normalize().to_array()
                    }
                })
                .collect();
            tangent_mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, target_positions);
            tangent_mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, target_normals);
            tangent_mesh.generate_tangents().ok()?;
            let target_tangents = match tangent_mesh.attribute(Mesh::ATTRIBUTE_TANGENT)? {
                VertexAttributeValues::Float32x4(values) if values.len() == vertex_count => values,
                _ => return None,
            };

            for ((morph, base), target) in target
                .iter_mut()
                .zip(base_tangents.iter())
                .zip(target_tangents.iter())
            {
                // glTF morph tangent deltas encode XYZ only. Bevy's morph
                // shader likewise preserves the base W handedness sign.
                if base[3] != target[3] {
                    return None;
                }
                morph.tangent = Vec3::new(
                    target[0] - base[0],
                    target[1] - base[1],
                    target[2] - base[2],
                );
            }
        }
        tangent_mesh.set_morph_targets(targets.clone());
    }

    tangent_mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, base_positions);
    tangent_mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, base_normals);
    tangent_mesh.insert_attribute(Mesh::ATTRIBUTE_TANGENT, base_tangents);
    if let Some(uv0) = uv0 {
        tangent_mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uv0);
    } else {
        tangent_mesh.remove_attribute(Mesh::ATTRIBUTE_UV_0);
    }
    Some(tangent_mesh)
}

fn supported_uv_channel(
    tex_coord: u32,
    texture_kind: &str,
) -> u32 {
    match tex_coord {
        0 | 1 => tex_coord,
        unsupported => {
            warn!(
                texture_kind,
                tex_coord = unsupported,
                "MToon supports only UV0 and UV1; falling back to UV0"
            );
            0
        }
    }
}

/// Bind an image through a view format matching the texture role's transfer
/// function. The decoded/compressed pixel payload is left unchanged. Formats
/// without a corresponding sRGB/Unorm pair fail closed for this slot.
fn image_for_texture_role(
    source_handle: Option<&Handle<Image>>,
    srgb: bool,
    texture_kind: &str,
    asset_server: &AssetServer,
    images: &mut Assets<Image>,
    variants: &mut HashMap<(AssetId<Image>, bool), Option<Handle<Image>>>,
) -> TextureRoleImage {
    let Some(handle) = source_handle else {
        return TextureRoleImage::Ready(None);
    };
    let key = (handle.id(), srgb);
    if let Some(cached) = variants.get(&key) {
        return TextureRoleImage::Ready(cached.clone());
    }

    let Some(source) = images.get(handle.id()) else {
        return match asset_server.get_load_state(handle.id()) {
            Some(LoadState::NotLoaded | LoadState::Loading) | None => TextureRoleImage::Pending,
            Some(LoadState::Failed(_)) | Some(LoadState::Loaded) => {
                warn!(
                    texture_kind,
                    "MToon texture image failed to become available; disabling this texture slot"
                );
                variants.insert(key, None);
                TextureRoleImage::Ready(None)
            }
        };
    };
    let source_format = source.texture_descriptor.format;
    if source_format.is_srgb() == srgb {
        let handle = handle.clone();
        variants.insert(key, Some(handle.clone()));
        return TextureRoleImage::Ready(Some(handle));
    }

    let target_format = if srgb {
        source_format.add_srgb_suffix()
    } else {
        source_format.remove_srgb_suffix()
    };
    if target_format == source_format {
        warn!(
            texture_kind,
            ?source_format,
            srgb,
            "MToon texture format has no required color-space pair; disabling this texture slot"
        );
        variants.insert(key, None);
        return TextureRoleImage::Ready(None);
    }
    let Some(variant) = image_with_texture_role_color_space(source, srgb) else {
        if source.data.is_none() {
            warn!(
                texture_kind,
                ?source_format,
                srgb,
                "MToon texture pixel data is unavailable for color-space conversion; disabling this texture slot"
            );
        } else {
            warn!(
                texture_kind,
                ?source_format,
                srgb,
                "MToon texture format has no required color-space pair; disabling this texture slot"
            );
        }
        variants.insert(key, None);
        return TextureRoleImage::Ready(None);
    };

    let variant_handle = images.add(variant);
    variants.insert(key, Some(variant_handle.clone()));
    TextureRoleImage::Ready(Some(variant_handle))
}

fn image_with_texture_role_color_space(
    source: &Image,
    srgb: bool,
) -> Option<Image> {
    let source_format = source.texture_descriptor.format;
    let target_format = if srgb {
        source_format.add_srgb_suffix()
    } else {
        source_format.remove_srgb_suffix()
    };
    if source.data.is_none() || (target_format == source_format && source_format.is_srgb() != srgb)
    {
        return None;
    }

    let mut variant = source.clone();
    variant.texture_descriptor.format = target_format;
    Some(variant)
}

fn refresh_texture_role_variants(
    mut image_events: MessageReader<AssetEvent<Image>>,
    mut images: ResMut<Assets<Image>>,
    mut registries: Query<&mut VrmcMaterialRegistry>,
) {
    let modified_images: HashSet<AssetId<Image>> = image_events
        .read()
        .filter_map(|event| match event {
            AssetEvent::Added { id } | AssetEvent::Modified { id } => Some(*id),
            _ => None,
        })
        .collect();
    if modified_images.is_empty() {
        return;
    }

    for source_id in modified_images {
        let Some(source) = images.get(source_id).cloned() else {
            continue;
        };
        for mut registry in &mut registries {
            for srgb in [false, true] {
                let Some(Some(variant_handle)) = registry
                    .texture_color_space_variants
                    .get(&(source_id, srgb))
                    .cloned()
                else {
                    continue;
                };
                // Same-format slots directly share the source asset and already
                // receive Bevy's image update. Only cloned transfer-function
                // variants need to be refreshed here.
                if variant_handle.id() == source_id {
                    continue;
                }
                let Some(variant) = image_with_texture_role_color_space(&source, srgb) else {
                    warn!(
                        ?source_id,
                        srgb,
                        "MToon source image changed to an unsupported color-space variant; retaining the last valid texture"
                    );
                    continue;
                };
                images.insert(variant_handle.id(), variant);
            }
        }
    }
}

fn refresh_uv1_tangent_meshes(
    mut commands: Commands,
    mut mesh_events: MessageReader<AssetEvent<Mesh>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<MToonMaterial>>,
    mut registries: Query<(Entity, &mut VrmcMaterialRegistry)>,
    parents: Query<&ChildOf>,
    mesh_entities: Query<(Entity, &Mesh3d, &MeshMaterial3d<MToonMaterial>)>,
) {
    let mut changed_meshes = HashSet::new();
    let mut removed_meshes = HashSet::new();
    for event in mesh_events.read() {
        match event {
            AssetEvent::Added { id }
            | AssetEvent::Modified { id }
            | AssetEvent::LoadedWithDependencies { id } => {
                changed_meshes.insert(*id);
            }
            AssetEvent::Removed { id } => {
                removed_meshes.insert(*id);
            }
            AssetEvent::Unused { .. } => {}
        }
    }
    if changed_meshes.is_empty() && removed_meshes.is_empty() {
        return;
    }

    // Generated UV1 tangent meshes are private per VRM, and their strong cache
    // handles can outlive all mesh entities. Handle explicit source/generated
    // asset removal from the registry itself so an already-despawned primitive
    // cannot leave a retained generated mesh behind.
    for (root, mut registry) in &mut registries {
        let affected_sources: Vec<AssetId<Mesh>> = registry
            .normal_map_tangent_sources
            .iter()
            .filter_map(|(source_id, source)| {
                if source.has_authored_tangents || source.normal_uv_channel != 1 {
                    return None;
                }
                let generated_removed = registry
                    .normal_map_tangent_meshes
                    .get(source_id)
                    .is_some_and(|handle| removed_meshes.contains(&handle.id()));
                let source_removed = removed_meshes.contains(source_id);
                // A source reload can coincide with either source removal or
                // generated-mesh removal. Preserve the source mapping until
                // the normal Added/Modified path has rebuilt the tangent mesh.
                if !should_cleanup_removed_tangent_cache(
                    source_removed,
                    generated_removed,
                    changed_meshes.contains(source_id),
                    meshes.get(*source_id).is_some(),
                ) {
                    return None;
                }
                Some(*source_id)
            })
            .collect();

        for source_id in affected_sources {
            let Some(source_handle) = registry
                .normal_map_tangent_source_handles
                .get(&source_id)
                .cloned()
            else {
                continue;
            };
            let removed_generated = registry.normal_map_tangent_meshes.remove(&source_id);
            if let Some(generated) = &removed_generated {
                registry
                    .normal_map_tangent_source_meshes
                    .remove(&generated.id());
                if !removed_meshes.contains(&generated.id()) && meshes.get(generated.id()).is_some()
                {
                    meshes.remove(generated.id());
                }
            }
            registry.normal_map_tangent_fallbacks.insert(source_id);

            for (entity, mesh, material) in &mesh_entities {
                if parents.root_ancestor(entity) != root {
                    continue;
                }
                let current_id = mesh.id();
                let current_maps_to_source = registry
                    .normal_map_tangent_source_meshes
                    .get(&current_id)
                    .is_some_and(|mapped_source| *mapped_source == source_id);
                let is_removed_generated = removed_generated
                    .as_ref()
                    .is_some_and(|generated| generated.id() == current_id);
                if current_id != source_id && !current_maps_to_source && !is_removed_generated {
                    continue;
                }
                commands
                    .entity(entity)
                    .insert(Mesh3d(source_handle.clone()));
                if let Some(mut material) = materials.get_mut(material.id()) {
                    material.normal_map_tangent_uv_channel = u32::MAX;
                }
            }
        }
    }

    if changed_meshes.is_empty() {
        return;
    }

    let mut affected: HashMap<(Entity, AssetId<Mesh>), Vec<(Entity, AssetId<MToonMaterial>)>> =
        HashMap::new();
    for (entity, mesh_3d, material) in &mesh_entities {
        let root = parents.root_ancestor(entity);
        let Ok((_, registry)) = registries.get(root) else {
            continue;
        };
        let current_mesh_id = mesh_3d.id();
        let source_mesh_id = registry
            .normal_map_tangent_source_meshes
            .get(&current_mesh_id)
            .copied()
            .unwrap_or(current_mesh_id);
        if !changed_meshes.contains(&source_mesh_id)
            || !registry
                .normal_map_tangent_sources
                .get(&source_mesh_id)
                .is_some_and(|source| {
                    !source.has_authored_tangents && source.normal_uv_channel == 1
                })
        {
            continue;
        }
        affected
            .entry((root, source_mesh_id))
            .or_default()
            .push((entity, material.id()));
    }

    for ((root, source_mesh_id), entities) in affected {
        let Ok((_, mut registry)) = registries.get_mut(root) else {
            continue;
        };
        let Some(source_handle) = registry
            .normal_map_tangent_source_handles
            .get(&source_mesh_id)
            .cloned()
        else {
            continue;
        };
        let Some(source_mesh) = meshes.get(source_mesh_id).cloned() else {
            continue;
        };
        let previous_tangent_handle = registry
            .normal_map_tangent_meshes
            .get(&source_mesh_id)
            .cloned();

        if let Some(updated_tangent_mesh) = regenerate_tangents_for_uv1(&source_mesh) {
            let tangent_handle = match previous_tangent_handle {
                Some(handle)
                    if meshes
                        .insert(handle.id(), updated_tangent_mesh.clone())
                        .is_ok() =>
                {
                    handle
                }
                _ => meshes.add(updated_tangent_mesh),
            };
            if let Some(previous) = registry
                .normal_map_tangent_meshes
                .insert(source_mesh_id, tangent_handle.clone())
                && previous.id() != tangent_handle.id()
            {
                registry
                    .normal_map_tangent_source_meshes
                    .remove(&previous.id());
            }
            registry
                .normal_map_tangent_source_meshes
                .insert(tangent_handle.id(), source_mesh_id);
            registry
                .normal_map_tangent_fallbacks
                .remove(&source_mesh_id);
            for (entity, material_id) in entities {
                commands
                    .entity(entity)
                    .insert(Mesh3d(tangent_handle.clone()));
                if let Some(mut material) = materials.get_mut(material_id) {
                    material.normal_map_tangent_uv_channel = 1;
                }
            }
        } else {
            if let Some(previous) = registry.normal_map_tangent_meshes.remove(&source_mesh_id) {
                registry
                    .normal_map_tangent_source_meshes
                    .remove(&previous.id());
            }
            registry.normal_map_tangent_fallbacks.insert(source_mesh_id);
            for (entity, material_id) in entities {
                commands
                    .entity(entity)
                    .insert(Mesh3d(source_handle.clone()));
                if let Some(mut material) = materials.get_mut(material_id) {
                    material.normal_map_tangent_uv_channel = u32::MAX;
                }
            }
            warn!(
                ?source_mesh_id,
                "Modified mesh no longer supports UV1 MikkTSpace generation; using shader derivative fallback"
            );
        }
    }
}

fn should_cleanup_removed_tangent_cache(
    source_removed: bool,
    generated_removed: bool,
    source_change_pending: bool,
    source_available: bool,
) -> bool {
    (source_removed || generated_removed) && !(source_change_pending && source_available)
}

impl Plugin for MToonMaterialSetupPlugin {
    fn build(
        &self,
        app: &mut App,
    ) {
        app.add_systems(
            Update,
            (
                refresh_uv1_tangent_meshes,
                turn_to_mtoon_material,
                refresh_texture_role_variants,
            )
                .chain(),
        )
        .add_systems(
            PostUpdate,
            (
                apply_standard_expression_colors,
                apply_mtoon_expression_colors,
            )
                .after(VrmSystemSets::Expressions),
        );
    }
}

fn turn_to_mtoon_material(
    mut commands: Commands,
    mut mtoon_materials: ResMut<Assets<MToonMaterial>>,
    mut standard_materials: ResMut<Assets<StandardMaterial>>,
    mut images: ResMut<Assets<Image>>,
    mut meshes: ResMut<Assets<Mesh>>,
    asset_server: Res<AssetServer>,
    mut registries: Query<&mut VrmcMaterialRegistry>,
    expressions: Query<&VrmExpressionRegistry>,
    parents: Query<&ChildOf>,
    added_materials: Query<
        (Entity, Option<&Mesh3d>, &MeshMaterial3d<StandardMaterial>),
        Or<(
            Added<MeshMaterial3d<StandardMaterial>>,
            With<PendingMToonMaterialSetup>,
        )>,
    >,
) {
    added_materials.iter().for_each(|(entity, mesh_3d, handle)| {
        let root = parents.root_ancestor(entity);
        let Ok(mut registry) = registries.get_mut(root) else {
            return;
        };
        let Some(index) = registry.material_indices.get(&handle.id()).copied() else {
            return;
        };
        let has_mtoon_binds = expressions.get(root).is_ok_and(|registry| {
            registry.values().any(|metadata| {
                metadata.material_color_binds.iter().any(|bind| {
                    bind.material == index
                        && matches!(
                            bind.color_type.as_str(),
                            "color"
                                | "emissionColor"
                                | "shadeColor"
                                | "matcapColor"
                                | "rimColor"
                                | "outlineColor"
                        )
                }) || metadata
                    .texture_transform_binds
                    .iter()
                    .any(|bind| bind.material == index)
            })
        });
        let Some(base) = standard_materials.get(handle.id()).cloned() else {
            return;
        };
        let Some(extension) = registry.materials.get(&handle.id()).cloned() else {
            let has_supported_binds = expressions.get(root).is_ok_and(|registry| {
                registry.values().any(|metadata| {
                    metadata.material_color_binds.iter().any(|bind| {
                        bind.material == index
                            && matches!(bind.color_type.as_str(), "color" | "emissionColor")
                    }) || metadata
                        .texture_transform_binds
                        .iter()
                        .any(|bind| bind.material == index)
                })
            });
            if !has_supported_binds {
                return;
            }
            let material_handle = registry
                .expression_standard_materials
                .entry(index)
                .or_insert_with(|| standard_materials.add(base.clone()))
                .clone();
            commands.entity(entity).insert((
                MeshMaterial3d(material_handle),
                StandardExpressionMaterial {
                    root,
                    index,
                    base_color: base.base_color,
                    emissive: base.emissive,
                    uv_transform: base.uv_transform,
                },
            ));
            return;
        };
        let core_texture_infos = registry
            .core_texture_infos
            .get(&index)
            .copied()
            .unwrap_or_default();
        let base_color_tex_coord = core_texture_infos
            .base_color
            .map(|info| info.tex_coord)
            .unwrap_or_else(|| {
                if matches!(base.base_color_channel, bevy::mesh::UvChannel::Uv1) {
                    1
                } else {
                    0
                }
            });
        let base_color_uv_channel = supported_uv_channel(base_color_tex_coord, "base color");
        let emissive_tex_coord = core_texture_infos
            .emissive
            .map(|info| info.tex_coord)
            .unwrap_or_else(|| {
                if matches!(base.emissive_channel, bevy::mesh::UvChannel::Uv1) {
                    1
                } else {
                    0
                }
            });
        let emissive_uv_channel = supported_uv_channel(emissive_tex_coord, "emissive");
        let normal_map_tex_coord = core_texture_infos
            .normal
            .map(|info| info.tex_coord)
            .unwrap_or_else(|| {
                if matches!(base.normal_map_channel, bevy::mesh::UvChannel::Uv1) {
                    1
                } else {
                    0
                }
            });
        let normal_map_uv_channel = supported_uv_channel(normal_map_tex_coord, "normal map");
        let mut normal_map_tangent_uv_channel = u32::MAX;
        if let Some(mesh_3d) = mesh_3d {
            let mesh_id = mesh_3d.0.id();
            let source_mesh_id = registry
                .normal_map_tangent_source_meshes
                .get(&mesh_id)
                .copied()
                .unwrap_or(mesh_id);
            if let Some(tangent_source) = registry.normal_map_tangent_sources.get(&source_mesh_id) {
                if tangent_source.has_authored_tangents {
                    if meshes
                        .get(source_mesh_id)
                        .is_some_and(|mesh| mesh.attribute(Mesh::ATTRIBUTE_TANGENT).is_some())
                    {
                        normal_map_tangent_uv_channel = normal_map_uv_channel;
                    }
                } else if normal_map_uv_channel == 0
                    && meshes
                        .get(source_mesh_id)
                        .is_some_and(|mesh| mesh.attribute(Mesh::ATTRIBUTE_TANGENT).is_some())
                {
                    // Bevy's generated UV0 tangent frame is correct for UV0.
                    normal_map_tangent_uv_channel = 0;
                } else if normal_map_uv_channel == 1 {
                    if !registry
                        .normal_map_tangent_meshes
                        .contains_key(&source_mesh_id)
                        && !registry
                            .normal_map_tangent_fallbacks
                            .contains(&source_mesh_id)
                    {
                        if let Some(source_mesh) = meshes.get(source_mesh_id)
                        {
                            if let Some(tangent_mesh) = regenerate_tangents_for_uv1(source_mesh) {
                                let tangent_handle = meshes.add(tangent_mesh);
                                registry
                                    .normal_map_tangent_source_meshes
                                    .insert(tangent_handle.id(), source_mesh_id);
                                registry
                                    .normal_map_tangent_meshes
                                    .insert(source_mesh_id, tangent_handle);
                            } else {
                                registry
                                    .normal_map_tangent_fallbacks
                                    .insert(source_mesh_id);
                                warn!(
                                    ?source_mesh_id,
                                    "Could not generate MikkTSpace tangents from normal-map UV1; using shader derivative fallback"
                                );
                            }
                        } else {
                            warn!(
                                ?source_mesh_id,
                                "Source mesh unavailable for UV1 MikkTSpace tangent generation; using shader derivative fallback"
                            );
                        }
                    }
                    if let Some(tangent_handle) = registry
                        .normal_map_tangent_meshes
                        .get(&source_mesh_id)
                        .cloned()
                    {
                        commands.entity(entity).insert(Mesh3d(tangent_handle));
                        normal_map_tangent_uv_channel = 1;
                    }
                }
            }
        }
        let mut shade = Shade::from(&extension);
        shade.texture_uv_channel = supported_uv_channel(shade.texture_uv_channel, "shading-shift");

        let uv_animation_mask_source = extension
            .uv_animation_mask_texture
            .and_then(|tex| registry.images.get(tex.index))
            .cloned();
        let shade_multiply_source = extension
            .shade_multiply_texture
            .and_then(|tex| registry.images.get(tex.index))
            .cloned();
        let shading_shift_source = extension
            .shading_shift_texture
            .and_then(|tex| registry.images.get(tex.index))
            .cloned();
        let matcap_source = extension
            .matcap_texture
            .and_then(|tex| registry.images.get(tex.index))
            .cloned();
        let rim_multiply_source = extension
            .rim_multiply_texture
            .and_then(|tex| registry.images.get(tex.index))
            .cloned();
        let outline_width_source = extension
            .outline_width_multiply_texture
            .and_then(|tex| registry.images.get(tex.index))
            .cloned();
        macro_rules! role_texture {
            ($source:expr, $srgb:expr, $kind:literal) => {
                match image_for_texture_role(
                    $source,
                    $srgb,
                    $kind,
                    &asset_server,
                    &mut images,
                    &mut registry.texture_color_space_variants,
                ) {
                    TextureRoleImage::Ready(handle) => handle,
                    TextureRoleImage::Pending => {
                        commands.entity(entity).insert(PendingMToonMaterialSetup);
                        return;
                    }
                }
            };
        }
        let base_color_texture =
            role_texture!(base.base_color_texture.as_ref(), true, "base-color");
        let emissive_texture = role_texture!(base.emissive_texture.as_ref(), true, "emissive");
        let normal_map_texture = role_texture!(base.normal_map_texture.as_ref(), false, "normal-map");
        let uv_animation_mask_texture =
            role_texture!(uv_animation_mask_source.as_ref(), false, "UV-animation-mask");
        let shade_multiply_texture =
            role_texture!(shade_multiply_source.as_ref(), true, "shade-multiply");
        let shading_shift_texture =
            role_texture!(shading_shift_source.as_ref(), false, "shading-shift");
        let matcap_texture = role_texture!(matcap_source.as_ref(), true, "matcap");
        let rim_multiply_texture = role_texture!(rim_multiply_source.as_ref(), true, "rim-multiply");
        let outline_width_multiply_texture =
            role_texture!(outline_width_source.as_ref(), false, "outline-width");
        let material = MToonMaterial {
            base_color_texture,
            uv_animation_mask_texture,
            shade_multiply_texture,
            shading_shift_texture,
            matcap_texture,
            rim_multiply_texture,
            outline_width_multiply_texture,
            normal_map_texture,
            base_color_uv_channel,
            emissive_uv_channel,
            shade_multiply_uv_channel: extension
                .shade_multiply_texture
                .map(|t| t.extensions.tex_coord(t.tex_coord))
                .map(|channel| supported_uv_channel(channel, "shade-multiply"))
                .unwrap_or_default(),
            rim_multiply_uv_channel: extension
                .rim_multiply_texture
                .map(|t| t.extensions.tex_coord(t.tex_coord))
                .map(|channel| supported_uv_channel(channel, "rim-multiply"))
                .unwrap_or_default(),
            uv_animation_mask_uv_channel: extension
                .uv_animation_mask_texture
                .map(|t| t.extensions.tex_coord(t.tex_coord))
                .map(|channel| supported_uv_channel(channel, "UV-animation-mask"))
                .unwrap_or_default(),
            outline_width_multiply_uv_channel: extension
                .outline_width_multiply_texture
                .map(|t| t.extensions.tex_coord(t.tex_coord))
                .map(|channel| supported_uv_channel(channel, "outline-width"))
                .unwrap_or_default(),
            normal_map_uv_channel,
            normal_map_tangent_uv_channel,
            uv_transform: Affine2::IDENTITY,
            base_color_uv_transform: core_texture_infos
                .base_color
                .map(|info| info.uv_transform)
                .unwrap_or(base.uv_transform),
            emissive_uv_transform: core_texture_infos
                .emissive
                .map(|info| info.uv_transform)
                .unwrap_or(Affine2::IDENTITY),
            shading_shift_uv_transform: extension
                .shading_shift_texture
                .map(|texture| texture.extensions.affine())
                .unwrap_or(Affine2::IDENTITY),
            shade_multiply_uv_transform: extension
                .shade_multiply_texture
                .map(|texture| texture.extensions.affine())
                .unwrap_or(Affine2::IDENTITY),
            rim_multiply_uv_transform: extension
                .rim_multiply_texture
                .map(|texture| texture.extensions.affine())
                .unwrap_or(Affine2::IDENTITY),
            uv_animation_mask_uv_transform: extension
                .uv_animation_mask_texture
                .map(|texture| texture.extensions.affine())
                .unwrap_or(Affine2::IDENTITY),
            outline_width_multiply_uv_transform: extension
                .outline_width_multiply_texture
                .map(|texture| texture.extensions.affine())
                .unwrap_or(Affine2::IDENTITY),
            matcap_uv_transform: extension
                .matcap_texture
                .map(|texture| texture.extensions.affine())
                .unwrap_or(Affine2::IDENTITY),
            normal_map_uv_transform: core_texture_infos
                .normal
                .map(|info| info.uv_transform)
                .unwrap_or(Affine2::IDENTITY),
            normal_map_scale: core_texture_infos
                .normal
                .map(|info| info.scale)
                .unwrap_or(1.0),
            flip_normal_map_y: base.flip_normal_map_y,
            shade,
            outline: MToonOutline::from(&extension),
            rim_lighting: RimLighting::from(&extension),
            uv_animation: UVAnimation::from(&extension),
            gi_equalization_factor: extension.gi_equalization_factor,
            double_sided: base.double_sided,
            alpha_mode: base.alpha_mode,
            depth_bias: base.depth_bias,
            render_queue_offset: extension.render_queue_offset_number,
            transparent_with_z_write: extension.transparent_with_z_write,
            opaque_renderer_method: base.opaque_render_method,
            base_color: base.base_color,
            cull_mode: base.cull_mode,
            emissive: base.emissive,
            emissive_texture,
        };
        let mut cmd = commands.entity(entity);
        cmd.remove::<PendingMToonMaterialSetup>()
            .remove::<MeshMaterial3d<StandardMaterial>>()
            .insert(MeshMaterial3d(mtoon_materials.add(material.clone())));
        if has_mtoon_binds {
            cmd.insert(MtoonExpressionMaterial {
                root,
                index,
                base: MtoonExpressionBaseline {
                    base_color: material.base_color,
                    emissive: material.emissive,
                    shade_color: material.shade.color,
                    matcap_color: material.rim_lighting.mat_cap_color,
                    rim_color: material.rim_lighting.color,
                    outline_color: material.outline.color,
                    uv_transform: Affine2::IDENTITY,
                },
            });
        }
    });
}

/// Each converted primitive owns its MToon asset and an immutable expression baseline.
#[derive(Component)]
struct MtoonExpressionMaterial {
    root: Entity,
    index: usize,
    base: MtoonExpressionBaseline,
}

struct MtoonExpressionBaseline {
    base_color: Color,
    emissive: LinearRgba,
    shade_color: LinearRgba,
    matcap_color: LinearRgba,
    rim_color: LinearRgba,
    outline_color: LinearRgba,
    uv_transform: Affine2,
}

/// Targeted StandardMaterials are cloned once per avatar and source material
/// index so expression changes cannot leak between avatars.
#[derive(Component)]
struct StandardExpressionMaterial {
    root: Entity,
    index: usize,
    base_color: Color,
    emissive: LinearRgba,
    uv_transform: Affine2,
}

/// Accumulate deltas from the authored base, as specified by VRM 1.0.
fn add_color_delta(
    current: &mut [f32; 4],
    base: [f32; 4],
    target: [f32; 4],
    weight: f32,
    components: usize,
) {
    if !weight.is_finite() || !target.iter().all(|x| x.is_finite()) {
        return;
    }
    for i in 0..components {
        current[i] += (target[i] - base[i]) * weight;
    }
}

fn rgba(c: LinearRgba) -> [f32; 4] {
    [c.red, c.green, c.blue, c.alpha]
}
fn linear(c: [f32; 4]) -> LinearRgba {
    LinearRgba::new(c[0], c[1], c[2], c[3])
}

fn add_uv_delta(
    current: &mut Vec2,
    base: Vec2,
    target: [f32; 2],
    weight: f32,
) {
    if !weight.is_finite() || !target.iter().all(|value| value.is_finite()) {
        return;
    }
    *current += (Vec2::from_array(target) - base) * weight;
}

/// Decompose the nonsheared glTF UV transform without Glam's nonzero-scale
/// assertions. Zero scale is legal input and must not panic the render loop.
fn uv_parts(transform: Affine2) -> (Vec2, f32, Vec2) {
    let matrix = transform.matrix2;
    let determinant = matrix.determinant();
    let x_scale = matrix.x_axis.length() * if determinant < 0.0 { -1.0 } else { 1.0 };
    let y_scale = matrix.y_axis.length();
    let angle = if matrix.y_axis.length_squared() > 0.0 {
        (-matrix.y_axis.x).atan2(matrix.y_axis.y)
    } else if matrix.x_axis.length_squared() > 0.0 {
        matrix.x_axis.y.atan2(matrix.x_axis.x)
    } else {
        0.0
    };
    (Vec2::new(x_scale, y_scale), angle, transform.translation)
}

fn apply_mtoon_expression_colors(
    targets: Query<(&MtoonExpressionMaterial, &MeshMaterial3d<MToonMaterial>)>,
    rigs: Query<(&VrmExpressionRegistry, &ExpressionEntityMap)>,
    weights: Query<&EffectiveExpressionWeight>,
    mut materials: ResMut<Assets<MToonMaterial>>,
) {
    for (target, handle) in &targets {
        let Ok((registry, entities)) = rigs.get(target.root) else {
            continue;
        };
        let Some(current) = materials.get(handle.id()) else {
            continue;
        };
        let bases = [
            rgba(target.base.base_color.to_linear()),
            rgba(target.base.emissive),
            rgba(target.base.shade_color),
            rgba(target.base.matcap_color),
            rgba(target.base.rim_color),
            rgba(target.base.outline_color),
        ];
        let mut values = bases;
        let mut touched = [false; 6];
        let (base_uv_scale, uv_rotation, base_uv_offset) = uv_parts(target.base.uv_transform);
        let mut uv_scale = base_uv_scale;
        let mut uv_offset = base_uv_offset;
        let mut uv_touched = false;
        for (name, expression) in registry.iter() {
            let Some(entity) = entities.0.get(name) else {
                continue;
            };
            let Ok(weight) = weights.get(*entity) else {
                continue;
            };
            for bind in &expression.material_color_binds {
                if bind.material != target.index {
                    continue;
                }
                let slot = match bind.color_type.as_str() {
                    "color" => 0,
                    "emissionColor" => 1,
                    "shadeColor" => 2,
                    "matcapColor" => 3,
                    "rimColor" => 4,
                    "outlineColor" => 5,
                    _ => continue,
                };
                if !weight.0.is_finite() || !bind.target_value.iter().all(|v| v.is_finite()) {
                    continue;
                }
                touched[slot] = true;
                add_color_delta(
                    &mut values[slot],
                    bases[slot],
                    bind.target_value,
                    weight.0,
                    if slot == 0 { 4 } else { 3 },
                );
            }
            for bind in &expression.texture_transform_binds {
                if bind.material != target.index || !weight.0.is_finite() {
                    continue;
                }
                if !bind
                    .scale
                    .iter()
                    .chain(bind.offset.iter())
                    .all(|v| v.is_finite())
                {
                    continue;
                }
                uv_touched = true;
                add_uv_delta(&mut uv_scale, base_uv_scale, bind.scale, weight.0);
                add_uv_delta(&mut uv_offset, base_uv_offset, bind.offset, weight.0);
            }
        }
        if !touched.iter().any(|v| *v) && !uv_touched {
            continue;
        }
        let mut next = current.clone();
        if touched[0] {
            next.base_color = Color::LinearRgba(linear(values[0]));
        }
        if touched[1] {
            next.emissive = linear(values[1]);
        }
        if touched[2] {
            next.shade.color = linear(values[2]);
        }
        if touched[3] {
            next.rim_lighting.mat_cap_color = linear(values[3]);
        }
        if touched[4] {
            next.rim_lighting.color = linear(values[4]);
        }
        if touched[5] {
            next.outline.color = linear(values[5]);
        }
        if uv_touched {
            next.uv_transform =
                Affine2::from_scale_angle_translation(uv_scale, uv_rotation, uv_offset);
        }
        if *current != next
            && let Some(mut material) = materials.get_mut(handle.id())
        {
            *material = next;
        }
    }
}

fn apply_standard_expression_colors(
    targets: Query<(
        &StandardExpressionMaterial,
        &MeshMaterial3d<StandardMaterial>,
    )>,
    rigs: Query<(&VrmExpressionRegistry, &ExpressionEntityMap)>,
    weights: Query<&EffectiveExpressionWeight>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let mut updated_materials = HashSet::new();
    for (target, handle) in &targets {
        if !updated_materials.insert((target.root, target.index)) {
            continue;
        }
        let Ok((registry, entities)) = rigs.get(target.root) else {
            continue;
        };
        let Some(current) = materials.get(handle.id()) else {
            continue;
        };
        let base_values = [rgba(target.base_color.to_linear()), rgba(target.emissive)];
        let mut values = base_values;
        let mut touched = [false; 2];
        let (base_uv_scale, uv_rotation, base_uv_offset) = uv_parts(target.uv_transform);
        let mut uv_scale = base_uv_scale;
        let mut uv_offset = base_uv_offset;
        let mut uv_touched = false;
        for (name, expression) in registry.iter() {
            let Some(entity) = entities.0.get(name) else {
                continue;
            };
            let Ok(weight) = weights.get(*entity) else {
                continue;
            };
            for bind in &expression.material_color_binds {
                if bind.material != target.index || !weight.0.is_finite() {
                    continue;
                }
                let slot = match bind.color_type.as_str() {
                    "color" => 0,
                    "emissionColor" => 1,
                    _ => continue,
                };
                if !bind.target_value.iter().all(|value| value.is_finite()) {
                    continue;
                }
                touched[slot] = true;
                add_color_delta(
                    &mut values[slot],
                    base_values[slot],
                    bind.target_value,
                    weight.0,
                    if slot == 0 { 4 } else { 3 },
                );
            }
            for bind in &expression.texture_transform_binds {
                if bind.material != target.index || !weight.0.is_finite() {
                    continue;
                }
                if !bind
                    .scale
                    .iter()
                    .chain(bind.offset.iter())
                    .all(|v| v.is_finite())
                {
                    continue;
                }
                uv_touched = true;
                add_uv_delta(&mut uv_scale, base_uv_scale, bind.scale, weight.0);
                add_uv_delta(&mut uv_offset, base_uv_offset, bind.offset, weight.0);
            }
        }
        if !touched.iter().any(|value| *value) && !uv_touched {
            continue;
        }
        let mut next = current.clone();
        if touched[0] {
            next.base_color = Color::LinearRgba(linear(values[0]));
        }
        if touched[1] {
            next.emissive = linear(values[1]);
        }
        if uv_touched {
            next.uv_transform =
                Affine2::from_scale_angle_translation(uv_scale, uv_rotation, uv_offset);
        }
        let changed = (touched[0] && current.base_color != next.base_color)
            || (touched[1] && current.emissive != next.emissive)
            || (uv_touched && current.uv_transform != next.uv_transform);
        if changed && let Some(mut material) = materials.get_mut(handle.id()) {
            *material = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vrm::VrmExpression;
    use crate::vrm::gltf::extensions::VrmExtensions;
    use crate::vrm::mtoon::NormalMapTangentSource;
    use bevy::asset::RenderAssetUsages;
    use bevy::gltf::GltfNode;
    use serde_json::json;

    #[test]
    fn source_change_defers_tangent_cleanup_for_both_removed_asset_kinds() {
        assert!(!should_cleanup_removed_tangent_cache(
            false, true, true, true
        ));
        assert!(!should_cleanup_removed_tangent_cache(
            true, false, true, true
        ));
        assert!(should_cleanup_removed_tangent_cache(
            false, true, false, true
        ));
        assert!(should_cleanup_removed_tangent_cache(
            true, false, true, false
        ));
        assert!(!should_cleanup_removed_tangent_cache(
            false, false, true, true
        ));
    }

    #[test]
    fn modified_source_rebuilds_when_generated_tangent_is_removed_same_update() {
        let mut app = App::new();
        app.init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<MToonMaterial>>()
            .add_message::<AssetEvent<Mesh>>()
            .add_systems(PreUpdate, emit_removed_and_modified_mesh_events)
            .add_systems(Update, refresh_uv1_tangent_meshes);

        let source_mesh = uv1_triangle_mesh([[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]);
        let generated_mesh = regenerate_tangents_for_uv1(&source_mesh)
            .expect("valid UV1 triangle should generate tangents");
        let original_tangents = generated_mesh
            .attribute(Mesh::ATTRIBUTE_TANGENT)
            .expect("generated mesh has tangents")
            .clone();
        let (source_handle, generated_handle) = {
            let mut meshes = app.world_mut().resource_mut::<Assets<Mesh>>();
            (meshes.add(source_mesh), meshes.add(generated_mesh))
        };
        let source_id = source_handle.id();
        let generated_id = generated_handle.id();
        let material_handle = app
            .world_mut()
            .resource_mut::<Assets<MToonMaterial>>()
            .add(MToonMaterial::default());

        let mut registry = VrmcMaterialRegistry::default();
        registry.normal_map_tangent_sources.insert(
            source_id,
            NormalMapTangentSource {
                has_authored_tangents: false,
                normal_uv_channel: 1,
            },
        );
        registry
            .normal_map_tangent_source_handles
            .insert(source_id, source_handle.clone());
        registry
            .normal_map_tangent_meshes
            .insert(source_id, generated_handle.clone());
        registry
            .normal_map_tangent_source_meshes
            .insert(generated_id, source_id);
        let root = app.world_mut().spawn(registry).id();
        let entity = app
            .world_mut()
            .spawn((
                Mesh3d(generated_handle),
                MeshMaterial3d(material_handle.clone()),
                ChildOf(root),
            ))
            .id();

        let updated_source = uv1_triangle_mesh([[0.0, 0.0], [0.0, 1.0], [-1.0, 0.0]]);
        let expected_tangents = regenerate_tangents_for_uv1(&updated_source)
            .expect("updated UV1 triangle should generate tangents")
            .attribute(Mesh::ATTRIBUTE_TANGENT)
            .expect("updated generated mesh has tangents")
            .clone();
        assert_ne!(expected_tangents, original_tangents);
        app.world_mut()
            .resource_mut::<Assets<Mesh>>()
            .insert(source_id, updated_source)
            .expect("source mesh remains present");
        app.world_mut()
            .resource_mut::<Assets<Mesh>>()
            .remove(generated_id);
        app.insert_resource(MeshLifecycleEvents {
            generated_removed: Some(generated_id),
            source_modified: Some(source_id),
            source_removed: None,
        });

        app.update();

        let refreshed_id = app.world().get::<Mesh3d>(entity).unwrap().id();
        assert_ne!(refreshed_id, source_id);
        let refreshed_mesh = app
            .world()
            .resource::<Assets<Mesh>>()
            .get(refreshed_id)
            .expect("removed generated handle was rebuilt or remapped");
        assert_eq!(
            refreshed_mesh.attribute(Mesh::ATTRIBUTE_TANGENT),
            Some(&expected_tangents)
        );
        let registry = app.world().get::<VrmcMaterialRegistry>(root).unwrap();
        assert_eq!(
            registry
                .normal_map_tangent_meshes
                .get(&source_id)
                .map(Handle::id),
            Some(refreshed_id)
        );
        assert_eq!(
            registry.normal_map_tangent_source_meshes.get(&refreshed_id),
            Some(&source_id)
        );
        assert!(!registry.normal_map_tangent_fallbacks.contains(&source_id));
        assert_eq!(
            app.world()
                .resource::<Assets<MToonMaterial>>()
                .get(&material_handle)
                .unwrap()
                .normal_map_tangent_uv_channel,
            1
        );

        // A removed private tangent cache with a still-available source must
        // safely fall back, then rebuild when the source changes later.
        app.world_mut()
            .resource_mut::<Assets<Mesh>>()
            .remove(refreshed_id);
        app.insert_resource(MeshLifecycleEvents {
            generated_removed: Some(refreshed_id),
            source_modified: None,
            source_removed: None,
        });
        app.update();

        let registry = app.world().get::<VrmcMaterialRegistry>(root).unwrap();
        assert!(!registry.normal_map_tangent_meshes.contains_key(&source_id));
        assert!(
            !registry
                .normal_map_tangent_source_meshes
                .contains_key(&refreshed_id)
        );
        assert!(registry.normal_map_tangent_fallbacks.contains(&source_id));
        assert_eq!(app.world().get::<Mesh3d>(entity).unwrap().id(), source_id);
        assert_eq!(
            app.world()
                .resource::<Assets<MToonMaterial>>()
                .get(&material_handle)
                .unwrap()
                .normal_map_tangent_uv_channel,
            u32::MAX
        );

        let rebuilt_source = uv1_triangle_mesh([[0.0, 0.0], [-1.0, 0.0], [0.0, -1.0]]);
        let rebuilt_expected_tangents = regenerate_tangents_for_uv1(&rebuilt_source)
            .expect("changed UV1 source should regenerate after fallback")
            .attribute(Mesh::ATTRIBUTE_TANGENT)
            .expect("rebuilt generated mesh has tangents")
            .clone();
        app.world_mut()
            .resource_mut::<Assets<Mesh>>()
            .insert(source_id, rebuilt_source)
            .expect("source mesh remains present for fallback recovery");
        app.insert_resource(MeshLifecycleEvents {
            generated_removed: None,
            source_modified: Some(source_id),
            source_removed: None,
        });
        app.update();

        let rebuilt_id = app.world().get::<Mesh3d>(entity).unwrap().id();
        assert_ne!(rebuilt_id, source_id);
        assert_eq!(
            app.world()
                .resource::<Assets<Mesh>>()
                .get(rebuilt_id)
                .and_then(|mesh| mesh.attribute(Mesh::ATTRIBUTE_TANGENT)),
            Some(&rebuilt_expected_tangents)
        );
        let registry = app.world().get::<VrmcMaterialRegistry>(root).unwrap();
        assert_eq!(
            registry
                .normal_map_tangent_meshes
                .get(&source_id)
                .map(Handle::id),
            Some(rebuilt_id)
        );
        assert!(!registry.normal_map_tangent_fallbacks.contains(&source_id));
        assert_eq!(
            app.world()
                .resource::<Assets<MToonMaterial>>()
                .get(&material_handle)
                .unwrap()
                .normal_map_tangent_uv_channel,
            1
        );

        // If the source disappears without a replacement event, the private
        // tangent cache must be discarded and affected entities must return
        // to the retained source handle with derivative fallback selected.
        app.world_mut()
            .resource_mut::<Assets<Mesh>>()
            .remove(source_id);
        app.insert_resource(MeshLifecycleEvents {
            generated_removed: None,
            source_modified: None,
            source_removed: Some(source_id),
        });
        app.update();

        let registry = app.world().get::<VrmcMaterialRegistry>(root).unwrap();
        assert!(!registry.normal_map_tangent_meshes.contains_key(&source_id));
        assert!(
            !registry
                .normal_map_tangent_source_meshes
                .contains_key(&rebuilt_id)
        );
        assert!(registry.normal_map_tangent_fallbacks.contains(&source_id));
        assert!(
            app.world()
                .resource::<Assets<Mesh>>()
                .get(rebuilt_id)
                .is_none()
        );
        assert_eq!(app.world().get::<Mesh3d>(entity).unwrap().id(), source_id);
        assert_eq!(
            app.world()
                .resource::<Assets<MToonMaterial>>()
                .get(&material_handle)
                .unwrap()
                .normal_map_tangent_uv_channel,
            u32::MAX
        );
    }

    fn uv1_triangle_mesh(uv1: [[f32; 2]; 3]) -> Mesh {
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        );
        mesh.insert_attribute(
            Mesh::ATTRIBUTE_POSITION,
            vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        );
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, 0.0, 1.0]; 3]);
        mesh.insert_attribute(
            Mesh::ATTRIBUTE_UV_0,
            vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
        );
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_1, uv1.to_vec());
        mesh
    }

    #[derive(Resource)]
    struct MeshLifecycleEvents {
        generated_removed: Option<AssetId<Mesh>>,
        source_modified: Option<AssetId<Mesh>>,
        source_removed: Option<AssetId<Mesh>>,
    }

    fn emit_removed_and_modified_mesh_events(
        mut events: MessageWriter<AssetEvent<Mesh>>,
        ids: Res<MeshLifecycleEvents>,
    ) {
        if let Some(source_id) = ids.source_removed {
            events.write(AssetEvent::Removed { id: source_id });
        } else {
            if let Some(generated_id) = ids.generated_removed {
                events.write(AssetEvent::Removed { id: generated_id });
            }
            if let Some(source_id) = ids.source_modified {
                events.write(AssetEvent::Modified { id: source_id });
            }
        }
    }

    #[test]
    fn material_expression_combines_restores_and_isolates_instances() {
        let mut app = App::new();
        app.init_resource::<Assets<MToonMaterial>>()
            .add_systems(Update, apply_mtoon_expression_colors);
        let extensions = VrmExtensions::new(
            &serde_json::from_value(json!({"VRMC_vrm": {
                "specVersion": "1.0", "humanoid": {"humanBones": {}},
                "expressions": {"preset": {
                    "happy": {"materialColorBinds": [{"material": 0, "type": "color", "targetValue": [1.0, 0.0, 0.0, 0.2]}]},
                    "sad": {"materialColorBinds": [{"material": 0, "type": "color", "targetValue": [0.0, 0.0, 1.0, 0.6]}]}
                }}
            }})).unwrap(),
        ).unwrap();
        let happy = app.world_mut().spawn(EffectiveExpressionWeight(0.5)).id();
        let sad = app.world_mut().spawn(EffectiveExpressionWeight(0.25)).id();
        let nodes = Assets::<GltfNode>::default();
        let registry = VrmExpressionRegistry::new(&extensions, &nodes, &[]);
        let map = ExpressionEntityMap(
            [
                (VrmExpression::from("happy"), happy),
                (VrmExpression::from("sad"), sad),
            ]
            .into_iter()
            .collect(),
        );
        let root = app.world_mut().spawn((registry, map)).id();
        let base = MToonMaterial {
            base_color: Color::linear_rgba(0.2, 0.4, 0.6, 1.0),
            ..default()
        };
        let (handle, unrelated) = {
            let mut assets = app.world_mut().resource_mut::<Assets<MToonMaterial>>();
            (assets.add(base.clone()), assets.add(base.clone()))
        };
        app.world_mut().spawn((
            MtoonExpressionMaterial {
                root,
                index: 0,
                base: MtoonExpressionBaseline {
                    base_color: base.base_color,
                    emissive: base.emissive,
                    shade_color: base.shade.color,
                    matcap_color: base.rim_lighting.mat_cap_color,
                    rim_color: base.rim_lighting.color,
                    outline_color: base.outline.color,
                    uv_transform: base.uv_transform,
                },
            },
            MeshMaterial3d(handle.clone()),
        ));
        app.update();
        let assets = app.world().resource::<Assets<MToonMaterial>>();
        let result = assets.get(&handle).unwrap().base_color.to_linear();
        for (actual, expected) in rgba(result).into_iter().zip([0.55, 0.1, 0.4, 0.5]) {
            assert!(
                (actual - expected).abs() < 0.00001,
                "{actual} != {expected}"
            );
        }
        assert_eq!(assets.get(&unrelated).unwrap().base_color, base.base_color);
        app.world_mut()
            .entity_mut(happy)
            .insert(EffectiveExpressionWeight(0.0));
        app.world_mut()
            .entity_mut(sad)
            .insert(EffectiveExpressionWeight(0.0));
        app.update();
        let restored = app
            .world()
            .resource::<Assets<MToonMaterial>>()
            .get(&handle)
            .unwrap()
            .base_color
            .to_linear();
        for (actual, expected) in rgba(restored)
            .into_iter()
            .zip(rgba(base.base_color.to_linear()))
        {
            assert!((actual - expected).abs() < 0.00001);
        }
    }

    #[test]
    fn rgb_bind_does_not_change_alpha_and_invalid_values_are_ignored() {
        let base = [0.2, 0.3, 0.4, 0.7];
        let mut out = base;
        add_color_delta(&mut out, base, [1.0, 0.5, 0.0, 0.0], 0.5, 3);
        assert_eq!(out[3], 0.7);
        let before = out;
        add_color_delta(&mut out, base, [f32::NAN, 1.0, 1.0, 1.0], 1.0, 3);
        assert_eq!(out, before);
    }
}
