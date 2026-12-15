use std::collections::{BTreeMap, btree_map::Entry};
use std::fmt;

use serde::de::{Error, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

/// The versioned, declarative input for an episode.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub schema_version: u32,
    pub episode_id: String,
    pub cues: Vec<Cue>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cast: BTreeMap<String, CastMember>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<EpisodeMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loudness: Option<Loudness>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sfx_ceiling_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variants: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scenes: Vec<Scene>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exceptions: Vec<Exception>,
}

/// An identifiable item in the episode timeline.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cue {
    pub id: String,
    pub kind: CueKind,
    pub start: Anchor,
    pub duration_ms: u64,
    #[serde(default, deserialize_with = "deserialize_word_marks")]
    pub word_marks_ms: BTreeMap<String, u64>,
    #[serde(default)]
    pub asset: Option<String>,
    #[serde(default)]
    pub speaker: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub placeholder: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub take: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fade_in_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fade_out_ms: Option<u64>,
    #[serde(default, rename = "loop", skip_serializing_if = "Option::is_none")]
    pub loop_audio: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bus: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duck: Option<Ducking>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CueKind {
    #[default]
    Speech,
    Pause,
    Sfx,
    MusicBed,
    Song,
    Image,
    Subtitle,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CastMember {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<VoiceSettings>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_voice: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub look: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_image: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pronunciation: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stability: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub similarity: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EpisodeMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_card: Option<TitleCard>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_song: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_brief_markdown: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub unresolved_assets: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TitleCard {
    pub lines: Vec<String>,
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Loudness {
    pub lufs: f64,
    pub true_peak: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ducking {
    pub depth_db: f64,
    pub hold_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scene {
    pub id: String,
    pub at: SceneAnchor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub characters: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exception {
    pub line_id: String,
    pub reason: String,
    pub approved_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SceneAnchor {
    Shorthand(String),
    Full(Anchor),
}

/// Explicit, non-destructive migration of the in-memory v1 project.
pub fn migrate_v1_to_v2(project: &Project) -> Result<Project, &'static str> {
    if project.schema_version != 1 {
        return Err("expected schema version 1");
    }
    let mut migrated = project.clone();
    migrated.schema_version = 2;
    Ok(migrated)
}

/// All offsets are measured in milliseconds relative to the selected anchor.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Anchor {
    Absolute {
        at_ms: u64,
    },
    CueStart {
        cue: String,
        #[serde(default)]
        offset_ms: i64,
    },
    CueEnd {
        cue: String,
        #[serde(default)]
        offset_ms: i64,
    },
    Word {
        cue: String,
        word: String,
        #[serde(default)]
        offset_ms: i64,
    },
}

impl Default for Anchor {
    fn default() -> Self {
        Self::Absolute { at_ms: 0 }
    }
}

fn deserialize_word_marks<'de, D>(deserializer: D) -> Result<BTreeMap<String, u64>, D::Error>
where
    D: Deserializer<'de>,
{
    struct WordMarksVisitor;

    impl<'de> Visitor<'de> for WordMarksVisitor {
        type Value = BTreeMap<String, u64>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a map of unique word marks to millisecond offsets")
        }

        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: MapAccess<'de>,
        {
            let mut marks = BTreeMap::new();
            while let Some((word, offset)) = map.next_entry::<String, u64>()? {
                match marks.entry(word) {
                    Entry::Vacant(entry) => {
                        entry.insert(offset);
                    }
                    Entry::Occupied(entry) => {
                        return Err(A::Error::custom(format!(
                            "duplicate word mark {:?}",
                            entry.key()
                        )));
                    }
                }
            }
            Ok(marks)
        }
    }

    deserializer.deserialize_map(WordMarksVisitor)
}

#[cfg(test)]
mod tests {
    use super::Project;

    #[test]
    fn duplicate_word_marks_are_rejected_in_json_and_yaml() {
        let json = r#"{"schema_version":1,"episode_id":"e","cues":[{"id":"a","kind":"speech","start":{"type":"absolute","at_ms":0},"duration_ms":1,"word_marks_ms":{"run":0,"run":1}}]}"#;
        let yaml = "schema_version: 1\nepisode_id: e\ncues:\n  - id: a\n    kind: speech\n    start: {type: absolute, at_ms: 0}\n    duration_ms: 1\n    word_marks_ms: {run: 0, run: 1}\n";
        let json_error = serde_json::from_str::<Project>(json)
            .unwrap_err()
            .to_string();
        let yaml_error = serde_yaml_ng::from_str::<Project>(yaml)
            .unwrap_err()
            .to_string();
        assert!(
            json_error.contains("duplicate word mark") && json_error.contains("run"),
            "{json_error}"
        );
        assert!(
            yaml_error.contains("duplicate word mark") && yaml_error.contains("run"),
            "{yaml_error}"
        );
    }

    #[test]
    fn integer_fields_reject_float_notation_in_json_and_yaml() {
        for (json, yaml) in [
            (
                r#"{"schema_version":1.0,"episode_id":"e","cues":[]}"#,
                "schema_version: 1.0\nepisode_id: e\ncues: []\n",
            ),
            (
                r#"{"schema_version":1,"episode_id":"e","cues":[{"id":"a","kind":"pause","start":{"type":"absolute","at_ms":0},"duration_ms":1.0}]}"#,
                "schema_version: 1\nepisode_id: e\ncues: [{id: a, kind: pause, start: {type: absolute, at_ms: 0}, duration_ms: 1.0}]\n",
            ),
            (
                r#"{"schema_version":1,"episode_id":"e","cues":[{"id":"a","kind":"pause","start":{"type":"cue_end","cue":"b","offset_ms":1.0},"duration_ms":1}]}"#,
                "schema_version: 1\nepisode_id: e\ncues: [{id: a, kind: pause, start: {type: cue_end, cue: b, offset_ms: 1.0}, duration_ms: 1}]\n",
            ),
        ] {
            assert!(
                serde_json::from_str::<Project>(json).is_err(),
                "JSON accepted: {json}"
            );
            assert!(
                serde_yaml_ng::from_str::<Project>(yaml).is_err(),
                "YAML accepted: {yaml}"
            );
        }
    }
}
