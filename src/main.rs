mod config;
mod daily;
mod repository;
mod state;

use anyhow::Result;
use config::Config;
use repository::RepositoryClient;

fn main() -> Result<()> {
    let config = Config::from_env()?;
    let repository = RepositoryClient::try_new(&config.dailies_repo_url)?;
    println!(
        "Локальная копия репозитория: {}",
        repository.path().display()
    );
    Ok(())
}
