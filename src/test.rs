use std::{
    fs,
    io::{ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    process::Command,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use chrono::{TimeZone, Utc};
use chrono_tz::Europe::Saratov;
use serde_json::Value;

use super::{App, report_repository_startup_error, should_sync};
use crate::{
    daily::{DailySnapshot, DailyTime},
    repository::RepositoryClient,
    schedule::Tick,
    state::{AppState, ReminderKey},
    telegram::{BotCommand, TelegramClient},
};

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Result<Self> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = std::env::temp_dir().join(format!(
            "task-notifier-scenario-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn read_message(stream: &mut TcpStream) -> Result<String> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 4096];
    let (body_start, content_length) = loop {
        let size = stream.read(&mut buffer)?;
        ensure!(size > 0, "HTTP-запрос закрыт до заголовков");
        bytes.extend_from_slice(&buffer[..size]);
        if let Some(header_end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = std::str::from_utf8(&bytes[..header_end])?;
            let content_length = headers
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .and_then(|value| value.trim().parse::<usize>().ok())
                })
                .context("нет Content-Length")?;
            break (header_end + 4, content_length);
        }
    };
    while bytes.len() - body_start < content_length {
        let size = stream.read(&mut buffer)?;
        ensure!(size > 0, "HTTP-запрос закрыт до конца тела");
        bytes.extend_from_slice(&buffer[..size]);
    }
    let body: Value = serde_json::from_slice(&bytes[body_start..body_start + content_length])?;
    Ok(body["text"]
        .as_str()
        .context("в sendMessage нет текста")?
        .to_owned())
}

fn mock_telegram(
    expected_count: usize,
) -> Result<(String, thread::JoinHandle<Result<Vec<String>>>)> {
    mock_telegram_responses(vec![true; expected_count])
}

fn mock_telegram_responses(
    responses: Vec<bool>,
) -> Result<(String, thread::JoinHandle<Result<Vec<String>>>)> {
    let expected_count = responses.len();
    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let url = format!("http://{}", listener.local_addr()?);
    let server = thread::spawn(move || {
        let mut messages = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while messages.len() < expected_count {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    messages.push(read_message(&mut stream)?);
                    let response = if responses[messages.len() - 1] {
                        r#"{"ok":true,"result":{"message_id":1}}"#
                    } else {
                        r#"{"ok":false,"error_code":500}"#
                    };
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                        response.len()
                    )?;
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    ensure!(
                        Instant::now() < deadline,
                        "Telegram получил меньше {expected_count} сообщений"
                    );
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(messages)
    });
    Ok((url, server))
}

#[test]
fn failed_pull_still_sends_local_due_reminders_once() -> Result<()> {
    let dir = TestDir::new()?;
    let repository_path = dir.0.join("repository");
    let repository =
        RepositoryClient::try_new_for_test(env!("CARGO_MANIFEST_DIR"), repository_path.clone())?;
    let now = Utc::now().with_timezone(&Saratov);
    let tick = Tick::at(now)?;
    let dailies_dir = repository_path.join("dailies");
    fs::create_dir(&dailies_dir)?;
    fs::write(
        dailies_dir.join(format!("{}.md", tick.date)),
        "📝 Main tasks:\n- [ ] Первая (0:00)\n- [ ] Вторая (0:00)\n- [ ] Третья (0:00)\n",
    )?;
    let status = Command::new("git")
        .arg("-C")
        .arg(&repository_path)
        .args(["remote", "set-url", "origin"])
        .arg(dir.0.join("unavailable"))
        .status()?;
    ensure!(status.success(), "не удалось подготовить Git для теста");

    let (api_url, server) = mock_telegram(4)?;
    let telegram = TelegramClient::try_new_for_test("test-token".to_owned(), 42, &api_url)?;
    let mut state = AppState::try_new(
        repository,
        PathBuf::from("dailies"),
        dir.0.join("delivery.state"),
    )?;
    state.delivery_mut().mark_summary_sent(tick.date)?;
    if let Some(date) = tick.backlog_date {
        state.delivery_mut().mark_backlog_sent(date)?;
    }
    let mut app = App {
        state,
        telegram,
        timezone: Saratov,
        offset: None,
        last_tick: None,
        last_sync_attempt: None,
        last_pull_date: None,
        last_backlog_pull_date: None,
        has_synced: false,
        sync_error_notified: false,
        data_error_notified: false,
        backlog_error_notified: false,
        delivery_error_notified_date: None,
    };

    app.on_tick(&tick);
    app.on_tick(&tick);
    let messages = server
        .join()
        .map_err(|_| anyhow::anyhow!("сервер упал"))??;
    assert!(messages[0].contains("Git не обновился"));
    for (message, task) in messages[1..].iter().zip(["Первая", "Вторая", "Третья"])
    {
        assert!(message.contains("данные из локальной копии"), "{message}");
        assert!(message.contains(task), "{message}");
    }
    let DailySnapshot::Loaded { dailies, .. } = app.state.snapshot() else {
        anyhow::bail!("локальный дейлик не загружен");
    };
    let scheduled = dailies.due_by(DailyTime::try_new(0, 0)?);
    let keys = ReminderKey::for_tasks(tick.date, &scheduled)?;
    assert_eq!(keys.len(), 3);
    assert!(
        keys.iter()
            .all(|key| app.state.delivery().reminder_sent(key))
    );
    Ok(())
}

#[test]
fn startup_repository_error_is_sent_to_telegram() -> Result<()> {
    let dir = TestDir::new()?;
    let url = dir.0.join("credential-secret-repository");
    let url = url.to_string_lossy().into_owned();
    let error = RepositoryClient::try_new_for_test(&url, dir.0.join("repository"))
        .err()
        .context("ожидалась ошибка клонирования")?;
    let (api_url, server) = mock_telegram(1)?;
    let telegram = TelegramClient::try_new_for_test("test-token".to_owned(), 42, &api_url)?;

    report_repository_startup_error(&telegram, &error);

    let messages = server
        .join()
        .map_err(|_| anyhow::anyhow!("сервер упал"))??;
    assert!(messages[0].contains("Бот не запустился"));
    assert!(messages[0].contains("клонирование завершилось с кодом"));
    assert!(messages[0].contains("fatal:"));
    assert!(messages[0].contains("<DAILIES_REPO_URL>"));
    assert!(!messages[0].contains("credential-secret"));
    assert!(messages[0].contains("перезапустите контейнер"));
    Ok(())
}

fn backlog_app(dir: &TestDir, api_url: &str) -> Result<App> {
    let repository =
        RepositoryClient::try_new_for_test(env!("CARGO_MANIFEST_DIR"), dir.0.join("repository"))?;
    Ok(App {
        state: AppState::try_new(
            repository,
            PathBuf::from("dailies"),
            dir.0.join("delivery.state"),
        )?,
        telegram: TelegramClient::try_new_for_test("test-token".to_owned(), 42, api_url)?,
        timezone: Saratov,
        offset: None,
        last_tick: None,
        last_sync_attempt: None,
        last_pull_date: None,
        last_backlog_pull_date: None,
        has_synced: true,
        sync_error_notified: false,
        data_error_notified: false,
        backlog_error_notified: false,
        delivery_error_notified_date: None,
    })
}

fn backlog_tick(month: u32, day: u32, hour: u32) -> Result<Tick> {
    Tick::at(
        Saratov
            .with_ymd_and_hms(2026, month, day, hour, 0, 0)
            .single()
            .unwrap(),
    )
}

#[test]
fn backlog_command_repeats_on_request_without_changing_scheduled_delivery() -> Result<()> {
    let dir = TestDir::new()?;
    let (api_url, server) = mock_telegram(3)?;
    let mut app = backlog_app(&dir, &api_url)?;
    fs::write(
        dir.0.join("repository/back_log_tasks.md"),
        "- [ ] Проверить backlog",
    )?;
    let saturday = backlog_tick(9, 26, 21)?;
    app.handle_command(BotCommand::Backlog)?;
    assert!(!app.state.delivery().backlog_sent(saturday.date));
    app.process_backlog(&saturday)?;
    assert!(app.state.delivery().backlog_sent(saturday.date));
    app.handle_command(BotCommand::Backlog)?;
    let messages = server
        .join()
        .map_err(|_| anyhow::anyhow!("сервер упал"))??;
    assert_eq!(
        messages,
        vec![
            "Backlog на еженедельную рефлексию\n☐ Проверить backlog";
            3
        ]
    );
    Ok(())
}

#[test]
fn backlog_command_reports_missing_file_and_can_be_retried_with_stale_data() -> Result<()> {
    let dir = TestDir::new()?;
    let (api_url, server) = mock_telegram(2)?;
    let mut app = backlog_app(&dir, &api_url)?;
    app.has_synced = false;
    app.handle_command(BotCommand::Backlog)?;
    fs::write(
        dir.0.join("repository/back_log_tasks.md"),
        "- [ ] Локальная задача",
    )?;
    app.handle_command(BotCommand::Backlog)?;
    let messages = server
        .join()
        .map_err(|_| anyhow::anyhow!("сервер упал"))??;
    assert!(messages[0].contains("Не удалось прочитать или отправить back_log_tasks.md"));
    assert!(messages[1].contains("данные из локальной копии"));
    assert!(messages[1].contains("☐ Локальная задача"));
    Ok(())
}

#[test]
fn weekly_backlog_survives_restart_and_sends_updated_tasks_next_saturday() -> Result<()> {
    let dir = TestDir::new()?;
    let (api_url, server) = mock_telegram(2)?;
    let mut app = backlog_app(&dir, &api_url)?;
    let path = dir.0.join("repository/back_log_tasks.md");
    fs::write(&path, "- [ ] Первая\n  - [ ] Подзадача\n- [x] Закрытая\n")?;
    let saturday = backlog_tick(9, 26, 21)?;
    app.process_backlog(&backlog_tick(9, 26, 20)?)?;
    assert!(!app.state.delivery().backlog_sent(saturday.date));
    app.process_backlog(&saturday)?;
    app.process_backlog(&saturday)?;
    drop(app);

    let mut app = backlog_app(&dir, &api_url)?;
    app.process_backlog(&backlog_tick(9, 26, 23)?)?;
    app.state
        .delivery_mut()
        .ensure_day(backlog_tick(9, 27, 0)?.date)?;
    app.process_backlog(&backlog_tick(9, 27, 21)?)?;
    fs::write(&path, "- [x] Первая\n- [ ] Новая\n")?;
    let next_saturday = backlog_tick(10, 3, 21)?;
    app.process_backlog(&next_saturday)?;
    assert!(app.state.delivery().backlog_sent(next_saturday.date));
    let messages = server
        .join()
        .map_err(|_| anyhow::anyhow!("сервер упал"))??;
    assert_eq!(
        messages[0],
        "Backlog на еженедельную рефлексию\n☐ Первая\n  ☐ Подзадача"
    );
    assert_eq!(messages[1], "Backlog на еженедельную рефлексию\n☐ Новая");
    Ok(())
}

#[test]
fn backlog_read_and_delivery_failures_allow_retry_with_stale_data() -> Result<()> {
    let dir = TestDir::new()?;
    let (api_url, server) = mock_telegram_responses(vec![false, true])?;
    let mut app = backlog_app(&dir, &api_url)?;
    app.has_synced = false;
    let saturday = backlog_tick(9, 26, 21)?;
    assert!(app.process_backlog(&saturday).is_err());
    assert!(!app.state.delivery().backlog_sent(saturday.date));
    fs::write(
        dir.0.join("repository/back_log_tasks.md"),
        "- [ ] Локальная задача",
    )?;
    assert!(app.process_backlog(&saturday).is_err());
    assert!(!app.state.delivery().backlog_sent(saturday.date));
    app.process_backlog(&saturday)?;
    assert!(app.state.delivery().backlog_sent(saturday.date));
    let messages = server
        .join()
        .map_err(|_| anyhow::anyhow!("сервер упал"))??;
    assert_eq!(messages[0], messages[1]);
    assert!(messages[1].contains("данные из локальной копии"));
    assert!(messages[1].contains("☐ Локальная задача"));
    Ok(())
}

#[test]
fn broken_daily_does_not_block_weekly_backlog() -> Result<()> {
    let dir = TestDir::new()?;
    let (api_url, server) = mock_telegram(2)?;
    let mut app = backlog_app(&dir, &api_url)?;
    let saturday = backlog_tick(9, 26, 21)?;
    let dailies = dir.0.join("repository/dailies");
    fs::create_dir(&dailies)?;
    fs::write(
        dailies.join(format!("{}.md", saturday.date)),
        "📝 Main tasks:\n- [ ] Ошибка (25:00)",
    )?;
    fs::write(
        dir.0.join("repository/back_log_tasks.md"),
        "- [ ] Рефлексия",
    )?;
    app.process_day_logged(&saturday);
    app.process_day_logged(&saturday);
    assert!(app.state.delivery().backlog_sent(saturday.date));
    let messages = server
        .join()
        .map_err(|_| anyhow::anyhow!("сервер упал"))??;
    assert!(messages[0].contains("☐ Рефлексия"));
    assert!(messages[1].contains("Не удалось прочитать сегодняшний дейлик"));
    Ok(())
}

#[test]
fn saturday_pull_is_separate_from_morning_and_retries_without_blocking_backlog() -> Result<()> {
    let dir = TestDir::new()?;
    let (api_url, server) = mock_telegram(1)?;
    let mut app = backlog_app(&dir, &api_url)?;
    let repository_path = dir.0.join("repository");
    fs::create_dir(repository_path.join("dailies"))?;
    fs::write(
        repository_path.join("back_log_tasks.md"),
        "- [ ] Локальная задача",
    )?;
    let morning = backlog_tick(9, 26, 5)?;
    app.sync(&morning)?;
    assert_eq!(app.last_pull_date, Some(morning.date));
    assert_eq!(app.last_backlog_pull_date, None);
    let due = |app: &App, tick: &Tick| {
        should_sync(
            app.has_synced,
            app.last_pull_date,
            app.last_backlog_pull_date,
            tick,
        )
    };
    assert!(!due(&app, &backlog_tick(9, 26, 19)?));
    let evening = backlog_tick(9, 26, 20)?;
    assert!(due(&app, &evening));

    let status = Command::new("git")
        .arg("-C")
        .arg(&repository_path)
        .args(["remote", "set-url", "origin"])
        .arg(dir.0.join("unavailable"))
        .status()?;
    ensure!(status.success(), "не удалось подготовить origin");
    assert!(app.sync(&evening).is_err());
    assert_eq!(app.last_backlog_pull_date, None);
    assert!(due(&app, &evening));
    let nine = backlog_tick(9, 26, 21)?;
    app.process_backlog(&nine)?;
    let messages = server
        .join()
        .map_err(|_| anyhow::anyhow!("сервер упал"))??;
    assert!(messages[0].contains("данные из локальной копии"));
    assert!(messages[0].contains("Локальная задача"));

    let status = Command::new("git")
        .arg("-C")
        .arg(&repository_path)
        .args(["remote", "set-url", "origin", env!("CARGO_MANIFEST_DIR")])
        .status()?;
    ensure!(status.success(), "не удалось восстановить origin");
    app.sync(&nine)?;
    assert_eq!(app.last_backlog_pull_date, Some(nine.date));
    assert!(!due(&app, &nine));
    assert!(!due(&app, &backlog_tick(9, 26, 23)?));
    // Утренний pull следующей субботы не закрывает вечерний.
    app.sync(&backlog_tick(10, 3, 5)?)?;
    assert!(due(&app, &backlog_tick(10, 3, 20)?));
    Ok(())
}
