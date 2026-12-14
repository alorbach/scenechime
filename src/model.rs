use std::collections::{BTreeMap, btree_map::Entry};
use std::fmt;

use serde::de::{Error, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

/// The versioned, declarative input for an episode.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub schema_version: u32,
    pub episode_id: String,
    pub cues: Vec<Cue>,
}

/// An identifiable item in the episode timeline.
#[derive(Debug, Clone, Serialize, Deserialize)]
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
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CueKind {
    Speech,
    Pause,
    Sfx,
    MusicBed,
    Song,
    Image,
    Subtitle,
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
