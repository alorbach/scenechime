//! Read-only planning for replacing a song with a new duration.

use std::collections::HashMap;

use serde::Serialize;

use crate::model::{Anchor, CueKind, Project, SceneAnchor};
use crate::timeline::{TimelineError, resolve};

#[derive(Debug, Clone, Serialize)]
pub struct ReplacementPlan {
    pub song_id: String,
    pub old_song_start_ms: u64,
    pub old_song_end_ms: u64,
    pub old_song_duration_ms: u64,
    pub new_song_start_ms: u64,
    pub new_song_end_ms: u64,
    pub new_song_duration_ms: u64,
    pub duration_delta_ms: i128,
    pub old_audio_duration_ms: u64,
    pub new_audio_duration_ms: u64,
    pub old_total_duration_ms: u64,
    pub new_total_duration_ms: u64,
    /// Only cues whose start changes, in the project's original cue order.
    pub shifted: Vec<ShiftedCue>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ShiftedCue {
    pub id: String,
    pub kind: CueKind,
    pub old_start_ms: u64,
    pub old_end_ms: u64,
    pub new_start_ms: u64,
    pub new_end_ms: u64,
    pub delta_ms: i128,
}

fn error(code: &'static str, message: impl Into<String>, cue_id: &str) -> TimelineError {
    TimelineError {
        code,
        message: message.into(),
        cue_id: Some(cue_id.to_owned()),
        reference: None,
        word: None,
    }
}

/// Resolve the original and a modified clone, leaving the input unchanged.
/// Existing song word marks cannot describe a replacement recording. A word
/// anchor to the song therefore requires fresh marks before it can be planned.
pub fn plan_replacement(
    project: &Project,
    song_id: &str,
    duration_ms: u64,
) -> Result<ReplacementPlan, TimelineError> {
    // Validate the original first, including uniqueness, before matching IDs.
    let old = resolve(project)?;
    let song = project
        .cues
        .iter()
        .find(|c| c.id == song_id)
        .ok_or_else(|| {
            error(
                "unknown_song",
                format!("No cue with ID {song_id:?}"),
                song_id,
            )
        })?;
    if song.kind != CueKind::Song {
        return Err(error(
            "not_a_song",
            format!("Cue {song_id:?} is not a song"),
            song_id,
        ));
    }
    if duration_ms == 0 {
        return Err(error(
            "invalid_song_duration",
            "Replacement song duration must be greater than zero",
            song_id,
        ));
    }
    for cue in &project.cues {
        if let Anchor::Word {
            cue: referenced,
            word,
            ..
        } = &cue.start
        {
            if referenced == song_id {
                let mut err = error(
                    "replacement_word_marks_required",
                    format!(
                        "Cue {:?} depends on a word mark of the replaced song; fresh word marks are required",
                        cue.id
                    ),
                    &cue.id,
                );
                err.reference = Some(song_id.to_owned());
                err.word = Some(word.clone());
                return Err(err);
            }
        }
    }
    for scene in &project.scenes {
        if let SceneAnchor::Full(Anchor::Word { cue, word, .. }) = &scene.at {
            if cue == song_id {
                let mut err = error(
                    "replacement_word_marks_required",
                    "Scene depends on a word mark of the replaced song; fresh word marks are required",
                    &scene.id,
                );
                err.reference = Some(song_id.to_owned());
                err.word = Some(word.clone());
                return Err(err);
            }
        }
    }

    let mut updated = project.clone();
    let replacement = updated.cues.iter_mut().find(|c| c.id == song_id).unwrap();
    replacement.duration_ms = duration_ms;
    replacement.word_marks_ms.clear();
    let new = resolve(&updated)?;
    let old_by_id: HashMap<_, _> = old.cues.iter().map(|c| (c.id.as_str(), c)).collect();
    let new_by_id: HashMap<_, _> = new.cues.iter().map(|c| (c.id.as_str(), c)).collect();
    let old_song = old_by_id[song_id];
    let new_song = new_by_id[song_id];
    let mut shifted: Vec<ShiftedCue> = project
        .cues
        .iter()
        .filter_map(|cue| {
            let before = old_by_id[cue.id.as_str()];
            let after = new_by_id[cue.id.as_str()];
            (before.start_ms != after.start_ms).then(|| ShiftedCue {
                id: cue.id.clone(),
                kind: cue.kind,
                old_start_ms: before.start_ms,
                old_end_ms: before.end_ms,
                new_start_ms: after.start_ms,
                new_end_ms: after.end_ms,
                delta_ms: i128::from(after.start_ms) - i128::from(before.start_ms),
            })
        })
        .collect();
    for (before, after) in old.scenes.iter().zip(&new.scenes) {
        if before.start_ms != after.start_ms {
            shifted.push(ShiftedCue {
                id: before.id.clone(),
                kind: CueKind::Image,
                old_start_ms: before.start_ms,
                old_end_ms: before.start_ms,
                new_start_ms: after.start_ms,
                new_end_ms: after.start_ms,
                delta_ms: i128::from(after.start_ms) - i128::from(before.start_ms),
            });
        }
    }

    Ok(ReplacementPlan {
        song_id: song_id.to_owned(),
        old_song_start_ms: old_song.start_ms,
        old_song_end_ms: old_song.end_ms,
        old_song_duration_ms: song.duration_ms,
        new_song_start_ms: new_song.start_ms,
        new_song_end_ms: new_song.end_ms,
        new_song_duration_ms: duration_ms,
        duration_delta_ms: i128::from(duration_ms) - i128::from(song.duration_ms),
        old_audio_duration_ms: old.audio_duration_ms,
        new_audio_duration_ms: new.audio_duration_ms,
        old_total_duration_ms: old.total_duration_ms,
        new_total_duration_ms: new.total_duration_ms,
        shifted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Cue;
    use std::collections::BTreeMap;

    fn cue(id: &str, kind: CueKind, start: Anchor, duration_ms: u64) -> Cue {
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
            ..Cue::default()
        }
    }

    fn project() -> Project {
        Project {
            schema_version: 1,
            episode_id: "episode".into(),
            cues: vec![
                cue("song", CueKind::Song, Anchor::Absolute { at_ms: 100 }, 1000),
                cue(
                    "following",
                    CueKind::Speech,
                    Anchor::CueEnd {
                        cue: "song".into(),
                        offset_ms: 0,
                    },
                    400,
                ),
                cue(
                    "linked",
                    CueKind::Sfx,
                    Anchor::CueStart {
                        cue: "following".into(),
                        offset_ms: 100,
                    },
                    100,
                ),
                cue(
                    "fixed",
                    CueKind::Image,
                    Anchor::Absolute { at_ms: 3000 },
                    100,
                ),
            ],
            ..Project::default()
        }
    }

    #[test]
    fn reports_only_shifted_cues_and_preserves_input() {
        let p = project();
        let before = serde_json::to_value(&p).unwrap();
        let plan = plan_replacement(&p, "song", 1500).unwrap();
        assert_eq!(
            (
                plan.old_song_start_ms,
                plan.old_song_end_ms,
                plan.new_song_end_ms
            ),
            (100, 1100, 1600)
        );
        assert_eq!(plan.duration_delta_ms, 500);
        assert_eq!(
            (plan.old_audio_duration_ms, plan.new_audio_duration_ms),
            (1500, 2000)
        );
        assert_eq!(
            (plan.old_total_duration_ms, plan.new_total_duration_ms),
            (3100, 3100)
        );
        assert_eq!(
            plan.shifted
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            vec!["following", "linked"]
        );
        assert_eq!(
            (
                plan.shifted[0].old_start_ms,
                plan.shifted[0].new_start_ms,
                plan.shifted[0].new_end_ms,
                plan.shifted[0].delta_ms
            ),
            (1100, 1600, 2000, 500)
        );
        assert_eq!(serde_json::to_value(&p).unwrap(), before);
        serde_json::to_string(&plan).unwrap();
    }

    #[test]
    fn shortening_and_no_change_are_reported() {
        let p = project();
        let shortened = plan_replacement(&p, "song", 300).unwrap();
        assert_eq!(shortened.duration_delta_ms, -700);
        assert_eq!(shortened.shifted[0].delta_ms, -700);
        let unchanged = plan_replacement(&p, "song", 1000).unwrap();
        assert!(unchanged.shifted.is_empty());
    }

    #[test]
    fn validates_target_and_new_timeline() {
        let p = project();
        assert_eq!(
            plan_replacement(&p, "unknown", 1).unwrap_err().code,
            "unknown_song"
        );
        assert_eq!(
            plan_replacement(&p, "fixed", 1).unwrap_err().code,
            "not_a_song"
        );
        assert_eq!(
            plan_replacement(&p, "song", 0).unwrap_err().code,
            "invalid_song_duration"
        );
        assert_eq!(
            plan_replacement(&p, "song", u64::MAX).unwrap_err().code,
            "time_overflow"
        );
        let mut p = project();
        p.cues[1].start = Anchor::CueEnd {
            cue: "song".into(),
            offset_ms: -900,
        };
        assert_eq!(
            plan_replacement(&p, "song", 100).unwrap_err().code,
            "negative_position"
        );
    }

    #[test]
    fn replaced_song_marks_are_never_reused() {
        let mut p = project();
        p.cues[0].word_marks_ms.insert("chorus".into(), 900);
        // Unused old marks do not stop a shorter replacement.
        plan_replacement(&p, "song", 100).unwrap();
        p.cues[1].start = Anchor::Word {
            cue: "song".into(),
            word: "chorus".into(),
            offset_ms: 0,
        };
        let err = plan_replacement(&p, "song", 1500).unwrap_err();
        assert_eq!(err.code, "replacement_word_marks_required");
        assert_eq!(err.cue_id.as_deref(), Some("following"));
        assert_eq!(err.reference.as_deref(), Some("song"));
        assert_eq!(err.word.as_deref(), Some("chorus"));
    }
}
