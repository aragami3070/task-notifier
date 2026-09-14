mod app;
mod config;
mod daily;
mod repository;
mod schedule;
mod state;
mod telegram;

use anyhow::Result;
use app::App;
use config::Config;

fn main() -> Result<()> {
    let config = Config::from_env()?;
    App::try_new(config)?.run()
}
