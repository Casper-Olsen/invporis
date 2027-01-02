use anyhow::anyhow;
use directories::ProjectDirs;
use std::path::PathBuf;

pub fn config_directory() -> Result<PathBuf, anyhow::Error> {
    project_directories()
        .map(|p| p.config_dir().to_path_buf())
        .ok_or_else(|| anyhow!("Could not determine config directory"))
}

pub fn data_directory() -> Result<PathBuf, anyhow::Error> {
    project_directories()
        .map(|p| p.data_dir().to_path_buf())
        .ok_or_else(|| anyhow!("Could not determine data directory"))
}

fn project_directories() -> Option<ProjectDirs> {
    ProjectDirs::from("io", "casperolsen", "invporis")
}
