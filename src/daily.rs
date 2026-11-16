use std::{fmt, fs, io::ErrorKind, path::Path};

use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;

type Mark = char;

type TaskText<'a> = &'a str;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Priority {
    Main,
    Quick,
    Other,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct DailyTime {
    hour: u8,
    minute: u8,
}

impl DailyTime {
    pub(crate) fn try_new(hour: u8, minute: u8) -> Result<Self> {
        ensure!(
            hour < 24 && minute < 60,
            "некорректное время {hour:02}:{minute:02}: часы должны быть 0..23, минуты 0..59"
        );
        Ok(Self { hour, minute })
    }
}

impl fmt::Display for DailyTime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:02}:{:02}", self.hour, self.minute)
    }
}

pub(crate) struct Daily {
    pub(crate) text: String,
    pub(crate) time: Option<DailyTime>,
    pub(crate) priority: Priority,
    pub(crate) children: Vec<Daily>,
}

impl Daily {
    fn try_new(mark: Mark, title: TaskText<'_>, priority: Priority) -> Result<Option<Self>> {
        if mark != ' ' {
            return Ok(None);
        }

        let (text, time) = Self::text_and_time(title)?;
        Ok(Some(Self {
            text,
            time,
            priority,
            children: Vec::new(),
        }))
    }

    fn append_line(&mut self, line: &str) -> Result<()> {
        let (text, time) = Self::text_and_time(line)?;
        if let Some(time) = time {
            ensure!(self.time.is_none(), "у задачи указано несколько времен");
            self.time = Some(time);
        }
        self.append_text(&text);
        Ok(())
    }

    fn append_text(&mut self, text: &str) {
        if !text.is_empty() {
            if !self.text.is_empty() {
                self.text.push(' ');
            }
            self.text.push_str(text);
        }
    }

    fn text_and_time(text: &str) -> Result<(String, Option<DailyTime>)> {
        let text = text.trim();
        let time_markers = text
            .split('(')
            .skip(1)
            .filter_map(|part| part.split_once(')'))
            .filter(|(raw_time, _)| Self::looks_like_time(raw_time))
            .count();
        ensure!(time_markers <= 1, "у задачи указано несколько времен");

        let Some((before_time, suffix)) = text.rsplit_once('(') else {
            return Ok((text.to_owned(), None));
        };
        let Some(raw_time) = suffix.strip_suffix(')') else {
            return Ok((text.to_owned(), None));
        };
        if !Self::looks_like_time(raw_time) {
            return Ok((text.to_owned(), None));
        }

        let (hour, minute) = raw_time
            .split_once(':')
            .context("у времени нет разделителя ':'")?;
        ensure!(
            (1..=2).contains(&hour.len())
                && minute.len() == 2
                && hour.bytes().all(|byte| byte.is_ascii_digit())
                && minute.bytes().all(|byte| byte.is_ascii_digit()),
            "некорректный формат времени ({raw_time}): ожидается (H:MM) или (HH:MM)"
        );
        let time = DailyTime::try_new(hour.parse()?, minute.parse()?)?;
        Ok((before_time.trim_end().to_owned(), Some(time)))
    }

    fn looks_like_time(raw_time: &str) -> bool {
        let Some((hour, _)) = raw_time.trim_start().split_once(':') else {
            return false;
        };
        !hour.is_empty() && hour.bytes().all(|byte| byte.is_ascii_digit())
    }

    fn earliest_time_in_branch(&self) -> Option<DailyTime> {
        self.children
            .iter()
            .filter_map(Self::earliest_time_in_branch)
            .chain(self.time)
            .min()
    }
}

pub(crate) struct TodayDailies {
    roots: Vec<Daily>,
}

pub(crate) struct ScheduledTask<'a> {
    pub(crate) task: &'a Daily,
    pub(crate) parents: Vec<&'a Daily>,
}

impl TodayDailies {
    pub(crate) fn new(mut roots: Vec<Daily>) -> Self {
        sort_tasks(&mut roots);
        Self { roots }
    }

