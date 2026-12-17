use std::borrow::Cow;
use std::ops::Range;

use anyhow::{Context, Result, ensure};
use sqlparser::ast::{ObjectName, Statement};
use sqlparser::dialect::SQLiteDialect;
use sqlparser::keywords::Keyword;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Location, Token, Tokenizer};

use super::kind::{Kind, KindSelector, Scope};

#[derive(PartialEq, Eq)]
enum Effect {
    Creates,
    Alters,
}

struct TableStatement {
    effect: Effect,
    table: String,
    bytes: Range<usize>,
}

pub(super) struct SqlSource {
    len: usize,
    statements: Vec<TableStatement>,
}

impl SqlSource {
    fn parse(text: &str) -> Result<Self> {
        let dialect = SQLiteDialect {};
        let tokens = Tokenizer::new(&dialect, text)
            .tokenize_with_location()?
            .into_iter()
            .filter(|token| !matches!(token.token, Token::Whitespace(_)))
            .collect();
        let mut parser = Parser::new(&dialect).with_tokens_with_locations(tokens);
        let mut statements = Vec::new();
        let line_starts: Vec<_> = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(i, _)| i + 1))
            .collect();

        loop {
            while parser.consume_token(&Token::SemiColon) {}
            let first = parser.peek_token_ref();
            if first.token == Token::EOF {
                break;
            }
            let start = first.span.start;
            // A trigger changes no table's shape, and SQLite's trigger SQL is wider than
            // sqlparser's (`WHEN NEW.state IS NOT 'paid'`), so its whole `BEGIN ... END`,
            // inner semicolons included, is read past as one statement.
            let statement = if starts_trigger(&parser) {
                skip_trigger(&mut parser)?;
                None
            } else {
                Some(parser.parse_statement()?)
            };
            // The AST has spans, but some omit keywords and punctuation. The parser
            // tells us which tokens belong to the statement, even with nested SQL.
            ensure!(
                parser.consume_token(&Token::SemiColon)
                    || parser.peek_token_ref().token == Token::EOF,
                "expected end of SQL statement"
            );
            let end = parser.get_current_token().span.end;
            let (effect, table): (Effect, ObjectName) = match statement {
                Some(Statement::CreateTable(table)) => (Effect::Creates, table.name),
                Some(Statement::AlterTable(table)) => (Effect::Alters, table.name),
                Some(Statement::CreateIndex(index)) => (Effect::Alters, index.table_name),
                _ => continue,
            };
            if let Some(table) = table.0.last().and_then(|part| part.as_ident()) {
                let start =
                    byte_at(text, &line_starts, start).context("missing SQL statement start")?;
                let end = byte_at(text, &line_starts, end).context("missing SQL statement end")?;
                ensure!(start < end, "invalid SQL statement span");
                statements.push(TableStatement {
                    effect,
                    table: table.value.clone(),
                    bytes: start..end,
                });
            }
        }
        Ok(Self {
            len: text.len(),
            statements,
        })
    }

    pub(super) fn rust_literal(literal: &str) -> Result<Self> {
        let (prefix, tail) = literal
            .split_once('"')
            .context("missing Rust string delimiter")?;
        let body = tail
            .strip_suffix(prefix.strip_prefix('r').unwrap_or(""))
            .and_then(|tail| tail.strip_suffix('"'))
            .context("missing closing Rust string delimiter")?;
        let body_start = prefix.len() + 1;
        let (text, origins) = if prefix.is_empty() && body.contains('\\') {
            let (text, origins) = decode_escapes(body)?;
            (Cow::Owned(text), origins)
        } else {
            (Cow::Borrowed(body), Vec::new())
        };
        let mut source = Self::parse(&text)?;
        source.len = literal.len();
        for statement in &mut source.statements {
            let range = &mut statement.bytes;
            if !origins.is_empty() {
                *range = origins[range.start].start..origins[range.end - 1].end;
            }
            *range = body_start + range.start..body_start + range.end;
        }
        Ok(source)
    }

    pub(super) fn find(&self, selector: &KindSelector, migration: bool) -> Vec<Range<usize>> {
        if selector.kind == Kind::Table {
            return self
                .statements
                .iter()
                .filter(|s| s.effect == Effect::Creates && selector.matches_name(Some(&s.table)))
                .map(|s| s.bytes.clone())
                .collect();
        }
        if migration
            && self.statements.iter().any(|s| {
                let wanted = match s.effect {
                    Effect::Creates => &selector.creates,
                    Effect::Alters => &selector.alters,
                };
                wanted.as_deref() == Some(s.table.as_str())
            })
        {
            return vec![0..self.len];
        }
        Vec::new()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.statements.is_empty()
    }
}

