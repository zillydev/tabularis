//! Straightens the curly quotes a word processor or a chat puts around SQL
//! strings, without touching the ones inside a text value.

/// Replace curly quotes that delimit a string or a name with straight ones.
///
/// Whether a backslash escapes a quote and whether `#` starts a comment
/// depends on the dialect, so a quote is replaced only when it is outside of
/// text under every reading.
pub(super) fn straighten_delimiters(sql: &str) -> String {
    if !sql.contains(['\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}']) {
        return sql.to_string();
    }
    let chars: Vec<char> = sql.chars().collect();
    let readings = [(true, true), (true, false), (false, true), (false, false)]
        .map(|(escapes, hash_comments)| delimiters(&chars, escapes, hash_comments));
    chars
        .iter()
        .enumerate()
        .map(|(at, &c)| {
            let is_delimiter = readings.iter().all(|reading| reading[at]);
            match c {
                '\u{2018}' | '\u{2019}' if is_delimiter => '\'',
                '\u{201C}' | '\u{201D}' if is_delimiter => '"',
                _ => c,
            }
        })
        .collect()
}

/// For each character, whether it opens or closes a quoted text.
fn delimiters(chars: &[char], backslash_escapes: bool, hash_comments: bool) -> Vec<bool> {
    let mut found = vec![false; chars.len()];
    let mut at = 0;
    while at < chars.len() {
        let next = chars.get(at + 1).copied();
        let end = match (chars[at], next) {
            ('-', Some('-')) => find(chars, at, |rest| rest[0] == '\n'),
            ('#', _) if hash_comments => find(chars, at, |rest| rest[0] == '\n'),
            ('/', Some('*')) => find(chars, at + 2, |rest| rest.starts_with(&['*', '/'])),
            ('$', _) => match dollar_tag(&chars[at..]) {
                Some(tag) => find(chars, at + tag.len(), |rest| rest.starts_with(&tag))
                    .map(|end| end + tag.len() - 1),
                None => Some(at),
            },
            (open, _) => match closing_quotes(open) {
                Some(closing) => {
                    found[at] = true;
                    let close = closing_quote(chars, at + 1, closing, backslash_escapes);
                    if let Some(close) = close {
                        found[close] = true;
                    }
                    close
                }
                None => Some(at),
            },
        };
        match end {
            Some(end) => at = end + 1,
            None => break,
        }
    }
    found
}

/// The characters that end a text opened by `open`. Pasted text can mix a
/// straight quote on one side with a curly one on the other only by mistake,
/// so each kind ends with its own.
fn closing_quotes(open: char) -> Option<&'static [char]> {
    match open {
        '\'' => Some(&['\'']),
        '"' => Some(&['"']),
        '`' => Some(&['`']),
        '\u{2018}' | '\u{2019}' => Some(&['\u{2018}', '\u{2019}']),
        '\u{201C}' | '\u{201D}' => Some(&['\u{201C}', '\u{201D}']),
        _ => None,
    }
}

fn closing_quote(
    chars: &[char],
    from: usize,
    closing: &[char],
    backslash_escapes: bool,
) -> Option<usize> {
    let mut at = from;
    while at < chars.len() {
        if backslash_escapes && chars[at] == '\\' {
            at += 2;
        } else if closing.contains(&chars[at]) {
            return Some(at);
        } else {
            at += 1;
        }
    }
    None
}

fn find(chars: &[char], from: usize, matches: impl Fn(&[char]) -> bool) -> Option<usize> {
    (from..chars.len()).find(|&at| matches(&chars[at..]))
}

/// The opening `$tag$` of a dollar-quoted text.
fn dollar_tag(chars: &[char]) -> Option<Vec<char>> {
    let length = 1 + chars[1..]
        .iter()
        .position(|c| !(c.is_alphanumeric() || *c == '_'))?;
    (chars[length] == '$').then(|| chars[..=length].to_vec())
}

#[cfg(test)]
mod tests {
    use super::straighten_delimiters;

    #[test]
    fn delimiters_become_straight() {
        for (typed, sent) in [
            ("SELECT ‘value’, “column”", "SELECT 'value', \"column\""),
            ("SELECT ‘’, ‘a “b” c’", "SELECT '', 'a “b” c'"),
            ("SELECT 'a', ‘b’ -- it’s", "SELECT 'a', 'b' -- it’s"),
        ] {
            assert_eq!(straighten_delimiters(typed), sent);
        }
    }

    #[test]
    fn text_keeps_its_quotes() {
        for sql in [
            "INSERT INTO posts VALUES ('She said “no”')",
            "UPDATE posts SET body = 'It’s fine'",
            "SELECT 'it''s “x”'",
            "SELECT 'it\\'s “x”'",
            "SELECT 'C:\\', 'a’b'",
            "SELECT $$ “x” $$, $tag$ ‘y’ $tag$",
            "SELECT \"a “b”\", `c ’d`",
            "SELECT 1 /* “x” */",
            "# don't rerun\nINSERT INTO posts VALUES ('She said “no”')",
            "SELECT 'never closed “x”",
        ] {
            assert_eq!(straighten_delimiters(sql), sql);
        }
    }
}
