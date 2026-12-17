use anyhow::{Context, Result, ensure};
use ast_grep_core::tree_sitter::StrDoc;
use tree_sitter::Node;

use super::kind::{Kind, KindSelector, Scope, children, nodes};
use super::{Lang, enclosing_export, kind_place, parse, sql};

pub(crate) struct ScriptSource {
    doc: StrDoc<Lang>,
}

/// A TypeScript or JavaScript file with a syntax error: the 1-based line of its first ERROR or
/// MISSING node. How the grammar recovers around an error cannot be told by reading the file, so
/// no place in it is read at all.
#[derive(Debug)]
pub(crate) struct Unclean {
    pub(crate) lang: &'static str,
    pub(crate) line: usize,
}

impl std::fmt::Display for Unclean {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} does not parse cleanly, so its places cannot be told",
            self.lang
        )
    }
}

impl std::error::Error for Unclean {}

/// The first ERROR or MISSING node under `node`, in document order.
fn first_error(node: Node<'_>) -> Option<Node<'_>> {
    if node.is_error() || node.is_missing() {
        return Some(node);
    }
    if !node.has_error() {
        return None;
    }
    let mut cursor = node.walk();
    let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
    children.into_iter().find_map(first_error)
}

impl ScriptSource {
    /// Refuses a file with a syntax error anywhere, as [`Unclean`].
    pub(crate) fn parse(src: &str, tsx: bool) -> Result<Self> {
        let lang = if tsx { Lang::Tsx } else { Lang::TypeScript };
        let doc = parse(lang, src)?;
        if let Some(error) = first_error(doc.tree.root_node()) {
            return Err(Unclean {
                lang: lang.name(),
                line: error.start_position().row + 1,
            }
            .into());
        }
        Ok(Self { doc })
    }

    pub(crate) fn syntax(&self) -> (tree_sitter::Node<'_>, &str) {
        (self.doc.tree.root_node(), &self.doc.src)
    }

    pub(crate) fn find(
        &self,
        selector: &KindSelector,
        package: Option<&str>,
    ) -> Vec<(usize, usize, &str)> {
        let src = self.doc.src.as_str();
        let package_scope = || package.map(|name| Scope::Package(name.into()));
        if selector.kind == Kind::Module {
            return selector
                .inside(package_scope())
                .then(|| (1, src.lines().count().max(1), src))
                .into_iter()
                .collect();
        }
        let mut matches = Vec::new();
        for node in nodes(self.doc.tree.root_node()) {
            let span = match selector.kind {
                Kind::Fn | Kind::Component => {
                    let Some((name, function)) = definition(node, src) else {
                        continue;
                    };
                    if !selector.matches_name(Some(name))
                        || (selector.kind == Kind::Component && !returns_jsx(function, src))
                    {
                        continue;
                    }
                    definition_span(node)
                }
                Kind::Test => {
                    let Some((name, statement)) = test_statement(node, src) else {
                        continue;
                    };
                    if !selector.matches_name(Some(&name)) {
                        continue;
                    }
                    statement
                }
                Kind::Const => {
                    let Some(name) = constant(node, src) else {
                        continue;
                    };
                    if !selector.matches_name(Some(name)) {
                        continue;
                    }
                    definition_span(node)
                }
                Kind::Class | Kind::Type | Kind::Interface => {
                    let kinds: &[&str] = match selector.kind {
                        Kind::Class => &CLASSES,
                        Kind::Type => &["type_alias_declaration"],
                        _ => &["interface_declaration"],
                    };
                    let Some(name) = declared(node, src, kinds) else {
                        continue;
                    };
                    if !selector.matches_name(Some(name)) {
                        continue;
                    }
                    enclosing_export(node)
                }
                _ => continue,
            };
            let lang = self.doc.lang;
            let parents =
                std::iter::successors(node.parent(), Node::parent).flat_map(move |parent| {
                    let class =
                        declared(parent, src, &CLASSES).map(|name| Scope::Class(name.into()));
                    let function =
                        definition(parent, src)
                            .into_iter()
                            .flat_map(move |(name, function)| {
                                let component = (lang == Lang::Tsx && returns_jsx(function, src))
                                    .then(|| Scope::Component(name.into()));
                                std::iter::once(Scope::Fn(name.into())).chain(component)
                            });
                    class.into_iter().chain(function)
                });
            if selector.inside(parents.chain(package_scope())) {
                let (first, last) = kind_place(span, src);
                matches.push((first, last, &src[span.byte_range()]));
            }
        }
        matches
    }
}

fn definition<'s, 't>(node: Node<'t>, src: &'s str) -> Option<(&'s str, Node<'t>)> {
    let function = match node.kind() {
        "function_declaration" | "generator_function_declaration" | "method_definition" => node,
        "variable_declarator" => node.child_by_field_name("value").filter(|value| {
            matches!(
                value.kind(),
                "arrow_function" | "function_expression" | "generator_function"
            )
        })?,
        _ => return None,
    };
    let name = node.child_by_field_name("name").filter(|name| {
        matches!(
            name.kind(),
            "identifier" | "property_identifier" | "private_property_identifier"
        )
    })?;
    Some((&src[name.byte_range()], function))
}

/// The name of a `const` declarator: `const a = …` and each name of `const a = 1, b = 2`
/// (`let` and `var` are not constants).
fn constant<'s>(node: Node<'_>, src: &'s str) -> Option<&'s str> {
    if node.kind() != "variable_declarator" {
        return None;
    }
    let declaration = node
        .parent()
        .filter(|parent| parent.kind() == "lexical_declaration")?;
    let keyword = declaration.child(0)?;
    if &src[keyword.byte_range()] != "const" {
        return None;
    }
    let name = node
        .child_by_field_name("name")
        .filter(|name| name.kind() == "identifier")?;
    Some(&src[name.byte_range()])
}

/// The node kinds of a class declaration (`class A {}`, `abstract class A {}`).
const CLASSES: [&str; 2] = ["class_declaration", "abstract_class_declaration"];

/// The name of a declaration of one of `kinds`: a class, a `type` alias or an `interface`.
fn declared<'s>(node: Node<'_>, src: &'s str, kinds: &[&str]) -> Option<&'s str> {
    if !kinds.contains(&node.kind()) {
        return None;
    }
    let name = node.child_by_field_name("name")?;
    Some(&src[name.byte_range()])
}

fn definition_span(node: Node<'_>) -> Node<'_> {
    if node.kind() == "variable_declarator"
        && let Some(declaration) = node.parent()
    {
        let export = enclosing_export(declaration);
        if export != declaration
            || children(declaration)
                .filter(|n| n.kind() == "variable_declarator")
                .count()
                == 1
        {
            return export;
        }
    }
    enclosing_export(node)
}

fn returns_jsx(function: Node<'_>, src: &str) -> bool {
    function.child_by_field_name("body").is_some_and(|body| {
        if body.kind() == "statement_block" {
            has_jsx_return(body, src)
        } else {
            jsx_expression(body, src)
        }
    })
}

fn has_jsx_return(node: Node<'_>, src: &str) -> bool {
    match node.kind() {
        "return_statement" => children(node).any(|expr| jsx_expression(expr, src)),
        "arrow_function"
        | "function_expression"
        | "generator_function"
        | "method_definition"
        | "function_declaration"
        | "generator_function_declaration"
        | "class"
        | "class_declaration" => false,
        _ => children(node).any(|child| has_jsx_return(child, src)),
    }
}

fn jsx_expression(node: Node<'_>, src: &str) -> bool {
    match node.kind() {
        "jsx_element" | "jsx_self_closing_element" => true,
        "parenthesized_expression"
        | "as_expression"
        | "satisfies_expression"
        | "non_null_expression" => children(node)
            .next()
            .is_some_and(|n| jsx_expression(n, src)),
        "ternary_expression" => ["consequence", "alternative"]
            .into_iter()
            .filter_map(|field| node.child_by_field_name(field))
            .any(|n| jsx_expression(n, src)),
        "binary_expression" => node
            .child_by_field_name("operator")
            .is_some_and(|operator| {
                matches!(&src[operator.byte_range()], "&&" | "||" | "??")
                    && children(node).any(|n| jsx_expression(n, src))
            }),
        _ => false,
    }
}

fn test_statement<'t>(node: Node<'t>, src: &str) -> Option<(String, Node<'t>)> {
    if node.kind() != "call_expression" {
        return None;
    }
    let function = node.child_by_field_name("function")?;
    if function.kind() != "identifier"
        || !matches!(&src[function.byte_range()], "test" | "it" | "describe")
    {
        return None;
    }
    let statement = node
        .parent()
        .filter(|p| p.kind() == "expression_statement")?;
    let arg = children(node.child_by_field_name("arguments")?).next()?;
    if arg.kind() != "string" {
        return None;
    }
    Some((string_value(&src[arg.byte_range()])?, statement))
}

// The syntax tree has validated the literal. Decode its escapes for exact and regex matching.
pub(super) fn string_value(literal: &str) -> Option<String> {
    let mut chars = literal
        .get(1..literal.len().checked_sub(1)?)?
        .chars()
        .peekable();
    let mut units = Vec::new();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            units.extend_from_slice(ch.encode_utf16(&mut [0; 2]));
            continue;
        }
        let escaped = chars.next()?;
        let unit = match escaped {
            '\r' => {
                chars.next_if_eq(&'\n');
                continue;
            }
            '\n' | '\u{2028}' | '\u{2029}' => continue,
            'b' => 8,
            'f' => 12,
            'n' => 10,
            'r' => 13,
            't' => 9,
            'v' => 11,
            'x' => hex_units(&mut chars, 2)?,
            'u' if chars.next_if_eq(&'{').is_some() => {
                let mut code: u32 = 0;
                while chars.next_if_eq(&'}').is_none() {
                    code = code
                        .checked_mul(16)?
                        .checked_add(chars.next()?.to_digit(16)?)?;
                }
                if let Ok(unit) = u16::try_from(code) {
                    units.push(unit);
                } else {
                    units.extend_from_slice(char::from_u32(code)?.encode_utf16(&mut [0; 2]));
                }
                continue;
            }
            'u' => hex_units(&mut chars, 4)?,
            '0'..='7' => {
                let mut octal = escaped.to_digit(8)?;
                for _ in 0..if octal < 4 { 2 } else { 1 } {
                    let Some(digit) = chars.next_if(|c| matches!(c, '0'..='7')) else {
                        break;
                    };
                    octal = octal * 8 + digit.to_digit(8)?;
                }
                octal as u16
            }
            other => {
                units.extend_from_slice(other.encode_utf16(&mut [0; 2]));
                continue;
            }
        };
        units.push(unit);
    }
    String::from_utf16(&units).ok()
}

