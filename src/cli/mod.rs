//! Command-line parsing facade.

pub(crate) mod help;
mod implementation;
mod run_flags;
pub(crate) mod sessions;
pub(crate) mod trust;

pub(crate) use implementation::*;

/// A required value can follow the flag or the first equals sign.
/// Presence and validity are separate so empty values reach the same setter.
struct Flag<'a> {
    name: &'a str,
    inline: Option<&'a str>,
}

impl<'a> Flag<'a> {
    fn parse(arg: &'a str) -> Self {
        match arg.split_once('=') {
            Some((name, value)) => Self {
                name,
                inline: Some(value),
            },
            None => Self {
                name: arg,
                inline: None,
            },
        }
    }

    fn value(
        &self,
        args: &mut impl Iterator<Item = &'a str>,
        expected: &str,
    ) -> anyhow::Result<&'a str> {
        self.inline
            .or_else(|| args.next())
            .ok_or_else(|| anyhow::anyhow!("{} requires {expected}", self.name))
    }
}

fn set_optional_string(slot: &mut Option<String>, flag: &str, value: &str) -> anyhow::Result<()> {
    if value.trim().is_empty() {
        anyhow::bail!("{flag} requires a non-empty value.");
    }
    if slot.replace(value.to_string()).is_some() {
        anyhow::bail!("{flag} can only be provided once.");
    }
    Ok(())
}
