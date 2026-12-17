use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};

use tree_sitter::Node;

use super::kind::{children, nodes};
use super::{last_line, leading};

pub(crate) type Span<'a> = (usize, usize, &'a str);

pub(super) fn ordinary_comment(node: Node<'_>, src: &str) -> bool {
    let text = &src[node.byte_range()];
    match node.kind() {
        "line_comment" | "block_comment" => !children(node).any(|child| {
            matches!(
                child.kind(),
                "outer_doc_comment_marker" | "inner_doc_comment_marker"
            )
        }),
        "comment" => {
            text.starts_with('#')
                || ((text.starts_with("//") || text.starts_with("/*")) && !text.starts_with("/**"))
        }
        _ => false,
    }
}

fn exact_node<'tree>(root: Node<'tree>, bytes: &Range<usize>) -> Option<Node<'tree>> {
    let mut node = root.descendant_for_byte_range(bytes.start, bytes.end)?;
    while node.byte_range() != *bytes {
        node = node.parent()?;
    }
    Some(node)
}

pub(crate) fn item_bytes(root: Node<'_>, bytes: &Range<usize>, first_line: usize) -> Range<usize> {
    let start = exact_node(root, bytes)
        .and_then(|node| {
            leading(node)
                .take_while(|n| n.start_position().row + 1 >= first_line)
                .last()
        })
        .map_or(bytes.start, |node| node.start_byte());
    start..bytes.end
}

/// The contiguous ordinary comments above the part already pinned by the item.
pub(crate) fn comments<'a>(
    root: Node<'_>,
    src: &'a str,
    bytes: &Range<usize>,
    first_line: usize,
) -> Option<Span<'a>> {
    let node = exact_node(root, bytes)?;
    // A route call can be the value of a statement that starts on the same line.
    let statement = if matches!(node.kind(), "call_expression" | "call") {
        std::iter::successors(node.parent(), Node::parent)
            .take_while(|parent| parent.start_position().row == node.start_position().row)
            .find(|parent| matches!(parent.kind(), "let_declaration" | "expression_statement"))
            .unwrap_or(node)
    } else {
        node
    };
    let mut block = leading(statement)
        .skip_while(|above| last_line(*above) >= first_line)
        .take_while(|&above| {
            ordinary_comment(above, src)
                && above.start_position().row < first_line - 1
                && starts_line(above, src)
        });
    let last = block.next()?;
    let first = block.last().unwrap_or(last);
    Some((
        first.start_position().row + 1,
        last_line(last),
        &src[first.start_byte()..last.end_byte()],
    ))
}

/// The byte spans belong to one registry name, in file order. A shared import
/// follows the first matched item that uses a name from it.
pub(crate) fn imports<'a>(
    root: Node<'_>,
    src: &'a str,
    items: &[Range<usize>],
    rust: bool,
) -> Vec<(usize, Span<'a>)> {
    let declaration = if rust {
        "use_declaration"
    } else {
        "import_statement"
    };
    let mut uses: BTreeMap<&str, Vec<Range<usize>>> = BTreeMap::new();
    let mut imports = Vec::new();
    let mut import_end = 0;
    for node in nodes(root) {
        if node.start_byte() < import_end {
            continue;
        }
        if node.kind() == declaration || (!rust && node.kind() == "import_alias") {
            let mut names = Vec::new();
            let valid = if rust {
                node.child_by_field_name("argument")
                    .is_some_and(|arg| rust_names(arg, src, None, &mut names))
            } else if node.kind() == "import_alias" {
                names.extend(children(node).next().map(|child| identifier(child, src)));
                true
            } else {
                script_names(node, src, &mut names)
            };
            if valid && !names.is_empty() {
                imports.push((node, names));
            }
            import_end = node.end_byte();
        } else if matches!(
            node.kind(),
            "identifier"
                | "type_identifier"
                | "shorthand_property_identifier"
                | "shorthand_field_identifier"
        ) {
            let name = identifier(node, src);
            uses.entry(name).or_default().push(node.byte_range());
        }
    }
    imports
        .into_iter()
        .filter_map(|(node, names)| {
            let mut owner = items.len();
            for name in names {
                for occurrence in uses.get(name)? {
                    let index = items.iter().position(|item| {
                        item.start <= occurrence.start && occurrence.end <= item.end
                    })?;
                    owner = owner.min(index);
                }
            }
            Some((owner, span(node, src)))
        })
        .collect()
}

fn identifier<'a>(node: Node<'_>, src: &'a str) -> &'a str {
    let name = &src[node.byte_range()];
    name.strip_prefix("r#").unwrap_or(name)
}

fn rust_names<'a>(
    node: Node<'_>,
    src: &'a str,
    prefix: Option<&'a str>,
    names: &mut Vec<&'a str>,
) -> bool {
    let name = match node.kind() {
        "identifier" => Some(identifier(node, src)),
        "scoped_identifier" => node.child_by_field_name("name").map(|n| identifier(n, src)),
        "use_as_clause" => node
            .child_by_field_name("alias")
            .map(|n| identifier(n, src)),
        "self" => prefix,
        "scoped_use_list" => {
            let prefix = node
                .child_by_field_name("path")
                .map(|path| identifier(path.child_by_field_name("name").unwrap_or(path), src));
            return node
                .child_by_field_name("list")
                .is_some_and(|list| rust_names(list, src, prefix, names));
        }
        "use_list" => return children(node).all(|child| rust_names(child, src, prefix, names)),
        _ => None,
    };
    if let Some(name) = name.filter(|&name| name != "_") {
        names.push(name);
        true
    } else {
        false
    }
}

