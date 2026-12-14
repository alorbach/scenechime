//! Deterministic, millisecond-resolution timeline validation and resolution.

use std::collections::{HashMap, VecDeque};
use std::fmt;

use serde::Serialize;

use crate::model::{Anchor, CueKind, Project};

#[derive(Debug, Clone, Serialize)]
pub struct Timeline {
    pub episode_id: String,
    /// End of the last cue, including visual cues.
    pub total_duration_ms: u64,
    /// End of the last non-visual cue.
    pub audio_duration_ms: u64,
    pub cues: Vec<ResolvedCue>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResolvedCue {
    pub id: String,
    pub kind: CueKind,
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TimelineError {
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cue_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub word: Option<String>,
}

impl fmt::Display for TimelineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for TimelineError {}

fn error(
    code: &'static str,
    message: impl Into<String>,
    cue_id: Option<&str>,
    reference: Option<&str>,
    word: Option<&str>,
) -> TimelineError {
    TimelineError {
        code,
        message: message.into(),
        cue_id: cue_id.map(str::to_owned),
        reference: reference.map(str::to_owned),
        word: word.map(str::to_owned),
    }
}

/// Resolve forward and backward references without recursive traversal.
pub fn resolve(project: &Project) -> Result<Timeline, TimelineError> {
    if project.schema_version != 1 {
        return Err(error(
            "unsupported_schema_version",
            format!(
                "Unsupported schema version {}; expected 1",
                project.schema_version
            ),
            None,
            None,
            None,
        ));
    }
    if project.episode_id.trim().is_empty() {
        return Err(error(
            "empty_episode_id",
            "Episode ID must not be empty or whitespace",
            None,
            None,
            None,
        ));
    }

    let cues = &project.cues;
    let mut ids = HashMap::with_capacity(cues.len());
    for (i, cue) in cues.iter().enumerate() {
        if cue.id.trim().is_empty() {
            return Err(error(
                "empty_cue_id",
                "Cue ID must not be empty or whitespace",
                Some(&cue.id),
                None,
                None,
            ));
        }
        if ids.insert(cue.id.as_str(), i).is_some() {
            return Err(error(
                "duplicate_cue_id",
                format!("Duplicate cue ID {:?}", cue.id),
                Some(&cue.id),
                None,
                None,
            ));
        }
        for (word, &mark) in &cue.word_marks_ms {
            if word.trim().is_empty() {
                return Err(error(
                    "empty_word_mark",
                    "Word mark key must not be empty or whitespace",
                    Some(&cue.id),
                    None,
                    Some(word),
                ));
            }
            if mark > cue.duration_ms {
                return Err(error(
                    "word_mark_out_of_range",
                    format!(
                        "Word mark {:?} at {} ms exceeds cue duration {} ms",
                        word, mark, cue.duration_ms
                    ),
                    Some(&cue.id),
                    None,
                    Some(word),
                ));
            }
        }
    }

    let mut dependency = vec![None; cues.len()];
    let mut dependents = vec![Vec::new(); cues.len()];
    let mut ready = VecDeque::new();
    for (i, cue) in cues.iter().enumerate() {
        let (reference, word) = match &cue.start {
            Anchor::Absolute { .. } => {
                ready.push_back(i);
                continue;
            }
            Anchor::CueStart { cue, .. } | Anchor::CueEnd { cue, .. } => (cue, None),
            Anchor::Word { cue, word, .. } => (cue, Some(word)),
        };
        let &parent = ids.get(reference.as_str()).ok_or_else(|| {
            error(
                "missing_cue",
                format!("Cue {:?} refers to missing cue {:?}", cue.id, reference),
                Some(&cue.id),
                Some(reference),
                word.map(String::as_str),
            )
        })?;
        if let Some(word) = word {
            if !cues[parent].word_marks_ms.contains_key(word) {
                return Err(error(
                    "missing_word_mark",
                    format!("Cue {:?} has no word mark {:?}", reference, word),
                    Some(&cue.id),
                    Some(reference),
                    Some(word),
                ));
            }
        }
        dependency[i] = Some(parent);
        dependents[parent].push(i);
    }

    let mut times: Vec<Option<(u64, u64)>> = vec![None; cues.len()];
    while let Some(i) = ready.pop_front() {
        let cue = &cues[i];
        let (base, offset): (u64, i64) = match &cue.start {
            Anchor::Absolute { at_ms } => (*at_ms, 0),
            Anchor::CueStart { offset_ms, .. } => {
                (times[dependency[i].unwrap()].unwrap().0, *offset_ms)
            }
            Anchor::CueEnd { offset_ms, .. } => {
                (times[dependency[i].unwrap()].unwrap().1, *offset_ms)
            }
            Anchor::Word {
                word, offset_ms, ..
            } => {
                let parent = dependency[i].unwrap();
                let start = times[parent].unwrap().0;
                let mark = cues[parent].word_marks_ms[word];
                // A valid mark is bounded by the parent's already-checked end.
                (
                    start
                        .checked_add(mark)
                        .expect("validated word mark and parent end"),
                    *offset_ms,
                )
            }
        };
        // i128 handles all u64 values and i64::MIN without negation overflow.
        let position = i128::from(base) + i128::from(offset);
        let reference = dependency[i].map(|p| cues[p].id.as_str());
        if position < 0 {
            return Err(error(
                "negative_position",
                format!("Cue {:?} starts before zero", cue.id),
                Some(&cue.id),
                reference,
                None,
            ));
        }
        let start = u64::try_from(position).map_err(|_| {
            error(
                "time_overflow",
                format!("Start time for cue {:?} exceeds u64 milliseconds", cue.id),
                Some(&cue.id),
                reference,
                None,
            )
        })?;
        let end = start.checked_add(cue.duration_ms).ok_or_else(|| {
            error(
                "time_overflow",
                format!("End time for cue {:?} exceeds u64 milliseconds", cue.id),
                Some(&cue.id),
                reference,
                None,
            )
        })?;
        times[i] = Some((start, end));
        ready.extend(dependents[i].iter().copied());
    }

    if let Some(mut i) = times.iter().position(Option::is_none) {
        // Follow dependencies until a node repeats so the reported ID belongs
        // to the cycle, even if the first unresolved cue merely depends on it.
        let mut visited = vec![false; cues.len()];
        while !visited[i] {
            visited[i] = true;
            i = dependency[i].expect("unresolved node has unresolved dependency");
        }
        let parent = dependency[i].unwrap();
        return Err(error(
            "anchor_cycle",
            format!("Cue {:?} is part of an anchor cycle", cues[i].id),
            Some(&cues[i].id),
            Some(&cues[parent].id),
            None,
        ));
    }

    let mut ordered: Vec<usize> = (0..cues.len()).collect();
    ordered.sort_by_key(|&i| (times[i].unwrap().0, i));
    let total_duration_ms = times.iter().map(|t| t.unwrap().1).max().unwrap_or(0);
    let audio_duration_ms = cues
        .iter()
        .enumerate()
        .filter(|(_, cue)| !matches!(cue.kind, CueKind::Image | CueKind::Subtitle))
        .map(|(i, _)| times[i].unwrap().1)
        .max()
        .unwrap_or(0);
    let cues = ordered
        .into_iter()
        .map(|i| {
            let (start_ms, end_ms) = times[i].unwrap();
            ResolvedCue {
                id: cues[i].id.clone(),
                kind: cues[i].kind,
                start_ms,
                end_ms,
            }
        })
        .collect();
    Ok(Timeline {
        episode_id: project.episode_id.clone(),
        total_duration_ms,
        audio_duration_ms,
        cues,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Cue;
    use std::collections::BTreeMap;

    fn cue(id: &str, start: Anchor, duration_ms: u64, kind: CueKind) -> Cue {
        Cue {
            id: id.into(),
            kind,
            start,
            duration_ms,
            word_marks_ms: BTreeMap::new(),
            asset: None,
            speaker: None,
            text: None,
            placeholder: false,
        }
    }

    fn project(cues: Vec<Cue>) -> Project {
        Project {
            schema_version: 1,
            episode_id: "episode".into(),
            cues,
        }
    }

    #[test]
    fn forward_word_anchor_tie_order_and_visual_duration() {
        let mut speech = cue(
            "speech",
            Anchor::Absolute { at_ms: 100 },
            1000,
            CueKind::Speech,
        );
        speech.word_marks_ms.insert("run#1".into(), 300);
        let hit = cue(
            "hit",
            Anchor::Word {
                cue: "speech".into(),
                word: "run#1".into(),
                offset_ms: -50,
            },
            100,
            CueKind::Sfx,
        );
        let marker = cue("marker", Anchor::Absolute { at_ms: 350 }, 0, CueKind::Pause);
        let image = cue(
            "image",
            Anchor::Absolute { at_ms: 2000 },
            300,
            CueKind::Image,
        );
        let t = resolve(&project(vec![hit, marker, speech, image])).unwrap();
        assert_eq!(
            t.cues.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            vec!["speech", "hit", "marker", "image"]
        );
        assert_eq!((t.cues[1].start_ms, t.cues[1].end_ms), (350, 450));
        assert_eq!((t.audio_duration_ms, t.total_duration_ms), (1100, 2300));
    }

    #[test]
    fn rejects_missing_invalid_and_duplicate_references() {
        let missing = cue(
            "a",
            Anchor::CueEnd {
                cue: "b".into(),
                offset_ms: 0,
            },
            1,
            CueKind::Sfx,
        );
        assert_eq!(
            resolve(&project(vec![missing])).unwrap_err().code,
            "missing_cue"
        );
        let a = cue("a", Anchor::Absolute { at_ms: 0 }, 1, CueKind::Speech);
        let word = cue(
            "b",
            Anchor::Word {
                cue: "a".into(),
                word: "missing".into(),
                offset_ms: 0,
            },
            1,
            CueKind::Sfx,
        );
        assert_eq!(
            resolve(&project(vec![a, word])).unwrap_err().code,
            "missing_word_mark"
        );
        let a = cue("a", Anchor::Absolute { at_ms: 0 }, 1, CueKind::Speech);
        let duplicate = cue("a", Anchor::Absolute { at_ms: 0 }, 1, CueKind::Speech);
        assert_eq!(
            resolve(&project(vec![a, duplicate])).unwrap_err().code,
            "duplicate_cue_id"
        );
        let mut bad_mark = cue("a", Anchor::Absolute { at_ms: 0 }, 1, CueKind::Speech);
        bad_mark.word_marks_ms.insert("word".into(), 2);
        assert_eq!(
            resolve(&project(vec![bad_mark])).unwrap_err().code,
            "word_mark_out_of_range"
        );
        let mut empty_mark = cue("a", Anchor::Absolute { at_ms: 0 }, 1, CueKind::Speech);
        empty_mark.word_marks_ms.insert(" ".into(), 0);
        assert_eq!(
            resolve(&project(vec![empty_mark])).unwrap_err().code,
            "empty_word_mark"
        );
    }

    #[test]
    fn identifies_actual_cycle_instead_of_dependent() {
        let make = |id: &str, parent: &str| {
            cue(
                id,
                Anchor::CueStart {
                    cue: parent.into(),
                    offset_ms: 0,
                },
                1,
                CueKind::Sfx,
            )
        };
        let e = resolve(&project(vec![
            make("outside", "a"),
            make("a", "b"),
            make("b", "a"),
        ]))
        .unwrap_err();
        assert_eq!(e.code, "anchor_cycle");
        assert!(matches!(e.cue_id.as_deref(), Some("a" | "b")));
    }

    #[test]
    fn offsets_and_ends_are_checked_at_boundaries() {
        let base = cue("base", Anchor::Absolute { at_ms: 0 }, 0, CueKind::Pause);
        let negative = cue(
            "negative",
            Anchor::CueStart {
                cue: "base".into(),
                offset_ms: i64::MIN,
            },
            0,
            CueKind::Sfx,
        );
        assert_eq!(
            resolve(&project(vec![base, negative])).unwrap_err().code,
            "negative_position"
        );
        let base = cue(
            "base",
            Anchor::Absolute { at_ms: u64::MAX },
            0,
            CueKind::Pause,
        );
        let overflow = cue(
            "overflow",
            Anchor::CueStart {
                cue: "base".into(),
                offset_ms: 1,
            },
            0,
            CueKind::Sfx,
        );
        assert_eq!(
            resolve(&project(vec![base, overflow])).unwrap_err().code,
            "time_overflow"
        );
        let end = cue("end", Anchor::Absolute { at_ms: u64::MAX }, 1, CueKind::Sfx);
        assert_eq!(
            resolve(&project(vec![end])).unwrap_err().code,
            "time_overflow"
        );
    }

    #[test]
    fn rejects_unsupported_schema_and_empty_id() {
        let mut p = project(vec![]);
        p.schema_version = 2;
        assert_eq!(resolve(&p).unwrap_err().code, "unsupported_schema_version");
        p.schema_version = 1;
        p.episode_id = " ".into();
        assert_eq!(resolve(&p).unwrap_err().code, "empty_episode_id");
        assert_eq!(
            resolve(&project(vec![cue(
                " ",
                Anchor::Absolute { at_ms: 0 },
                0,
                CueKind::Pause
            )]))
            .unwrap_err()
            .code,
            "empty_cue_id"
        );
    }
}