fn hex_units(chars: &mut impl Iterator<Item = char>, digits: usize) -> Option<u16> {
    (0..digits).try_fold(0, |value, _| {
        Some(value * 16 + chars.next()?.to_digit(16)? as u16)
    })
}

pub(crate) struct WholeFile {
    text: String,
    name: Option<String>,
}

impl WholeFile {
    pub(crate) fn svelte(text: String, stem: &str) -> Result<Self> {
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&tree_sitter_svelte_ng::LANGUAGE.into())?;
        let tree = parser.parse(&text, None).context("parse Svelte")?;
        ensure!(
            !tree.root_node().has_error(),
            "Svelte does not parse cleanly"
        );
        Ok(Self {
            text,
            name: Some(stem.into()),
        })
    }

    pub(crate) fn workflow(text: String) -> Result<Self> {
        let document: serde_yaml::Value =
            serde_yaml::from_str(&text).context("workflow YAML does not parse cleanly")?;
        let name = document
            .as_mapping()
            .and_then(|mapping| mapping.get("name"))
            .and_then(serde_yaml::Value::as_str)
            .map(str::to_owned);
        Ok(Self { text, name })
    }

    pub(crate) fn find(
        &self,
        selector: &KindSelector,
        package: Option<&str>,
    ) -> Option<(usize, usize, &str)> {
        let name = self.name.as_deref()?;
        (selector.matches_name(Some(name))
            && selector.inside(package.map(|name| Scope::Package(name.into()))))
        .then(|| sql::place(&self.text, 0..self.text.len()))
    }
}
