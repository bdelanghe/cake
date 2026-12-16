use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::{FileKind, Match, Names, Source, SourceFile, SourceTree, attachments::local_path};

#[derive(Clone, Copy)]
struct Coverage<'a> {
    name: &'a str,
    selector: usize,
    first: usize,
    last: usize,
}

pub(super) fn attach_entries(
    tree: &SourceTree<'_>,
    text: &impl Fn(&str) -> Option<String>,
    names: &mut Names,
) {
    let bazel_files = tree
        .files
        .iter()
        .filter(|file| matches!(file.kind, FileKind::Bazel { .. }));
    if bazel_files.clone().next().is_none() {
        return;
    }
    let mut files: BTreeMap<&str, Vec<Coverage<'_>>> = BTreeMap::new();
    let mut targets = BTreeMap::new();
    for (name, places) in names.iter() {
        for (selector, found) in places.selectors.iter().enumerate() {
            if found.why.is_some() {
                continue;
            }
            let spans = found
                .places
                .iter()
                .map(|(file, first, last)| (file.as_str(), *first, *last, None))
                .chain(found.matches.iter().map(|m| {
                    let target_hash =
                        (found.kind == "target" && !m.attached).then_some(m.node_sha256.as_str());
                    (m.file.as_str(), m.start_line, m.end_line, target_hash)
                }));
            for (file, first, last, target_hash) in spans {
                let coverage = Coverage {
                    name,
                    selector,
                    first,
                    last,
                };
                files.entry(file).or_default().push(coverage);
                if let Some(hash) = target_hash {
                    targets
                        .entry(file)
                        .or_insert_with(Vec::new)
                        .push((coverage, hash));
                }
            }
        }
    }
    if files.is_empty() {
        return;
    }

    let mut labels = BTreeMap::new();
    for file in bazel_files
        .clone()
        .filter(|file| targets.contains_key(file.path))
    {
        let Ok(Source::Bazel(source)) = file.parse(tree.repo) else {
            continue;
        };
        for (name, _, (first, last, text)) in source.targets() {
            let hash = crate::pins::sha256(text);
            for &(owner, pinned_hash) in &targets[file.path] {
                if owner.first == first && owner.last == last && pinned_hash == hash {
                    let label = format!("//{}:{name}", file.directory());
                    labels.entry(label).or_insert_with(Vec::new).push(owner);
                }
            }
        }
    }

    let mut lengths = BTreeMap::new();
    let mut matches = Vec::new();
    let mut notes = BTreeSet::new();
    for file in bazel_files {
        let Ok(Source::Bazel(source)) = file.parse(tree.repo) else {
            continue;
        };
        for (value, keys, span) in source.entries() {
            let package = package_of(tree, file, &keys);
            let (owners, lines) = if value.starts_with("//") || value.starts_with(':') {
                let Some(owners) = label(package, &value).and_then(|label| labels.get(&label))
                else {
                    continue;
                };
                (owners, None)
            } else {
                let Some(path) = referenced_file(tree, package, &value) else {
                    continue;
                };
                let Some(owners) = files.get(path.as_str()) else {
                    continue;
                };
                let Some(lines) = *lengths
                    .entry(path.clone())
                    .or_insert_with(|| text(&path).map(|s| s.lines().count().max(1)))
                else {
                    continue;
                };
                (owners, Some(lines))
            };
            let mut eligible = owners
                .iter()
                .filter(|owner| lines.is_none_or(|lines| owner.first == 1 && owner.last >= lines));
            let Some(owner) = eligible.next() else {
                continue;
            };
            if owners.iter().any(|other| other.name != owner.name) {
                let note = format!("{}:{} ({value})", file.path, span.0);
                notes.insert((owner.name.to_owned(), note.clone()));
                notes.extend(eligible.map(|other| (other.name.to_owned(), note.clone())));
            } else if !files.get(file.path).is_some_and(|coverage| {
                coverage
                    .iter()
                    .any(|m| m.first <= span.1 && span.0 <= m.last)
            }) {
                matches.push(Match::new(
                    owner.name,
                    owner.selector,
                    (file.path, file.blob),
                    span,
                    true,
                ));
            }
        }
    }
    for (name, note) in notes {
        let places = names.get_mut(&name).unwrap();
        places.notes.push(format!("shared entry: {note}"));
        places.shared_entries.insert(note);
    }
    for matched in matches {
        names.get_mut(&matched.name).unwrap().selectors[matched.selector_index]
            .matches
            .push(matched);
    }
    for places in names.values_mut() {
        for found in &mut places.selectors {
            Match::sort(&mut found.matches);
        }
    }
}

fn package_of<'a>(tree: &SourceTree<'_>, file: &'a SourceFile<'_>, keys: &'a [String]) -> &'a str {
    if matches!(file.kind, FileKind::Bazel { build: true }) {
        return file.directory();
    }
    keys.iter()
        .map(String::as_str)
        .find(|dir| tree.bazel_dirs.contains(dir))
        .or_else(|| {
            Path::new(file.directory())
                .ancestors()
                .filter_map(Path::to_str)
                .find(|dir| tree.bazel_dirs.contains(dir))
        })
        .unwrap_or("")
}

fn referenced_file(tree: &SourceTree<'_>, package: &str, value: &str) -> Option<String> {
    if value.is_empty() || value.starts_with('@') || value.chars().any(char::is_control) {
        return None;
    }
    [package, ""].into_iter().find_map(|base| {
        let path = local_path(Path::new(base), Path::new(value))?
            .into_os_string()
            .into_string()
            .ok()?;
        (tree.data.contains_key(path.as_str())
            || tree
                .files
                .binary_search_by_key(&path.as_str(), |file| file.path)
                .is_ok())
        .then_some(path)
    })
}

fn label(package: &str, value: &str) -> Option<String> {
    if value.starts_with(':') {
        return Some(format!("//{package}{value}"));
    }
    let absolute = value.strip_prefix("//")?;
    if absolute.contains(':') {
        return Some(value.to_owned());
    }
    let name = absolute
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())?;
    Some(format!("{value}:{name}"))
}
