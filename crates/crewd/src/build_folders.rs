//! The project setting "Build folders to clone".

use std::path::{Component, Path};

use crew_core::build_folders;
use crew_core::ids::ProjectId;
use crew_proto::BuildFolders;

use crate::review::src;
use crate::service::{Reply, Service, blocking, json, log};

impl Service {
    pub(crate) async fn build_folders(&self, project: ProjectId) -> Reply {
        let (stored, chosen) = {
            let db = self.db();
            let stored = db.store.project(project).map_err(|e| e.to_string())?;
            let chosen = db.store.build_folders(project).map_err(|e| e.to_string())?;
            (stored, chosen)
        };
        let detected = blocking(move || {
            let found = stored.kind.repos().into_iter().flat_map(|repo| {
                build_folders::detect(&src(&stored, &repo))
                    .into_iter()
                    .map(move |f| match repo.as_str() {
                        "" => f,
                        repo => format!("{repo}/{f}"),
                    })
            });
            Ok::<_, String>(found.collect())
        })
        .await?;
        json(BuildFolders { detected, chosen })
    }

    pub(crate) fn set_build_folders(
        &self,
        project: ProjectId,
        folders: Option<Vec<String>>,
    ) -> Reply {
        let folders = match folders {
            Some(folders) => Some(normalised(&folders)?),
            None => None,
        };
        self.db()
            .store
            .set_build_folders(project, folders.as_deref())
            .map_err(|e| e.to_string())?;
        Ok(serde_json::Value::Null)
    }

    /// The list someone set for `project`, or `None` to clone what's detected.
    pub(crate) fn chosen_build_folders(&self, project: ProjectId) -> Option<Vec<String>> {
        self.db()
            .store
            .build_folders(project)
            .map_err(log)
            .ok()
            .flatten()
    }
}

/// What to clone from the repo at `dir`, `repo` being its path in the project.
pub(crate) fn for_repo(dir: &Path, chosen: Option<&[String]>, repo: &str) -> Vec<String> {
    match chosen {
        Some(chosen) => build_folders::in_repo(chosen, repo),
        None => build_folders::detect(dir),
    }
}

/// Trimmed, without empty lines, stray slashes or repeats, as git names them back.
fn normalised(folders: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for folder in folders.iter().map(|f| f.trim()).filter(|f| !f.is_empty()) {
        let parts: Option<Vec<_>> = (!folder.starts_with('/'))
            .then(|| {
                Path::new(folder)
                    .components()
                    .map(|c| match c {
                        Component::Normal(p) => Some(p.to_string_lossy()),
                        _ => None,
                    })
                    .collect()
            })
            .flatten();
        let Some(parts) = parts.filter(|p| !p.is_empty()) else {
            return Err(format!(
                "“{folder}” must be a folder inside the project, such as target or packages/web/node_modules."
            ));
        };
        let folder = parts.join("/");
        if !out.contains(&folder) {
            out.push(folder);
        }
    }
    Ok(out)
}
