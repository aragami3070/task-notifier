use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{ErrorKind, Write},
    path::PathBuf,
};

use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;

use crate::{
    daily::{DailySnapshot, Priority, ScheduledTask},
    repository::RepositoryClient,
};

const STATE_VERSION: &str = "task-notifier-state-v3";

#[derive(Clone, Default)]
struct DeliveryData {
    date: Option<NaiveDate>,
    summary_sent: bool,
    missing_sent: bool,
    backlog_sent_date: Option<NaiveDate>,
    reminders: BTreeSet<String>,
}

pub(crate) struct DeliveryState {
    path: PathBuf,
    data: DeliveryData,
}

impl DeliveryState {
    pub(crate) fn try_open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let data = match fs::read_to_string(&path) {
            Ok(contents) => parse_state(&contents)
                .with_context(|| format!("не удалось разобрать {}", path.display()))?,
            Err(error) if error.kind() == ErrorKind::NotFound => DeliveryData::default(),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("не удалось прочитать {}", path.display()));
            }
        };
        log::info!(
            "Состояние отправок загружено: дата={:?}, напоминаний={}",
            data.date,
            data.reminders.len()
        );
        Ok(Self { path, data })
    }

    pub(crate) fn ensure_day(&mut self, date: NaiveDate) -> Result<()> {
        if self.data.date == Some(date) {
            return Ok(());
        }
        if let Some(previous) = self.data.date {
            log::info!("Пропускаем отправки за прошедшую дату {previous}");
        }
        let next = DeliveryData {
            date: Some(date),
            backlog_sent_date: self.data.backlog_sent_date,
            ..DeliveryData::default()
        };
        self.save(&next)?;
        self.data = next;
        Ok(())
    }

    pub(crate) fn summary_sent(&self, date: NaiveDate) -> bool {
        self.data.date == Some(date) && self.data.summary_sent
    }

    pub(crate) fn backlog_sent(&self, date: NaiveDate) -> bool {
        self.data.backlog_sent_date == Some(date)
    }

    pub(crate) fn mark_backlog_sent(&mut self, date: NaiveDate) -> Result<bool> {
        if self.backlog_sent(date) {
            return Ok(false);
        }
        if self.data.date.is_none() {
            self.ensure_day(date)?;
        }
        let mut next = self.data.clone();
        next.backlog_sent_date = Some(date);
        self.save(&next)?;
        self.data = next;
        log::debug!("Отмечена отправка backlog за {date}");
        Ok(true)
    }

    pub(crate) fn missing_sent(&self, date: NaiveDate) -> bool {
        self.data.date == Some(date) && self.data.missing_sent
    }

    pub(crate) fn mark_missing_sent(&mut self, date: NaiveDate) -> Result<bool> {
        self.ensure_day(date)?;
        if self.data.missing_sent || self.data.summary_sent {
            return Ok(false);
        }
        let mut next = self.data.clone();
        next.missing_sent = true;
        self.save(&next)?;
        self.data = next;
        log::debug!("Отмечено сообщение об отсутствующем дейлике за {date}");
        Ok(true)
    }

    pub(crate) fn mark_summary_sent(&mut self, date: NaiveDate) -> Result<bool> {
        self.ensure_day(date)?;
        if self.data.summary_sent {
            return Ok(false);
        }
        let mut next = self.data.clone();
        next.summary_sent = true;
        self.save(&next)?;
        self.data = next;
        log::debug!("Отмечена отправка утренней сводки за {date}");
        Ok(true)
    }

    pub(crate) fn reminder_sent(&self, key: &ReminderKey) -> bool {
        self.data.date == Some(key.date) && self.data.reminders.contains(&key.value)
    }

    pub(crate) fn mark_reminder_sent(&mut self, key: &ReminderKey) -> Result<bool> {
        self.ensure_day(key.date)?;
        if self.data.reminders.contains(&key.value) {
            return Ok(false);
        }
        let mut next = self.data.clone();
        next.reminders.insert(key.value.clone());
        self.save(&next)?;
        self.data = next;
        log::debug!("Отмечена отправка напоминания за {}", key.date);
        Ok(true)
    }

    fn save(&self, data: &DeliveryData) -> Result<()> {
        let date = data.date.context("нельзя сохранить состояние без даты")?;
        if let Some(parent) = self
            .path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
        {
            fs::create_dir_all(parent).with_context(|| {
                format!("не удалось создать папку состояния {}", parent.display())
            })?;
        }
        let temp = self.path.with_extension("tmp");
        let mut contents = format!(
            "{STATE_VERSION}\n{date}\n{}\n{}\n{}\n",
            if data.missing_sent { "1" } else { "0" },
            if data.summary_sent { "1" } else { "0" },
            data.backlog_sent_date
                .map_or_else(|| "-".to_owned(), |date| date.to_string())
        );
        for reminder in &data.reminders {
            contents.push_str(reminder);
            contents.push('\n');
        }

        let mut file = File::create(&temp)
            .with_context(|| format!("не удалось создать {}", temp.display()))?;
        file.write_all(contents.as_bytes())
            .with_context(|| format!("не удалось записать {}", temp.display()))?;
        file.sync_all()
            .with_context(|| format!("не удалось синхронизировать {}", temp.display()))?;
        fs::rename(&temp, &self.path).with_context(|| {
            format!(
                "не удалось заменить состояние {} файлом {}",
                self.path.display(),
                temp.display()
            )
        })?;
        Ok(())
    }
}