fn script_names<'a>(node: Node<'_>, src: &'a str, names: &mut Vec<&'a str>) -> bool {
    for child in children(node) {
        match child.kind() {
            "import_clause" | "named_imports" | "namespace_import" | "import_require_clause" => {
                if !script_names(child, src, names) {
                    return false;
                }
            }
            "identifier" => names.push(identifier(child, src)),
            "import_specifier" => {
                let Some(local) = child
                    .child_by_field_name("alias")
                    .or_else(|| child.child_by_field_name("name"))
                    .filter(|name| name.kind() == "identifier")
                else {
                    return false;
                };
                names.push(identifier(local, src));
            }
            _ => {}
        }
    }
    true
}

pub(super) fn starts_line(node: Node<'_>, src: &str) -> bool {
    src[..node.start_byte()]
        .rsplit('\n')
        .next()
        .is_some_and(|prefix| prefix.trim().is_empty())
}

pub(super) fn span<'a>(node: Node<'_>, src: &'a str) -> Span<'a> {
    (
        node.start_position().row + 1,
        last_line(node),
        &src[node.byte_range()],
    )
}

pub(crate) fn local_path(base: &Path, path: &Path) -> Option<PathBuf> {
    let mut normalized = base.to_path_buf();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir if normalized.pop() => {}
            Component::Normal(part) => normalized.push(part),
            _ => return None,
        }
    }
    Some(normalized)
}

/// Resolve literal paths using the directory that the source construct reads from.
pub(crate) fn data_paths(
    root: Node<'_>,
    src: &str,
    directory: &Path,
    crate_root: Option<&Path>,
    rust: bool,
) -> Vec<(Range<usize>, String)> {
    nodes(root)
        .filter_map(|node| {
            let literal = &src[node.byte_range()];
            let (base, value) = if rust {
                if !matches!(node.kind(), "string_literal" | "raw_string_literal") {
                    return None;
                }
                let value = syn::parse_str::<syn::LitStr>(literal).ok()?.value();
                let invocation = std::iter::successors(node.parent(), Node::parent)
                    .find(|parent| parent.kind() == "macro_invocation");
                let include = invocation
                    .and_then(|call| call.child_by_field_name("macro"))
                    .and_then(|mac| src[mac.byte_range()].rsplit("::").next())
                    .is_some_and(|name| {
                        matches!(name, "include_str" | "include_bytes" | "include")
                    });
                (if include { directory } else { crate_root? }, value)
            } else {
                if node.kind() != "string"
                    && !(node.kind() == "template_string"
                        && children(node).all(|n| n.kind() != "template_substitution"))
                {
                    return None;
                }
                let value = super::web::string_value(literal)?;
                let import = node.parent().is_some_and(|parent| {
                    parent.kind() == "import_statement"
                        || (parent.kind() == "arguments"
                            && parent.parent().is_some_and(|call| {
                                call.child_by_field_name("function")
                                    .is_some_and(|name| name.kind() == "import")
                            }))
                });
                if import && !value.starts_with("./") && !value.starts_with("../") {
                    return None;
                }
                (directory, value)
            };
            if value.is_empty() || value.chars().any(char::is_control) {
                return None;
            }
            let path = local_path(base, Path::new(&value))?;
            Some((node.byte_range(), path.into_os_string().into_string().ok()?))
        })
        .collect()
}

/// Inline ancestors add directories. A literal path attribute can override the
/// conventional module filename.
pub(crate) fn module_declarations<'a>(
    root: Node<'_>,
    src: &'a str,
    file: &Path,
    directory: &Path,
    target: &Path,
) -> Vec<Span<'a>> {
    let module = if target.file_name().is_some_and(|name| name == "mod.rs") {
        target.parent().and_then(Path::file_name)
    } else {
        target.file_stem()
    };
    nodes(root)
        .filter(|node| node.kind() == "mod_item" && node.child_by_field_name("body").is_none())
        .filter_map(|node| {
            let name = |n: Node<'_>| n.child_by_field_name("name").map(|n| identifier(n, src));
            let module_name = name(node)?;
            if module != Some(module_name.as_ref()) {
                return None;
            }
            let parents: Vec<_> = std::iter::successors(node.parent(), Node::parent)
                .filter(|p| p.kind() == "mod_item")
                .filter_map(name)
                .collect();
            let mut path = PathBuf::from(directory);
            path.extend(parents.iter().rev());
            let prefix = || {
                std::iter::successors(node.prev_sibling(), Node::prev_sibling).take_while(|n| {
                    matches!(
                        n.kind(),
                        "attribute_item" | "line_comment" | "block_comment"
                    )
                })
            };
            let explicit = prefix()
                .filter(|n| n.kind() == "attribute_item")
                .filter_map(|n| n.named_child(0))
                .find(|n| {
                    n.named_child(0)
                        .is_some_and(|name| &src[name.byte_range()] == "path")
                });
            if let Some(attr) = explicit {
                let literal = attr.child_by_field_name("value")?;
                let relative = syn::parse_str::<syn::LitStr>(&src[literal.byte_range()])
                    .ok()?
                    .value();
                let base = if parents.is_empty() {
                    file.parent()?
                } else {
                    &path
                };
                if local_path(base, Path::new(&relative)).as_deref() != Some(target) {
                    return None;
                }
            } else {
                path.push(module_name);
                if target != path.with_extension("rs") && target != path.join("mod.rs") {
                    return None;
                }
            }
            let first = prefix()
                .filter(|&n| n.kind() == "attribute_item" || !ordinary_comment(n, src))
                .last()
                .unwrap_or(node);
            let first = leading(first)
                .take_while(|&above| ordinary_comment(above, src) && starts_line(above, src))
                .last()
                .unwrap_or(first);
            Some((
                first.start_position().row + 1,
                last_line(node),
                &src[first.start_byte()..node.end_byte()],
            ))
        })
        .collect()
}
