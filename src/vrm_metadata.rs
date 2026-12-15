use std::io::Read;
use std::path::Path;

/// Reads only the GLB header and JSON chunk. Embedded image and binary chunks
/// remain unread, so license metadata can be reviewed before loading/rendering.
pub(crate) fn inspect_vrm_metadata(path: &Path) -> Result<serde_json::Value, String> {
    if !path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("vrm"))
    {
        return Err("ファイル拡張子が.vrmではありません".to_owned());
    }

    let mut file =
        std::fs::File::open(path).map_err(|error| format!("ファイルを開けません: {error}"))?;
    let mut header = [0_u8; 20];
    file.read_exact(&mut header)
        .map_err(|error| format!("GLBヘッダーを読めません: {error}"))?;
    if &header[0..4] != b"glTF" {
        return Err("GLBマジックがありません".to_owned());
    }
    let glb_version = read_glb_header_u32(&header, 4)?;
    if glb_version != 2 {
        return Err(format!("未対応のGLBコンテナバージョン: {glb_version}"));
    }
    let declared_length = u64::from(read_glb_header_u32(&header, 8)?);
    let json_length = u64::from(read_glb_header_u32(&header, 12)?);
    if &header[16..20] != b"JSON" || json_length > 64 * 1024 * 1024 {
        return Err("先頭チャンクがJSONでないか、JSONが64 MiBを超えています".to_owned());
    }
    if 20_u64.saturating_add(json_length) > declared_length {
        return Err("JSONチャンク長がGLBの宣言サイズを超えています".to_owned());
    }

    let mut json_bytes = vec![0_u8; json_length as usize];
    file.read_exact(&mut json_bytes)
        .map_err(|error| format!("GLBのJSONチャンクを読めません: {error}"))?;
    let document: serde_json::Value = serde_json::from_slice(&json_bytes)
        .map_err(|error| format!("GLBのJSONが不正です: {error}"))?;
    let metadata = document
        .pointer("/extensions/VRMC_vrm/meta")
        .ok_or_else(|| "VRMC_vrm.metaがありません（VRM 1.0形式を確認してください）".to_owned())?;

    let fields = [
        "name",
        "version",
        "authors",
        "copyrightInformation",
        "contactInformation",
        "references",
        "thirdPartyLicenses",
        "licenseUrl",
        "avatarPermission",
        "allowExcessivelyViolentUsage",
        "allowExcessivelySexualUsage",
        "commercialUsage",
        "allowPoliticalOrReligiousUsage",
        "allowAntisocialOrHateUsage",
        "creditNotation",
        "allowRedistribution",
        "modification",
    ];
    let mut selected_metadata = serde_json::Map::new();
    for field in fields {
        if let Some(value) = metadata.get(field) {
            selected_metadata.insert(field.to_owned(), value.clone());
        }
    }
    let materials = document
        .get("materials")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mtoon_material_indices = materials
        .iter()
        .enumerate()
        .filter_map(|(index, material)| {
            material
                .pointer("/extensions/VRMC_materials_mtoon")
                .is_some()
                .then_some(index)
        })
        .collect::<Vec<_>>();
    let textures = document
        .get("textures")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    let images = document
        .get("images")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    let nodes = document
        .get("nodes")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let meshes = document
        .get("meshes")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let skin_count = document
        .get("skins")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    let skinned_mesh_node_count = nodes
        .iter()
        .filter(|node| node.get("mesh").is_some() && node.get("skin").is_some())
        .count();
    let human_bones = document
        .pointer("/extensions/VRMC_vrm/humanoid/humanBones")
        .and_then(serde_json::Value::as_object);
    let mut humanoid_bone_names = human_bones
        .map(|bones| bones.keys().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    humanoid_bone_names.sort();
    let mut morph_target_names = meshes
        .iter()
        .filter_map(|mesh| mesh.pointer("/extras/targetNames"))
        .filter_map(serde_json::Value::as_array)
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    morph_target_names.sort();
    morph_target_names.dedup();
    let morph_target_entry_count = meshes
        .iter()
        .filter_map(|mesh| mesh.get("primitives"))
        .filter_map(serde_json::Value::as_array)
        .flatten()
        .filter_map(|primitive| primitive.get("targets"))
        .filter_map(serde_json::Value::as_array)
        .map(Vec::len)
        .sum::<usize>();
    let preset_expressions = document
        .pointer("/extensions/VRMC_vrm/expressions/preset")
        .and_then(serde_json::Value::as_object);
    let custom_expressions = document
        .pointer("/extensions/VRMC_vrm/expressions/custom")
        .and_then(serde_json::Value::as_object);
    let spring_bone = document.pointer("/extensions/VRMC_springBone");
    let spring_chains = spring_bone
        .and_then(|extension| extension.get("springs"))
        .and_then(serde_json::Value::as_array);
    let spring_joint_count = spring_chains
        .into_iter()
        .flatten()
        .filter_map(|spring| spring.get("joints"))
        .filter_map(serde_json::Value::as_array)
        .map(Vec::len)
        .sum::<usize>();
    let first_person_annotation_count = document
        .pointer("/extensions/VRMC_vrm/firstPerson/meshAnnotations")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    const MAX_LISTED_MODEL_NAMES: usize = 64;
    let listed_morph_target_names = morph_target_names
        .iter()
        .take(MAX_LISTED_MODEL_NAMES)
        .cloned()
        .collect::<Vec<_>>();
    Ok(serde_json::json!({
        "vrmStandard": "VRM 1.0 (VRMC_vrm)",
        "metadata": selected_metadata,
        "avatarStructure": {
            "nodeCount": nodes.len(),
            "meshCount": meshes.len(),
            "skinCount": skin_count,
            "skinnedMeshNodeCount": skinned_mesh_node_count,
            "humanoidBoneCount": humanoid_bone_names.len(),
            "humanoidHasHips": human_bones.is_some_and(|bones| bones.contains_key("hips")),
            "humanoidBoneNames": humanoid_bone_names,
            "lookAtDeclared": document.pointer("/extensions/VRMC_vrm/lookAt").is_some(),
            "firstPersonAnnotationCount": first_person_annotation_count,
            "springBoneDeclared": spring_bone.is_some(),
            "springChainCount": spring_chains.map_or(0, Vec::len),
            "springJointCount": spring_joint_count,
            "springColliderCount": spring_bone
                .and_then(|extension| extension.get("colliders"))
                .and_then(serde_json::Value::as_array)
                .map_or(0, Vec::len),
            "presetExpressionNames": preset_expressions
                .map(|expressions| expressions.keys().cloned().collect::<Vec<_>>())
                .unwrap_or_default(),
            "customExpressionNames": custom_expressions
                .map(|expressions| expressions.keys().cloned().collect::<Vec<_>>())
                .unwrap_or_default(),
            "morphTargetEntryCount": morph_target_entry_count,
            "uniqueMorphTargetNameCount": morph_target_names.len(),
            "morphTargetNames": listed_morph_target_names,
            "morphTargetNamesTruncated": morph_target_names.len() > MAX_LISTED_MODEL_NAMES,
            "scope": "GLB JSON declarations only; Bevy runtime initialization and rendered behavior are not verified"
        },
        "materialInventory": {
            "materialCount": materials.len(),
            "mtoonMaterialCount": mtoon_material_indices.len(),
            "mtoonMaterialIndices": mtoon_material_indices,
            "textureCount": textures,
            "imageCount": images,
            "scope": "GLB JSON declarations only; texture payloads, Bevy asset resolution, material conversion, and rendered appearance are not verified"
        },
        "inspectionScope": "GLB header and JSON only; binary and embedded image chunks were not read or decoded",
        "licenseAssessment": "Metadata is self-reported and does not prove ownership or permission to use the model"
    }))
}

