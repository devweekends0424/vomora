use std::io::Read;
use std::path::Path;

/// Reads only the GLB header and JSON chunk. Embedded image and binary chunks
/// remain unread, so license metadata can be reviewed before loading/rendering.
fn read_vrm_json(path: &Path) -> Result<serde_json::Value, String> {
    if !path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("vrm"))
    {
        return Err("ファイル拡張子が.vrmではありません".to_owned());
    }

    let file = std::fs::File::open(path).map_err(|error| format!("ファイルを開けません: {error}"))?;
    read_vrm_json_reader(file)
}

fn read_vrm_json_reader(mut file: impl Read) -> Result<serde_json::Value, String> {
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
    serde_json::from_slice(&json_bytes)
        .map_err(|error| format!("GLBのJSONが不正です: {error}"))
}

pub(crate) const LEGACY_VRM_HINT_JA: &str = "VRM 0.xは開けません。このアプリはVRM 1.0形式を使用します。作者の改変・利用条件を確認し、許可された場合だけ別ファイルに変換してください。元のモデルは変更しません。";
pub(crate) const LEGACY_VRM_HINT_EN: &str = "VRM 0.x cannot be opened. This app uses VRM 1.0. Check the author's license and usage terms, and convert to a separate file only if permitted. The original model is not changed.";

fn has_legacy_extension(document: &serde_json::Value) -> bool {
    document.pointer("/extensions/VRMC_vrm").is_none()
        && document.pointer("/extensions/VRM").is_some_and(serde_json::Value::is_object)
}

/// On a failed model load, distinguish a legacy model from a broken or plain GLB.
pub(crate) fn is_legacy_vrm(path: &Path) -> bool {
    read_vrm_json(path).is_ok_and(|document| has_legacy_extension(&document))
}

pub(crate) fn inspect_vrm_metadata(path: &Path) -> Result<serde_json::Value, String> {
    metadata_from_document(&read_vrm_json(path)?)
}

const MOUTH_PRESETS: [(&str, &str); 5] = [("a", "aa"), ("i", "ih"), ("u", "ou"), ("e", "ee"), ("o", "oh")];
const HEAD_BONES: [&str; 2] = ["head", "neck"];
const TORSO_BONES: [&str; 4] = ["hips", "spine", "chest", "upperChest"];
const ARM_BONES: [&str; 6] = ["leftUpperArm", "leftLowerArm", "leftHand", "rightUpperArm", "rightLowerArm", "rightHand"];
const LEG_BONES: [&str; 6] = ["leftUpperLeg", "leftLowerLeg", "leftFoot", "rightUpperLeg", "rightLowerLeg", "rightFoot"];
const FINGER_SEGMENTS: [&str; 15] = [
    "ThumbMetacarpal", "ThumbProximal", "ThumbDistal",
    "IndexProximal", "IndexIntermediate", "IndexDistal",
    "MiddleProximal", "MiddleIntermediate", "MiddleDistal",
    "RingProximal", "RingIntermediate", "RingDistal",
    "LittleProximal", "LittleIntermediate", "LittleDistal",
];

fn image_rgba_estimate(images: &[serde_json::Value]) -> serde_json::Value {
    let (mut bytes, mut known, mut unknown) = (0_u64, 0_u64, 0_u64);
    for image in images {
        // glTF does not require dimensions. An exporter may put them in
        // image.extras; never open a URI or decode an image to fill this estimate.
        let measured = image.pointer("/extras/width").and_then(serde_json::Value::as_u64)
            .zip(image.pointer("/extras/height").and_then(serde_json::Value::as_u64))
            .filter(|&(w, h)| (1..=65536).contains(&w) && (1..=65536).contains(&h))
            .and_then(|(w, h)| w.checked_mul(h)?.checked_mul(4))
            .and_then(|size| bytes.checked_add(size));
        if let Some(sum) = measured { bytes = sum; known += 1; }
        else { unknown += 1; }
    }
    serde_json::json!({"rgba8Bytes":bytes,"knownImages":known,"unknownImages":unknown})
}

fn material_alpha_modes(materials: &[serde_json::Value]) -> serde_json::Value {
    let mut counts = [0_u64; 5];
    for material in materials {
        match (material.is_object(), material.get("alphaMode")) {
            (true, None) => { counts[0] += 1; counts[3] += 1; }
            (_, Some(mode)) => match mode.as_str() {
                Some("OPAQUE") => counts[0] += 1,
                Some("MASK") => counts[1] += 1,
                Some("BLEND") => counts[2] += 1,
                _ => counts[4] += 1,
            },
            _ => counts[4] += 1,
        }
    }
    serde_json::json!({"opaque":counts[0],"mask":counts[1],"blend":counts[2],"opaqueDefault":counts[3],"unknown":counts[4]})
}

fn first_person_types(annotations: &[serde_json::Value]) -> serde_json::Value {
    let mut counts = [0_u64; 6];
    for annotation in annotations {
        let kind = annotation.get("type").or_else(|| annotation.get("firstPersonFlag"));
        match (annotation.is_object(), kind.and_then(serde_json::Value::as_str), kind.is_none()) {
            (true, Some("auto"), _) => counts[0] += 1,
            (true, Some("both"), _) => counts[1] += 1,
            (true, Some("firstPersonOnly"), _) => counts[2] += 1,
            (true, Some("thirdPersonOnly"), _) => counts[3] += 1,
            (true, None, true) => { counts[0] += 1; counts[4] += 1; }
            _ => counts[5] += 1,
        }
    }
    serde_json::json!({"auto":counts[0],"both":counts[1],"firstPersonOnly":counts[2],
        "thirdPersonOnly":counts[3],"autoDefault":counts[4],"unknown":counts[5]})
}

