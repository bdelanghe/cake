use std::cell::OnceCell;
use std::ops::Range;

use anyhow::Result;
use ast_grep_core::tree_sitter::StrDoc;
use tree_sitter::Node;

use super::kind::{Kind, KindSelector, Scope, children, nodes};
use super::sql::{self, SqlSource};
use super::{Lang, kind_place, last_line, parse_clean};

impl KindSelector {
    fn matches(&self, node: Node<'_>, src: &str) -> bool {
        let kind = match node.kind() {
            "function_item" => Kind::Fn,
            "struct_item" => Kind::Struct,
            "enum_item" => Kind::Enum,
            "trait_item" => Kind::Trait,
            "const_item" => Kind::Const,
            "impl_item" => Kind::Impl,
            "mod_item" if self.kind == Kind::Test || node.child_by_field_name("body").is_some() => {
                Kind::Module
            }
            _ => return false,
        };
        if self.kind == Kind::Test {
            let attribute = match kind {
                Kind::Module => test_module,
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

    pub(crate) fn matches_module_file(&self, package: Option<&str>, modules: &[&str]) -> bool {
        self.kind == Kind::Module
            && modules.split_last().is_some_and(|(name, parents)| {
                self.matches_name(Some(name))
                    && self.inside(
                        parents
                            .iter()
                            .rev()
                            .map(|name| Scope::Module((*name).into()))
                            .chain(package.map(|name| Scope::Crate(name.into()))),
                    )
            })
    }

    fn inside_rust(
        &self,
        node: Node<'_>,
        src: &str,
        package: Option<&str>,
        modules: &[&str],
    ) -> bool {
        let parents = std::iter::successors(node.parent(), Node::parent).filter_map(|parent| {
            let name = item_name(parent, src)?;
            match parent.kind() {
                "mod_item" => Some(Scope::Module(name.into())),
                "impl_item" => Some(Scope::Impl(name.into())),
                "function_item" => Some(Scope::Fn(name.into())),
                _ => None,
            }
        });
        self.inside(
            parents
                .chain(
                    modules
                        .iter()
                        .rev()
                        .map(|name| Scope::Module((*name).into())),
                )
                .chain(package.map(|name| Scope::Crate(name.into()))),
        )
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

    pub(crate) fn syntax(&self) -> (tree_sitter::Node<'_>, &str) {
        (self.doc.tree.root_node(), &self.doc.src)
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
        if selector.matches_module_file(package, modules) {
            out.push((1, src.lines().count().max(1), src));
        }
        for node in nodes(self.doc.tree.root_node()) {
            if selector.matches(node, src) && selector.inside_rust(node, src, package, modules) {
                let (first, last) = kind_place(node, src);
                out.push((first, last, &src[node.byte_range()]));
            }
        }
        out
    }

    pub(crate) fn routes<'s>(
        &'s self,
        selector: &KindSelector,
        package: Option<&str>,
        modules: &[&str],
    ) -> Vec<((usize, usize, &'s str), Option<&'s str>)> {
        let src = self.doc.src.as_str();
        nodes(self.doc.tree.root_node())
            .filter_map(|node| {
                let (route, handler) = route_call(node, src, selector)?;
                if !selector.inside_rust(node, src, package, modules) {
                    return None;
                }
                // A later route of a chain is only its own `.route(...)`, so chained routes
                // never overlap.
                let (first, _) = kind_place(route, src);
                let text = &src[route.start_byte()..node.end_byte()];
                Some(((first, last_line(node), text), handler))
            })
            .collect()
    }

    pub(crate) fn handlers<'s>(
        &'s self,
        name: &'s str,
    ) -> impl Iterator<Item = (usize, usize, &'s str)> {
        let src = self.doc.src.as_str();
        nodes(self.doc.tree.root_node()).filter_map(move |node| {
            if node.kind() != "function_item" || item_name(node, src) != Some(name) {
                return None;
            }
            let parent = node.parent()?;
            // A bare handler can name a free function, including one in another module.
            if parent.kind() != "source_file"
                && parent
                    .parent()
                    .is_none_or(|n| n.kind() != "mod_item" && parent.kind() != "block")
            {
                return None;
            }
            let (first, last) = kind_place(node, src);
            Some((first, last, &src[node.byte_range()]))
        })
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
                    .inside_rust(node, src, package, modules)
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

/// A `.route(url, method(handler))` call the selector names: where its place starts (the call,
/// or its dot when an earlier route precedes it in the chain), and the handler when it is a
/// bare name.
fn route_call<'t, 's>(
    node: Node<'t>,
    src: &'s str,
    selector: &KindSelector,
) -> Option<(Node<'t>, Option<&'s str>)> {
    if node.kind() != "call_expression" {
        return None;
    }
    let function = node.child_by_field_name("function")?;
    let field = function.child_by_field_name("field")?;
    if function.kind() != "field_expression" || &src[field.byte_range()] != "route" {
        return None;
    }
    // The first route of a chain keeps its whole call, receiver included, and with it the
    // comments above its statement. A later route's call holds the routes before it, so its
    // place starts at its own dot.
    let receiver = function.child_by_field_name("value")?;
    let start = if nodes(receiver).any(|n| calls_route(n, src)) {
        field.prev_sibling().filter(|n| n.kind() == ".").unwrap_or(field)
    } else {
        node
    };
    let mut args = children(node.child_by_field_name("arguments")?);
    let url = args.next().filter(|n| is_string(*n, src))?;
    let routing = args.next().filter(|n| n.kind() == "call_expression")?;
    if args.next().is_some() {
        return None;
    }
    let url = syn::parse_str::<syn::LitStr>(&src[url.byte_range()])
        .ok()?
        .value();
    let function = routing.child_by_field_name("function")?;
    let method = &src[function.byte_range()];
    let method = method.strip_prefix("axum::routing::").unwrap_or(method);
    if selector.method.as_deref() != Some(method) || !selector.matches_name(Some(&url)) {
        return None;
    }
    let mut args = children(routing.child_by_field_name("arguments")?);
    let handler = args.next()?;
    if args.next().is_some() {
        return None;
    }
    Some((
        start,
        (handler.kind() == "identifier").then(|| &src[handler.byte_range()]),
    ))
}

fn calls_route(node: Node<'_>, src: &str) -> bool {
    node.kind() == "call_expression"
        && node
            .child_by_field_name("function")
            .and_then(|function| function.child_by_field_name("field"))
            .is_some_and(|field| &src[field.byte_range()] == "route")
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
