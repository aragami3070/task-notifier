use anyhow::Result;
use chrono::{DateTime, Datelike, NaiveDate, Timelike, Weekday};
use chrono_tz::Tz;

use crate::daily::DailyTime;

pub(crate) struct Tick {
    pub(crate) date: NaiveDate,
    pub(crate) time: DailyTime,
    pub(crate) minute: i64,
    pub(crate) pull_due: bool,
    pub(crate) summary_due: bool,
    pub(crate) backlog_date: Option<NaiveDate>,
    pub(crate) backlog_pull_date: Option<NaiveDate>,
}

impl Tick {
    pub(crate) fn at(now: DateTime<Tz>) -> Result<Self> {
        let saratov = now.with_timezone(&chrono_tz::Europe::Saratov);
        Ok(Self {
            date: now.date_naive(),
            time: DailyTime::try_new(now.hour() as u8, now.minute() as u8)?,
            minute: now.timestamp().div_euclid(60),
            pull_due: now.hour() >= 5,
            summary_due: now.hour() >= 6,
            backlog_date: (saratov.weekday() == Weekday::Sat && saratov.hour() >= 21)
                .then_some(saratov.date_naive()),
            backlog_pull_date: (saratov.weekday() == Weekday::Sat && saratov.hour() >= 20)
                .then_some(saratov.date_naive()),
        })
    }

    pub(crate) fn poll_timeout(now: DateTime<Tz>) -> u64 {
        u64::from(60 - now.second()).min(25)
    }
}

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use chrono::TimeZone;
    use chrono_tz::Europe::Saratov;

    use super::Tick;

    #[test]
    fn backlog_is_due_only_on_saturday_after_nine_in_saratov() -> Result<()> {
        for (day, hour, minute, due) in [
            (25, 21, 0, false),
            (26, 20, 59, false),
            (26, 21, 0, true),
            (26, 23, 59, true),
            (27, 0, 0, false),
            (27, 21, 0, false),
        ] {
            let now = Saratov
                .with_ymd_and_hms(2026, 9, day, hour, minute, 0)
                .single()
                .unwrap();
            let tick = Tick::at(now)?;
            assert_eq!(tick.backlog_date, due.then_some(now.date_naive()), "{now}");
            let in_another_timezone = Tick::at(now.with_timezone(&chrono_tz::UTC))?;
            assert_eq!(in_another_timezone.backlog_date, tick.backlog_date);
        }
        Ok(())
    }

    #[test]
    fn backlog_pull_is_due_from_saturday_eight_in_saratov() -> Result<()> {
        for (day, hour, minute, due) in [
            (25, 20, 0, false),
            (26, 19, 59, false),
            (26, 20, 0, true),
            (26, 21, 0, true),
            (26, 23, 59, true),
            (27, 0, 0, false),
        ] {
            let now = Saratov
                .with_ymd_and_hms(2026, 9, day, hour, minute, 0)
                .single()
                .unwrap();
            let tick = Tick::at(now)?;
            assert_eq!(
                tick.backlog_pull_date,
                due.then_some(now.date_naive()),
                "{now}"
            );
            assert_eq!(
                Tick::at(now.with_timezone(&chrono_tz::UTC))?.backlog_pull_date,
                tick.backlog_pull_date
            );
        }
        Ok(())
    }

    #[test]
    fn boundaries_and_date_rollover() -> Result<()> {
        let before = Saratov
            .with_ymd_and_hms(2026, 9, 14, 4, 59, 59)
            .single()
            .unwrap();
        let pull = Saratov
            .with_ymd_and_hms(2026, 9, 14, 5, 0, 0)
            .single()
            .unwrap();
        let summary = Saratov
            .with_ymd_and_hms(2026, 9, 14, 6, 0, 0)
            .single()
            .unwrap();
        let tomorrow = Saratov
            .with_ymd_and_hms(2026, 9, 15, 0, 0, 0)
            .single()
            .unwrap();
        let before = Tick::at(before)?;
        let pull = Tick::at(pull)?;
        let summary = Tick::at(summary)?;
        let tomorrow = Tick::at(tomorrow)?;
        assert!(!before.pull_due && !before.summary_due);
        assert!(pull.pull_due && !pull.summary_due);
        assert!(summary.pull_due && summary.summary_due);
        assert!(!tomorrow.pull_due && !tomorrow.summary_due);
        assert_ne!(summary.date, tomorrow.date);
        assert_eq!(
            Tick::poll_timeout(
                Saratov
                    .with_ymd_and_hms(2026, 9, 14, 4, 59, 59)
                    .single()
                    .unwrap()
            ),
            1
        );
        Ok(())
    }
}
