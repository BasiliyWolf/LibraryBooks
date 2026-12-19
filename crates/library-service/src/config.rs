use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{net::SocketAddr, path::{Path, PathBuf}};

#[derive(Clone, Serialize, Deserialize)]
pub struct Config {
    pub listen: SocketAddr,
    pub token: String,
    pub library: PathBuf,
    pub database: PathBuf,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let config: Self = serde_json::from_slice(&std::fs::read(path).context("Create config.json using scripts/New-Config.ps1")?)?;
        ensure!(config.listen.ip().is_loopback(), "v0.1 permits loopback only; use a trusted HTTPS proxy in a later release");
        ensure!(config.token.len() >= 32, "API token must be at least 32 characters");
        ensure!(config.library.is_absolute() && config.database.is_absolute(), "Use absolute paths");
        std::fs::create_dir_all(&config.library)?;
        if let Some(parent) = config.database.parent() { std::fs::create_dir_all(parent)?; }
        Ok(config)
    }
}
