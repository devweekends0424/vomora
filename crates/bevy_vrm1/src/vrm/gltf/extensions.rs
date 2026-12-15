pub mod vrmc_node_constraint;
pub mod vrmc_spring_bone;
pub mod vrmc_vrm;

use crate::error::AppResult;
use crate::vrm::gltf::extensions::vrmc_spring_bone::VRMCSpringBone;
use crate::vrm::gltf::extensions::vrmc_vrm::VrmcVrm;
use anyhow::Context;
use bevy::gltf::Gltf;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct VrmExtensions {
    #[serde(rename = "VRMC_vrm")]
    pub vrmc_vrm: VrmcVrm,

    #[serde(rename = "VRMC_springBone")]
    pub vrmc_spring_bone: Option<VRMCSpringBone>,
}

impl VrmExtensions {
    pub fn new(json: &serde_json::map::Map<String, serde_json::Value>) -> AppResult<Self> {
        let vrmc_spring_bone = json
            .get("VRMC_springBone")
            .map(|value| {
                serde_json::from_value(value.clone())
                    .context("Failed to parse VRMC_springBone extension")
            })
            .transpose()?;

        Ok(Self {
            vrmc_vrm: serde_json::from_value(obtain_vrmc_vrm(json)?)?,
            vrmc_spring_bone,
        })
    }

    /// Creates a new [`VrmExtensions`] from the glTF asset.
    pub fn from_gltf(gltf: &Gltf) -> AppResult<Self> {
        Self::new(obtain_extensions(gltf)?)
    }

    /// Gets the name of the VRM avatar.
    ///
    /// Returns `None` if the name does not exist in the meta information.
    pub fn name(&self) -> Option<String> {
        self.vrmc_vrm.meta.as_ref()?.name.clone()
    }
}

/// Represents a node in the glTF file.
#[derive(Serialize, Deserialize, Clone, Debug, Copy)]
pub struct VrmNode {
    /// The index of the node in the glTF file.
    pub node: usize,
}

pub(crate) fn obtain_extensions(
    gltf: &Gltf
) -> AppResult<&serde_json::map::Map<String, serde_json::Value>> {
    gltf.source
        .as_ref()
        .and_then(|source| source.extensions())
        .context("Not found gltf extensions")
}

pub(crate) fn obtain_vrmc_vrm(
    json: &serde_json::map::Map<String, serde_json::Value>
) -> AppResult<serde_json::Value> {
    Ok(json
        .get("VRMC_vrm")
        .or_else(|| json.get("VRMC_vrm_animation"))
        .context("Not found VRMC_vrm or VRMC_vrm_animation")?
        .clone())
}

pub(crate) fn obtain_vrmc_springs(
    json: &serde_json::map::Map<String, serde_json::Value>
) -> AppResult<serde_json::Value> {
    Ok(json
        .get("VRMC_springBone")
        .context("Not found VRMC_springBone")?
        .clone())
}

#[cfg(test)]
mod tests {
    use super::VrmExtensions;
    use serde_json::{Map, json};

    fn minimal_vrm_extensions() -> Map<String, serde_json::Value> {
        serde_json::from_value(json!({
            "VRMC_vrm": {
                "specVersion": "1.0",
                "humanoid": { "humanBones": {} }
            }
        }))
        .expect("minimal VRM 1.0 extension should be a JSON object")
    }

    #[test]
    fn absent_spring_bone_extension_is_optional() {
        let extensions = minimal_vrm_extensions();

        let parsed = VrmExtensions::new(&extensions)
            .expect("VRM without the optional Spring Bone extension should parse");

        assert!(parsed.vrmc_spring_bone.is_none());
    }

    #[test]
    fn malformed_spring_bone_extension_returns_error_instead_of_panicking() {
        let mut extensions = minimal_vrm_extensions();
        extensions.insert(
            "VRMC_springBone".to_owned(),
            json!({ "specVersion": "1.0", "colliders": "not-an-array" }),
        );

        let error = match VrmExtensions::new(&extensions) {
            Ok(_) => panic!("malformed Spring Bone data should be rejected"),
            Err(error) => error,
        };

        assert!(error.to_string().contains("VRMC_springBone"));
    }
}
