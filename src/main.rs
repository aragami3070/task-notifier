mod app;
mod config;
mod daily;
mod repository;
mod schedule;
mod state;
mod telegram;

use std::process::ExitCode;

use app::App;
use config::Config;

fn main() -> ExitCode {
    // Load .env before the logger so RUST_LOG works for local runs too.
    let config = Config::from_env();
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("warn,task_notifier=info"),
    )
    .format_timestamp_secs()
    .init();

    match config.and_then(App::try_new).and_then(App::run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            log::error!("Бот завершился с ошибкой: {error:#}");
            ExitCode::FAILURE
        }
    }
}
