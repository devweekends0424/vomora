//! Safe starter scene choices; these never alter device routing or start media.

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StarterId { Everyday, Chat, Reading }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Starter {
    pub id: StarterId,
    pub name: &'static str,
    pub motion_percent: Option<u32>,
    pub disable_bgm: bool,
    pub disable_wind: bool,
}

const STARTERS: [Starter; 3] = [
    Starter {
        id: StarterId::Everyday,
        name: "普段どおり",
        motion_percent: None,
        disable_bgm: false,
        disable_wind: false,
    },
    Starter {
        id: StarterId::Chat,
        name: "雑談",
        motion_percent: Some(65),
        disable_bgm: false,
        disable_wind: false,
    },
    Starter {
        id: StarterId::Reading,
        name: "静かな朗読",
        motion_percent: Some(18),
        disable_bgm: true,
        disable_wind: true,
    },
];

pub(crate) fn offered(existing: &[(&str, Option<StarterId>)], max: usize) -> Vec<Starter> {
    if existing.len() >= max { return Vec::new(); }
    STARTERS.iter().copied().filter(|starter| {
        !existing.iter().any(|(name, id)| id == &Some(starter.id) || name.trim() == starter.name)
    }).collect()
}

#[cfg(test)]
pub(crate) fn missing(existing: &[&str], max: usize) -> Option<Vec<Starter>> {
    let add: Vec<_> = STARTERS
        .iter()
        .copied()
        .filter(|starter| !existing.iter().any(|name| name.trim() == starter.name))
        .collect();
    (add.len() <= max.saturating_sub(existing.len())).then_some(add)
}

#[cfg(test)]
pub(crate) fn missing_options(existing: &[&str], max: usize) -> Vec<Starter> {
    if existing.len() >= max { return Vec::new(); }
    missing(existing, usize::MAX).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_three_different_starters() {
        let options = missing(&[], 32).unwrap();
        assert_eq!(options.len(), 3);
        assert_eq!(options[0].motion_percent, None);
        assert!(options[2].disable_bgm && options[2].disable_wind);
    }

    #[test]
    fn skips_existing_names_and_is_idempotent() {
        assert_eq!(missing(&[" 雑談 "], 32).unwrap().len(), 2);
        assert!(
            missing(&["普段どおり", "雑談", "静かな朗読"], 32)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn refuses_partial_creation_when_capacity_is_short() {
        assert!(missing(&["自分の設定", "雑談"], 3).is_none());
        assert_eq!(missing(&["雑談"], 3).unwrap().len(), 2);
    }
}
