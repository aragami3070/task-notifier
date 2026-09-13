use std::{
    env, fmt,
    path::{Component, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use chrono_tz::Tz;

pub(crate) struct Config {
    pub(crate) telegram_bot_token: String,
    pub(crate) telegram_chat_id: i64,
    pub(crate) dailies_repo_url: String,
    pub(crate) dailies_dir: PathBuf,
    pub(crate) timezone: Tz,
}

impl Config {
    pub(crate) fn from_env() -> Result<Self> {
        load_dotenv()?;
        Self::from_lookup(|name| match env::var(name) {
            Ok(value) => Ok(Some(value)),
            Err(env::VarError::NotPresent) => Ok(None),
            Err(env::VarError::NotUnicode(_)) => bail!("{name} должен содержать текст в UTF-8"),
        })
    }

    fn from_lookup(mut lookup: impl FnMut(&'static str) -> Result<Option<String>>) -> Result<Self> {
        let telegram_bot_token = required(&mut lookup, "TELEGRAM_BOT_TOKEN")?;
        ensure!(
            !telegram_bot_token.chars().any(char::is_whitespace),
            "TELEGRAM_BOT_TOKEN не должен содержать пробельные символы"
        );

        let telegram_chat_id = required(&mut lookup, "TELEGRAM_CHAT_ID")?
            .parse::<i64>()
            .context("TELEGRAM_CHAT_ID должен быть целым числом")?;
        ensure!(
            telegram_chat_id > 0,
            "TELEGRAM_CHAT_ID должен быть положительным ID личного чата"
        );

        let dailies_repo_url = required(&mut lookup, "DAILIES_REPO_URL")?;

        let dailies_dir = PathBuf::from(required(&mut lookup, "DAILIES_DIR")?);
        ensure!(
            dailies_dir
                .components()
                .all(|component| matches!(component, Component::CurDir | Component::Normal(_))),
            "DAILIES_DIR должен быть относительным путём внутри репозитория"
        );

        let timezone = required(&mut lookup, "TZ")?
            .parse::<Tz>()
            .context("TZ должен быть существующим часовым поясом IANA, например Europe/Saratov")?;

        Ok(Self {
            telegram_bot_token,
            telegram_chat_id,
            dailies_repo_url,
            dailies_dir,
            timezone,
        })
    }
}

fn load_dotenv() -> Result<()> {
    match dotenvy::from_path(".env") {
        Ok(()) => Ok(()),
        Err(error) if error.not_found() => Ok(()),
        Err(dotenvy::Error::LineParse(..)) => bail!("ошибка синтаксиса .env"),
        Err(error) => Err(error).context("не удалось загрузить .env"),
    }
}

fn required(
    lookup: &mut impl FnMut(&'static str) -> Result<Option<String>>,
    name: &'static str,
) -> Result<String> {
    let value = lookup(name)?.with_context(|| format!("{name} не задана"))?;
    let value = value.trim();
    ensure!(!value.is_empty(), "{name} не может быть пустой");
    Ok(value.to_owned())
}

impl fmt::Debug for Config {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Config")
            .field(
                "telegram_bot_token_set",
                &!self.telegram_bot_token.is_empty(),
            )
            .field("telegram_chat_id", &self.telegram_chat_id)
            .field("dailies_repo_url_set", &!self.dailies_repo_url.is_empty())
            .field("dailies_dir", &self.dailies_dir)
            .field("timezone", &self.timezone)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use anyhow::{Result, anyhow};

    use super::Config;

    fn values() -> HashMap<&'static str, String> {
        HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "12345:secret".to_owned()),
            ("TELEGRAM_CHAT_ID", "123456789".to_owned()),
            (
                "DAILIES_REPO_URL",
                "git@github.com:owner/notes.git".to_owned(),
            ),
            ("DAILIES_DIR", "dailies".to_owned()),
            ("TZ", "Europe/Saratov".to_owned()),
        ])
    }

    fn load(values: &HashMap<&'static str, String>) -> Result<Config> {
        Config::from_lookup(|name| Ok(values.get(name).cloned()))
    }

    #[test]
    fn parses_all_variables() -> Result<()> {
        let config = load(&values())?;
        assert_eq!(config.telegram_bot_token, "12345:secret");
        assert_eq!(config.telegram_chat_id, 123456789);
        assert_eq!(config.dailies_repo_url, "git@github.com:owner/notes.git");
        assert_eq!(config.dailies_dir, std::path::Path::new("dailies"));
        assert_eq!(config.timezone.to_string(), "Europe/Saratov");
        Ok(())
    }

    #[test]
    fn trims_outer_whitespace() -> Result<()> {
        let mut vars = values();
        vars.insert("TELEGRAM_CHAT_ID", " 123456789 ".to_owned());
        vars.insert("DAILIES_DIR", " dailies ".to_owned());
        vars.insert("TZ", " Europe/Saratov ".to_owned());
        let config = load(&vars)?;
        assert_eq!(config.telegram_chat_id, 123456789);
        assert_eq!(config.dailies_dir, std::path::Path::new("dailies"));
        assert_eq!(config.timezone.to_string(), "Europe/Saratov");
        Ok(())
    }

    #[test]
    fn reports_each_missing_or_empty_variable() {
        for name in [
            "TELEGRAM_BOT_TOKEN",
            "TELEGRAM_CHAT_ID",
            "DAILIES_REPO_URL",
            "DAILIES_DIR",
            "TZ",
        ] {
            let mut vars = values();
            vars.remove(name);
            let error = load(&vars).unwrap_err();
            assert!(error.to_string().contains(name));

            vars.insert(name, "  ".to_owned());
            let error = load(&vars).unwrap_err();
            assert!(error.to_string().contains(name));
        }
    }

    #[test]
    fn rejects_invalid_chat_ids() {
        for value in ["abc", "0", "-100", "9223372036854775808"] {
            let mut vars = values();
            vars.insert("TELEGRAM_CHAT_ID", value.to_owned());
            let error = load(&vars).unwrap_err();
            assert!(error.to_string().contains("TELEGRAM_CHAT_ID"));
        }
    }

    #[test]
    fn rejects_invalid_timezone() {
        let mut vars = values();
        vars.insert("TZ", "Saratov".to_owned());
        let error = load(&vars).unwrap_err();
        assert!(error.to_string().contains("TZ"));
    }

    #[test]
    fn rejects_paths_outside_repository() {
        for path in ["/tmp/dailies", "../dailies", "dailies/../other"] {
            let mut vars = values();
            vars.insert("DAILIES_DIR", path.to_owned());
            let error = load(&vars).unwrap_err();
            assert!(error.to_string().contains("DAILIES_DIR"));
        }
    }

    #[test]
    fn rejects_token_with_inner_whitespace() {
        let mut vars = values();
        vars.insert("TELEGRAM_BOT_TOKEN", "12345:bad token".to_owned());
        let error = load(&vars).unwrap_err();
        assert!(error.to_string().contains("TELEGRAM_BOT_TOKEN"));
        assert!(!error.to_string().contains("12345:bad token"));
    }

    #[test]
    fn keeps_secrets_out_of_debug_output() -> Result<()> {
        let config = load(&values())?;
        let debug = format!("{config:?}");
        assert!(!debug.contains("12345:secret"));
        assert!(!debug.contains("git@github.com:owner/notes.git"));
        assert!(debug.contains("Europe/Saratov"));
        Ok(())
    }

    #[test]
    fn propagates_environment_lookup_errors() {
        let error =
            Config::from_lookup(|_| Err(anyhow!("неверная кодировка переменной"))).unwrap_err();
        assert!(error.to_string().contains("неверная кодировка"));
    }
}
