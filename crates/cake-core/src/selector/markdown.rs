use std::ops::Range;

use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use super::attachments::Span;
use super::kind::{Kind, KindSelector, Scope};

pub(crate) struct MarkdownSource {
    text: String,
    line_starts: Vec<usize>,
    blocks: Vec<Block>,
}

struct Block {
    kind: Kind,
    name: String,
    bytes: Range<usize>,
    section: Option<usize>,
}

impl MarkdownSource {
    pub(crate) fn parse(text: String) -> Self {
        let line_starts: Vec<_> = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(offset, _)| offset + 1))
            .collect();
        let line_start = |byte| line_starts[line_starts.partition_point(|&n| n <= byte) - 1];
        let mut blocks: Vec<Block> = Vec::new();
        let mut sections: Vec<(HeadingLevel, usize)> = Vec::new();
        let mut depth = 0;
        let mut events = Parser::new_ext(&text, Options::ENABLE_TABLES).into_offset_iter();
        while let Some((event, range)) = events.next() {
            let (kind, name, bytes) = match event {
                Event::Start(Tag::Heading { level, .. }) if depth == 0 => {
                    let heading_start = line_start(range.start);
                    while sections.last().is_some_and(|&(open, _)| open >= level) {
                        let (_, index) = sections.pop().unwrap();
                        blocks[index].bytes.end = heading_start;
                    }
                    let mut inline = range.end..range.start;
                    for (event, range) in events.by_ref() {
                        if matches!(event, Event::End(TagEnd::Heading(_))) {
                            break;
                        }
                        inline.start = inline.start.min(range.start);
                        inline.end = inline.end.max(range.end);
                    }
                    let name = text.get(inline).unwrap_or("").trim().to_owned();
                    (Kind::Section, name, heading_start..text.len())
                }
                Event::Start(Tag::TableRow) => {
                    let mut name = String::new();
                    for (event, _) in events.by_ref() {
                        match event {
                            Event::Text(text) | Event::Code(text) => name.push_str(&text),
                            Event::End(TagEnd::TableCell) => break,
                            _ => {}
                        }
                    }
                    for (event, _) in events.by_ref() {
                        if matches!(event, Event::End(TagEnd::TableRow)) {
                            break;
                        }
                    }
                    (Kind::Row, name.trim().to_owned(), range)
                }
                Event::Start(Tag::Item) if depth == 1 => {
                    depth += 1;
                    let item = text[range.clone()].trim();
                    let name = item
                        .split_once(char::is_whitespace)
                        .map_or("", |(_, content)| content.trim_start());
                    let end = range.start + text[range.clone()].trim_end().len();
                    (Kind::Item, name.to_owned(), range.start..end)
                }
                Event::Start(_) => {
                    depth += 1;
                    continue;
                }
                Event::End(_) => {
                    depth -= 1;
                    continue;
                }
                _ => continue,
            };
            let section = sections.last().map(|&(_, index)| index);
            if let Event::Start(Tag::Heading { level, .. }) = event {
                sections.push((level, blocks.len()));
            }
            blocks.push(Block {
                kind,
                name,
                bytes,
                section,
            });
        }
        Self {
            text,
            line_starts,
            blocks,
        }
    }

    pub(crate) fn find(
        &self,
        selector: &KindSelector,
        stem: &str,
        krate: Option<&str>,
        package: Option<&str>,
    ) -> Vec<Span<'_>> {
        self.blocks
            .iter()
            .filter(|block| block.kind == selector.kind && selector.matches_name(Some(&block.name)))
            .filter(|block| {
                let sections =
                    std::iter::successors(block.section, |&index| self.blocks[index].section)
                        .map(|index| Scope::Section(self.blocks[index].name.clone()));
                selector.inside(
                    sections
                        .chain([Scope::Doc(stem.into())])
                        .chain(package.map(|name| Scope::Package(name.into())))
                        .chain(krate.map(|name| Scope::Crate(name.into()))),
                )
            })
            .map(|block| {
                let first = self
                    .line_starts
                    .partition_point(|&n| n <= block.bytes.start);
                let last = self.line_starts.partition_point(|&n| n < block.bytes.end);
                let start = self.line_starts[first - 1];
                let end = self
                    .line_starts
                    .get(last)
                    .copied()
                    .unwrap_or(self.text.len());
                (first, last, &self.text[start..end])
            })
            .collect()
    }
}
