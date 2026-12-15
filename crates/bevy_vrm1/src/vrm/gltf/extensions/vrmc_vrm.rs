use crate::vrm::gltf::extensions::VrmNode;
use bevy::platform::collections::HashMap;
use bevy::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct VrmcVrm {
    pub expressions: Option<Expressions>,
    #[serde(rename = "firstPerson", default)]
    pub first_person: Option<FirstPerson>,
    pub humanoid: Humanoid,
    #[serde(rename = "lookAt")]
    pub look_at: Option<LookAtProperties>,
    pub meta: Option<Meta>,
    #[serde(rename = "specVersion")]
    pub spec_version: String,
}

#[derive(Serialize, Deserialize)]
pub struct Expressions {
    #[serde(default)]
    pub preset: HashMap<String, VrmPreset>,
    #[serde(default)]
    pub custom: HashMap<String, VrmPreset>,
}

#[derive(Serialize, Deserialize)]
pub struct VrmPreset {
    /// If this value is `true`, `weight` value greater than 0.5 is 1.0, otherwise 0.0.
    #[serde(rename = "isBinary", default)]
    pub is_binary: bool,
    #[serde(rename = "morphTargetBinds")]
    pub morph_target_binds: Option<Vec<MorphTargetBind>>,
    #[serde(rename = "materialColorBinds")]
    pub material_color_binds: Option<Vec<MaterialColorBind>>,
    #[serde(rename = "textureTransformBinds")]
    pub texture_transform_binds: Option<Vec<TextureTransformBind>>,
    #[serde(rename = "overrideBlink", default = "default_expression_override")]
    pub override_blink: String,
    #[serde(rename = "overrideLookAt", default = "default_expression_override")]
    pub override_look_at: String,
    #[serde(rename = "overrideMouth", default = "default_expression_override")]
    pub override_mouth: String,
}

fn default_expression_override() -> String {
    "none".to_owned()
}

#[derive(Serialize, Deserialize)]
pub struct MorphTargetBind {
    pub index: usize,
    pub node: usize,
    pub weight: f32,
}

/// VRM 1.0 material expression data. Runtime material application is not yet implemented.
#[derive(Serialize, Deserialize, Debug, Clone, Reflect)]
pub struct MaterialColorBind {
    pub material: usize,
    #[serde(rename = "type")]
    pub color_type: String,
    #[serde(rename = "targetValue")]
    pub target_value: [f32; 4],
}

/// UV transform expression data; omitted scale and offset use the VRM defaults.
#[derive(Serialize, Deserialize, Debug, Clone, Reflect)]
pub struct TextureTransformBind {
    pub material: usize,
    #[serde(default = "default_texture_scale")]
    pub scale: [f32; 2],
    #[serde(default)]
    pub offset: [f32; 2],
}

fn default_texture_scale() -> [f32; 2] {
    [1.0, 1.0]
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Humanoid {
    #[serde(rename = "humanBones")]
    pub human_bones: HashMap<String, VrmNode>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default, Reflect)]
#[serde(rename_all = "camelCase")]
pub enum FirstPersonFlag {
    #[default]
    Auto,
    Both,
    ThirdPersonOnly,
    FirstPersonOnly,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy)]
pub struct MeshAnnotation {
    pub node: usize,
    // The current VRM 1.0 schema uses `type`. Accept `firstPersonFlag` too
    // because the prose specification and older assets use that spelling.
    #[serde(rename = "type", alias = "firstPersonFlag", default)]
    pub first_person_flag: FirstPersonFlag,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct FirstPerson {
    #[serde(rename = "meshAnnotations", default)]
    pub mesh_annotations: Vec<MeshAnnotation>,
}

#[cfg(test)]
mod tests {
    use super::{FirstPersonFlag, MeshAnnotation, VrmPreset};

    #[test]
    fn expression_material_binds_preserve_values_and_vrm_defaults() {
        let expression: VrmPreset = serde_json::from_value(serde_json::json!({
            "materialColorBinds": [{"material": 2, "type": "rimColor", "targetValue": [0.2, 0.3, 0.4, 1.0]}],
            "textureTransformBinds": [{"material": 3}, {"material": 4, "scale": [2.0, 3.0], "offset": [0.1, 0.2]}]
        })).expect("valid expression should parse");
        let colors = expression.material_color_binds.unwrap();
        assert_eq!(colors[0].material, 2);
        assert_eq!(colors[0].color_type, "rimColor");
        assert_eq!(colors[0].target_value, [0.2, 0.3, 0.4, 1.0]);
        let transforms = expression.texture_transform_binds.unwrap();
        assert_eq!(transforms[0].scale, [1.0, 1.0]);
        assert_eq!(transforms[0].offset, [0.0, 0.0]);
        assert_eq!(transforms[1].scale, [2.0, 3.0]);
        assert_eq!(transforms[1].offset, [0.1, 0.2]);
    }

