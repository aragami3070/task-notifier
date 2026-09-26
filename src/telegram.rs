use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use reqwest::blocking::Client;
use serde_json::{Value, json};

use crate::daily::{Daily, DailySnapshot, Priority, ScheduledTask, parse_backlog};

const API_URL: &str = "https://api.telegram.org";
const POLL_TIMEOUT_SECONDS: u64 = 25;
const MESSAGE_LIMIT: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BotCommand {
    Start,
    Pull,
    Backlog,
}

pub(crate) struct PollResult {
    pub(crate) next_offset: Option<i64>,
    pub(crate) commands: Vec<BotCommand>,
}

pub(crate) struct TelegramClient {
    client: Client,
    base_url: String,
    token: String,
    chat_id: i64,
}

impl TelegramClient {
    pub(crate) fn try_new(token: String, chat_id: i64) -> Result<Self> {
        Self::try_new_at(token, chat_id, API_URL)
    }

    #[cfg(test)]
    pub(crate) fn try_new_for_test(token: String, chat_id: i64, base_url: &str) -> Result<Self> {
        Self::try_new_at(token, chat_id, base_url)
    }

    fn try_new_at(token: String, chat_id: i64, base_url: &str) -> Result<Self> {
        ensure!(!token.is_empty(), "токен Telegram не задан");
        ensure!(chat_id > 0, "ID личного чата должен быть положительным");
        let client = Client::builder()
            .timeout(Duration::from_secs(POLL_TIMEOUT_SECONDS + 15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("не удалось создать HTTP-клиент Telegram")?;
        Ok(Self {
            client,
            base_url: base_url.trim_end_matches('/').to_owned(),
            token,
            chat_id,
        })
    }

    pub(crate) fn send_message(&self, text: &str) -> Result<()> {
        ensure!(!text.is_empty(), "нельзя отправить пустое сообщение");
        ensure!(
            text.chars().count() <= MESSAGE_LIMIT,
            "сообщение длиннее лимита Telegram в {MESSAGE_LIMIT} символов"
        );
        let result = self.request(
            "sendMessage",
            json!({"chat_id": self.chat_id, "text": text}),
        )?;
        ensure!(
            result.is_object(),
            "Telegram вернул sendMessage без сообщения"
        );
        Ok(())
    }

    pub(crate) fn poll_commands(&self, offset: Option<i64>, timeout: u64) -> Result<PollResult> {
        ensure!(
            timeout <= POLL_TIMEOUT_SECONDS,
            "слишком долгое ожидание обновлений"
        );
        let mut payload = json!({
            "timeout": timeout,
            "allowed_updates": ["message"]
        });
        if let Some(offset) = offset {
            payload["offset"] = json!(offset);
        }
        let response = self.request("getUpdates", payload)?;
        let updates = response
            .as_array()
            .context("Telegram вернул getUpdates без списка обновлений")?;
        let mut next_offset = offset;
        let mut commands = Vec::new();
        for update in updates {
            let id = update
                .get("update_id")
                .and_then(Value::as_i64)
                .context("Telegram вернул обновление без update_id")?;
            let after_id = id.checked_add(1).context("update_id переполнен")?;
            next_offset = Some(next_offset.map_or(after_id, |current| current.max(after_id)));

            let Some(message) = update.get("message") else {
                continue;
            };
            let chat = &message["chat"];
            if chat["id"].as_i64() != Some(self.chat_id) || chat["type"].as_str() != Some("private")
            {
                continue;
            }
            if let Some(command) = message["text"].as_str().and_then(parse_command) {
                commands.push(command);
            }
        }
        Ok(PollResult {
            next_offset,
            commands,
        })
    }

    fn request(&self, method: &str, payload: Value) -> Result<Value> {
        let url = format!("{}/bot{}/{method}", self.base_url, self.token);
        let response = self
            .client
            .post(url)
            .json(&payload)
            .send()
            .map_err(|error| {
                if error.is_timeout() {
                    anyhow::anyhow!("Telegram API {method}: истекло время ожидания")
                } else {
                    anyhow::anyhow!("Telegram API {method}: ошибка соединения")
                }
            })?;
        let status = response.status();
        let body: Value = response
            .json()
            .map_err(|_| anyhow::anyhow!("Telegram API {method}: неверный JSON в ответе"))?;
        if !status.is_success() || body["ok"].as_bool() != Some(true) {
            let code = body["error_code"]
                .as_i64()
                .unwrap_or(i64::from(status.as_u16()));
            bail!("Telegram API {method}: ошибка {code}");
        }
        body.get("result")
            .cloned()
            .with_context(|| format!("Telegram API {method}: в ответе нет result"))
    }
}

fn parse_command(text: &str) -> Option<BotCommand> {
    match text.split_whitespace().next()? {
        "/start" => Some(BotCommand::Start),
        "/pull" => Some(BotCommand::Pull),
        "/back_log" => Some(BotCommand::Backlog),
        _ => None,
    }
}

pub(crate) fn summary_text(snapshot: &DailySnapshot) -> Result<String> {
    match snapshot {
        DailySnapshot::Unloaded => bail!("дейлик ещё не загружен"),
        DailySnapshot::Missing { date } => Ok(format!("Дейлик на {date} не найден.")),
        DailySnapshot::Loaded { date, dailies } => {
            let mut message = format!("Задачи на {date}");
            let mut has_tasks = false;
            for priority in [Priority::Main, Priority::Quick, Priority::Other] {
                let tasks: Vec<_> = dailies.for_priority(priority).collect();
                if tasks.is_empty() {
                    continue;
                }
                has_tasks = true;
                message.push_str("\n\n");
                message.push_str(priority_label(priority));
                for task in tasks {
                    append_task(&mut message, task, 0);
                }
            }
            if !has_tasks {
                message.push_str("\nОткрытых задач нет.");
            }
            Ok(message)
        }
    }
}

pub(crate) fn backlog_text(contents: &str) -> Result<String> {
    let tasks = parse_backlog(contents)?;
    let mut message = String::from("Backlog на еженедельную рефлексию");
    if tasks.is_empty() {
        message.push_str("\nОткрытых задач нет.");
    }
    for task in &tasks {
        append_task(&mut message, task, 0);
    }
    Ok(message)
}

fn append_task(message: &mut String, task: &Daily, depth: usize) {
    message.push('\n');
    message.push_str(&"  ".repeat(depth));
    message.push_str("☐ ");
    message.push_str(&task.text);
    if let Some(time) = task.time {
        message.push_str(&format!(" ({time})"));
    }
    for child in &task.children {
        append_task(message, child, depth + 1);
    }
}

pub(crate) fn reminder_text(scheduled: &ScheduledTask<'_>) -> Result<String> {
    let task = scheduled.task;
    let time = task.time.context("у напоминания нет времени")?;
    let mut message = format!("⏰ {time} · {}", priority_label(task.priority));
    if !scheduled.parents.is_empty() {
        message.push('\n');
        message.push_str(
            &scheduled
                .parents
                .iter()
                .map(|parent| parent.text.as_str())
                .collect::<Vec<_>>()
                .join(" → "),
        );
    }
    message.push_str("\n☐ ");
    message.push_str(&task.text);
    Ok(message)
}

fn priority_label(priority: Priority) -> &'static str {
    match priority {
        Priority::Main => "Main",
        Priority::Quick => "Quick",
        Priority::Other => "Other",
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::{TcpListener, TcpStream},
        thread::{self, JoinHandle},
    };

    use anyhow::{Context, Result};
    use chrono::NaiveDate;
    use serde_json::{Value, json};

    use super::{
        BotCommand, TelegramClient, backlog_text, parse_command, reminder_text, summary_text,
    };
    use crate::daily::{Daily, DailySnapshot, DailyTime, Priority, TodayDailies};

    type RecordedRequests = Vec<(String, Value)>;
    type MockServer = JoinHandle<Result<RecordedRequests>>;

    fn mock_api(responses: Vec<Value>) -> Result<(String, MockServer)> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = format!("http://{}", listener.local_addr()?);
        let handle = thread::spawn(move || {
            let mut requests = Vec::new();
            for response in responses {
                let (mut stream, _) = listener.accept()?;
                requests.push(read_request(&mut stream)?);
                let body = response.to_string();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )?;
            }
            Ok(requests)
        });
        Ok((address, handle))
    }

    fn read_request(stream: &mut TcpStream) -> Result<(String, Value)> {
        let mut bytes = Vec::new();
        let mut buffer = [0_u8; 4096];
        let (body_start, content_length) = loop {
            let size = stream.read(&mut buffer)?;
            anyhow::ensure!(size > 0, "соединение закрыто до конца запроса");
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
            anyhow::ensure!(size > 0, "соединение закрыто до конца запроса");
            bytes.extend_from_slice(&buffer[..size]);
        }
        let first_line = std::str::from_utf8(&bytes)?
            .lines()
            .next()
            .context("нет строки запроса")?
            .to_owned();
        let body = serde_json::from_slice(&bytes[body_start..body_start + content_length])?;
        Ok((first_line, body))
    }

    fn test_date() -> Result<NaiveDate> {
        NaiveDate::from_ymd_opt(2026, 9, 14).context("неверная дата теста")
    }

    #[test]
    fn backlog_preserves_open_tasks_and_hierarchy_without_scheduling() -> Result<()> {
        let text = backlog_text(
            "---\n- [ ] YAML не задача\n---\n\n# Backlog\n\
             - [ ] Проект (20:30)\n  пояснение\n  - [ ] Первый шаг (25:90) (1:00)\n\
             - [x] Сделано\n  - [ ] Скрытый ребёнок\n\
             - [-] Снято\n  - [ ] Тоже скрыто\n\
             ## Другое\n- [ ] \n  - [ ] Под пустым родителем\n\
             - [ ] Последняя (9:00)\n",
        )?;
        assert_eq!(
            text,
            "Backlog на еженедельную рефлексию\n☐ Проект (20:30) пояснение\n  ☐ Первый шаг (25:90) (1:00)\n☐ Под пустым родителем\n☐ Последняя (9:00)"
        );
        assert_eq!(
            backlog_text("- [x] Готово\n")?,
            "Backlog на еженедельную рефлексию\nОткрытых задач нет."
        );
        assert!(backlog_text("---\ntags: []\n").is_err());
        Ok(())
    }

    #[test]
    fn sends_message_and_filters_commands_by_private_chat() -> Result<()> {
        let (url, server) = mock_api(vec![
            json!({"ok": true, "result": {"message_id": 1}}),
            json!({"ok": true, "result": [
                {"update_id": 10, "message": {"chat": {"id": 12, "type": "private"}, "text": "/pull"}},
                {"update_id": 11, "message": {"chat": {"id": 42, "type": "group"}, "text": "/pull"}},
                {"update_id": 12, "message": {"chat": {"id": 42, "type": "private"}, "text": "/start hello"}},
                {"update_id": 13, "message": {"chat": {"id": 42, "type": "private"}, "text": "/pull"}},
                {"update_id": 14, "message": {"chat": {"id": 12, "type": "private"}, "text": "/back_log"}},
                {"update_id": 15, "message": {"chat": {"id": 42, "type": "group"}, "text": "/back_log"}},
                {"update_id": 16, "message": {"chat": {"id": 42, "type": "private"}, "text": "/back_log"}}
            ]}),
        ])?;
        let client = TelegramClient::try_new_at("test-secret".to_owned(), 42, &url)?;
        client.send_message("☐ Проверить")?;
        let polled = client.poll_commands(Some(10), 1)?;
        assert_eq!(polled.next_offset, Some(17));
        assert_eq!(
            polled.commands,
            vec![BotCommand::Start, BotCommand::Pull, BotCommand::Backlog]
        );

        let requests = server
            .join()
            .map_err(|_| anyhow::anyhow!("сервер упал"))??;
        assert!(requests[0].0.contains("/bottest-secret/sendMessage"));
        assert_eq!(requests[0].1["chat_id"], 42);
        assert_eq!(requests[0].1["text"], "☐ Проверить");
        assert_eq!(requests[1].1["offset"], 10);
        assert_eq!(requests[1].1["timeout"], 1);
        Ok(())
    }

    #[test]
    fn telegram_error_does_not_expose_token() -> Result<()> {
        let (url, server) = mock_api(vec![json!({
            "ok": false,
            "error_code": 403,
            "description": "Forbidden"
        })])?;
        let client = TelegramClient::try_new_at("test-secret".to_owned(), 42, &url)?;
        let error = client.send_message("hi").unwrap_err().to_string();
        assert!(error.contains("403"));
        assert!(!error.contains("test-secret"));
        server
            .join()
            .map_err(|_| anyhow::anyhow!("сервер упал"))??;
        Ok(())
    }

    #[test]
    fn formats_summary_and_nested_reminder() -> Result<()> {
        let child = Daily {
            text: "Созвон".to_owned(),
            time: Some(DailyTime::try_new(12, 0)?),
            priority: Priority::Main,
            children: Vec::new(),
        };
        let parent = Daily {
            text: "Работа".to_owned(),
            time: None,
            priority: Priority::Main,
            children: vec![child],
        };
        let snapshot = DailySnapshot::Loaded {
            date: test_date()?,
            dailies: TodayDailies::new(vec![parent]),
        };
        let summary = summary_text(&snapshot)?;
        assert!(summary.contains("Main\n☐ Работа\n  ☐ Созвон (12:00)"));
        let DailySnapshot::Loaded { dailies, .. } = &snapshot else {
            anyhow::bail!("ожидался загруженный дейлик");
        };
        let scheduled = dailies.due_by(DailyTime::try_new(12, 0)?);
        assert_eq!(
            reminder_text(&scheduled[0])?,
            "⏰ 12:00 · Main\nРабота\n☐ Созвон"
        );
        assert_eq!(
            summary_text(&DailySnapshot::Missing { date: test_date()? })?,
            "Дейлик на 2026-09-14 не найден."
        );
        Ok(())
    }

    #[test]
    fn parses_only_supported_commands() {
        assert_eq!(parse_command("/pull"), Some(BotCommand::Pull));
        assert_eq!(parse_command("/back_log"), Some(BotCommand::Backlog));
        assert_eq!(parse_command("/start argument"), Some(BotCommand::Start));
        assert_eq!(parse_command("/unknown"), None);
        assert_eq!(parse_command("hello"), None);
    }
}
