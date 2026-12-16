use std::cell::OnceCell;
use std::ops::Range;

use anyhow::Result;
use ast_grep_core::tree_sitter::StrDoc;
use tree_sitter::Node;

use super::kind::{Kind, KindSelector, Scope};
use super::sql::{self, SqlSource};
use super::{Lang, parse_clean, place};

impl KindSelector {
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
        self.matches_name(name)
            && self.of.as_deref().is_none_or(|wanted| name == Some(wanted))
            && self.trait_name.as_deref().is_none_or(|wanted| {
                type_name(node.child_by_field_name("trait"), src) == Some(wanted)
            })
    }

    pub(super) fn inside(
        &self,
        node: Option<Node<'_>>,
        src: &str,
        package: Option<&str>,
        modules: &[&str],
    ) -> bool {
        if self.scopes.is_empty() {
            return true;
        }
        let mut steps = self.scopes.iter().rev().peekable();
        let mut take = |scope: &Scope| {
            if steps.peek().is_some_and(|step| *step == scope) {
                steps.next();
            }
        };
        for parent in std::iter::successors(node.and_then(|node| node.parent()), Node::parent) {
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

pub(crate) struct RustSource {
    doc: StrDoc<Lang>,
    sql: OnceCell<Vec<EmbeddedSql>>,
}

struct EmbeddedSql {
    literal: Range<usize>,
    migration: bool,
    source: SqlSource,
}

impl RustSource {
    pub(crate) fn parse(src: &str) -> Result<Self> {
        Ok(Self {
            doc: parse_clean(Lang::Rust, src)?,
            sql: OnceCell::new(),
        })
    }

    pub(crate) fn find<'s>(
        &'s self,
        selector: &KindSelector,
        package: Option<&str>,
        modules: &[&str],
    ) -> Vec<(usize, usize, &'s str)> {
        let src = self.doc.src.as_str();
        if selector.is_sql() {
            return self.find_sql(selector, package, modules);
        }
        let mut out = vec![];
        for node in nodes(self.doc.tree.root_node()) {
            if selector.matches(node, src) && selector.inside(Some(node), src, package, modules) {
                let (first, last) = place(node);
                out.push((first, last, &src[node.byte_range()]));
            }
        }
        out
    }

    fn find_sql<'s>(
        &'s self,
        selector: &KindSelector,
        package: Option<&str>,
        modules: &[&str],
    ) -> Vec<(usize, usize, &'s str)> {
        let src = self.doc.src.as_str();
        let root = self.doc.tree.root_node();
        let embedded = self.sql.get_or_init(|| {
            nodes(root)
                .filter(|node| is_string(*node, src))
                .filter_map(|node| {
                    let literal = node.byte_range();
                    let source = SqlSource::rust_literal(&src[literal.clone()]).ok()?;
                    (!source.is_empty()).then(|| EmbeddedSql {
                        literal,
                        migration: in_migrations(node, src),
                        source,
                    })
                })
                .collect()
        });
        embedded
            .iter()
            .filter_map(|entry| {
                let range = &entry.literal;
                let node = root.descendant_for_byte_range(range.start, range.end)?;
                selector
                    .inside(Some(node), src, package, modules)
                    .then_some(entry)
            })
            .flat_map(|entry| {
                entry
                    .source
                    .find(selector, entry.migration)
                    .into_iter()
                    .map(|range| {
                        sql::place(
                            src,
                            entry.literal.start + range.start..entry.literal.start + range.end,
                        )
                    })
            })
            .collect()
    }
}

fn nodes(root: Node<'_>) -> impl Iterator<Item = Node<'_>> {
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

fn is_string(node: Node<'_>, src: &str) -> bool {
    let text = &src[node.byte_range()];
    match node.kind() {
        "string_literal" => text.starts_with('"'),
        "raw_string_literal" => text.starts_with('r'),
        _ => false,
    }
}

fn in_migrations(node: Node<'_>, src: &str) -> bool {
    let Some(array) = node
        .parent()
        .filter(|parent| parent.kind() == "array_expression")
    else {
        return false;
    };
    let Some(mut parent) = array.parent() else {
        return false;
    };
    let mut value = array;
    if parent.kind() == "reference_expression" {
        value = parent;
        let Some(item) = parent.parent() else {
            return false;
        };
        parent = item;
    }
    if parent.kind() != "const_item"
        || parent.child_by_field_name("value") != Some(value)
        || !item_name(parent, src).is_some_and(|name| name.contains("MIGRATIONS"))
        || array.child_by_field_name("length").is_some()
    {
        return false;
    }
    let mut cursor = array.walk();
    array
        .named_children(&mut cursor)
        .filter(|child| !child.is_extra() && child.kind() != "attribute_item")
        .all(|child| is_string(child, src))
}