    #[test]
    fn mesh_annotation_reads_vrm_1_schema_type() {
        let annotation: MeshAnnotation = serde_json::from_value(serde_json::json!({
            "node": 2,
            "type": "thirdPersonOnly"
        }))
        .expect("VRM 1.0 mesh annotation should parse");

        assert_eq!(annotation.node, 2);
        assert_eq!(
            annotation.first_person_flag,
            FirstPersonFlag::ThirdPersonOnly
        );
    }

    #[test]
    fn mesh_annotation_accepts_documented_legacy_spelling() {
        let annotation: MeshAnnotation = serde_json::from_value(serde_json::json!({
            "node": 1,
            "firstPersonFlag": "firstPersonOnly"
        }))
        .expect("documented legacy mesh annotation should parse");

        assert_eq!(annotation.node, 1);
        assert_eq!(
            annotation.first_person_flag,
            FirstPersonFlag::FirstPersonOnly
        );
    }
}

#[derive(Serialize, Deserialize)]
pub struct Struct5 {
    #[serde(rename = "isBinary")]
    pub is_binary: bool,
    #[serde(rename = "overrideBlink")]
    pub override_blink: String,
    #[serde(rename = "overrideLookAt")]
    pub override_look_at: String,
    #[serde(rename = "overrideMouth")]
    pub override_mouth: String,
}

#[derive(Serialize, Deserialize)]
pub struct Meta {
    #[serde(rename = "allowAntisocialOrHateUsage")]
    pub allow_antisocial_or_hate_usage: bool,
    #[serde(rename = "allowExcessivelySexualUsage")]
    pub allow_excessively_sexual_usage: bool,
    #[serde(rename = "allowExcessivelyViolentUsage")]
    pub allow_excessively_violent_usage: bool,
    #[serde(rename = "allowPoliticalOrReligiousUsage")]
    pub allow_political_or_religious_usage: bool,
    #[serde(rename = "allowRedistribution")]
    pub allow_redistribution: bool,
    pub authors: Vec<String>,
    #[serde(rename = "avatarPermission")]
    pub avatar_permission: Option<String>,
    #[serde(rename = "commercialUsage")]
    pub commercial_usage: Option<String>,
    #[serde(rename = "creditNotation")]
    pub credit_notation: Option<String>,
    #[serde(rename = "licenseUrl")]
    pub license_url: Option<String>,
    pub modification: Option<String>,
    pub name: Option<String>,
    #[serde(rename = "otherLicenseUrl")]
    pub other_license_url: Option<String>,
    #[serde(rename = "thumbnailImage")]
    pub thumbnail_image: Option<i64>,
    pub version: Option<String>,
}

#[derive(Component, Debug, Clone, Reflect, Serialize, Deserialize)]
#[reflect(Component)]
#[cfg_attr(feature = "serde", reflect(Serialize, Deserialize))]
pub struct LookAtProperties {
    /// An offset from the head bone to the lookAt reference position (between both eyes).
    #[serde(rename = "offsetFromHeadBone")]
    pub offset_from_head_bone: [f32; 3],
    /// A range map for the horizontal inner eye movement.
    #[serde(rename = "rangeMapHorizontalInner")]
    pub range_map_horizontal_inner: RangeMap,
    /// A range map for the horizontal outer eye movement (used by Expression's `LookLeft` and `LookRight`).
    #[serde(rename = "rangeMapHorizontalOuter")]
    pub range_map_horizontal_outer: RangeMap,
    /// A range map for the vertical down eye movement.
    #[serde(rename = "rangeMapVerticalDown")]
    pub range_map_vertical_down: RangeMap,
    /// A range map for the vertical up eye movement.
    #[serde(rename = "rangeMapVerticalUp")]
    pub range_map_vertical_up: RangeMap,
    /// `bone` or `expression` to look at.
    #[serde(rename = "type")]
    pub r#type: LookAtType,
}

#[derive(Serialize, Deserialize, Debug, Copy, Clone, PartialEq, Reflect)]
#[cfg_attr(feature = "serde", reflect(Serialize, Deserialize))]
pub struct RangeMap {
    #[serde(rename = "inputMaxValue")]
    pub input_max_value: f32,
    #[serde(rename = "outputScale")]
    pub output_scale: f32,
}

#[derive(Serialize, Deserialize, Debug, Copy, Clone, PartialEq, Eq, Reflect)]
#[cfg_attr(feature = "serde", reflect(Serialize, Deserialize))]
#[serde(rename_all = "snake_case")]
pub enum LookAtType {
    Bone,
    Expression,
}