fn inspected_expressions(presets: Option<&serde_json::Map<String, serde_json::Value>>) -> serde_json::Value {
    let declared = |name: &str| presets.and_then(|map| map.get(name)).is_some_and(serde_json::Value::is_object);
    let missing = MOUTH_PRESETS.iter().filter(|(_, key)| !declared(key))
        .map(|(vowel, key)| serde_json::json!({"vowel":vowel,"preset":key})).collect::<Vec<_>>();
    let (combined, left, right) = (declared("blink"), declared("blinkLeft"), declared("blinkRight"));
    serde_json::json!({"missingMouth":missing,"blink":{"combined":combined,"left":left,"right":right}})
}

fn bone_declaration_coverage(bones: Option<&serde_json::Map<String, serde_json::Value>>, nodes: usize) -> serde_json::Value {
    let present = |key: &str| bones.and_then(|bones| bones.get(key))
        .and_then(|b| b.get("node")).and_then(serde_json::Value::as_u64)
        .is_some_and(|index| index < nodes as u64);
    let group = |keys: &[&str]| {
        let declared = keys.iter().copied().filter(|key| present(key)).collect::<Vec<_>>();
        serde_json::json!({"declared":declared,"total":keys.len()})
    };
    let fingers = |side| {
        let declared = FINGER_SEGMENTS.iter().filter(|part| present(&format!("{side}{part}"))).count();
        serde_json::json!({"declared":declared,"total":FINGER_SEGMENTS.len()})
    };
    serde_json::json!({"head":group(&HEAD_BONES),"torso":group(&TORSO_BONES),
        "armsHands":group(&ARM_BONES),"legs":group(&LEG_BONES),
        "leftFingers":fingers("left"),"rightFingers":fingers("right"),
        "runtimeTrackingVerified":false})
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TermRule {
    Boolean,
    Choice(&'static [&'static str]),
    Reference,
}

