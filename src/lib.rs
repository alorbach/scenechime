use std::{fs, path::Path};

use serde::Serialize;

pub mod apply;
pub mod backup;
pub mod brief;
pub mod edits;
pub mod extra;
pub mod import;
pub mod mix;
pub mod model;
pub mod probe;
pub mod qa;
pub mod queue;
pub mod replacement;
pub mod sfx;
pub mod status;
pub mod timeline;
pub mod tts;
pub mod video;

use model::Project;

#[derive(Debug, Serialize)]
pub struct LoadError {
    pub code: &'static str,
    pub message: String,
}

pub fn load_project(path: &Path) -> Result<Project, LoadError> {
    let format = ProjectFormat::from_path(path)?;
    let source = fs::read_to_string(path).map_err(|error| LoadError {
        code: "project_read_failed",
        message: error.to_string(),
    })?;
    format.parse(&source)
}

#[derive(Clone, Copy)]
pub(crate) enum ProjectFormat {
    Json,
    Yaml,
}

impl ProjectFormat {
    pub(crate) fn from_path(path: &Path) -> Result<Self, LoadError> {
        let extension = path.extension().and_then(|value| value.to_str());
        match extension.map(str::to_ascii_lowercase).as_deref() {
            Some("json") => Ok(Self::Json),
            Some("yaml" | "yml") => Ok(Self::Yaml),
            _ => Err(LoadError {
                code: "unsupported_project_format",
                message: "Expected a .yaml, .yml or .json project file.".into(),
            }),
        }
    }

    pub(crate) fn parse(self, source: &str) -> Result<Project, LoadError> {
        let project = match self {
            Self::Json => serde_json::from_str(source).map_err(|error| error.to_string()),
            Self::Yaml => serde_yaml_ng::from_str(source).map_err(|error| error.to_string()),
        };
        project.map_err(|message| LoadError {
            code: "project_parse_failed",
            message,
        })
    }
}