fn read_glb_header_u32(header: &[u8; 20], offset: usize) -> Result<u32, String> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| "GLBヘッダーの整数範囲が不正です".to_owned())?;
    let bytes = header
        .get(offset..end)
        .ok_or_else(|| "GLBヘッダーの整数範囲が不正です".to_owned())?;
    let bytes: [u8; 4] = bytes
        .try_into()
        .map_err(|_| "GLBヘッダーの整数幅が不正です".to_owned())?;
    Ok(u32::from_le_bytes(bytes))
}

fn format_vrm_metadata_value(field: &str, value: Option<&serde_json::Value>) -> String {
    let default = match field {
        "avatarPermission" => Some("onlyAuthor"),
        "allowExcessivelyViolentUsage"
        | "allowExcessivelySexualUsage"
        | "allowPoliticalOrReligiousUsage"
        | "allowAntisocialOrHateUsage"
        | "allowRedistribution" => Some("false"),
        "commercialUsage" => Some("personalNonProfit"),
        "creditNotation" => Some("required"),
        "modification" => Some("prohibited"),
        _ => None,
    };
    let (text, uses_default) = match value {
        Some(serde_json::Value::String(text)) if !text.is_empty() => (text.as_str(), false),
        Some(serde_json::Value::Bool(value)) => (if *value { "true" } else { "false" }, false),
        Some(_) => ("", false),
        None => default.map_or(("", false), |value| (value, true)),
    };
    let formatted = match field {
        "avatarPermission" => match text {
            "onlyAuthor" => "作者本人のみ",
            "onlySeparatelyLicensedPerson" => "別途許諾された人のみ",
            "everyone" => "すべての人",
            _ => text,
        },
        "commercialUsage" => match text {
            "personalNonProfit" => "個人・非営利のみ",
            "personalProfit" => "個人・営利を含む",
            "corporation" => "法人利用可",
            _ => text,
        },
        "creditNotation" => match text {
            "required" => "クレジット表示が必要",
            "unnecessary" => "クレジット表示は不要",
            _ => text,
        },
        "modification" => match text {
            "prohibited" => "改変不可",
            "allowModification" => "改変可（改変物の再配布許可は別項目）",
            "allowModificationRedistribution" => "改変・改変物の再配布が許可",
            _ => text,
        },
        "allowRedistribution"
        | "allowExcessivelyViolentUsage"
        | "allowExcessivelySexualUsage"
        | "allowPoliticalOrReligiousUsage"
        | "allowAntisocialOrHateUsage" => match text {
            "true" => "許可",
            "false" => "許可なし",
            _ => text,
        },
        _ => text,
    };
    if uses_default {
        format!("{formatted}（VRM 1.0の未記載時既定値）")
    } else if formatted.is_empty() {
        "記載なし".to_owned()
    } else {
        formatted.to_owned()
    }
}

pub(crate) fn format_vrm_metadata_field(metadata: &serde_json::Value, field: &str) -> String {
    let value = metadata.get(field);
    match value {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect::<Vec<_>>()
            .join(", "),
        _ => format_vrm_metadata_value(field, value),
    }
}