fn keyword(token: &Token) -> Option<Keyword> {
    match token {
        Token::Word(word) if word.quote_style.is_none() => Some(word.keyword),
        _ => None,
    }
}

/// `CREATE [TEMP | TEMPORARY] TRIGGER` is next.
fn starts_trigger(parser: &Parser) -> bool {
    let at = |n| keyword(&parser.peek_nth_token_ref(n).token);
    at(0) == Some(Keyword::CREATE)
        && match at(1) {
            Some(Keyword::TEMP | Keyword::TEMPORARY) => at(2) == Some(Keyword::TRIGGER),
            next => next == Some(Keyword::TRIGGER),
        }
}

/// Consume a trigger through the `END` that closes its `BEGIN`. A `CASE ... END`, in the
/// `WHEN` clause or the body, closes on its own `END`.
fn skip_trigger(parser: &mut Parser) -> Result<()> {
    let (mut depth, mut body) = (0usize, false);
    loop {
        let token = parser.next_token().token;
        ensure!(token != Token::EOF, "expected END of SQL trigger");
        match keyword(&token) {
            Some(Keyword::BEGIN) => (depth, body) = (depth + 1, true),
            Some(Keyword::CASE) => depth += 1,
            Some(Keyword::END) if depth > 0 => {
                depth -= 1;
                if body && depth == 0 {
                    return Ok(());
                }
            }
            _ => {}
        }
    }
}

fn byte_at(text: &str, line_starts: &[usize], loc: Location) -> Option<usize> {
    let start = *line_starts.get(usize::try_from(loc.line).ok()?.checked_sub(1)?)?;
    let column = usize::try_from(loc.column).ok()?.checked_sub(1)?;
    let tail = &text[start..];
    tail.char_indices()
        .map(|(offset, _)| offset)
        .chain(std::iter::once(tail.len()))
        .nth(column)
        .map(|offset| start + offset)
}

// Each decoded byte remembers the source character or escape that produced it.
// Line continuations consume source bytes without producing any SQL bytes.
fn decode_escapes(body: &str) -> Result<(String, Vec<Range<usize>>)> {
    let mut text = String::new();
    let mut origins = Vec::new();
    let mut chars = body.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        let decoded = if ch == '\\' {
            let (_, escaped) = chars.next().context("incomplete Rust escape")?;
            match escaped {
                '\r' | '\n' => {
                    while chars
                        .next_if(|(_, c)| matches!(c, ' ' | '\t' | '\r' | '\n'))
                        .is_some()
                    {}
                    continue;
                }
                'x' => {
                    chars.nth(1).context("incomplete Rust ASCII escape")?;
                }
                'u' => {
                    chars
                        .by_ref()
                        .find(|(_, c)| *c == '}')
                        .context("incomplete Rust Unicode escape")?;
                }
                _ => {}
            }
            let end = chars.peek().map_or(body.len(), |(offset, _)| *offset);
            let escape = format!("\"{}\"", &body[start..end]);
            syn::parse_str::<syn::LitStr>(&escape)?.value()
        } else {
            let end = start + ch.len_utf8();
            text.push(ch);
            origins.extend(std::iter::repeat_n(start..end, ch.len_utf8()));
            continue;
        };
        let end = chars.peek().map_or(body.len(), |(offset, _)| *offset);
        origins.extend(std::iter::repeat_n(start..end, decoded.len()));
        text.push_str(&decoded);
    }
    Ok((text, origins))
}

pub(super) fn place(src: &str, bytes: Range<usize>) -> (usize, usize, &str) {
    let text = &src[bytes.clone()];
    let first = src.as_bytes()[..bytes.start]
        .iter()
        .filter(|&&c| c == b'\n')
        .count()
        + 1;
    let last = first
        + text
            .strip_suffix('\n')
            .unwrap_or(text)
            .bytes()
            .filter(|&c| c == b'\n')
            .count();
    (first, last, text)
}

pub(crate) struct SqlFile {
    text: String,
    source: SqlSource,
}

impl SqlFile {
    pub(crate) fn parse(text: String) -> Result<Self> {
        let source = SqlSource::parse(&text).context("SQL does not parse cleanly")?;
        Ok(Self { text, source })
    }

    pub(crate) fn find(
        &self,
        selector: &KindSelector,
        package: Option<&str>,
    ) -> Vec<(usize, usize, &str)> {
        if !selector.inside(package.map(|name| Scope::Crate(name.into()))) {
            return Vec::new();
        }
        self.source
            .find(selector, true)
            .into_iter()
            .map(|range| place(&self.text, range))
            .collect()
    }
}