fn parse_state(contents: &str) -> Result<DeliveryData> {
    let mut lines = contents.lines();
    let version = lines.next();
    ensure!(
        matches!(version, Some(STATE_VERSION | "task-notifier-state-v2")),
        "неизвестная версия состояния"
    );
    let date = lines
        .next()
        .context("в состоянии нет даты")?
        .parse::<NaiveDate>()
        .context("в состоянии неверная дата")?;
    let missing_sent = match lines.next() {
        Some("0") => false,
        Some("1") => true,
        _ => anyhow::bail!("в состоянии неверная отметка отсутствия дейлика"),
    };
    let summary_sent = match lines.next() {
        Some("0") => false,
        Some("1") => true,
        _ => anyhow::bail!("в состоянии неверная отметка сводки"),
    };
    let backlog_sent_date = if version == Some(STATE_VERSION) {
        match lines.next().context("в состоянии нет отметки backlog")? {
            "-" => None,
            date => Some(
                date.parse::<NaiveDate>()
                    .context("в состоянии неверная дата backlog")?,
            ),
        }
    } else {
        None
    };
    let mut reminders = BTreeSet::new();
    for reminder in lines {
        ensure!(
            !reminder.is_empty()
                && reminder.len().is_multiple_of(2)
                && reminder.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "в состоянии неверный ключ напоминания"
        );
        reminders.insert(reminder.to_owned());
    }
    Ok(DeliveryData {
        date: Some(date),
        summary_sent,
        missing_sent,
        backlog_sent_date,
        reminders,
    })
}

pub(crate) struct ReminderKey {
    date: NaiveDate,
    value: String,
}

impl ReminderKey {
    pub(crate) fn for_tasks(date: NaiveDate, tasks: &[ScheduledTask<'_>]) -> Result<Vec<Self>> {
        let mut occurrences = BTreeMap::<String, usize>::new();
        tasks
            .iter()
            .map(|scheduled| {
                let base = reminder_identity(date, scheduled)?;
                let occurrence = occurrences.entry(base.clone()).or_default();
                let mut value = base;
                append_component(&mut value, &occurrence.to_string());
                *occurrence += 1;
                Ok(Self {
                    date,
                    value: hex_encode(value.as_bytes()),
                })
            })
            .collect()
    }
}

fn reminder_identity(date: NaiveDate, scheduled: &ScheduledTask<'_>) -> Result<String> {
    let time = scheduled.task.time.context("у напоминания нет времени")?;
    let priority = match scheduled.task.priority {
        Priority::Main => "main",
        Priority::Quick => "quick",
        Priority::Other => "other",
    };
    let mut value = String::new();
    append_component(&mut value, &date.to_string());
    append_component(&mut value, priority);
    append_component(&mut value, &time.to_string());
    for parent in &scheduled.parents {
        append_component(&mut value, &parent.text);
    }
    append_component(&mut value, &scheduled.task.text);
    Ok(value)
}

fn append_component(value: &mut String, component: &str) {
    value.push_str(&component.len().to_string());
    value.push(':');
    value.push_str(component);
}

fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(DIGITS[(byte >> 4) as usize] as char);
        encoded.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    encoded
}