const USAGE_RULES: [(&str, TermRule); 12] = [
    ("avatarPermission", TermRule::Choice(&["onlyAuthor", "onlySeparatelyLicensedPerson", "everyone"])),
    ("commercialUsage", TermRule::Choice(&["personalNonProfit", "personalProfit", "corporation"])),
    ("creditNotation", TermRule::Choice(&["required", "unnecessary"])),
    ("modification", TermRule::Choice(&["prohibited", "allowModification", "allowModificationRedistribution"])),
    ("allowRedistribution", TermRule::Boolean),
    ("allowExcessivelyViolentUsage", TermRule::Boolean),
    ("allowExcessivelySexualUsage", TermRule::Boolean),
    ("allowPoliticalOrReligiousUsage", TermRule::Boolean),
    ("allowAntisocialOrHateUsage", TermRule::Boolean),
    ("licenseUrl", TermRule::Reference),
    ("otherLicenseUrl", TermRule::Reference),
    ("thirdPartyLicenses", TermRule::Reference),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeclaredTerm<'a> { Explicit(&'a str), Default(&'static str), Omitted, Invalid }

fn usage_term<'a>(metadata: &'a serde_json::Value, key: &str, rule: TermRule) -> DeclaredTerm<'a> {
    let value = metadata.get(key);
    match (rule, value) {
        (TermRule::Boolean, None) => DeclaredTerm::Default("false"),
        (TermRule::Choice(choices), None) => DeclaredTerm::Default(choices[0]),
        (TermRule::Reference, None) => DeclaredTerm::Omitted,
        (TermRule::Boolean, Some(serde_json::Value::Bool(v))) => DeclaredTerm::Explicit(if *v { "true" } else { "false" }),
        (TermRule::Choice(choices), Some(serde_json::Value::String(v))) if choices.contains(&v.as_str()) =>
            DeclaredTerm::Explicit(v.as_str()),
        (TermRule::Reference, Some(serde_json::Value::String(v))) if !v.trim().is_empty() =>
            DeclaredTerm::Explicit(v.trim()),
        _ => DeclaredTerm::Invalid,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UsageChange { Effective, Provenance, NeedsReview, Invalid }

pub(crate) fn changed_usage_terms(before: &serde_json::Value, after: &serde_json::Value) -> Vec<(&'static str, UsageChange)> {
    USAGE_RULES.into_iter().filter_map(|(key, rule)| {
        let old = usage_term(before, key, rule);
        let new = usage_term(after, key, rule);
        use DeclaredTerm::*;
        let changed = match (old, new) {
            (Invalid, _) | (_, Invalid) => UsageChange::Invalid,
            (a, b) if a == b => return None,
            _ if rule == TermRule::Reference => UsageChange::NeedsReview,
            (Explicit(a), Default(b)) | (Default(a), Explicit(b)) if a == b => UsageChange::Provenance,
            _ => UsageChange::Effective,
        };
        Some((key, changed))
    }).collect()
}

fn usage_label(key: &str, language: super::UiLanguage) -> &str {
    let tr = |ja, en| language.text(ja, en);
    match key {
        "avatarPermission" => tr("アバター利用対象", "Avatar use"),
        "commercialUsage" => tr("商用利用", "Commercial use"),
        "creditNotation" => tr("クレジット表記", "Attribution"),
        "modification" => tr("改変", "Modification"),
        "allowRedistribution" => tr("再配布", "Redistribution"),
        "licenseUrl" => tr("ライセンス参照先", "License reference"),
        "otherLicenseUrl" => tr("追加ライセンス参照先", "Additional license reference"),
        "thirdPartyLicenses" => tr("第三者ライセンス", "Third-party license notices"),
        "allowExcessivelyViolentUsage" => tr("暴力表現", "Violent content"),
        "allowExcessivelySexualUsage" => tr("性的表現", "Sexual content"),
        "allowPoliticalOrReligiousUsage" => tr("政治・宗教目的", "Political or religious use"),
        "allowAntisocialOrHateUsage" => tr("反社会的・ヘイト用途", "Antisocial or hate use"),
        _ => key,
    }
}

pub(crate) fn show_usage_changes(ui: &mut super::egui::Ui, before: &serde_json::Value, after: &serde_json::Value,
    language: super::UiLanguage) {
    let changes = changed_usage_terms(before, after);
    if changes.is_empty() { return; }
    let tr = |ja, en| language.text(ja, en);
    ui.strong(tr("差し替え前に利用条件の差を確認", "Review usage changes before replacing"));
    for (key, change) in changes {
        let note = match change {
            UsageChange::Effective => tr("宣言値が変更", "declared value changed"),
            UsageChange::Provenance => tr("値は同じ、明記と既定の違い", "same value, explicit/default changed"),
            UsageChange::NeedsReview => tr("参照先または注記が変更", "reference or notice changed"),
            UsageChange::Invalid => tr("不明な値または形式", "invalid or unknown value"),
        };
        if change == UsageChange::Effective {
            let format = |meta: &serde_json::Value| {
                let formatted = format_vrm_metadata_field(meta, key);
                formatted
            };
            ui.small(format!("{}: {} → {}", usage_label(key, language), format(before), format(after)));
        } else {
            ui.small(format!("{}: {note}", usage_label(key, language)));
        }
    }
    ui.weak(tr("モデルの宣言差のみです。利用許諾は別途確認してください。",
        "Only embedded declarations are compared. Confirm permission separately."));
}

pub(crate) fn declared_model_title(metadata: &serde_json::Value) -> Option<&str> {
    metadata.get("name").and_then(serde_json::Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

pub(crate) fn inspect_model_title(path: &Path) -> Option<String> {
    let document = read_vrm_json(path).ok()?;
    let meta = document.pointer("/extensions/VRMC_vrm/meta")?;
    declared_model_title(meta).map(str::to_owned)
}

fn morph_bind_is_resolvable(bind: &serde_json::Value, nodes: &[serde_json::Value], meshes: &[serde_json::Value]) -> bool {
    let index = |v: &serde_json::Value, key| v.get(key).and_then(serde_json::Value::as_u64)
        .and_then(|i| usize::try_from(i).ok());
    let Some(mesh) = index(bind, "node").and_then(|node| nodes.get(node))
        .and_then(|node| index(node, "mesh")).and_then(|id| meshes.get(id))
        .and_then(|mesh| mesh.get("primitives")).and_then(serde_json::Value::as_array) else { return false; };
    let Some(target) = index(bind, "index") else { return false; };
    if !bind.get("weight").and_then(serde_json::Value::as_f64).is_some_and(|w| w > 0.0 && w <= 1.0) { return false; }
    mesh.iter().any(|primitive| primitive.get("targets").and_then(serde_json::Value::as_array)
        .and_then(|targets| targets.get(target)).is_some_and(|v| v.as_object().is_some_and(|v| !v.is_empty())))
}

fn expression_binding_inventory(
    presets: Option<&serde_json::Map<String, serde_json::Value>>,
    custom: Option<&serde_json::Map<String, serde_json::Value>>,
    nodes: &[serde_json::Value], meshes: &[serde_json::Value],
) -> serde_json::Value {
    let mut rows = Vec::new();
    let mut usable = 0;
    for (kind, map) in [("preset", presets), ("custom", custom)] {
        for (key, expr) in map.into_iter().flatten() {
            let binds = expr.get("morphTargetBinds").and_then(serde_json::Value::as_array);
            let nonempty = |k| expr.get(k).and_then(serde_json::Value::as_array).is_some_and(|b| !b.is_empty());
            let classification = if binds.into_iter().flatten().any(|b| morph_bind_is_resolvable(b, nodes, meshes)) {
                usable += 1;
                "morphReference"
            } else if nonempty("morphTargetBinds") { "unresolvedMorph" }
            else if nonempty("materialColorBinds") || nonempty("textureTransformBinds") { "materialOnly" }
            else { "noBindings" };
            rows.push(serde_json::json!({"kind":kind,"key":key,"status":classification}));
        }
    }
    let total = rows.len();
    rows.truncate(64);
    serde_json::json!({"morphReferences":usable,"total": total,"rows":rows,"truncated":total>64})
}

fn metadata_from_document(document: &serde_json::Value) -> Result<serde_json::Value, String> {
    if has_legacy_extension(document) {
        return Err(LEGACY_VRM_HINT_JA.to_owned());
    }
    let metadata = document
        .pointer("/extensions/VRMC_vrm/meta")
        .filter(|value| value.is_object())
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
        "otherLicenseUrl",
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
                .is_some_and(serde_json::Value::is_object)
                .then_some(index)
        })
        .collect::<Vec<_>>();
    let textures = document
        .get("textures")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    let images = document.get("images").and_then(serde_json::Value::as_array)
        .map(Vec::as_slice).unwrap_or_default();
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
    let (spring_joint_count, spring_joint_max) = spring_chains.into_iter().flatten()
        .filter_map(|spring| spring.get("joints")).filter_map(serde_json::Value::as_array)
        .map(Vec::len).fold((0, 0), |(sum, max), n| (sum + n, n.max(max)));
    let first_person_annotations = document.pointer("/extensions/VRMC_vrm/firstPerson/meshAnnotations")
        .and_then(serde_json::Value::as_array).map(Vec::as_slice).unwrap_or_default();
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
            "firstPersonAnnotationCount": first_person_annotations.len(),
            "firstPersonTypes": first_person_types(first_person_annotations),
            "presetCoverage": inspected_expressions(preset_expressions),
            "boneDeclarationCoverage": bone_declaration_coverage(human_bones, nodes.len()),
            "springBoneDeclared": spring_bone.is_some(),
            "springChainCount": spring_chains.map_or(0, Vec::len),
            "springJointCount": spring_joint_count,
            "springMaxChainJoints": spring_joint_max,
            "expressionBindings": expression_binding_inventory(preset_expressions, custom_expressions, nodes, meshes),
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
            "alphaModes": material_alpha_modes(&materials),
            "mtoonMaterialCount": mtoon_material_indices.len(),
            "mtoonMaterialIndices": mtoon_material_indices,
            "textureCount": textures,
            "imageCount": images.len(),
            "imageRgbaEstimate": image_rgba_estimate(images),
            "scope": "GLB JSON declarations only; texture payloads, Bevy asset resolution, material conversion, and rendered appearance are not verified"
        },
        "inspectionScope": "GLB header and JSON only; binary and embedded image chunks were not read or decoded",
        "licenseAssessment": "Metadata is self-reported and does not prove ownership or permission to use the model"
    }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VrmGeneration { Legacy, Modern, Unknown }

