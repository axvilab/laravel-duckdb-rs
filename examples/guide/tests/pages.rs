//! The pages in `docs/`: each has its front matter and a heading of its title, its links and
//! pictures lead somewhere, the menu names every folder, and every Rust block is code of this
//! crate, which compiles.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// A page: its path, front matter and text.
struct Page {
    path: PathBuf,
    title: String,
    summary: String,
    order: Option<u32>,
    text: String,
}

fn docs() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs")
}

/// The files under `directory` with `extension`, in name order.
fn files(directory: &Path, extension: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files(&path, extension));
        } else if path.extension().is_some_and(|found| found == extension) {
            found.push(path);
        }
    }
    found.sort();

    found
}

fn pages() -> Vec<Page> {
    files(&docs(), "md").into_iter().map(|path| read(&path)).collect()
}

fn read(path: &Path) -> Page {
    let text = fs::read_to_string(path).unwrap();
    let mut page = Page {
        path: path.to_owned(),
        title: String::new(),
        summary: String::new(),
        order: None,
        text: text.clone(),
    };
    let Some(front) = text.strip_prefix("---\n").and_then(|rest| rest.split_once("\n---\n")) else {
        return page;
    };
    for line in front.0.lines() {
        let Some((key, value)) = line.split_once(": ") else {
            continue;
        };
        match key {
            "title" => page.title = value.to_owned(),
            "summary" => page.summary = value.to_owned(),
            "order" => page.order = value.parse().ok(),
            _ => {}
        }
    }
    page.text = front.1.to_owned();

    page
}

/// The lines of `text` outside fenced code blocks.
fn prose(text: &str) -> Vec<&str> {
    let mut fenced = false;
    text.lines()
        .filter(|line| {
            if line.trim_start().starts_with("```") {
                fenced = !fenced;
                return false;
            }
            !fenced
        })
        .collect()
}

/// `line` without its inline code.
fn without_code(line: &str) -> String {
    line.split('`').step_by(2).collect()
}

/// The targets of the links and pictures in `text`.
fn links(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for line in prose(text) {
        let line = without_code(line);
        let mut rest = line.as_str();
        while let Some(start) = rest.find("](") {
            rest = &rest[start + 2..];
            let Some(end) = rest.find(')') else {
                break;
            };
            found.push(rest[..end].to_owned());
            rest = &rest[end..];
        }
    }

    found
}

/// The anchors of the headings in `text`, as GitHub makes them.
fn anchors(text: &str) -> BTreeSet<String> {
    prose(text)
        .into_iter()
        .filter_map(|line| line.strip_prefix('#'))
        .map(|heading| {
            heading
                .trim_start_matches('#')
                .trim()
                .to_lowercase()
                .chars()
                .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
                .map(|c| if c == ' ' { '-' } else { c })
                .collect()
        })
        .collect()
}

#[test]
fn every_page_has_its_front_matter_and_a_heading_of_its_title() {
    let pages = pages();
    assert!(pages.len() > 10, "{} pages", pages.len());
    for page in pages {
        let path = page.path.display();
        assert!(!page.title.is_empty(), "{path}: no title");
        assert!(page.summary.ends_with('.'), "{path}: the summary is one sentence");
        assert!(
            !page.summary.trim_end_matches('.').contains(". "),
            "{path}: the summary is one sentence"
        );
        assert!(page.order.is_some(), "{path}: no order");
        let heading = prose(&page.text).into_iter().find(|line| line.starts_with('#'));
        assert_eq!(heading, Some(format!("# {}", page.title).as_str()), "{path}");
    }
}

#[test]
fn the_menu_names_every_folder_in_order() {
    let menu = fs::read_to_string(docs().join("menu.toml")).unwrap();
    let named: Vec<_> = menu
        .lines()
        .filter_map(|line| {
            line.split_once("folder = \"")?
                .1
                .split_once('"')
                .map(|(folder, _)| folder)
        })
        .collect();
    let mut folders: Vec<_> = fs::read_dir(docs())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_dir() && path.file_name().is_some_and(|name| name != "images"))
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    folders.sort();
    let mut sorted = named.clone();
    sorted.sort_unstable();

    assert_eq!(sorted, folders);
    assert_eq!(named, ["start", "guide", "reference", "further"]);
}

#[test]
fn every_link_and_picture_leads_somewhere() {
    let mut broken = Vec::new();
    for page in pages() {
        for link in links(&page.text) {
            if link.starts_with("https://") || link.starts_with("http://") {
                continue;
            }
            let (file, anchor) = link.split_once('#').unwrap_or((&link, ""));
            let target = if file.is_empty() {
                page.path.clone()
            } else {
                page.path.parent().unwrap().join(file)
            };
            let fine = match Path::new(file).extension().and_then(|extension| extension.to_str()) {
                _ if file.is_empty() => true,
                Some("md") => target.is_file(),
                Some("png") => file.starts_with("images/") && target.is_file(),
                _ => false,
            };
            let anchored = anchor.is_empty() || (fine && anchors(&read(&target).text).contains(anchor));
            if !fine || !anchored {
                broken.push(format!("{}: {link}", page.path.display()));
            }
        }
    }

    assert!(broken.is_empty(), "broken links:\n{}", broken.join("\n"));
}

#[test]
fn the_pages_say_only_what_works_now() {
    for page in pages() {
        let text = page.text.to_lowercase();
        for promise in ["coming soon", "roadmap", "planned", "in a future", "not yet", "todo"] {
            assert!(!text.contains(promise), "{}: `{promise}`", page.path.display());
        }
    }
}

#[test]
fn every_rust_block_of_the_pages_is_code_of_this_crate() {
    let squeeze = |text: &str| text.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let here: String = files(root, "rs")
        .iter()
        .filter(|path| !path.starts_with(root.join("target")))
        .map(|path| squeeze(&fs::read_to_string(path).unwrap()))
        .collect();
    let mut checked = 0;
    let mut missing = Vec::new();
    for page in pages() {
        let mut block: Option<String> = None;
        for line in page.text.lines() {
            match (&mut block, line.trim_start()) {
                (None, "```rust") => block = Some(String::new()),
                (Some(code), "```") => {
                    checked += 1;
                    if !here.contains(&squeeze(code)) {
                        missing.push(format!("{}:\n{code}", page.path.display()));
                    }
                    block = None;
                }
                (Some(code), _) => {
                    code.push_str(line);
                    code.push('\n');
                }
                (None, _) => {}
            }
        }
    }

    assert!(checked > 20, "{checked} Rust blocks");
    assert!(
        missing.is_empty(),
        "blocks not in examples/guide:\n\n{}",
        missing.join("\n\n")
    );
}