pub(crate) struct AppState {
    repository: RepositoryClient,
    dailies_dir: PathBuf,
    snapshot: DailySnapshot,
    delivery: DeliveryState,
    last_pull_succeeded: bool,
}

impl AppState {
    pub(crate) fn try_new(
        repository: RepositoryClient,
        dailies_dir: PathBuf,
        state_path: impl Into<PathBuf>,
    ) -> Result<Self> {
        Ok(Self {
            repository,
            dailies_dir,
            snapshot: DailySnapshot::Unloaded,
            delivery: DeliveryState::try_open(state_path)?,
            last_pull_succeeded: false,
        })
    }

    pub(crate) fn sync(&mut self, date: NaiveDate) -> Result<()> {
        log::info!("Синхронизация репозитория для {date}");
        let pull_result = self
            .repository
            .pull()
            .context("не удалось обновить репозиторий");
        self.last_pull_succeeded = pull_result.is_ok();
        let local_result = self.reload_local(date);
        pull_result?;
        local_result?;
        log::info!("Репозиторий и дейлик за {date} обновлены");
        Ok(())
    }

    pub(crate) fn reload_local(&mut self, date: NaiveDate) -> Result<()> {
        self.snapshot = DailySnapshot::Unloaded;
        self.delivery.ensure_day(date)?;
        let dailies_dir = self.repository.path().join(&self.dailies_dir);
        self.snapshot.try_load(date, &dailies_dir)?;
        Ok(())
    }

    pub(crate) fn snapshot(&self) -> &DailySnapshot {
        &self.snapshot
    }

    pub(crate) fn read_backlog(&self) -> Result<String> {
        let path = self.repository.path().join("back_log_tasks.md");
        fs::read_to_string(&path)
            .with_context(|| format!("не удалось прочитать {}", path.display()))
    }

    pub(crate) fn last_pull_succeeded(&self) -> bool {
        self.last_pull_succeeded
    }

    pub(crate) fn delivery(&self) -> &DeliveryState {
        &self.delivery
    }

