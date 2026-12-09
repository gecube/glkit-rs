//! Writes the pieces of a GitLab merge request note that every reviewing tool
//! needs: markdown table rows and links to a file at a commit. What goes into
//! a cell is the caller's to escape.

/// Writes a table's header row and its separator.
pub fn table_head<I, S>(b: &mut String, cols: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let cols: Vec<S> = cols.into_iter().collect();
    table_row(b, &cols);
    table_row(b, cols.iter().map(|_| "---"));
}

/// Writes one table row: `| a | b |`.
pub fn table_row<I, S>(b: &mut String, cells: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    b.push('|');
    for c in cells {
        b.push(' ');
        b.push_str(c.as_ref());
        b.push_str(" |");
    }
    b.push('\n');
}

/// Links to `file` at commit `sha` in the project at `project_url`
/// (`CI_PROJECT_URL`), at `line` when given. `None` when there is nothing
/// safe to link: no sha, or a project URL that is not https.
pub fn blob_url(project_url: &str, sha: &str, file: &str, line: Option<u32>) -> Option<String> {
    if !project_url.starts_with("https://") || sha.is_empty() || file.is_empty() {
        return None;
    }
    let mut href = format!(
        "{}/-/blob/{}/{}",
        project_url.trim_end_matches('/'),
        crate::escape::segment(sha),
        crate::escape::path(file)
    );
    if let Some(line) = line.filter(|&l| l > 0) {
        href.push_str(&format!("#L{line}"));
    }
    Some(href)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table() {
        let mut b = String::new();
        table_head(&mut b, ["Code", "Where"]);
        table_row(&mut b, vec![String::from("`X-1`"), String::new()]);
        assert_eq!(b, "| Code | Where |\n| --- | --- |\n| `X-1` |  |\n");
    }

    #[test]
    fn blob_urls() {
        for (project, sha, file, line, want) in [
            (
                "https://gitlab.com/g/p",
                "abc",
                "a/b.yaml",
                Some(7),
                Some("https://gitlab.com/g/p/-/blob/abc/a/b.yaml#L7"),
            ),
            ("https://gitlab.com/g/p/", "abc", "a/b.yaml", None, Some("https://gitlab.com/g/p/-/blob/abc/a/b.yaml")),
            ("https://gitlab.com/g/p", "abc", "a/b.yaml", Some(0), Some("https://gitlab.com/g/p/-/blob/abc/a/b.yaml")),
            (
                "https://gitlab.com/g/p",
                "abc",
                "dir with space/#1?.yaml",
                None,
                Some("https://gitlab.com/g/p/-/blob/abc/dir%20with%20space/%231%3F.yaml"),
            ),
            ("http://gitlab.com/g/p", "abc", "a.yaml", None, None),
            ("javascript:alert(1)//", "abc", "a.yaml", None, None),
            ("https://gitlab.com/g/p", "", "a.yaml", None, None),
            ("https://gitlab.com/g/p", "abc", "", None, None),
        ] {
            assert_eq!(blob_url(project, sha, file, line).as_deref(), want, "{project} {sha} {file} {line:?}");
        }
    }
}
