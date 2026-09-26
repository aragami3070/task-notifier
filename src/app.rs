use std::{thread, time::Duration};

use anyhow::Result;
use chrono::{NaiveDate, Utc};
use chrono_tz::Tz;

use crate::{
    config::Config,
    daily::DailySnapshot,
    repository::RepositoryClient,
    schedule::Tick,
    state::{AppState, ReminderKey},
    telegram::{BotCommand, TelegramClient, backlog_text, reminder_text, summary_text},
};

const STALE_NOTE: &str = "⚠ Git не обновился; данные из локальной копии.\n";

pub(crate) struct App {
    state: AppState,
    telegram: TelegramClient,
    timezone: Tz,
    offset: Option<i64>,
    last_tick: Option<i64>,
    last_sync_attempt: Option<i64>,
    last_pull_date: Option<NaiveDate>,
    last_backlog_pull_date: Option<NaiveDate>,
    has_synced: bool,
    sync_error_notified: bool,
    data_error_notified: bool,
    backlog_error_notified: bool,
    delivery_error_notified_date: Option<NaiveDate>,
}

impl App {
    pub(crate) fn try_new(config: Config) -> Result<Self> {
        let telegram = TelegramClient::try_new(config.telegram_bot_token, config.telegram_chat_id)?;
        let repository = match RepositoryClient::try_new(&config.dailies_repo_url) {
            Ok(repository) => repository,
            Err(error) => {
                report_repository_startup_error(&telegram, &error);
                return Err(error);
            }
        };
        let state = AppState::try_new(repository, config.dailies_dir, "data/delivery.state")?;
        Ok(Self {
            state,
            telegram,
            timezone: config.timezone,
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
        })
    }

    pub(crate) fn run(mut self) -> Result<()> {
        log::info!("Бот запущен, часовой пояс: {}", self.timezone);
        loop {
            let now = Utc::now().with_timezone(&self.timezone);
            let tick = Tick::at(now)?;
            if self.last_tick != Some(tick.minute) {
                self.last_tick = Some(tick.minute);
                self.on_tick(&tick);
            }

            let timeout = Tick::poll_timeout(Utc::now().with_timezone(&self.timezone));
            match self.telegram.poll_commands(self.offset, timeout) {
                Ok(polled) => {
                    self.offset = polled.next_offset;
                    for command in polled.commands {
                        self.handle_command(command)?;
                    }
                }
                Err(error) => {
                    log::error!("Ошибка получения команд Telegram: {error:#}");
                    thread::sleep(Duration::from_secs(5));
                }
            }
        }
    }

    fn on_tick(&mut self, tick: &Tick) {
        if should_sync(
            self.has_synced,
            self.last_pull_date,
            self.last_backlog_pull_date,
            tick,
        ) && self.last_sync_attempt != Some(tick.minute)
        {
            self.last_sync_attempt = Some(tick.minute);
            if let Err(error) = self.sync(tick) {
                log::error!("Ошибка синхронизации: {error:#}");
                if !self.sync_error_notified {
                    self.sync_error_notified = self.notify_error(self.sync_failure_message());
                }
            } else {
                self.sync_error_notified = false;
            }
        }
        let current = match Tick::at(Utc::now().with_timezone(&self.timezone)) {
            Ok(current) => current,
            Err(error) => {
                log::error!("Не удалось определить текущее время: {error:#}");
                return;
            }
        };
        if current.date != tick.date {
            return;
        }
        self.process_day_logged(&current);
    }

    fn sync(&mut self, tick: &Tick) -> Result<()> {
        let result = self.state.sync(tick.date);
        self.has_synced = self.state.last_pull_succeeded();
        if self.has_synced && tick.pull_due {
            self.last_pull_date = Some(tick.date);
        }
        if self.has_synced
            && let Some(date) = tick.backlog_pull_date
        {
            self.last_backlog_pull_date = Some(date);
        }
        result
    }

    fn process_day_logged(&mut self, tick: &Tick) {
        match self.process_backlog(tick) {
            Ok(()) => self.backlog_error_notified = false,
            Err(error) => {
                log::error!("Ошибка еженедельной отправки backlog: {error:#}");
                if !self.backlog_error_notified {
                    self.backlog_error_notified = self.notify_error(
                        "Не удалось прочитать или отправить back_log_tasks.md для рефлексии. Подробности в логах.",
                    );
                }
            }
        }
        match self.process_day(tick) {
            Ok(()) => {
                self.data_error_notified = false;
                if self.has_synced {
                    self.sync_error_notified = false;
                }
            }
            Err(error) => {
                log::error!("Ошибка обработки дейлика за {}: {error:#}", tick.date);
                if !self.data_error_notified {
                    self.data_error_notified = self.notify_error(
                        "Не удалось прочитать сегодняшний дейлик. Подробности в логах.",
                    );
                }
            }
        }
    }