pub(crate) struct ImportReview {
    pub(crate) generation: VrmGeneration,
    pub(crate) info: Option<serde_json::Value>,
}

impl ImportReview {
    pub(crate) fn can_load(&self) -> bool { self.generation == VrmGeneration::Modern && self.info.is_some() }

    pub(crate) fn label(&self, language: super::UiLanguage) -> &'static str {
        match self.generation {
            VrmGeneration::Legacy => language.text("VRM 0.x（未対応）", "VRM 0.x (not supported)"),
            VrmGeneration::Modern => language.text("VRM 1.0（メタデータのみ確認）", "VRM 1.0 (metadata checked only)"),
            VrmGeneration::Unknown => language.text("VRM世代を確認できません", "VRM generation could not be determined"),
        }
    }
}

fn review_document(document: &serde_json::Value) -> ImportReview {
    let generation = if has_legacy_extension(document) {
        VrmGeneration::Legacy
    } else if document.pointer("/extensions/VRMC_vrm").is_some_and(serde_json::Value::is_object)
        && document.pointer("/extensions/VRMC_vrm/specVersion").is_none_or(|v| v.as_str() == Some("1.0"))
    {
        VrmGeneration::Modern
    } else {
        VrmGeneration::Unknown
    };
    let info = (generation == VrmGeneration::Modern).then(|| metadata_from_document(document).ok()).flatten();
    ImportReview { generation, info }
}

pub(crate) fn review_import(path: &Path) -> Result<ImportReview, String> {
    read_vrm_json(path).map(|document| review_document(&document))
}

pub(crate) fn model_name(metadata: &serde_json::Value, language: super::UiLanguage) -> &str {
    metadata.get("name").and_then(serde_json::Value::as_str).map(str::trim).filter(|s| !s.is_empty())
        .unwrap_or(language.text("未記載", "Not specified"))
}

fn public_credit_value(text: &str) -> Option<&str> {
    let text = text.trim();
    if text.is_empty() || text.len() > 512 || text.chars().any(char::is_control)
        || text.contains(['@', '/', char::from(92)])
        || text.to_ascii_lowercase().starts_with("mailto:")
    { None } else { Some(text) }
}

