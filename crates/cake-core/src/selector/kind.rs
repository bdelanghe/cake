use anyhow::{Result, ensure};
use regex::Regex;
use serde::Deserialize;
use tree_sitter::Node;

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Kind {
    Fn,
    Struct,
    Enum,
    Trait,
    Const,
    Impl,
    Class,
    Type,
    Interface,
    Module,
    Test,
    Table,
    Migration,
    Component,
    Route,
    Workflow,
    Section,
    Row,
    Item,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Scope {
    Crate(String),
    Package(String),
    Component(String),
    Module(String),
    Impl(String),
    Class(String),
    Fn(String),
    Doc(String),
    Section(String),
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
    pub(super) method: Option<String>,
    pub(super) route: Option<String>,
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
            matches!(sel.kind, Kind::Impl | Kind::Migration | Kind::Route)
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
        if sel.kind == Kind::Route {
            ensure!(
                matches!(
                    sel.method.as_deref(),
                    Some("get" | "post" | "put" | "delete" | "patch")
                ),
                "route requires method get, post, put, delete or patch"
            );
            ensure!(
                sel.name.is_none() && (sel.route.is_some() != sel.pattern.is_some()),
                "route uses either route or pattern"
            );
        } else {
            ensure!(
                sel.method.is_none() && sel.route.is_none(),
                "method and route apply only to route"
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

    pub(crate) fn package_name(&self) -> Option<&str> {
        self.scopes.iter().find_map(|step| match step {
            Scope::Package(name) => Some(name.as_str()),
            _ => None,
        })
    }

    /// The name this selector looks for, when any file it matches in holds that name verbatim:
    /// a Rust or TypeScript fn, struct, enum, trait, const, class, type or interface, or an impl's
    /// type, is matched by the identifier's own text. `None` for a pattern, and for every other kind: a test matches
    /// a title string that escapes can spell, and a module, component, workflow, route, table,
    /// migration or Markdown selector is matched by a path or a spelling of its own.
    pub(crate) fn name_in_text(&self) -> Option<&str> {
        match self.kind {
            Kind::Fn
            | Kind::Struct
            | Kind::Enum
            | Kind::Trait
            | Kind::Const
            | Kind::Impl
            | Kind::Class
            | Kind::Type
            | Kind::Interface => self.name.as_deref(),
            _ => None,
        }
    }

    pub(crate) fn is_route(&self) -> bool {
        self.kind == Kind::Route
    }

    pub(crate) fn accepts_rust(&self) -> bool {
        self.package_name().is_none()
            && !matches!(
                self.kind,
                Kind::Component | Kind::Workflow | Kind::Class | Kind::Type | Kind::Interface
            )
            && !self.is_markdown()
    }

    fn is_markdown(&self) -> bool {
        matches!(self.kind, Kind::Section | Kind::Row | Kind::Item)
    }

    pub(crate) fn accepts_markdown(&self, stem: &str) -> bool {
        self.is_markdown()
            && self.scopes.iter().all(|scope| match scope {
                Scope::Doc(doc) => doc == stem,
                Scope::Crate(_) | Scope::Package(_) | Scope::Section(_) => true,
                _ => false,
            })
    }

    pub(crate) fn accepts_script(&self, tsx: bool, stem: &str) -> bool {
        self.crate_name().is_none()
            && match self.kind {
                Kind::Fn
                | Kind::Test
                | Kind::Const
                | Kind::Class
                | Kind::Type
                | Kind::Interface => true,
                Kind::Module => self.matches_name(Some(stem)),
                Kind::Component => tsx,
                _ => false,
            }
    }

    pub(crate) fn accepts_component_file(&self, stem: &str) -> bool {
        self.kind == Kind::Component && self.crate_name().is_none() && self.matches_name(Some(stem))
    }

    pub(crate) fn is_workflow(&self) -> bool {
        self.kind == Kind::Workflow
    }

    // The caller supplies ancestors in order from the innermost to the outermost.
    pub(super) fn inside(&self, ancestors: impl IntoIterator<Item = Scope>) -> bool {
        let mut ancestors = ancestors.into_iter();
        self.scopes
            .iter()
            .rev()
            .all(|step| ancestors.any(|ancestor| step == &ancestor))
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
            .or(self.route.as_deref())
            .is_none_or(|wanted| name == Some(wanted))
            && self
                .pattern
                .as_ref()
                .is_none_or(|p| name.is_some_and(|n| p.is_match(n)))
    }
}

pub(super) fn children(node: Node<'_>) -> impl DoubleEndedIterator<Item = Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|n| !n.is_extra())
        .collect::<Vec<_>>()
        .into_iter()
}

pub(super) fn nodes(root: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    let mut pending = vec![root];
    std::iter::from_fn(move || {
        let node = pending.pop()?;
        let mut cursor = node.walk();
        let first_child = pending.len();
        pending.extend(node.named_children(&mut cursor));
        pending[first_child..].reverse();
        Some(node)
    })
}