    fn process_backlog(&mut self, tick: &Tick) -> Result<()> {
        let Some(date) = tick.backlog_date else {
            return Ok(());
        };
        if self.state.delivery().backlog_sent(date) {
            return Ok(());
        }
        self.send_backlog()?;
        self.state.delivery_mut().mark_backlog_sent(date)?;
        log::info!("Backlog для рефлексии за {date} отправлен");
        Ok(())
    }

    fn send_backlog(&self) -> Result<()> {
        let contents = self.state.read_backlog()?;
        let text = self.with_freshness_note(backlog_text(&contents)?);
        self.telegram.send_message(&text)
    }

    fn process_day(&mut self, tick: &Tick) -> Result<()> {
        self.state.reload_local(tick.date)?;
        if tick.summary_due {
            self.send_summary_if_needed(tick);
        }
        let pending = self.pending_reminders(tick)?;
        if !pending.is_empty() {
            log::info!("Напоминаний к отправке за {}: {}", tick.date, pending.len());
        }
        for (key, text) in pending {
            if Utc::now().with_timezone(&self.timezone).date_naive() != tick.date {
                log::warn!("Дата изменилась во время отправки; старые напоминания пропущены");
                break;
            }
            match self.telegram.send_message(&text) {
                Ok(()) => match self.state.delivery_mut().mark_reminder_sent(&key) {
                    Ok(_) => log::info!("Напоминание отправлено за {}", tick.date),
                    Err(error) => self.report_delivery_error(tick.date, &error),
                },
                Err(error) => self.report_delivery_error(tick.date, &error),
            }
        }
        Ok(())
    }

    fn send_summary_if_needed(&mut self, tick: &Tick) {
        if Utc::now().with_timezone(&self.timezone).date_naive() != tick.date {
            return;
        }
        let missing = matches!(self.state.snapshot(), DailySnapshot::Missing { .. });
        if missing && !self.has_synced {
            return;
        }
        let delivery = self.state.delivery();
        let already_sent =
            delivery.summary_sent(tick.date) || (missing && delivery.missing_sent(tick.date));
        if already_sent {
            return;
        }
        let result = summary_text(self.state.snapshot())
            .map(|text| self.with_freshness_note(text))
            .and_then(|text| self.telegram.send_message(&text))
            .and_then(|()| {
                if missing {
                    self.state.delivery_mut().mark_missing_sent(tick.date)?;
                } else {
                    self.state.delivery_mut().mark_summary_sent(tick.date)?;
                }
                Ok(())
            });
        match result {
            Ok(()) => log::info!("Утренняя сводка за {} отправлена", tick.date),
            Err(error) => self.report_delivery_error(tick.date, &error),
        }
    }

    fn pending_reminders(&self, tick: &Tick) -> Result<Vec<(ReminderKey, String)>> {
        let DailySnapshot::Loaded { dailies, .. } = self.state.snapshot() else {
            return Ok(Vec::new());
        };
        let scheduled = dailies.due_by(tick.time);
        let keys = ReminderKey::for_tasks(tick.date, &scheduled)?;
        scheduled
            .iter()
            .zip(keys)
            .filter(|(_, key)| !self.state.delivery().reminder_sent(key))
            .map(|(task, key)| Ok((key, self.with_freshness_note(reminder_text(task)?))))
            .collect()
    }

    fn handle_command(&mut self, command: BotCommand) -> Result<()> {
        match command {
            BotCommand::Start => {
                if let Err(error) = self
                    .telegram
                    .send_message("Бот работает. /pull — обновить репозиторий. /back_log — показать backlog из локальной копии.")
                {
                    log::error!("Не удалось ответить на /start: {error:#}");
                }
            }
            BotCommand::Backlog => {
                match self.send_backlog() {
                    Ok(()) => log::info!("Backlog отправлен по команде /back_log"),
                    Err(error) => {
                        log::error!("Ошибка /back_log: {error:#}");
                        self.notify_error("Не удалось прочитать или отправить back_log_tasks.md. Подробности в логах.");
                    }
                }
            }
            BotCommand::Pull => {
                let tick = Tick::at(Utc::now().with_timezone(&self.timezone))?;
                self.last_sync_attempt = Some(tick.minute);
                match self.sync(&tick) {
                    Ok(()) => {
                        self.sync_error_notified = false;
                        if let Err(error) = self.telegram.send_message("Репозиторий обновлён.")
                        {
                            log::error!("Не удалось ответить на /pull: {error:#}");
                        }
                    }
                    Err(error) => {
                        log::error!("Ошибка /pull: {error:#}");
                        if !self.has_synced {
                            self.last_pull_date = None;
                        }
                        self.sync_error_notified = self.notify_error(self.sync_failure_message());
                    }
                }
                let current = Tick::at(Utc::now().with_timezone(&self.timezone))?;
                if current.date == tick.date {
                    self.process_day_logged(&current);
                }
            }
        }
        Ok(())
    }

