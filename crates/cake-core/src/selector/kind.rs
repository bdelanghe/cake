use anyhow::{Result, ensure};
use regex::Regex;
use serde::Deserialize;

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Kind {
    Fn,
    Struct,
    Enum,
    Trait,
    Const,
    Impl,
    Test,
    Table,
    Migration,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Scope {
    Crate(String),
    Module(String),
    Impl(String),
    Fn(String),
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Expect {
    One,
    Some,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct KindSelector {
    pub(super) kind: Kind,
    pub(super) name: Option<String>,
    #[serde(default, deserialize_with = "pattern")]
    pub(super) pattern: Option<Regex>,
    pub(super) of: Option<String>,
    #[serde(rename = "for")]
    pub(super) trait_name: Option<String>,
    #[serde(rename = "in", default)]
    pub(super) scopes: Vec<Scope>,
    expect: Option<Expect>,
    pub(super) creates: Option<String>,
    pub(super) alters: Option<String>,
}

fn pattern<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<Regex>, D::Error> {
    Option::<String>::deserialize(de)?
        .map(|s| Regex::new(&s).map_err(serde::de::Error::custom))
        .transpose()
}

impl KindSelector {
    pub(crate) fn read(value: &serde_json::Value) -> Result<Self> {
        let sel: Self = serde_json::from_value(value.clone())?;
        ensure!(
            sel.name.is_none() || sel.pattern.is_none(),
            "use either name or pattern"
        );
        ensure!(
            sel.kind == Kind::Impl || (sel.of.is_none() && sel.trait_name.is_none()),
            "of and for apply only to impl"
        );
        ensure!(
            matches!(sel.kind, Kind::Impl | Kind::Migration)
                || sel.name.is_some()
                || sel.pattern.is_some(),
            "a selector needs a name or pattern"
        );
        if sel.kind == Kind::Migration {
            ensure!(
                sel.name.is_none() && sel.pattern.is_none(),
                "migration uses creates or alters"
            );
            ensure!(
                sel.creates.is_some() != sel.alters.is_some(),
                "use either creates or alters"
            );
        } else {
            ensure!(
                sel.creates.is_none() && sel.alters.is_none(),
                "creates and alters apply only to migration"
            );
        }
        Ok(sel)
    }

    pub(crate) fn expects_one(&self) -> bool {
        match self.expect {
            Some(Expect::One) => true,
            Some(Expect::Some) => false,
            None => self.pattern.is_none(),
        }
    }

    pub(crate) fn crate_name(&self) -> Option<&str> {
        self.scopes.iter().find_map(|step| match step {
            Scope::Crate(name) => Some(name.as_str()),
            _ => None,
        })
    }

    pub(crate) fn is_sql(&self) -> bool {
        matches!(self.kind, Kind::Table | Kind::Migration)
    }

    pub(crate) fn accepts_sql_file(&self, stem: &str) -> bool {
        self.kind == Kind::Table
            || stem.to_ascii_lowercase().contains("migration")
            || stem.split_once(['_', '-']).is_some_and(|(version, _)| {
                !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit())
            })
    }

    pub(super) fn matches_name(&self, name: Option<&str>) -> bool {
        self.name
            .as_deref()
            .is_none_or(|wanted| name == Some(wanted))
            && self
                .pattern
                .as_ref()
                .is_none_or(|p| name.is_some_and(|n| p.is_match(n)))
    }
}