pub(crate) fn credit_payload(metadata: &serde_json::Value) -> Option<String> {
    let title = metadata.get("name").and_then(serde_json::Value::as_str).and_then(public_credit_value);
    let authors = metadata.get("authors").and_then(serde_json::Value::as_array).into_iter().flatten()
        .filter_map(serde_json::Value::as_str).filter_map(public_credit_value).take(32)
        .collect::<Vec<_>>();
    match (title, authors.as_slice()) {
        (Some(title), []) => Some(title.to_owned()),
        (Some(title), authors) => Some(format!("{title} — {}", authors.join(", "))),
        (None, []) => None,
        (None, authors) => Some(authors.join(", ")),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UsageDisclosure { Missing, Declared, Restricted }

impl UsageDisclosure {
    pub(crate) fn label(self, language: super::UiLanguage) -> &'static str {
        match self {
            Self::Missing => language.text("利用条件：未記載（許諾未確認）", "Usage terms: not stated (permission unverified)"),
            Self::Declared => language.text("利用条件：記載あり（許諾未確認）", "Usage terms: stated (permission unverified)"),
            Self::Restricted => language.text("利用条件：制限の記載あり（条件を確認）", "Usage terms: stated restrictions (review the terms)"),
        }
    }
}

pub(crate) fn usage_disclosure(metadata: &serde_json::Value) -> UsageDisclosure {
    let str_field = |key| metadata.get(key).and_then(serde_json::Value::as_str).map(str::trim);
    let str_is = |key, values: &[&str]| str_field(key).is_some_and(|v| values.contains(&v));
    let limit = str_is("avatarPermission", &["onlyAuthor", "onlySeparatelyLicensedPerson"])
        || str_is("modification", &["prohibited", "allowModification"])
        || str_is("commercialUsage", &["personalNonProfit", "personalProfit"])
        || str_is("creditNotation", &["required"])
        || metadata.get("allowRedistribution").and_then(serde_json::Value::as_bool) == Some(false);
    if limit { return UsageDisclosure::Restricted; }
    let declared = ["licenseUrl", "thirdPartyLicenses"].into_iter().any(|k| str_field(k).is_some_and(|v| !v.is_empty()))
        || str_is("avatarPermission", &["everyone"]) || str_is("commercialUsage", &["corporation"])
        || str_is("modification", &["allowModificationRedistribution"])
        || str_is("creditNotation", &["unnecessary"])
        || metadata.get("allowRedistribution").and_then(serde_json::Value::as_bool) == Some(true);
    if declared { UsageDisclosure::Declared } else { UsageDisclosure::Missing }
}

pub(crate) fn mtoon_summary(info: &serde_json::Value) -> Option<String> {
    let inventory = info.get("materialInventory")?;
    let total = inventory.get("materialCount")?.as_u64()?;
    let mtoon = inventory.get("mtoonMaterialCount")?.as_u64()?;
    Some(format!("MToon: {mtoon}/{total}"))
}

fn blink_status(row: &serde_json::Value, language: super::UiLanguage) -> (&'static str, bool) {
    let read = |k| row.get(k).and_then(serde_json::Value::as_bool).unwrap_or(false);
    let tr = |ja, en| language.text(ja, en);
    match (read("combined"), read("left"), read("right")) {
        (_, true, false) => (tr("個別まばたき：左のみ（右未宣言）", "Separate blink: left only (right not declared)"), true),
        (_, false, true) => (tr("個別まばたき：右のみ（左未宣言）", "Separate blink: right only (left not declared)"), true),
        (_, true, true) => (tr("個別まばたき：左右あり", "Separate blink: both sides declared"), false),
        (true, false, false) => (tr("まばたき：両目共通のみ", "Blink: combined only"), false),
        _ => (tr("まばたき：未宣言", "Blink: not declared"), true),
    }
}

pub(crate) fn show_declaration_summary(ui: &mut super::egui::Ui, info: &serde_json::Value, language: super::UiLanguage) {
    let tr = |ja, en| language.text(ja, en);
    let count = |group: &serde_json::Value, key: &str| group.get(key).and_then(serde_json::Value::as_u64).unwrap_or(0);
    if let Some(images) = info.pointer("/materialInventory/imageRgbaEstimate") {
        let mib = count(images, "rgba8Bytes") as f64 / 1_048_576.0;
        ui.small(format!("{}: {mib:.2} MiB · {} {} · {} {}",
            tr("画像の概算（非圧縮RGBA8）", "Image estimate (uncompressed RGBA8)"),
            tr("寸法記載あり", "dimensions stated"), count(images, "knownImages"),
            tr("寸法不明", "dimensions unknown"), count(images, "unknownImages")));
        ui.weak(tr("寸法の記載がある画像のみ。実測VRAMではありません。",
            "Only images with stated dimensions. This is not measured VRAM."));
    }
    if let Some(alpha) = info.pointer("/materialInventory/alphaModes") {
        ui.small(format!("{}: OPAQUE {} ({} {}) · MASK {} · BLEND {} · {} {}",
            tr("素材の透過宣言", "Material alpha declarations"), count(alpha, "opaque"), tr("既定", "default"),
            count(alpha, "opaqueDefault"), count(alpha, "mask"), count(alpha, "blend"), tr("不明", "unknown"), count(alpha, "unknown")));
    }
    if let Some(presets) = info.pointer("/avatarStructure/presetCoverage") {
        let missing = presets.get("missingMouth").and_then(serde_json::Value::as_array).into_iter().flatten()
            .filter_map(|row| Some(format!("{} ({})", row.get("vowel")?.as_str()?, row.get("preset")?.as_str()?)))
            .collect::<Vec<_>>();
        ui.small(if missing.is_empty() { tr("口形状：5種のプリセット宣言あり", "Mouth: five presets declared").to_owned() }
            else { format!("{}: {}", tr("未宣言の口形状", "Missing mouth declarations"), missing.join(", ")) });
        if let Some(blink) = presets.get("blink") {
            let (label, warn) = blink_status(blink, language);
            if warn { ui.colored_label(super::egui::Color32::YELLOW, label); }
            else { ui.small(label); }
            if blink.get("combined").and_then(serde_json::Value::as_bool) == Some(true)
                && (blink.get("left").and_then(serde_json::Value::as_bool) == Some(true)
                    || blink.get("right").and_then(serde_json::Value::as_bool) == Some(true)) {
                ui.small(tr("両目共通のblink宣言もあり", "Combined blink is also declared"));
            }
        }
    }
    if let Some(types) = info.pointer("/avatarStructure/firstPersonTypes") {
        ui.small(format!("{}: auto {} ({} {}) · both {} · firstPersonOnly {} · thirdPersonOnly {} · {} {}",
            tr("一人称メッシュ注釈", "First-person mesh annotations"), count(types, "auto"), tr("既定", "default"),
            count(types, "autoDefault"), count(types, "both"), count(types, "firstPersonOnly"), count(types, "thirdPersonOnly"),
            tr("不明", "unknown"), count(types, "unknown")));
    }
    if let Some(structure) = info.get("avatarStructure") {
        ui.small(format!("{}: {} {} · {} {} · {} {}",
            tr("揺れの構造目安", "Spring complexity hint"), tr("チェーン", "chains"),
            count(structure,"springChainCount"), tr("関節合計", "total joints"), count(structure,"springJointCount"),
            tr("最長チェーン", "longest chain"), count(structure,"springMaxChainJoints")));
    }
    if let Some(bindings) = info.pointer("/avatarStructure/expressionBindings") {
        ui.small(format!("{}: {}/{}", tr("有効なモーフ参照（宣言）", "Resolvable morph references (declared)"),
            count(bindings, "morphReferences"), count(bindings, "total")));
        for row in bindings.get("rows").and_then(serde_json::Value::as_array).into_iter().flatten() {
            let Some(key) = row.get("key").and_then(serde_json::Value::as_str) else { continue; };
            let status = match row.get("status").and_then(serde_json::Value::as_str) {
                Some("morphReference") => tr("モーフ参照あり", "Morph reference present"),
                Some("unresolvedMorph") => tr("モーフ参照先を確認できない", "Unresolved morph references"),
                Some("materialOnly") => tr("素材参照のみ（動作未確認）", "Material bindings only (runtime not verified)"),
                _ => tr("バインドなし", "No bindings"),
            };
            ui.small(format!("{key}: {status}"));
        }
    }
    if let Some(bones) = info.pointer("/avatarStructure/boneDeclarationCoverage") {
        let names = [("head", tr("頭・首", "Head/neck")), ("torso", tr("胴体", "Torso")),
            ("armsHands", tr("腕・手", "Arms/hands")), ("legs", tr("脚", "Legs")),
            ("leftFingers", tr("左指", "Left fingers")), ("rightFingers", tr("右指", "Right fingers"))];
        let rows = names.into_iter().filter_map(|(key, label)| {
            let group = bones.get(key)?;
            let declared = group.get("declared")?;
            let n = declared.as_array().map_or_else(|| declared.as_u64().unwrap_or(0), |a| a.len() as u64);
            Some(format!("{label} {n}/{}", count(group, "total")))
        }).collect::<Vec<_>>();
        ui.small(rows.join(" · "));
        ui.weak(tr("モデル内の宣言のみ。描画、口パク、全身追従の動作は未確認。",
            "Model declarations only. Rendering, lip sync and full-body tracking are not verified."));
    }
}

pub(crate) fn show_author_rows(ui: &mut super::egui::Ui, metadata: &serde_json::Value,
    language: super::UiLanguage) -> Vec<super::egui::Rect> {
    let label = language.text("作者", "Authors");
    ui.small(label);
    let mut rows = Vec::new();
    for author in metadata.get("authors").and_then(serde_json::Value::as_array).into_iter().flatten()
        .filter_map(serde_json::Value::as_str).map(str::trim).filter(|a| !a.is_empty()).take(32) {
        let clean: String = author.chars().filter(|c| !c.is_control()).take(200).collect();
        rows.push(ui.add(super::egui::Label::new(clean).wrap()).rect);
    }
    if rows.is_empty() { ui.small(language.text("未記載", "Not specified")); }
    rows
}

pub(crate) fn show_import_review(ui: &mut super::egui::Ui, review: &Result<ImportReview, String>, language: super::UiLanguage) {
    match review {
        Ok(review) => {
            ui.label(review.label(language));
            if review.generation == VrmGeneration::Legacy {
                ui.small(language.text(LEGACY_VRM_HINT_JA, LEGACY_VRM_HINT_EN));
            } else if let Some(info) = &review.info && let Some(metadata) = info.get("metadata") {
                ui.label(model_name(metadata, language));
                show_author_rows(ui, metadata, language);
                ui.small(usage_disclosure(metadata).label(language));
                if let Some(summary) = mtoon_summary(info) { ui.small(summary); }
                ui.collapsing(language.text("素材・表情・骨格の宣言", "Material, expression and bone declarations"),
                    |ui| show_declaration_summary(ui, info, language));
                if let Some(credit) = credit_payload(metadata)
                    && ui.small_button(language.text("クレジットをコピー", "Copy credits")).clicked() {
                    ui.ctx().copy_text(credit);
                }
            } else {
                ui.small(language.text("有効なVRM 1.0メタデータなし", "No valid VRM 1.0 metadata"));
            }
        }
        Err(_) => {
            ui.small(language.text("ヘッダーまたはメタデータを読めません", "Cannot read header or metadata"));
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_hint_is_specific_and_loading_does_not_edit_models() {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("vomora-vrm-metadata-{seed}.vrm"));
        for (json, expected_old) in [
            (r#"{"extensions":{"VRM":{"specVersion":"0.0"}}}"#, true),
            (r#"{"extensions":{"VRMC_vrm":{"meta":{}}}}"#, false),
            (r#"{"extensions":{"VRMC_vrm":{"meta":{}},"VRM":{}}}"#, false),
            (r#"{"extensions":{"VRM":false}}"#, false),
            (r#"{"asset":{"version":"2.0"}}"#, false),
        ] {
            let mut payload = json.as_bytes().to_vec();
            while !payload.len().is_multiple_of(4) {
                payload.push(b' ');
            }
            let mut glb = b"glTF".to_vec();
            glb.extend(2_u32.to_le_bytes());
            glb.extend((20 + payload.len() as u32).to_le_bytes());
            glb.extend((payload.len() as u32).to_le_bytes());
            glb.extend(b"JSON");
            glb.extend(payload);
            std::fs::write(&path, &glb).unwrap();
            assert_eq!(is_legacy_vrm(&path), expected_old);
            let note = inspect_vrm_metadata(&path).err();
            assert_eq!(note.as_deref() == Some(LEGACY_VRM_HINT_JA), expected_old);
            assert_eq!(std::fs::read(&path).unwrap(), glb);
        }
        std::fs::write(&path, b"not a GLB").unwrap();
        assert!(!is_legacy_vrm(&path));
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod import_receipt_tests {
    use super::*;
    use serde_json::json;
    use crate::UiLanguage;

    fn mock_glb(document: serde_json::Value) -> Vec<u8> {
        let mut payload = serde_json::to_vec(&document).unwrap();
        while !payload.len().is_multiple_of(4) { payload.push(b' '); }
        let mut glb = b"glTF".to_vec();
        glb.extend(2u32.to_le_bytes());
        glb.extend((20 + payload.len() as u32).to_le_bytes());
        glb.extend((payload.len() as u32).to_le_bytes());
        glb.extend(b"JSON");
        glb.extend(payload);
        glb
    }

    #[test]
    fn v0385_generations_are_labeled_before_any_load_or_confirmation() {
        for (document, generation, can_load, label) in [
            (json!({"extensions":{"VRM":{"specVersion":"0.0"}}}), VrmGeneration::Legacy, false, "VRM 0.x"),
            (json!({"extensions":{"VRMC_vrm":{"specVersion":"1.0","meta":{"name":"Example"}}}}),
                VrmGeneration::Modern, true, "VRM 1.0"),
            (json!({"extensions":{"VRMC_vrm":{"specVersion":"3.0","meta":{}}}}),
                VrmGeneration::Unknown, false, "VRM generation"),
            (json!({"extensions":{"VRMC_vrm":{"specVersion":"1.0","meta":null}}}),
                VrmGeneration::Modern, false, "VRM 1.0"),
        ] {
            let glb = mock_glb(document);
            let review = review_document(&read_vrm_json_reader(glb.as_slice()).unwrap());
            assert_eq!(review.generation, generation);
            assert_eq!(review.can_load(), can_load);
            assert!(review.label(UiLanguage::English).starts_with(label));
        }
    }

    #[test]
    fn v0386_missing_null_and_blank_model_names_are_explicit() {
        for doc in [json!({}), json!({"name":null}), json!({"name":" \t\n "})] {
            assert_eq!(model_name(&doc, UiLanguage::Japanese), "未記載");
            assert_eq!(model_name(&doc, UiLanguage::English), "Not specified");
        }
        assert_eq!(model_name(&json!({"name":" ユキ "}), UiLanguage::Japanese), "ユキ");
    }

    #[test]
    fn v0387_credit_author_order_without_local_paths_or_contact_fields() {
        let meta = json!({
            "name":"ユキ","authors":["先の作者","次の作者",format!("{}@{}", "asset-probe", "privacy-fixture.invalid"),std::env::temp_dir().join("vrm-credit-fixture").display().to_string()],
            "path":std::env::temp_dir().join("vrm-credit-fixture").display().to_string(),"contactInformation":format!("{}@{}", "asset-probe", "privacy-fixture.invalid"),
            "references":["https://example.invalid/private"]
        });
        assert_eq!(credit_payload(&meta).as_deref(), Some("ユキ — 先の作者, 次の作者"));
        assert_eq!(credit_payload(&json!({"name":"https://example.invalid","authors":[]})), None);
    }

    #[test]
    fn v0388_three_usage_labels_never_derive_permission_from_missing_defaults() {
        for (metadata, state, words) in [
            (json!({"name":"No terms", "licenseUrl":" "}), UsageDisclosure::Missing, "not stated"),
            (json!({"licenseUrl":"https://example.invalid/terms"}), UsageDisclosure::Declared, "permission unverified"),
            (json!({"avatarPermission":"onlySeparatelyLicensedPerson","licenseUrl":"https://example.invalid/terms"}),
                UsageDisclosure::Restricted, "stated restrictions"),
        ] {
            let actual = usage_disclosure(&metadata);
            assert_eq!(actual, state);
            assert!(actual.label(UiLanguage::English).contains(words));
        }
    }

    #[test]
    fn v0389_mtoon_inventory_reports_two_declared_out_of_three_materials() {
        let doc = json!({"extensions":{"VRMC_vrm":{"meta":{}}}, "materials":[
            {"extensions":{"VRMC_materials_mtoon":{"specVersion":"1.0"}}},
            {"extensions":{"VRMC_materials_mtoon":null}},
            {"extensions":{"VRMC_materials_mtoon":{"specVersion":"1.0"}}}
        ]});
        let info = metadata_from_document(&doc).unwrap();
        assert_eq!(mtoon_summary(&info).as_deref(), Some("MToon: 2/3"));
        assert_eq!(info["materialInventory"]["mtoonMaterialIndices"], json!([0,2]));
    }
}

#[cfg(test)]
mod declaration_receipt_tests {
    use super::*;
    use serde_json::json;
    use crate::UiLanguage;

    #[test]
    fn v0390_alpha_modes_group_exact_names_and_missing_defaults() {
        let make = |materials| metadata_from_document(&json!({
            "extensions":{"VRMC_vrm":{"meta":{}}}, "materials":materials,
        })).unwrap();
        let modes = [json!({"alphaMode":"OPAQUE"}), json!({"alphaMode":"MASK"}), json!({"alphaMode":"BLEND"})];
        let basic = make(modes.to_vec());
        assert_eq!(basic["materialInventory"]["alphaModes"], json!({"opaque":1,"mask":1,"blend":1,"opaqueDefault":0,"unknown":0}));
        let extended = make(modes.into_iter().chain([json!({}), json!({"alphaMode":null}), json!({"alphaMode":"Translucent"})]).collect());
        assert_eq!(extended["materialInventory"]["alphaModes"], json!({"opaque":2,"mask":1,"blend":1,"opaqueDefault":1,"unknown":2}));
    }

    #[test]
    fn v0391_only_u_missing_when_ou_is_not_declared_as_preset() {
        let info = metadata_from_document(&json!({"extensions":{"VRMC_vrm":{
            "meta":{}, "expressions":{"preset":{"aa":{},"ih":{},"ee":{},"oh":{}}, "custom":{"ou":{}}}
        }}})).unwrap();
        assert_eq!(info["avatarStructure"]["presetCoverage"]["missingMouth"], json!([{"vowel":"u","preset":"ou"}]));
    }

    #[test]
    fn v0392_side_only_and_combined_blink_have_distinct_diagnostics() {
        let make = |preset| metadata_from_document(&json!({"extensions":{"VRMC_vrm":{
            "meta":{}, "expressions":{"preset":preset}
        }}})).unwrap();
        let left = make(json!({"blinkLeft":{}}));
        let both = make(json!({"blink":{}}));
        let left = blink_status(&left["avatarStructure"]["presetCoverage"]["blink"], UiLanguage::English);
        let both = blink_status(&both["avatarStructure"]["presetCoverage"]["blink"], UiLanguage::English);
        assert_eq!(left, ("Separate blink: left only (right not declared)", true));
        assert_eq!(both, ("Blink: combined only", false));
        assert_ne!(left, both);
    }

    #[test]
    fn v0393_first_person_types_count_the_four_modes_and_keep_unknown_separate() {
        let four = [
            json!({"node":0,"type":"auto"}), json!({"node":1,"type":"both"}),
            json!({"node":2,"firstPersonFlag":"firstPersonOnly"}),
            json!({"node":3,"type":"thirdPersonOnly"}),
        ];
        let info = metadata_from_document(&json!({"extensions":{"VRMC_vrm":{"meta":{},
            "firstPerson":{"meshAnnotations":four}
        }}})).unwrap();
        assert_eq!(info["avatarStructure"]["firstPersonTypes"], json!({
            "auto":1,"both":1,"firstPersonOnly":1,"thirdPersonOnly":1,"autoDefault":0,"unknown":0
        }));
        assert_eq!(first_person_types(&[json!({"node":0}), json!({"node":1,"type":"mystery"})]), json!({
            "auto":1,"both":0,"firstPersonOnly":0,"thirdPersonOnly":0,"autoDefault":1,"unknown":1
        }));
    }

    #[test]
    fn v0394_partial_humanoid_without_fingers_reports_declarations_not_tracking() {
        let info = metadata_from_document(&json!({"nodes":[{},{},{},{}],"extensions":{"VRMC_vrm":{"meta":{},
            "humanoid":{"humanBones":{"head":{"node":0},"neck":{"node":1},"hips":{"node":2},"spine":{"node":3},
                "leftRingDistal":{"node":99},"rightRingDistal":null}}
        }}})).unwrap();
        let b = &info["avatarStructure"]["boneDeclarationCoverage"];
        assert_eq!(b["head"]["declared"], json!(["head","neck"]));
        assert_eq!(b["torso"]["declared"], json!(["hips","spine"]));
        assert_eq!(b["leftFingers"], json!({"declared":0,"total":15}));
        assert_eq!(b["rightFingers"], json!({"declared":0,"total":15}));
        assert_eq!(b["runtimeTrackingVerified"], json!(false));
    }
}

#[test]
fn v0395_rgba8_512_estimate_is_exact_and_unknown_image_separate() {
    let info = metadata_from_document(&serde_json::json!({
        "extensions":{"VRMC_vrm":{"meta":{}}},
        "images":[{"bufferView":0,"extras":{"width":512,"height":512}},{"uri":"not-read.png"}]
    })).unwrap();
    assert_eq!(info["materialInventory"]["imageRgbaEstimate"],
        serde_json::json!({"rgba8Bytes":1048576,"knownImages":1,"unknownImages":1}));
    assert_eq!(image_rgba_estimate(&[serde_json::json!({"extras":{"width":u64::MAX,"height":512}})])["unknownImages"], 1);
}

#[cfg(test)]
mod replacement_receipt_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn v0400_detect_only_changed_use_conditions_and_distinguish_default_provenance() {
        let before = json!({"name":"ユキ","allowRedistribution":true,"commercialUsage":"personalProfit",
            "contactInformation":format!("{}@{}", "asset-probe", "privacy-fixture.invalid")});
        let after = json!({"name":"ユキ","allowRedistribution":false,"commercialUsage":"personalProfit"});
        assert_eq!(changed_usage_terms(&before, &after), [("allowRedistribution", UsageChange::Effective)]);
        assert_eq!(changed_usage_terms(&before, &json!({"name":"ユキ"})), [
            ("commercialUsage", UsageChange::Effective),("allowRedistribution", UsageChange::Effective)]);
        assert_eq!(changed_usage_terms(&json!({"allowRedistribution":false}), &json!({})),
            [("allowRedistribution", UsageChange::Provenance)]);
        assert_eq!(changed_usage_terms(&json!({}), &json!({"allowRedistribution":"false","commercialUsage":"unknown"})),
            [("commercialUsage",UsageChange::Invalid),("allowRedistribution",UsageChange::Invalid)]);
        assert_eq!(changed_usage_terms(&json!({"otherLicenseUrl":"https://old.invalid","thirdPartyLicenses":"old"}),
            &json!({"otherLicenseUrl":"https://new.invalid","thirdPartyLicenses":"new"})),
            [("otherLicenseUrl",UsageChange::NeedsReview),("thirdPartyLicenses",UsageChange::NeedsReview)]);
    }

    #[test]
    fn v0403_two_spring_chain_lengths_report_total_and_max_not_performance() {
        let joints = |n| (0..n).map(|node| json!({"node":node})).collect::<Vec<_>>();
        let info = metadata_from_document(&json!({"extensions":{"VRMC_vrm":{"meta":{}},
            "VRMC_springBone":{"springs":[{"joints":joints(12)},{"joints":joints(2)}]}
        }})).unwrap();
        let s = &info["avatarStructure"];
        assert_eq!(s["springChainCount"], 2);
        assert_eq!(s["springJointCount"], 14);
        assert_eq!(s["springMaxChainJoints"], 12);
    }

    #[test]
    fn v0404_empty_nonempty_valid_and_nonempty_dangling_differ() {
        let doc = json!({"nodes":[{"mesh":0}],"meshes":[{"primitives":[{"targets":[{"POSITION":0}]}]}],
            "extensions":{"VRMC_vrm":{"meta":{},"expressions":{"custom":{
                "empty":{"morphTargetBinds":[]},
                "good":{"morphTargetBinds":[{"node":0,"index":0,"weight":0.8}]},
                "missing":{"morphTargetBinds":[{"node":99,"index":0,"weight":1.0}]}
            }}}}
        });
        let info = metadata_from_document(&doc).unwrap();
        let v = &info["avatarStructure"]["expressionBindings"];
        assert_eq!(v["morphReferences"], 1);
        let rows = v["rows"].as_array().unwrap();
        let find = |key| rows.iter().find(|row| row["key"].as_str() == Some(key)).unwrap()["status"].as_str();
        assert_eq!(find("empty"), Some("noBindings"));
        assert_eq!(find("good"), Some("morphReference"));
        assert_eq!(find("missing"), Some("unresolvedMorph"));
    }
}

#[test]
fn v0405_narrow_author_rows_wrap_without_overlap() {
    use crate::egui;
    let meta = serde_json::json!({"authors":["日".repeat(34), "W".repeat(34)]});
    let ctx = egui::Context::default();
    let mut rows = Vec::new();
    let _ = ctx.run_ui(egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(140.0, 400.0))), ..Default::default()
    }, |ui| {
        ui.set_width(120.0);
        rows = show_author_rows(ui, &meta, crate::UiLanguage::English);
    });
    assert_eq!(rows.len(), 2);
    assert!(rows[0].bottom() <= rows[1].top());
    assert!(rows[1].height() > 15.0);
    assert!(rows.iter().all(|row| row.width() <= 140.0));
}
