//! File and folder offers for `complete.path`.
use mercury_engine::text::completion_key;
use serde_json::{Value, json};
use std::{fs, path::Path};

pub(super) fn complete_path(base: &Path, word: &str) -> Vec<Value> {
    let word = word.trim_start_matches('@');
    // "/name" lists the root folder: split at its only slash, the folder would read as empty,
    // the working folder.
    let (folder, prefix) = match word.rsplit_once('/') {
        Some(("", prefix)) => ("/", prefix),
        Some(pair) => pair,
        None => ("", word),
    };
    let key = completion_key(prefix);
    let mut names: Vec<_> = fs::read_dir(base.join(folder)).into_iter().flatten().flatten()
        .map(|entry| (entry.file_name().to_string_lossy().into_owned(), entry.path().is_dir()))
        .filter(|(name, _)| completion_key(name).starts_with(&key) && (prefix.starts_with('.') || !name.starts_with('.')))
        .collect();
    names.sort();
    names.into_iter().take(50).map(|(name, dir)| {
        let path = match folder { "" => name.clone(), "/" => format!("/{name}"), _ => format!("{folder}/{name}") };
        json!({"text":if dir { format!("{path}/") } else { path },"display":name,"kind":if dir {"folder"} else {"file"}})
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_path_matches_decomposed_names_with_composed_typing() {
        let dir = tempfile::tempdir().unwrap();
        let accented = "Re\u{301}sume\u{301}.pdf";
        let hangul = "\u{1112}\u{1161}\u{11ab}\u{1100}\u{1173}\u{11af}\u{1106}\u{1165}\u{11ab}\u{1109}\u{1165}\u{11bc}.md";
        let folder = "E\u{301}bauches";
        fs::write(dir.path().join(accented), "x").unwrap();
        fs::write(dir.path().join(hangul), "x").unwrap();
        fs::create_dir(dir.path().join(folder)).unwrap();
        let one = complete_path(dir.path(), "@r\u{e9}su");
        assert_eq!(one.len(), 1, "{one:?}");
        assert_eq!(one[0]["text"], "Re\u{301}sume\u{301}.pdf", "the offered text keeps the on-disk spelling");
        let two = complete_path(dir.path(), "@\u{d55c}\u{ae00}");
        assert_eq!(two.len(), 1, "{two:?}");
        assert_eq!(two[0]["text"], hangul);
        let three = complete_path(dir.path(), "@\u{e9}bau");
        assert_eq!(three.len(), 1, "{three:?}");
        assert_eq!(three[0]["text"], format!("{folder}/"));
    }

    fn texts(rows: &[Value]) -> Vec<&str> {
        rows.iter().map(|row| row["text"].as_str().unwrap()).collect()
    }

    #[test]
    fn complete_path_offers_only_matching_names_and_hides_dot_files_until_asked() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["Notes.md", "notice.md", "other.md", ".notes"] {
            fs::write(dir.path().join(name), "x").unwrap();
        }
        assert_eq!(texts(&complete_path(dir.path(), "@NOT")), ["Notes.md", "notice.md"]);
        assert_eq!(texts(&complete_path(dir.path(), "@")), ["Notes.md", "notice.md", "other.md"]);
        assert_eq!(texts(&complete_path(dir.path(), "@.no")), [".notes"]);
    }

    #[test]
    fn complete_path_keeps_the_typed_folder_in_each_offer() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("docs/drafts")).unwrap();
        fs::write(dir.path().join("docs/design.md"), "x").unwrap();
        assert_eq!(complete_path(dir.path(), "@docs/d"), [
            json!({"text":"docs/design.md","display":"design.md","kind":"file"}),
            json!({"text":"docs/drafts/","display":"drafts","kind":"folder"}),
        ]);
    }

    #[test]
    fn complete_path_lists_the_root_folder_with_a_single_slash() {
        let dir = tempfile::tempdir().unwrap();
        let name = fs::read_dir("/").unwrap().flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .find(|name| !name.starts_with('.')).unwrap();
        let expected = format!("/{name}");
        let rows = complete_path(dir.path(), &expected);
        assert!(texts(&rows).iter().any(|text| text.trim_end_matches('/') == expected), "{expected}: {rows:?}");
    }
}
