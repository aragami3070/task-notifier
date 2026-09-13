mod config;

use anyhow::Result;
use config::Config;

fn main() -> Result<()> {
    let _config = Config::from_env()?;
    println!("Конфигурация проверена. Остальные компоненты бота пока не реализованы.");
    Ok(())
}
