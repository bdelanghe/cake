use anyhow::{Result, ensure};
use ast_grep_core::tree_sitter::StrDoc;
use regex::Regex;
use serde::Deserialize;
use tree_sitter::Node;

use super::{Lang, parse_clean, place};

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Fn,
    Struct,
    Enum,
    Trait,
    Const,
    Impl,
    Test,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Scope {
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
pub(crate) struct RustSelector {
    kind: Kind,
    name: Option<String>,
    #[serde(default, deserialize_with = "pattern")]
    pattern: Option<Regex>,
    of: Option<String>,
    #[serde(rename = "for")]
    trait_name: Option<String>,
    #[serde(rename = "in", default)]
    scopes: Vec<Scope>,
    expect: Option<Expect>,
}

fn pattern<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<Regex>, D::Error> {
    Option::<String>::deserialize(de)?
        .map(|s| Regex::new(&s).map_err(serde::de::Error::custom))
        .transpose()
}

impl RustSelector {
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
            sel.kind == Kind::Impl || sel.name.is_some() || sel.pattern.is_some(),
            "a selector needs a name or pattern"
        );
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

    fn matches(&self, node: Node<'_>, src: &str) -> bool {
        let kind = match node.kind() {
            "function_item" => Kind::Fn,
            "struct_item" => Kind::Struct,
            "enum_item" => Kind::Enum,
            "trait_item" => Kind::Trait,
            "const_item" => Kind::Const,
            "impl_item" => Kind::Impl,
            "mod_item" => Kind::Test,
            _ => return false,
        };
        if self.kind == Kind::Test {
            let attribute = match kind {
                Kind::Test => test_module,
                Kind::Fn => test_function,
                _ => return false,
            };
            if !outer_attributes(node).any(|a| attribute(a, src)) {
                return false;
            }
        } else if kind != self.kind {
            return false;
        }
        let name = item_name(node, src);
        self.name
            .as_deref()
            .is_none_or(|wanted| name == Some(wanted))
            && self
                .pattern
                .as_ref()
                .is_none_or(|p| name.is_some_and(|n| p.is_match(n)))
            && self.of.as_deref().is_none_or(|wanted| name == Some(wanted))
            && self.trait_name.as_deref().is_none_or(|wanted| {
                type_name(node.child_by_field_name("trait"), src) == Some(wanted)
            })
    }

    fn inside(&self, node: Node<'_>, src: &str, package: Option<&str>, modules: &[&str]) -> bool {
        if self.scopes.is_empty() {
            return true;
        }
        let mut steps = self.scopes.iter().rev().peekable();
        let mut take = |scope: &Scope| {
            if steps.peek().is_some_and(|step| *step == scope) {
                steps.next();
            }
        };
        for parent in std::iter::successors(node.parent(), Node::parent) {
            let Some(name) = item_name(parent, src) else {
                continue;
            };
            let scope = match parent.kind() {
                "mod_item" => Scope::Module(name.into()),
                "impl_item" => Scope::Impl(name.into()),
                "function_item" => Scope::Fn(name.into()),
                _ => continue,
            };
            take(&scope);
        }
        for module in modules.iter().rev() {
            take(&Scope::Module((*module).into()));
        }
        if let Some(package) = package {
            take(&Scope::Crate(package.into()));
        }
        steps.next().is_none()
    }
}

fn item_name<'s>(node: Node<'_>, src: &'s str) -> Option<&'s str> {
    if node.kind() == "impl_item" {
        type_name(node.child_by_field_name("type"), src)
    } else {
        node.child_by_field_name("name")
            .map(|n| &src[n.byte_range()])
    }
}

fn type_name<'s>(node: Option<Node<'_>>, src: &'s str) -> Option<&'s str> {
    let node = node?;
    match node.kind() {
        "generic_type" | "reference_type" => type_name(node.child_by_field_name("type"), src),
        "scoped_type_identifier" => node
            .child_by_field_name("name")
            .map(|n| &src[n.byte_range()]),
        "type_identifier" | "primitive_type" => Some(&src[node.byte_range()]),
        _ => None,
    }
}

fn outer_attributes(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    // Rust outer attributes still apply when separated from the item by blank lines.
    std::iter::successors(node.prev_sibling(), Node::prev_sibling)
        .take_while(|n| {
            matches!(
                n.kind(),
                "attribute_item" | "line_comment" | "block_comment"
            )
        })
        .filter(|n| n.kind() == "attribute_item")
        .filter_map(|n| n.named_child(0))
}

fn test_function(attr: Node<'_>, src: &str) -> bool {
    let Some(path) = attr.named_child(0) else {
        return false;
    };
    match path.kind() {
        "scoped_identifier" => {
            path.child_by_field_name("path")
                .is_some_and(|n| &src[n.byte_range()] == "tokio")
                && path
                    .child_by_field_name("name")
                    .is_some_and(|n| &src[n.byte_range()] == "test")
        }
        "identifier" => &src[path.byte_range()] == "test",
        _ => false,
    }
}

fn test_module(attr: Node<'_>, src: &str) -> bool {
    if attr
        .named_child(0)
        .is_none_or(|n| &src[n.byte_range()] != "cfg")
    {
        return false;
    }
    let Some(args) = attr.child_by_field_name("arguments") else {
        return false;
    };
    let mut cursor = args.walk();
    args.children(&mut cursor)
        .filter(|n| !n.is_extra())
        .map(|n| &src[n.byte_range()])
        .eq(["(", "test", ")"])
}

pub(crate) struct RustSource(StrDoc<Lang>);

impl RustSource {
    pub(crate) fn parse(src: &str) -> Result<Self> {
        Ok(Self(parse_clean(Lang::Rust, src)?))
    }

    pub(crate) fn find<'s>(
        &'s self,
        selector: &RustSelector,
        package: Option<&str>,
        modules: &[&str],
    ) -> Vec<(usize, usize, &'s str)> {
        let src = self.0.src.as_str();
        let mut out = vec![];
        let mut pending = vec![self.0.tree.root_node()];
        while let Some(node) = pending.pop() {
            if selector.matches(node, src) && selector.inside(node, src, package, modules) {
                let (first, last) = place(node);
                out.push((first, last, &src[node.byte_range()]));
            }
            let mut cursor = node.walk();
            let first_child = pending.len();
            pending.extend(node.named_children(&mut cursor));
            pending[first_child..].reverse();
        }
        out
    }
}
