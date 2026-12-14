//! Robot-specific matching profiles (the one module that holds robot literals).
//!
//! Rebuild, bundle validation, repository admission, and unlinked-candidate
//! lookups query these profiles instead of embedding robot-specific literals.

/// Default robot id when a caller omits `--robot` on a parameterized intent or
/// single-robot CLI command.
pub const DEFAULT_ROBOT_ID: &str = "SO-101";

/// Parameter placeholder used in committed Intent JSON filters for `robot.id`.
pub const ROBOT_ID_PARAM: &str = "$robot_id";

/// Matching rules for one robot family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RobotProfile {
    /// Canonical `Robot.id` in the lineage graph.
    pub id: &'static str,
    /// Case-folded substrings that name this robot in URLs, labels, or READMEs.
    pub name_tokens: &'static [&'static str],
    /// Structured `meta/info.json` `robot_type` values that assert `uses` -> `id`.
    pub declared_robot_types: &'static [&'static str],
    /// Upstream model filenames linked in simulation-asset Overview sections.
    pub overview_model_files: &'static [&'static str],
}

impl RobotProfile {
    /// True when `text` names this robot in any of its configured spellings.
    pub fn names_text(&self, text: &str) -> bool {
        let lowered = text.to_lowercase();
        self.name_tokens
            .iter()
            .any(|token| lowered.contains(*token))
    }

    /// True when either `source_url` or `label` names this robot.
    pub fn names_source_or_label(&self, source_url: &str, label: &str) -> bool {
        self.names_text(source_url) || self.names_text(label)
    }

    /// True when a declared `meta/info.json` `robot_type` belongs to this robot.
    pub fn matches_robot_type(&self, robot_type: &str) -> bool {
        self.declared_robot_types.contains(&robot_type)
    }

    /// True when a resolved conflict value names this robot or one of its declared types.
    pub fn matches_resolved_value(&self, text: &str) -> bool {
        if self.names_text(text) {
            return true;
        }
        let lowered = text.to_lowercase();
        self.declared_robot_types
            .iter()
            .any(|robot_type| lowered.contains(*robot_type))
    }
}

/// All configured robot profiles.
pub const ROBOT_PROFILES: &[RobotProfile] = &[
    RobotProfile {
        id: "SO-100",
        name_tokens: &["so100", "so-100"],
        declared_robot_types: &["so100_follower"],
        overview_model_files: &["so100.xml"],
    },
    RobotProfile {
        id: "SO-101",
        name_tokens: &["so101", "so-101"],
        declared_robot_types: &["so101_follower"],
        overview_model_files: &["so101_new_calib.xml"],
    },
];

/// Look up a robot profile by canonical `Robot.id`.
pub fn profile_by_id(robot_id: &str) -> Option<&'static RobotProfile> {
    ROBOT_PROFILES.iter().find(|profile| profile.id == robot_id)
}

/// Look up the robot profile owning a declared `meta/info.json` `robot_type`.
pub fn profile_for_robot_type(robot_type: &str) -> Option<&'static RobotProfile> {
    ROBOT_PROFILES
        .iter()
        .find(|profile| profile.matches_robot_type(robot_type))
}

/// Every robot profile whose name spellings match `source_url` or `label`.
pub fn matching_name_profiles(source_url: &str, label: &str) -> Vec<&'static RobotProfile> {
    ROBOT_PROFILES
        .iter()
        .filter(|profile| profile.names_source_or_label(source_url, label))
        .collect()
}

/// True when `text` names any configured robot profile.
pub fn any_robot_named_in_text(text: &str) -> bool {
    ROBOT_PROFILES
        .iter()
        .any(|profile| profile.names_text(text))
}

/// True when `source_url` or `label` names any configured robot profile.
pub fn any_robot_named(source_url: &str, label: &str) -> bool {
    ROBOT_PROFILES
        .iter()
        .any(|profile| profile.names_source_or_label(source_url, label))
}

/// True when `source_url` or `label` names `robot_id`.
pub fn matches_robot_name(robot_id: &str, source_url: &str, label: &str) -> bool {
    if let Some(profile) = profile_by_id(robot_id) {
        return profile.names_source_or_label(source_url, label);
    }
    let lowered = robot_id.to_lowercase();
    source_url.to_lowercase().contains(&lowered) || label.to_lowercase().contains(&lowered)
}

/// True when `resolved_value` resolves a robot-type conflict in favour of `robot_id`.
pub fn matches_resolved_robot(robot_id: &str, resolved_value: &str) -> bool {
    if let Some(profile) = profile_by_id(robot_id) {
        return profile.matches_resolved_value(resolved_value);
    }
    resolved_value
        .to_lowercase()
        .contains(&robot_id.to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_match_so100_and_so101_without_cross_matching() {
        let so100 = profile_by_id("SO-100").expect("SO-100 profile");
        let so101 = profile_by_id("SO-101").expect("SO-101 profile");

        assert!(so100.names_text("example/so100-pick"));
        assert!(so100.names_text("SO-100 description"));
        assert!(!so100.names_text("example/so101-pick"));

        assert!(so101.names_text("example/so101-pick"));
        assert!(so101.names_text("SO-101 description"));
        assert!(!so101.names_text("example/so100-pick"));

        assert_eq!(profile_for_robot_type("so100_follower"), Some(so100));
        assert_eq!(profile_for_robot_type("so101_follower"), Some(so101));
        assert_eq!(profile_for_robot_type("aloha"), None);

        assert!(matches_resolved_robot(
            "SO-100",
            "so100_follower (meta/info.json declares robot_type so100_follower)"
        ));
        assert!(!matches_resolved_robot(
            "SO-101",
            "so100_follower (meta/info.json declares robot_type so100_follower)"
        ));
        assert!(matches_resolved_robot(
            "SO-101",
            "so101_follower (meta/info.json declares robot_type so101_follower)"
        ));
    }
}