    fn sync_failure_message(&self) -> &'static str {
        if self.has_synced {
            return "Git обновился, но сегодняшний дейлик не удалось прочитать. Подробности в логах.";
        }
        match self.state.snapshot() {
            DailySnapshot::Loaded { .. } => {
                "Git не обновился. Напоминания продолжатся из локальной копии. Подробности в логах."
            }
            DailySnapshot::Missing { .. } => {
                "Git не обновился, а сегодняшнего файла нет в локальной копии. Подробности в логах."
            }
            DailySnapshot::Unloaded => {
                "Не удалось обновить репозиторий или прочитать дейлик. Подробности в логах."
            }
        }
    }

    fn with_freshness_note(&self, text: String) -> String {
        if self.has_synced {
            text
        } else {
            format!("{STALE_NOTE}{text}")
        }
    }

    fn notify_error(&self, message: &str) -> bool {
        match self.telegram.send_message(message) {
            Ok(()) => true,
            Err(error) => {
                log::error!("Не удалось сообщить об ошибке в Telegram: {error:#}");
                false
            }
        }
    }

    fn report_delivery_error(&mut self, date: NaiveDate, error: &anyhow::Error) {
        log::error!("Не удалось отправить уведомление или сохранить отметку: {error:#}");
        if self.delivery_error_notified_date != Some(date)
            && self.notify_error("Не удалось отправить одно из уведомлений. Подробности в логах.")
        {
            self.delivery_error_notified_date = Some(date);
        }
    }
}

fn report_repository_startup_error(telegram: &TelegramClient, error: &anyhow::Error) {
    let message = format!(
        "Бот не запустился: не удалось подготовить локальный репозиторий.\n\
         Причина: {error:#}\n\
         Проверьте DAILIES_REPO_URL, доступ к репозиторию и origin в data/repository. \
         После исправления перезапустите контейнер."
    );
    log::error!("{message}");
    if let Err(send_error) = telegram.send_message(&message) {
        log::error!("Не удалось сообщить об ошибке запуска в Telegram: {send_error:#}");
    }
}

fn should_sync(
    has_synced: bool,
    last_pull_date: Option<NaiveDate>,
    last_backlog_pull_date: Option<NaiveDate>,
    tick: &Tick,
) -> bool {
    !has_synced
        || (tick.pull_due && last_pull_date != Some(tick.date))
        || tick
            .backlog_pull_date
            .is_some_and(|date| last_backlog_pull_date != Some(date))
}

#[cfg(test)]
#[path = "test.rs"]
mod test;

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use chrono::TimeZone;
    use chrono_tz::Europe::Saratov;

    use super::{Tick, should_sync};

    #[test]
    fn pulls_on_startup_and_once_after_five_each_day() -> Result<()> {
        let before = Tick::at(
            Saratov
                .with_ymd_and_hms(2026, 9, 14, 4, 59, 0)
                .single()
                .unwrap(),
        )?;
        let five = Tick::at(
            Saratov
                .with_ymd_and_hms(2026, 9, 14, 5, 0, 0)
                .single()
                .unwrap(),
        )?;
        let later = Tick::at(
            Saratov
                .with_ymd_and_hms(2026, 9, 14, 12, 0, 0)
                .single()
                .unwrap(),
        )?;
        let tomorrow = Tick::at(
            Saratov
                .with_ymd_and_hms(2026, 9, 15, 5, 0, 0)
                .single()
                .unwrap(),
        )?;
        assert!(should_sync(false, None, None, &before));
        assert!(!should_sync(true, None, None, &before));
        assert!(should_sync(true, None, None, &five));
        assert!(should_sync(false, None, None, &later));
        assert!(!should_sync(true, Some(five.date), None, &later));
        assert!(should_sync(true, Some(five.date), None, &tomorrow));
        Ok(())
    }
}
