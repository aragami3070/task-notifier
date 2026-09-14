use anyhow::Result;
use chrono::{DateTime, NaiveDate, Timelike};
use chrono_tz::Tz;

use crate::daily::DailyTime;

pub(crate) struct Tick {
    pub(crate) date: NaiveDate,
    pub(crate) time: DailyTime,
    pub(crate) minute: i64,
    pub(crate) pull_due: bool,
    pub(crate) summary_due: bool,
}

impl Tick {
    pub(crate) fn at(now: DateTime<Tz>) -> Result<Self> {
        Ok(Self {
            date: now.date_naive(),
            time: DailyTime::try_new(now.hour() as u8, now.minute() as u8)?,
            minute: now.timestamp().div_euclid(60),
            pull_due: now.hour() >= 5,
            summary_due: now.hour() >= 6,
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
