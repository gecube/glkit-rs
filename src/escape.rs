use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

/// What a path segment keeps as it is: the unreserved characters and the
/// sub-delimiters a segment may carry. Everything else is escaped, `/` too,
/// as Go's `url.PathEscape` does.
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~')
    .remove(b'$')
    .remove(b'&')
    .remove(b'+')
    .remove(b':')
    .remove(b'=')
    .remove(b'@');

/// Escapes s as one segment of a URL path.
pub(crate) fn segment(s: &str) -> String {
    utf8_percent_encode(s, SEGMENT).to_string()
}

/// Escapes each segment of a slash-separated path, keeping the slashes.
pub(crate) fn path(p: &str) -> String {
    p.split('/').map(segment).collect::<Vec<_>>().join("/")
}

#[cfg(test)]
mod tests {
    #[test]
    fn segment_escapes_like_go_path_escape() {
        assert_eq!(super::segment("group/sub repo"), "group%2Fsub%20repo");
        assert_eq!(super::segment("a$&+:=@-_.~b"), "a$&+:=@-_.~b");
        assert_eq!(super::segment("#?;,!*'()é"), "%23%3F%3B%2C%21%2A%27%28%29%C3%A9");
        assert_eq!(super::path("dir with space/#1?.yaml"), "dir%20with%20space/%231%3F.yaml");
    }
}