    pub(crate) fn due_by(&self, time: DailyTime) -> Vec<ScheduledTask<'_>> {
        let mut found = Vec::new();
        collect_due(&self.roots, time, &mut Vec::new(), &mut found);
        found.sort_by_key(|scheduled| scheduled.task.time);
        found
    }

    pub(crate) fn for_priority(&self, priority: Priority) -> impl Iterator<Item = &Daily> {
        self.roots
            .iter()
            .filter(move |daily| daily.priority == priority)
    }
}

fn sort_tasks(tasks: &mut [Daily]) {
    for task in tasks.iter_mut() {
        sort_tasks(&mut task.children);
    }
    tasks.sort_by_key(|task| {
        let time = task.earliest_time_in_branch();
        (task.priority, time.is_none(), time)
    });
}

fn collect_due<'a>(
    tasks: &'a [Daily],
    time: DailyTime,
    parents: &mut Vec<&'a Daily>,
    found: &mut Vec<ScheduledTask<'a>>,
) {
    for task in tasks {
        if task.time.is_some_and(|scheduled| scheduled <= time) {
            found.push(ScheduledTask {
                task,
                parents: parents.clone(),
            });
        }
        parents.push(task);
        collect_due(&task.children, time, parents, found);
        parents.pop();
    }
}

pub(crate) enum DailySnapshot {
    Unloaded,
    Missing {
        date: NaiveDate,
    },
    Loaded {
        date: NaiveDate,
        dailies: TodayDailies,
    },
}

impl DailySnapshot {
    pub(crate) fn try_load(&mut self, date: NaiveDate, dailies_dir: &Path) -> Result<()> {
        *self = Self::Unloaded;
        ensure!(
            dailies_dir.is_dir(),
            "папка дейликов не найдена: {}",
            dailies_dir.display()
        );

        let path = dailies_dir.join(format!("{date}.md"));
        let contents = match fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                *self = Self::Missing { date };
                return Ok(());
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("не удалось прочитать {}", path.display()));
            }
        };

        let dailies = parse_document(&contents)
            .with_context(|| format!("не удалось разобрать {}", path.display()))?;
        *self = Self::Loaded { date, dailies };
        Ok(())
    }
}

fn section(line: &str) -> Option<Option<Priority>> {
    Some(
        match line.trim().strip_prefix("📝 ")?.trim_end_matches(':') {
            "Main tasks" => Some(Priority::Main),
            "Quick tasks" => Some(Priority::Quick),
            "Others tasks" => Some(Priority::Other),
            _ => None,
        },
    )
}

struct Checkbox<'a> {
    indent: usize,
    mark: Mark,
    title: TaskText<'a>,
}

fn checkbox(line: &str) -> Option<Checkbox<'_>> {
    let indent = line.len() - line.trim_start().len();
    let mut chars = line
        .trim_start()
        .strip_prefix("- [")
        .or_else(|| line.trim_start().strip_prefix("-["))?
        .chars();
    Some(Checkbox {
        indent,
        mark: chars.next()?,
        title: chars.as_str().strip_prefix(']')?.trim_start(),
    })
}

struct PendingTask {
    indent: usize,
    task: Option<Daily>,
}

fn finish_task(pending: &mut Vec<PendingTask>, roots: &mut Vec<Daily>) {
    let Some(task) = pending.pop().and_then(|entry| entry.task) else {
        return;
    };
    let target = match pending.last_mut() {
        Some(PendingTask {
            task: Some(parent), ..
        }) => &mut parent.children,
        Some(_) => return,
        None => roots,
    };
    if task.text.is_empty() {
        target.extend(task.children);
    } else {
        target.push(task);
    }
}

fn parse_document(contents: &str) -> Result<TodayDailies> {
    Ok(TodayDailies::new(parse_tasks(contents, false)?))
}

pub(crate) fn parse_backlog(contents: &str) -> Result<Vec<Daily>> {
    parse_tasks(contents, true)
}

