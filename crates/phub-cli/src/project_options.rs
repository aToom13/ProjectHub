//! Command-line access to the project catalog and local settings.

use std::io::{self, IsTerminal, Write};

use anyhow::{Result, bail};
use clap::{
    Args,
    builder::{PossibleValuesParser, TypedValueParser},
};
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    terminal,
};
use projecthub_core::{
    lifecycle::Hub,
    provisioning::{Base, Package},
    registry::ProjectEntry,
    terminal::{Emulator, Shell},
};
use serde::{Serialize, de::DeserializeOwned};
use zeroize::{Zeroize, Zeroizing};

use crate::Target;

#[derive(Args)]
pub(crate) struct ShellOptions {
    #[command(flatten)]
    pub(crate) target: Target,
    /// Run as container root
    #[arg(long, conflicts_with = "workspace")]
    pub(crate) root: bool,
    /// Open the project in the managed shell workspace with project switching
    #[arg(long)]
    pub(crate) workspace: bool,
    /// Use this terminal for this invocation
    #[arg(long, value_parser = emulator_parser())]
    pub(crate) terminal: Option<Emulator>,
}

#[derive(Args)]
pub(crate) struct LocalOptions {
    /// Set the project's preferred terminal
    #[arg(long, value_parser = emulator_parser())]
    terminal: Option<Emulator>,
    /// Set the project's interactive shell
    #[arg(long, value_parser = shell_parser())]
    shell: Option<Shell>,
    /// Ask for a new container root password without echoing it
    #[arg(long, conflicts_with = "clear_root_password")]
    set_root_password: bool,
    /// Allow container root access without a password
    #[arg(long)]
    clear_root_password: bool,
}

impl LocalOptions {
    pub(crate) fn password(&self) -> Result<Option<Zeroizing<String>>> {
        if !self.set_root_password {
            return Ok(None);
        }
        if !io::stdin().is_terminal() {
            bail!("Setting a root password requires an interactive terminal");
        }
        terminal::enable_raw_mode()?;
        let _restore = RestoreInput;
        let password = read_password("Root password: ")?;
        if *password != *read_password("Confirm root password: ")? {
            bail!("Root passwords do not match");
        }
        Ok(Some(password))
    }

    pub(crate) fn save(
        &self,
        hub: &Hub,
        entry: &ProjectEntry,
        password: Option<&str>,
    ) -> Result<()> {
        if password.is_some() || self.clear_root_password {
            hub.set_root_password(entry, password)?;
        }
        if self.terminal.is_some() || self.shell.is_some() {
            hub.set_terminal_preferences(entry, self.terminal, self.shell)?;
        }
        Ok(())
    }
}

pub(crate) fn value_name(value: impl Serialize) -> Result<String> {
    Ok(serde_json::from_value(serde_json::to_value(value)?)?)
}

fn value_parser<T>(values: &[T]) -> impl TypedValueParser<Value = T>
where
    T: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
{
    let names: Vec<_> = values
        .iter()
        .filter_map(|value| value_name(value).ok())
        .collect();
    PossibleValuesParser::new(names)
        .try_map(|value| serde_json::from_value(serde_json::Value::String(value)))
}

pub(crate) fn base_parser() -> impl TypedValueParser<Value = Base> {
    value_parser(Base::ALL)
}

pub(crate) fn package_parser() -> impl TypedValueParser<Value = Package> {
    value_parser(Package::ALL)
}

pub(crate) fn default_package_parser() -> impl TypedValueParser<Value = Package> {
    value_parser(Package::DEVELOPMENT_DEFAULTS)
}

fn emulator_parser() -> impl TypedValueParser<Value = Emulator> {
    value_parser(&[Emulator::Integrated, Emulator::Foot, Emulator::Kitty])
}

fn shell_parser() -> impl TypedValueParser<Value = Shell> {
    value_parser(&[Shell::Auto, Shell::Bash, Shell::Fish, Shell::Sh])
}

struct RestoreInput;

impl Drop for RestoreInput {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
    }
}

fn read_password(label: &str) -> Result<Zeroizing<String>> {
    let mut out = io::stderr().lock();
    write!(out, "{label}")?;
    out.flush()?;
    let mut password = Zeroizing::new(String::with_capacity(255));
    loop {
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('c' | 'd')
                if key.code == KeyCode::Esc || key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                write!(out, "\r\n")?;
                bail!("Cancelled")
            }
            KeyCode::Enter => {
                write!(out, "\r\n")?;
                if password.is_empty() {
                    bail!("Enter a root password");
                }
                return Ok(password);
            }
            KeyCode::Backspace => {
                password.pop();
            }
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => password.zeroize(),
            KeyCode::Char(c)
                if !c.is_control()
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && password.len() + c.len_utf8() <= 255 =>
            {
                password.push(c);
            }
            _ => {}
        }
    }
}
