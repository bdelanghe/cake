use anyhow::Result;
use ast_grep_core::tree_sitter::StrDoc;
use tree_sitter::Node;

use super::attachments::{Span, span, starts_line};
use super::kind::{KindSelector, children, nodes};
use super::{Lang, parse_clean, web::string_value};

pub(crate) fn build_file(leaf: &str) -> bool {
    matches!(leaf, "BUILD" | "BUILD.bazel")
}

pub(crate) struct BazelSource {
    doc: StrDoc<Lang>,
}

impl BazelSource {
    pub(crate) fn parse(src: &str) -> Result<Self> {
        Ok(Self {
            doc: parse_clean(Lang::Python, src)?,
        })
    }

    pub(crate) fn syntax(&self) -> (Node<'_>, &str) {
        (self.doc.tree.root_node(), &self.doc.src)
    }

    pub(crate) fn targets(&self) -> impl Iterator<Item = (String, &str, Span<'_>)> {
        let (root, src) = self.syntax();
        children(root)
            .filter(|statement| statement.kind() == "expression_statement")
            .filter_map(|statement| children(statement).next())
            .filter(|call| call.kind() == "call")
            .filter_map(move |call| {
                let function = call.child_by_field_name("function")?;
                let rule = match function.kind() {
                    "identifier" => function,
                    "attribute" => function.child_by_field_name("attribute")?,
                    _ => return None,
                };
                let arguments = call.child_by_field_name("arguments")?;
                let argument = children(arguments).find(|arg| {
                    arg.kind() == "keyword_argument"
                        && arg
                            .child_by_field_name("name")
                            .is_some_and(|key| &src[key.byte_range()] == "name")
                })?;
                let name = literal(argument.child_by_field_name("value")?, src)?;
                Some((name, &src[rule.byte_range()], span(call, src)))
            })
    }

    pub(crate) fn find(&self, selector: &KindSelector) -> Vec<Span<'_>> {
        self.targets()
            .filter(|(name, rule, _)| {
                selector.matches_name(Some(name))
                    && selector.of.as_deref().is_none_or(|of| of == *rule)
            })
            .map(|(_, _, span)| span)
            .collect()
    }

    /// The enclosing dictionary keys can identify a package in workspace metadata.
    pub(crate) fn entries(&self) -> impl Iterator<Item = (String, Vec<String>, Span<'_>)> {
        let (root, src) = self.syntax();
        nodes(root).filter_map(move |node| {
            let parent = node.parent()?;
            let entry = match parent.kind() {
                "list" => node,
                "pair"
                    if parent
                        .parent()
                        .is_some_and(|dict| dict.kind() == "dictionary")
                        && parent.child_by_field_name("value") == Some(node) =>
                {
                    parent
                }
                _ => return None,
            };
            let value = literal(node, src)?;
            // Inline entries cannot move independently of whatever else is on the line.
            let suffix = src[entry.end_byte()..].split('\n').next()?.trim_start();
            let suffix = suffix.strip_prefix(',').unwrap_or(suffix).trim_start();
            if !starts_line(entry, src) || !(suffix.trim().is_empty() || suffix.starts_with('#')) {
                return None;
            }
            let keys = std::iter::successors(entry.parent(), Node::parent)
                .filter(|ancestor| ancestor.kind() == "pair")
                .filter_map(|pair| literal(pair.child_by_field_name("key")?, src))
                .collect();
            Some((value, keys, span(entry, src)))
        })
    }
}

fn literal(node: Node<'_>, src: &str) -> Option<String> {
    if node.kind() != "string" {
        return None;
    }
    let mut parts = children(node);
    let start = parts.next().filter(|part| part.kind() == "string_start")?;
    let end = parts
        .next_back()
        .filter(|part| part.kind() == "string_end")?;
    let delimiter = &src[end.byte_range()];
    let prefix = src[start.byte_range()].strip_suffix(delimiter)?;
    match prefix {
        "r" | "R" => Some(src[start.end_byte()..end.start_byte()].into()),
        "" => string_value(&src[start.end_byte() - 1..end.start_byte() + 1]),
        _ => None,
    }
}