    pub(crate) fn delivery_mut(&mut self) -> &mut DeliveryState {
        &mut self.delivery
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    use anyhow::Result;
    use chrono::NaiveDate;

    use super::{DeliveryState, ReminderKey};
    use crate::daily::{Daily, DailyTime, Priority, ScheduledTask};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Result<Self> {
            let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
            let path = std::env::temp_dir().join(format!(
                "task-notifier-state-{}-{stamp}",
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

    fn date(year: i32, month: u32, day: u32) -> Result<NaiveDate> {
        NaiveDate::from_ymd_opt(year, month, day)
            .ok_or_else(|| anyhow::anyhow!("некорректная дата теста"))
    }

    #[test]
    fn sent_marks_survive_restart_and_reset_on_next_day() -> Result<()> {
        let dir = TestDir::new()?;
        let path = dir.0.join("delivery.state");
        let today = date(2026, 9, 14)?;
        let tomorrow = date(2026, 9, 15)?;
        let task = Daily {
            text: "Позвонить".to_owned(),
            time: Some(DailyTime::try_new(12, 0)?),
            priority: Priority::Main,
            children: Vec::new(),
        };
        let scheduled = [ScheduledTask {
            task: &task,
            parents: Vec::new(),
        }];
        let key = ReminderKey::for_tasks(today, &scheduled)?.remove(0);

        let mut state = DeliveryState::try_open(&path)?;
        assert!(!state.summary_sent(today));
        assert!(!state.missing_sent(today));
        assert!(!state.reminder_sent(&key));
        assert!(state.mark_missing_sent(today)?);
        assert!(!state.mark_missing_sent(today)?);
        assert!(state.mark_summary_sent(today)?);
        assert!(state.mark_reminder_sent(&key)?);
        assert!(!state.mark_summary_sent(today)?);
        assert!(!state.mark_reminder_sent(&key)?);
        drop(state);

        let mut reopened = DeliveryState::try_open(&path)?;
        assert!(reopened.summary_sent(today));
        assert!(reopened.missing_sent(today));
        assert!(reopened.reminder_sent(&key));
        reopened.ensure_day(tomorrow)?;
        assert!(!reopened.summary_sent(tomorrow));
        assert!(!reopened.missing_sent(tomorrow));
        assert!(!reopened.reminder_sent(&key));
        assert!(!DeliveryState::try_open(&path)?.summary_sent(tomorrow));
        Ok(())
    }

    #[test]
    fn reminder_keys_distinguish_identical_tasks_and_parent_paths() -> Result<()> {
        let today = date(2026, 9, 14)?;
        let parent_a = Daily {
            text: "Работа".to_owned(),
            time: None,
            priority: Priority::Main,
            children: Vec::new(),
        };
        let parent_b = Daily {
            text: "Дом".to_owned(),
            time: None,
            priority: Priority::Main,
            children: Vec::new(),
        };
        let task = Daily {
            text: "Звонок".to_owned(),
            time: Some(DailyTime::try_new(12, 0)?),
            priority: Priority::Main,
            children: Vec::new(),
        };
        let scheduled = [
            ScheduledTask {
                task: &task,
                parents: vec![&parent_a],
            },
            ScheduledTask {
                task: &task,
                parents: vec![&parent_a],
            },
            ScheduledTask {
                task: &task,
                parents: vec![&parent_b],
            },
        ];
        let keys = ReminderKey::for_tasks(today, &scheduled)?;
        assert_ne!(keys[0].value, keys[1].value);
        assert_ne!(keys[0].value, keys[2].value);
        assert_eq!(
            keys[0].value,
            ReminderKey::for_tasks(today, &scheduled)?[0].value
        );
        Ok(())
    }

    #[test]
    fn corrupted_state_is_rejected() -> Result<()> {
        let dir = TestDir::new()?;
        let path = dir.0.join("delivery.state");
        fs::write(&path, "bad version\n2026-09-14\n1\n")?;
        assert!(DeliveryState::try_open(&path).is_err());
        Ok(())
    }

    #[test]
    fn v2_marks_survive_migration_and_backlog_survives_day_change() -> Result<()> {
        let dir = TestDir::new()?;
        let path = dir.0.join("delivery.state");
        let saturday = date(2026, 9, 26)?;
        let sunday = date(2026, 9, 27)?;
        fs::write(&path, "task-notifier-state-v2\n2026-09-26\n1\n1\n6162\n")?;
        let key = ReminderKey {
            date: saturday,
            value: "6162".to_owned(),
        };
        let mut state = DeliveryState::try_open(&path)?;
        assert!(state.summary_sent(saturday));
        assert!(state.missing_sent(saturday));
        assert!(state.reminder_sent(&key));
        assert!(!state.backlog_sent(saturday));
        assert!(state.mark_backlog_sent(saturday)?);
        assert!(!state.mark_backlog_sent(saturday)?);
        let mut reopened = DeliveryState::try_open(&path)?;
        assert!(reopened.summary_sent(saturday));
        assert!(reopened.missing_sent(saturday));
        assert!(reopened.reminder_sent(&key));
        assert!(reopened.backlog_sent(saturday));
        reopened.ensure_day(sunday)?;
        let reopened = DeliveryState::try_open(&path)?;
        assert!(!reopened.summary_sent(sunday));
        assert!(reopened.backlog_sent(saturday));
        assert!(!reopened.backlog_sent(date(2026, 10, 3)?));
        Ok(())
    }
}
