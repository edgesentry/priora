//! Robot-specific matching profiles (the one module that holds robot literals).
//!
//! Rebuild, bundle validation, repository admission, and unlinked-candidate
//! lookups query these profiles instead of embedding robot-specific literals.

/// Default robot id when a caller omits `--robot` on a parameterized intent or
/// single-robot CLI command.
pub const DEFAULT_ROBOT_ID: &str = "SO-101";

/// Parameter placeholder used in committed Intent JSON filters for `robot.id`.
pub const ROBOT_ID_PARAM: &str = "$robot_id";

/// Matching rules for one robot family, grounded in a public upstream source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RobotProfile {
    /// Canonical `Robot.id` in the lineage graph.
    pub id: &'static str,
    /// Short human-readable label for a materialized `Robot` node.
    pub label: &'static str,
    /// Public upstream source URL asserting this robot's identity and naming.
    pub source_url: &'static str,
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

/// All configured robot profiles, each grounded in a public upstream source.
pub const ROBOT_PROFILES: &[RobotProfile] = &[
    RobotProfile {
        id: "SO-100",
        label: "SO-100 follower arm (SO-ARM100 open hardware repository)",
        source_url: "https://github.com/TheRobotStudio/SO-ARM100",
        name_tokens: &["so100", "so-100"],
        declared_robot_types: &["so100_follower"],
        overview_model_files: &["so100.xml"],
    },
    RobotProfile {
        id: "SO-101",
        label: "SO-101 follower arm (SO-ARM100 open hardware repository)",
        source_url: "https://github.com/TheRobotStudio/SO-ARM100",
        name_tokens: &["so101", "so-101"],
        declared_robot_types: &["so101_follower"],
        overview_model_files: &["so101_new_calib.xml"],
    },
    RobotProfile {
        id: "ALOHA",
        label: "ALOHA bimanual manipulator (MuJoCo Menagerie / LeRobot)",
        source_url: "https://github.com/google-deepmind/mujoco_menagerie/tree/main/aloha",
        name_tokens: &["aloha"],
        declared_robot_types: &["aloha", "aloha_stationary", "aloha_mobile"],
        overview_model_files: &["aloha.xml"],
    },
    RobotProfile {
        id: "Koch-v1.1",
        label: "Koch v1.1 low-cost robot arm (LeRobot / MuJoCo Menagerie)",
        source_url: "https://github.com/jess-moss/koch-v1-1",
        name_tokens: &[
            "koch_v1_1",
            "koch-v1.1",
            "koch_follower",
            "low_cost_robot_arm",
        ],
        declared_robot_types: &["koch_follower", "koch"],
        overview_model_files: &["low_cost_robot_arm.xml"],
    },
    RobotProfile {
        id: "Franka-Panda",
        label: "Franka Emika Panda arm (MuJoCo Menagerie)",
        source_url:
            "https://github.com/google-deepmind/mujoco_menagerie/tree/main/franka_emika_panda",
        name_tokens: &[
            "franka_emika_panda",
            "franka_panda",
            "franka-panda",
            "franka emika panda",
        ],
        declared_robot_types: &["franka", "panda", "franka_panda"],
        overview_model_files: &["panda.xml"],
    },
    RobotProfile {
        id: "UR5e",
        label: "Universal Robots UR5e arm (MuJoCo Menagerie)",
        source_url:
            "https://github.com/google-deepmind/mujoco_menagerie/tree/main/universal_robots_ur5e",
        name_tokens: &["universal_robots_ur5e", "ur5e"],
        declared_robot_types: &["ur5e"],
        overview_model_files: &["ur5e.xml"],
    },
    RobotProfile {
        id: "Unitree-G1",
        label: "Unitree G1 humanoid (MuJoCo Menagerie / LeRobot)",
        source_url: "https://github.com/google-deepmind/mujoco_menagerie/tree/main/unitree_g1",
        name_tokens: &["unitree_g1", "unitree-g1", "unitree g1"],
        declared_robot_types: &["unitree_g1", "g1"],
        overview_model_files: &["g1.xml"],
    },
    RobotProfile {
        id: "Unitree-Go2",
        label: "Unitree Go2 quadruped (MuJoCo Menagerie)",
        source_url: "https://github.com/google-deepmind/mujoco_menagerie/tree/main/unitree_go2",
        name_tokens: &["unitree_go2", "unitree-go2", "unitree go2"],
        declared_robot_types: &["unitree_go2", "go2"],
        overview_model_files: &["go2.xml"],
    },
    RobotProfile {
        id: "LeKiwi",
        label: "LeKiwi mobile manipulator (LeRobot)",
        source_url: "https://github.com/SIGRobotics-UIUC/LeKiwi",
        name_tokens: &["lekiwi"],
        declared_robot_types: &["lekiwi", "lekiwi_client"],
        overview_model_files: &[],
    },
    RobotProfile {
        id: "HopeJR",
        label: "HopeJR robot arm and hand (LeRobot)",
        source_url: "https://github.com/huggingface/lerobot/tree/main/src/lerobot/robots/hope_jr",
        name_tokens: &["hope_jr", "hope-jr", "hopejr"],
        declared_robot_types: &["hope_jr_arm", "hope_jr_hand"],
        overview_model_files: &[],
    },
    RobotProfile {
        id: "Unitree-H1",
        label: "Unitree H1 humanoid (MuJoCo Menagerie)",
        source_url: "https://github.com/google-deepmind/mujoco_menagerie/tree/main/unitree_h1",
        name_tokens: &["unitree_h1", "unitree-h1", "unitree h1"],
        declared_robot_types: &["unitree_h1", "h1"],
        overview_model_files: &[],
    },
    RobotProfile {
        id: "Unitree-A1",
        label: "Unitree A1 quadruped (MuJoCo Menagerie)",
        source_url: "https://github.com/google-deepmind/mujoco_menagerie/tree/main/unitree_a1",
        name_tokens: &["unitree_a1", "unitree-a1", "unitree a1"],
        declared_robot_types: &["unitree_a1", "a1"],
        overview_model_files: &[],
    },
    RobotProfile {
        id: "Unitree-Go1",
        label: "Unitree Go1 quadruped (MuJoCo Menagerie)",
        source_url: "https://github.com/google-deepmind/mujoco_menagerie/tree/main/unitree_go1",
        name_tokens: &["unitree_go1", "unitree-go1", "unitree go1"],
        declared_robot_types: &["unitree_go1", "go1"],
        overview_model_files: &[],
    },
    RobotProfile {
        id: "ANYmal-C",
        label: "ANYbotics ANYmal C quadruped (MuJoCo Menagerie)",
        source_url:
            "https://github.com/google-deepmind/mujoco_menagerie/tree/main/anybotics_anymal_c",
        name_tokens: &["anybotics_anymal_c", "anymal_c", "anymal-c", "anymal c"],
        declared_robot_types: &["anymal_c", "anymal"],
        overview_model_files: &[],
    },
    RobotProfile {
        id: "Kinova-Gen3",
        label: "Kinova Gen3 arm (MuJoCo Menagerie)",
        source_url: "https://github.com/google-deepmind/mujoco_menagerie/tree/main/kinova_gen3",
        name_tokens: &["kinova_gen3", "kinova-gen3", "kinova gen3"],
        declared_robot_types: &["kinova_gen3", "gen3"],
        overview_model_files: &[],
    },
    RobotProfile {
        id: "KUKA-iiwa-14",
        label: "KUKA iiwa 14 arm (MuJoCo Menagerie)",
        source_url: "https://github.com/google-deepmind/mujoco_menagerie/tree/main/kuka_iiwa_14",
        name_tokens: &["kuka_iiwa_14", "kuka-iiwa-14", "kuka iiwa 14"],
        declared_robot_types: &["kuka_iiwa_14", "iiwa14", "iiwa_14"],
        overview_model_files: &[],
    },
    RobotProfile {
        id: "Shadow-Hand",
        label: "Shadow Hand dexterous hand (MuJoCo Menagerie)",
        source_url: "https://github.com/google-deepmind/mujoco_menagerie/tree/main/shadow_hand",
        name_tokens: &["shadow_hand", "shadow-hand", "shadow hand"],
        declared_robot_types: &["shadow_hand"],
        overview_model_files: &[],
    },
    RobotProfile {
        id: "Hello-Stretch",
        label: "Hello Robot Stretch mobile manipulator (MuJoCo Menagerie)",
        source_url:
            "https://github.com/google-deepmind/mujoco_menagerie/tree/main/hello_robot_stretch",
        name_tokens: &[
            "hello_robot_stretch",
            "hello robot stretch",
            "stretch3",
            "stretch 3",
        ],
        declared_robot_types: &["stretch3", "hello_stretch"],
        overview_model_files: &[],
    },
    RobotProfile {
        id: "UFactory-xArm7",
        label: "UFactory xArm7 arm (MuJoCo Menagerie)",
        source_url: "https://github.com/google-deepmind/mujoco_menagerie/tree/main/ufactory_xarm7",
        name_tokens: &["ufactory_xarm7", "ufactory-xarm7", "xarm7"],
        declared_robot_types: &["ufactory_xarm7", "xarm7"],
        overview_model_files: &[],
    },
    RobotProfile {
        id: "Franka-FR3",
        label: "Franka Robotics FR3 arm (MuJoCo Menagerie)",
        source_url: "https://github.com/google-deepmind/mujoco_menagerie/tree/main/franka_fr3",
        name_tokens: &["franka_fr3", "franka-fr3", "franka fr3"],
        declared_robot_types: &["franka_fr3", "fr3"],
        overview_model_files: &[],
    },
    RobotProfile {
        id: "UR10e",
        label: "Universal Robots UR10e arm (MuJoCo Menagerie)",
        source_url:
            "https://github.com/google-deepmind/mujoco_menagerie/tree/main/universal_robots_ur10e",
        name_tokens: &["universal_robots_ur10e", "ur10e"],
        declared_robot_types: &["ur10e"],
        overview_model_files: &[],
    },
    RobotProfile {
        id: "Robotis-OP3",
        label: "Robotis OP3 humanoid (MuJoCo Menagerie)",
        source_url: "https://github.com/google-deepmind/mujoco_menagerie/tree/main/robotis_op3",
        name_tokens: &["robotis_op3", "robotis-op3", "robotis op3"],
        declared_robot_types: &["robotis_op3", "op3"],
        overview_model_files: &[],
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
        assert_eq!(profile_for_robot_type("aloha"), profile_by_id("ALOHA"));
        assert_eq!(profile_for_robot_type("unknown_custom_arm"), None);

        for profile in ROBOT_PROFILES {
            assert!(
                profile.source_url.starts_with("https://"),
                "profile '{}' must name a public https:// source_url",
                profile.id
            );
            assert!(
                !profile.label.is_empty(),
                "profile '{}' must carry a non-empty label",
                profile.id
            );
        }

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