fn parse_tasks(contents: &str, backlog: bool) -> Result<Vec<Daily>> {
    let mut roots = Vec::new();
    let mut priority = backlog.then_some(Priority::Other);
    let mut pending = Vec::<PendingTask>::new();
    let mut frontmatter = false;

    for (index, line) in contents.lines().enumerate() {
        if backlog && index == 0 && line.trim() == "---" {
            frontmatter = true;
            continue;
        }
        if frontmatter {
            if line.trim() == "---" {
                frontmatter = false;
            }
            continue;
        }
        if backlog && line.trim_start().starts_with('#') {
            while !pending.is_empty() {
                finish_task(&mut pending, &mut roots);
            }
            continue;
        }
        if let Some(next_priority) = section(line) {
            while !pending.is_empty() {
                finish_task(&mut pending, &mut roots);
            }
            if !backlog {
                priority = next_priority;
            }
            continue;
        }

        if let Some(checkbox) = checkbox(line) {
            while pending
                .last()
                .is_some_and(|entry| entry.indent >= checkbox.indent)
            {
                finish_task(&mut pending, &mut roots);
            }
            let task = priority
                .filter(|_| !pending.last().is_some_and(|entry| entry.task.is_none()))
                .map(|priority| {
                    if backlog {
                        Ok((checkbox.mark == ' ').then(|| Daily {
                            text: checkbox.title.trim().to_owned(),
                            time: None,
                            priority,
                            children: Vec::new(),
                        }))
                    } else {
                        Daily::try_new(checkbox.mark, checkbox.title, priority)
                    }
                })
                .transpose()
                .with_context(|| format!("ошибка в строке {}", index + 1))?
                .flatten();
            pending.push(PendingTask {
                indent: checkbox.indent,
                task,
            });
            continue;
        }

        if let Some(task) = pending.last_mut().and_then(|entry| entry.task.as_mut()) {
            if backlog {
                task.append_text(line.trim());
            } else {
                task.append_line(line)
                    .with_context(|| format!("ошибка в строке {}", index + 1))?;
            }
        }
    }

    while !pending.is_empty() {
        finish_task(&mut pending, &mut roots);
    }
    ensure!(!frontmatter, "не закрыт YAML-заголовок backlog");
    Ok(roots)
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

    use super::{DailySnapshot, DailyTime, Priority, TodayDailies, parse_document};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Result<Self> {
            let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
            let path = std::env::temp_dir().join(format!(
                "task-notifier-daily-{}-{stamp}",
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

    #[test]
    fn rejects_invalid_time() -> Result<()> {
        assert_eq!(
            DailyTime::try_new(23, 59)?,
            DailyTime {
                hour: 23,
                minute: 59
            }
        );
        let invalid_hour = DailyTime::try_new(24, 0).unwrap_err();
        assert!(invalid_hour.to_string().contains("24:00"));
        let invalid_minute = DailyTime::try_new(12, 60).unwrap_err();
        assert!(invalid_minute.to_string().contains("12:60"));
        Ok(())
    }

    fn sample_dailies() -> Result<TodayDailies> {
        parse_document(
            "📝 Main tasks:\n- [ ] без времени\n- [ ] созвон (12:00)\n- [ ] отчёт (9:20)\n📝 Quick tasks:\n- [ ] перерыв (9:20)\n📝 Others tasks:\n- [ ] письмо (12:00)\n",
        )
    }

    #[test]
    fn finds_overdue_tasks_in_time_order() -> Result<()> {
        let dailies = sample_dailies()?;
        assert!(dailies.due_by(DailyTime::try_new(9, 19)?).is_empty());
        assert_eq!(
            dailies
                .due_by(DailyTime::try_new(9, 20)?)
                .iter()
                .map(|scheduled| scheduled.task.text.as_str())
                .collect::<Vec<_>>(),
            ["отчёт", "перерыв"]
        );
        assert_eq!(
            dailies
                .due_by(DailyTime::try_new(12, 0)?)
                .iter()
                .map(|scheduled| scheduled.task.text.as_str())
                .collect::<Vec<_>>(),
            ["отчёт", "перерыв", "созвон", "письмо"]
        );
        Ok(())
    }

    #[test]
    fn groups_tasks_by_priority() -> Result<()> {
        let dailies = sample_dailies()?;

        assert_eq!(
            dailies
                .for_priority(Priority::Main)
                .map(|daily| daily.text.as_str())
                .collect::<Vec<_>>(),
            ["отчёт", "созвон", "без времени"]
        );
        assert_eq!(
            dailies
                .for_priority(Priority::Quick)
                .map(|daily| daily.text.as_str())
                .collect::<Vec<_>>(),
            ["перерыв"]
        );
        assert_eq!(
            dailies
                .for_priority(Priority::Other)
                .map(|daily| daily.text.as_str())
                .collect::<Vec<_>>(),
            ["письмо"]
        );
        Ok(())
    }

    #[test]
    fn parses_multiline_tasks_and_skips_other_sections() -> Result<()> {
        let contents = "\
---
tags:
  - daily-notes
---
📝 Main tasks:
- [ ] Родительская задача (project)
  подробности
  - [x] Готовая подзадача (8:00)
    строка готовой подзадачи
    - [ ] Открытая внутри готовой (7:00)
  - [ ] Вложенная задача (9:20)
    продолжение
📝 Quick tasks:
- [x] Готовая быстрая (10:00)
- [ ] Быстрая (12:00)
📝 Others tasks:
- [ ] Другая
- [ ]
📝 Unforeseen:
- [ ] Не учитывать (13:00)
📝 Thoughts|Ideas:
- [i] Тоже не учитывать
";
        let dailies = parse_document(contents)?;
        let main = dailies.for_priority(Priority::Main).collect::<Vec<_>>();
        assert_eq!(main.len(), 1);
        assert_eq!(main[0].text, "Родительская задача (project) подробности");
        assert_eq!(main[0].time, None);
        assert_eq!(main[0].children.len(), 1);
        assert_eq!(main[0].children[0].text, "Вложенная задача продолжение");
        assert_eq!(main[0].children[0].time, Some(DailyTime::try_new(9, 20)?));
        let scheduled = dailies.due_by(DailyTime::try_new(9, 20)?);
        assert_eq!(scheduled[0].parents[0].text, main[0].text);
        assert_eq!(scheduled[0].task.text, main[0].children[0].text);
        assert_eq!(
            dailies.due_by(DailyTime::try_new(12, 0)?)[1].task.text,
            "Быстрая"
        );
        assert_eq!(dailies.for_priority(Priority::Other).count(), 1);
        assert!(dailies.due_by(DailyTime::try_new(7, 0)?).is_empty());
        assert!(dailies.due_by(DailyTime::try_new(8, 0)?).is_empty());
        assert_eq!(dailies.due_by(DailyTime::try_new(13, 0)?).len(), 2);
        Ok(())
    }

    #[test]
    fn keeps_nested_branches_together() -> Result<()> {
        let contents = "📝 Main tasks:\n- [ ] Поздняя ветка\n  - [ ] Поздняя задача (12:00)\n- [ ] Ранняя ветка\n  - [ ] Ранняя задача (9:20)\n    - [ ] Глубокая задача (9:20)\n";
        let dailies = parse_document(contents)?;
        let main = dailies.for_priority(Priority::Main).collect::<Vec<_>>();
        assert_eq!(main.len(), 2);
        assert_eq!(main[0].text, "Ранняя ветка");
        assert_eq!(main[0].children[0].text, "Ранняя задача");
        assert_eq!(main[0].children[0].children[0].text, "Глубокая задача");
        assert_eq!(main[1].text, "Поздняя ветка");

        let scheduled = dailies.due_by(DailyTime::try_new(9, 20)?);
        assert_eq!(scheduled.len(), 2);
        assert_eq!(scheduled[0].task.text, "Ранняя задача");
        assert_eq!(scheduled[0].parents.len(), 1);
        assert_eq!(scheduled[0].parents[0].text, "Ранняя ветка");
        assert_eq!(scheduled[1].task.text, "Глубокая задача");
        assert_eq!(
            scheduled[1]
                .parents
                .iter()
                .map(|parent| parent.text.as_str())
                .collect::<Vec<_>>(),
            ["Ранняя ветка", "Ранняя задача"]
        );
        Ok(())
    }

    #[test]
    fn keeps_children_of_empty_checkbox() -> Result<()> {
        let dailies = parse_document("📝 Main tasks:\n- [ ]\n  - [ ] Дочерняя (9:20)\n")?;
        let main = dailies.for_priority(Priority::Main).collect::<Vec<_>>();
        assert_eq!(main.len(), 1);
        assert_eq!(main[0].text, "Дочерняя");
        assert!(
            dailies.due_by(DailyTime::try_new(9, 20)?)[0]
                .parents
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn reports_invalid_task_time() {
        for time in ["25:00", "12:6", "12:0x"] {
            let contents = format!("📝 Main tasks:\n- [ ] Задача ({time})\n");
            let error = parse_document(&contents).err().unwrap();
            let message = format!("{error:#}");
            assert!(message.contains("строке 2"), "{message}");
            assert!(message.contains(time), "{message}");
        }

        let contents = "📝 Main tasks:\n- [ ] Задача (9:20)\n  детали (12:00)\n";
        let error = parse_document(contents).err().unwrap();
        assert!(format!("{error:#}").contains("несколько времен"));
    }

    #[test]
    fn keeps_descriptive_time_in_parentheses() -> Result<()> {
        let contents = "📝 Main tasks:\n- [ ] Право: презентация к практике 19.11 + довести дз (3 часа, до 17:30) (14:00)\n- [ ] Другая задача (3 часа, до 17:30)\n";
        let dailies = parse_document(contents)?;
        let tasks = dailies.for_priority(Priority::Main).collect::<Vec<_>>();
        assert_eq!(tasks.len(), 2);
        assert_eq!(
            tasks[0].text,
            "Право: презентация к практике 19.11 + довести дз (3 часа, до 17:30)"
        );
        assert_eq!(tasks[0].time, Some(DailyTime::try_new(14, 0)?));
        assert_eq!(tasks[1].text, "Другая задача (3 часа, до 17:30)");
        assert_eq!(tasks[1].time, None);
        assert_eq!(dailies.due_by(DailyTime::try_new(14, 0)?).len(), 1);
        Ok(())
    }

    #[test]
    fn rejects_two_times_on_same_line() {
        let contents = "📝 Main tasks:\n- [ ] Созвон (9:20) (10:00)\n";
        let error = parse_document(contents).err().unwrap();
        let message = format!("{error:#}");
        assert!(message.contains("строке 2"), "{message}");
        assert!(message.contains("несколько времен"), "{message}");
    }

    #[test]
    fn reads_time_from_continuation_line() -> Result<()> {
        let contents = "📝 Main tasks:\n- [ ] Задача\n\n  детали (9:20)\n-[ ] Другая задача\n";
        let dailies = parse_document(contents)?;
        let scheduled = dailies.due_by(DailyTime::try_new(9, 20)?);
        assert_eq!(scheduled.len(), 1);
        assert_eq!(scheduled[0].task.text, "Задача детали");
        assert_eq!(dailies.for_priority(Priority::Main).count(), 2);
        Ok(())
    }

    #[test]
    fn parses_multiline_task_without_space_after_dash() -> Result<()> {
        let contents = "📝 Main tasks:\n  -[ ] Aboba aboba aboba\n  Aboba Aboba Aboba\n";
        let dailies = parse_document(contents)?;
        let tasks = dailies.for_priority(Priority::Main).collect::<Vec<_>>();

        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].text, "Aboba aboba aboba Aboba Aboba Aboba");
        assert_eq!(tasks[0].time, None);
        Ok(())
    }

    #[test]
    fn loads_file_and_reports_missing_file() -> Result<()> {
        let dir = TestDir::new()?;
        let path = dir.0.join("2026-09-13.md");
        fs::write(&path, "📝 Main tasks:\n- [ ] Задача (9:20)\n")?;
        let mut snapshot = DailySnapshot::Unloaded;
        let date = "2026-09-13".parse::<NaiveDate>()?;

        snapshot.try_load(date, &dir.0)?;
        match &snapshot {
            DailySnapshot::Loaded {
                date: loaded_date,
                dailies,
            } => {
                assert_eq!(loaded_date, &date);
                assert_eq!(dailies.due_by(DailyTime::try_new(9, 20)?).len(), 1);
            }
            _ => panic!("ожидался загруженный дейлик"),
        }

        fs::remove_file(&path)?;
        snapshot.try_load(date, &dir.0)?;
        assert!(
            matches!(snapshot, DailySnapshot::Missing { date: missing_date } if missing_date == date)
        );

        fs::write(&path, "📝 Main tasks:\n- [ ] Задача (24:00)\n")?;
        assert!(snapshot.try_load(date, &dir.0).is_err());
        assert!(matches!(snapshot, DailySnapshot::Unloaded));
        Ok(())
    }
}
