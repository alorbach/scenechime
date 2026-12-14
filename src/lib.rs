use std::{fs, path::Path};

use serde::Serialize;

pub mod model;
pub mod probe;
pub mod replacement;
pub mod timeline;

use model::Project;

#[derive(Debug, Serialize)]
pub struct LoadError {
    pub code: &'static str,
    pub message: String,
}

pub fn load_project(path: &Path) -> Result<Project, LoadError> {
    let extension = path.extension().and_then(|value| value.to_str());
    let parse_json = match extension.map(str::to_ascii_lowercase).as_deref() {
        Some("json") => true,
        Some("yaml" | "yml") => false,
        _ => {
            return Err(LoadError {
                code: "unsupported_project_format",
                message: "Expected a .yaml, .yml or .json project file.".into(),
            });
        }
    };

    let source = fs::read_to_string(path).map_err(|error| LoadError {
        code: "project_read_failed",
        message: error.to_string(),
    })?;

    let project = if parse_json {
        serde_json::from_str(&source).map_err(|error| error.to_string())
    } else {
        serde_yaml_ng::from_str(&source).map_err(|error| error.to_string())
    };

    project.map_err(|message| LoadError {
        code: "project_parse_failed",
        message,
    })
}
