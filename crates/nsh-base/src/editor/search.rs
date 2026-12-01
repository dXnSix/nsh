//! Find and replace: the matches of an [`EditorSearch`] in the text, what
//! replaces each, and stepping from one match to the next.
//!
//! A plain query is escaped into a regular expression, so both kinds run on
//! `regex`: its case-insensitive matching folds Unicode case (`É` finds `é`,
//! `Σ` finds `ς`), and it runs in linear time whatever the app's query is.
//! `^` and `$` match at every line's start and end, as editors' searches do.

use std::ops::Range;

use nsh_core::prelude::SharedString;
use regex::{Regex, RegexBuilder};

use super::{buffer::Buffer, data::EditorSearch};

/// The regular expression of the last search, kept while its query and
/// options stay: an active search runs again after every edit, and
/// compiling its regex each time cost more than the finding.
#[derive(Default)]
pub(crate) struct Compiled(Option<(Query, Result<Option<Regex>, String>)>);

/// What a search's regex is compiled from: the query, case sensitivity and
/// whether it is a regex.
type Query = (SharedString, bool, bool);

impl Compiled {
    /// The regex `search` runs (see [`compile`]), compiled once per query.
    fn get(&mut self, search: &EditorSearch) -> Result<Option<Regex>, String> {
        let key = (search.query.clone(), search.case_sensitive, search.regex);
        match &self.0 {
            Some((cached, regex)) if *cached == key => regex.clone(),
            _ => self.0.insert((key, compile(search))).1.clone(),
        }
    }
}

/// Every match of `search` (at most `limit`); Err with the regex error for an
/// invalid regular expression. An empty query finds nothing. A regular
/// expression may match empty ranges (`^` finds every line's start, so a
/// replacement can prefix lines), never two at one offset.
pub(crate) fn find_all(
    buffer: &Buffer,
    search: &EditorSearch,
    compiled: &mut Compiled,
    limit: usize,
) -> Result<Vec<Range<usize>>, String> {
    let Some(regex) = compiled.get(search)? else {
        return Ok(Vec::new());
    };
    let text = buffer.text();
    Ok(matches(&regex, &text, search.whole_word, limit))
}

/// The text replacing match `range` (`$1`, `${name}` expanded for regexes;
/// `$$` is a `$`). A plain query's replacement is `with` as written. When
/// `search.preserve_case` is set, the replacement's casing adapts to the
/// matched text (after regex capture expansion).
pub(crate) fn replacement(
    buffer: &Buffer,
    range: Range<usize>,
    search: &EditorSearch,
    compiled: &mut Compiled,
    with: &str,
) -> String {
    let replaced = if !search.regex {
        with.to_owned()
    } else if let Ok(Some(regex)) = compiled.get(search) {
        // The lines the match is on are all the context `^`, `$` and `\b` look
        // at (lines end at '\n'), so the regex sees what it saw in the whole text
        // without building it again for every replacement.
        let start = buffer.line_start(buffer.line_of(range.start));
        let end = buffer.line_end(buffer.line_of(range.end));
        let context = buffer.slice(start..end.max(range.end));
        expand(&regex, &context, range.start - start, with)
    } else {
        with.to_owned()
    };
    if search.preserve_case {
        let matched = buffer.slice(range);
        apply_preserve_case(&matched, &replaced)
    } else {
        replaced
    }
}

/// What replacing each of `matches` (found by `search`) with `with` does:
/// the edits for one undo step. Compiles the regex and builds the text once,
/// where calling [`replacement`] per match would do both every time.
pub(crate) fn replace_all(
    buffer: &Buffer,
    matches: &[Range<usize>],
    search: &EditorSearch,
    compiled: &mut Compiled,
    with: &str,
) -> Vec<(Range<usize>, String)> {
    let regex = match compiled.get(search) {
        Ok(Some(regex)) if search.regex => Some(regex),
        _ => None,
    };
    let text = (regex.is_some() || search.preserve_case).then(|| buffer.text());
    matches
        .iter()
        .map(|range| {
            let mut replaced = match (&regex, &text) {
                (Some(regex), Some(text)) => expand(regex, text, range.start, with),
                _ => with.to_owned(),
            };
            if search.preserve_case
                && let Some(matched) = text.as_deref().and_then(|t| t.get(range.clone()))
            {
                replaced = apply_preserve_case(matched, &replaced);
            }
            (range.clone(), replaced)
        })
        .collect()
}

/// Adjusts `replacement`'s casing to match the casing pattern of `matched`
/// (VS Code Preserve Case / `AB` semantics):
/// - If `matched` is empty, `replacement` is empty, or `matched` has no cased
///   characters, returns `replacement` unchanged.
/// - If all cased characters in `matched` are uppercase (`URL`, `FOO_BAR`),
///   returns `replacement.to_uppercase()`.
/// - If all cased characters in `matched` are lowercase (`url`, `foo_bar`),
///   returns `replacement.to_lowercase()`.
/// - If `matched` is Title Case (`Url`, `Button`), uppercases the first cased
///   character of `replacement` and lowercases the rest (or title-cases each
///   whitespace-separated word when both `matched` and `replacement` are
///   multi-word).
/// - Otherwise (mixed / `camelCase` / `PascalCase`, e.g. `fooBar` vs `FooBar`),
///   applies the case of `matched`'s first cased character to `replacement`'s
///   first cased character, keeping the rest of `replacement` intact.
pub(crate) fn apply_preserve_case(matched: &str, replacement: &str) -> String {
    if matched.is_empty() || replacement.is_empty() {
        return replacement.to_owned();
    }

    let mut has_upper = false;
    let mut has_lower = false;
    let mut first_cased_upper = None;
    let mut rest_all_lower = true;

    for c in matched.chars() {
        if c.is_uppercase() {
            has_upper = true;
            if first_cased_upper.is_none() {
                first_cased_upper = Some(true);
            } else {
                rest_all_lower = false;
            }
        } else if c.is_lowercase() {
            has_lower = true;
            if first_cased_upper.is_none() {
                first_cased_upper = Some(false);
            }
        }
    }

    let Some(first_upper) = first_cased_upper else {
        return replacement.to_owned();
    };

    if has_upper && !has_lower {
        return replacement.to_uppercase();
    }
    if has_lower && !has_upper {
        return replacement.to_lowercase();
    }
    if first_upper && rest_all_lower {
        return title_case_single(replacement);
    }
    if is_multi_word_title_case(matched) && replacement.chars().any(char::is_whitespace) {
        return title_case_words(replacement);
    }
    apply_first_cased(replacement, first_upper)
}

fn title_case_single(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut titled = false;
    for c in s.chars() {
        if !titled && (c.is_uppercase() || c.is_lowercase()) {
            out.extend(c.to_uppercase());
            titled = true;
        } else {
            out.extend(c.to_lowercase());
        }
    }
    out
}

fn is_multi_word_title_case(s: &str) -> bool {
    let mut cased_words = 0usize;
    for word in s.split_whitespace() {
        let mut first_upper = None;
        for c in word.chars() {
            if c.is_uppercase() {
                if first_upper.is_none() {
                    first_upper = Some(true);
                } else {
                    return false;
                }
            } else if c.is_lowercase() && first_upper.is_none() {
                return false;
            }
        }
        if first_upper == Some(true) {
            cased_words += 1;
        }
    }
    cased_words >= 2
}

fn title_case_words(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut word_titled = false;
    for c in s.chars() {
        if c.is_whitespace() {
            out.push(c);
            word_titled = false;
        } else if !word_titled && (c.is_uppercase() || c.is_lowercase()) {
            out.extend(c.to_uppercase());
            word_titled = true;
        } else {
            out.extend(c.to_lowercase());
        }
    }
    out
}

fn apply_first_cased(s: &str, upper: bool) -> String {
    let mut out = String::with_capacity(s.len());
    let mut done = false;
    for c in s.chars() {
        if !done && (c.is_uppercase() || c.is_lowercase()) {
            if upper {
                out.extend(c.to_uppercase());
            } else {
                out.extend(c.to_lowercase());
            }
            done = true;
        } else {
            out.push(c);
        }
    }
    out
}

/// The index of the first match at or after `offset` (wrapping to 0).
/// `matches` are sorted, as [`find_all`] returns them.
pub(crate) fn next_match(matches: &[Range<usize>], offset: usize) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    let index = matches.partition_point(|m| m.start < offset);
    Some(if index == matches.len() { 0 } else { index })
}

/// The index of the last match starting before `offset` (wrapping to the
/// last one).
pub(crate) fn previous_match(matches: &[Range<usize>], offset: usize) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    let index = matches.partition_point(|m| m.start < offset);
    Some(if index == 0 {
        matches.len() - 1
    } else {
        index - 1
    })
}

/// The matches that lie inside one of `scope`'s ranges (a search in the
/// selection): both kinds sorted, as [`find_all`] returns matches.
pub(crate) fn within<'a>(
    matches: Vec<Range<usize>>,
    scope: impl IntoIterator<Item = &'a Range<usize>>,
) -> Vec<Range<usize>> {
    let mut scope: Vec<&Range<usize>> = scope.into_iter().collect();
    crate::sort::sort_by_key(&mut scope, |r| (r.start, r.end));
    matches
        .into_iter()
        .filter(|m| {
            // The last scope starting at or before the match is the only one
            // that can hold it, unless scopes overlap: check those before it
            // that still reach the match's end.
            let index = scope.partition_point(|r| r.start <= m.start);
            scope[..index].iter().rev().any(|r| m.end <= r.end)
        })
        .collect()
}

/// The regular expression `search` runs; None for an empty query.
fn compile(search: &EditorSearch) -> Result<Option<Regex>, String> {
    let query = search.query.as_str();
    if query.is_empty() {
        return Ok(None);
    }
    let pattern = if search.regex {
        query.to_owned()
    } else {
        // The text's lines end with '\n' only: a pasted "\r\n" still finds
        // the line breaks it was copied from.
        regex::escape(&query.replace("\r\n", "\n").replace('\r', "\n"))
    };
    RegexBuilder::new(&pattern)
        .case_insensitive(!search.case_sensitive)
        .multi_line(true)
        .build()
        .map(Some)
        .map_err(|error| error.to_string())
}

/// The matches of `regex` in `text`, sorted; with `whole_word` only those
/// whose ends are word boundaries.
fn matches(regex: &Regex, text: &str, whole_word: bool, limit: usize) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut at = 0;
    // Where the last match ended: an empty match right there is the empty
    // rest of that match, not one of its own (as `find_iter` skips it).
    let mut last_end = None;
    while at <= text.len() && found.len() < limit {
        let Some(m) = regex.find_at(text, at) else {
            break;
        };
        let range = m.range();
        let accepted = !(range.is_empty() && last_end == Some(range.start))
            && (!whole_word || is_whole_word(text, &range));
        if accepted {
            last_end = Some(range.end);
            found.push(range.clone());
            at = if range.is_empty() {
                next_char(text, range.end)
            } else {
                range.end
            };
        } else {
            // A rejected match may hide one starting inside it (`ab` in
            // "xab ab" for the word "ab"): try again one char further.
            at = next_char(text, range.start);
        }
    }
    found
}

/// Whether `range` starts and ends at a word boundary: a non-word char (or
/// the text's edge) on at least one side of each end, so a query starting or
/// ending with punctuation (`.len`, `foo(`) still finds whole-word matches.
fn is_whole_word(text: &str, range: &Range<usize>) -> bool {
    let before = text[..range.start].chars().next_back();
    let first = text[range.start..range.end].chars().next();
    let last = text[range.start..range.end].chars().next_back();
    let after = text[range.end..].chars().next();
    let left = !before.is_some_and(is_word) || !first.is_some_and(is_word);
    let right = !after.is_some_and(is_word) || !last.is_some_and(is_word);
    left && right
}

/// A word character, for every language: letters, digits and `_`.
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The offset after the char at `offset` (past the text's end at its end).
fn next_char(text: &str, offset: usize) -> usize {
    text[offset..]
        .chars()
        .next()
        .map_or(offset + 1, |c| offset + c.len_utf8())
}

/// `with` expanded with the captures of the match of `regex` at `start` of
/// `text`; `with` as written when the regex no longer matches there.
fn expand(regex: &Regex, text: &str, start: usize, with: &str) -> String {
    match regex.captures_at(text, start) {
        Some(captures) if captures.get(0).is_some_and(|m| m.start() == start) => {
            let mut out = String::new();
            captures.expand(with, &mut out);
            out
        }
        _ => with.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search(query: &str) -> EditorSearch {
        EditorSearch::new(query.to_owned())
    }

    fn find(text: &str, search: &EditorSearch) -> Vec<Range<usize>> {
        find_all(
            &Buffer::new(text),
            search,
            &mut Compiled::default(),
            usize::MAX,
        )
        .unwrap()
    }

    /// The texts matched (in a text without '\r', whose offsets the
    /// buffer keeps).
    fn found<'a>(text: &'a str, search: &EditorSearch) -> Vec<&'a str> {
        find(text, search).into_iter().map(|r| &text[r]).collect()
    }

    #[test]
    fn empty_query_and_empty_text_find_nothing() {
        assert!(find("abc", &search("")).is_empty());
        assert!(find("", &search("a")).is_empty());
        let mut regex = search("");
        regex.regex = true;
        assert!(find("abc", &regex).is_empty());
    }

    #[test]
    fn plain_queries_are_literal_and_ignore_case() {
        assert_eq!(find("a.b aXb A.B", &search("a.b")), vec![0..3, 8..11]);
        assert_eq!(
            found("Foo foo FOO", &search("foo")),
            vec!["Foo", "foo", "FOO"]
        );
        let mut sensitive = search("foo");
        sensitive.case_sensitive = true;
        assert_eq!(find("Foo foo FOO", &sensitive), vec![4..7]);
        assert_eq!(find("(a+b)*", &search("(a+b)")), vec![0..5]);
        assert_eq!(find("$1 $1", &search("$1")), vec![0..2, 3..5]);
    }

    #[test]
    fn case_folding_is_unicode() {
        assert_eq!(
            found("École école ÉCOLE", &search("école")),
            vec!["École", "école", "ÉCOLE"]
        );
        // Σ, σ and the final ς fold together.
        assert_eq!(found("ΣΊΣΥΦΟΣ σίσυφος", &search("σίσυφοσ")).len(), 2);
        assert_eq!(found("Straße STRASSE", &search("straße")), vec!["Straße"]);
    }

    #[test]
    fn multibyte_offsets_are_byte_offsets() {
        let text = "你好，世界。世界！";
        let ranges = find(text, &search("世界"));
        assert_eq!(ranges, vec![9..15, 18..24]);
        assert_eq!(&text[ranges[1].clone()], "世界");
        let emoji = "👋🏽 hi 👋🏽";
        assert_eq!(find(emoji, &search("👋🏽")), vec![0..8, 12..20]);
    }

    #[test]
    fn whole_words() {
        let mut word = search("ab");
        word.whole_word = true;
        assert_eq!(find("ab xab abx ab_ ab", &word), vec![0..2, 15..17]);
        // A rejected match does not hide one starting inside it.
        let mut aa = search("aa");
        aa.whole_word = true;
        assert_eq!(find("aaa aa", &aa), vec![4..6]);
        // Ends that are punctuation are boundaries themselves.
        let mut dot = search(".len");
        dot.whole_word = true;
        assert_eq!(find("s.len() s.length", &dot), vec![1..5]);
        // Letters of any script are word chars.
        let mut cjk = search("世界");
        cjk.whole_word = true;
        assert!(find("你好世界", &cjk).is_empty());
        assert_eq!(find("你好 世界", &cjk), vec![7..13]);
        let mut e = search("é");
        e.whole_word = true;
        assert_eq!(find("café é", &e), vec![6..8]);
    }

    #[test]
    fn regexes_and_their_errors() {
        let mut digits = search(r"\d+");
        digits.regex = true;
        assert_eq!(found("a1 b22\nc333", &digits), vec!["1", "22", "333"]);
        let mut bad = search("(a");
        bad.regex = true;
        assert!(find_all(&Buffer::new("a"), &bad, &mut Compiled::default(), 10).is_err());
        let mut lines = search("^\\w+$");
        lines.regex = true;
        assert_eq!(found("one\ntwo three\nfour", &lines), vec!["one", "four"]);
        let mut insensitive = search("[a-z]+");
        insensitive.regex = true;
        assert_eq!(found("ABC", &insensitive), vec!["ABC"]);
    }

    #[test]
    fn empty_regex_matches_once_per_offset() {
        let mut starts = search("^");
        starts.regex = true;
        assert_eq!(find("a\nb\n", &starts), vec![0..0, 2..2, 4..4]);
        let mut stars = search("a*");
        stars.regex = true;
        assert_eq!(find("aab", &stars), vec![0..2, 3..3]);
        // Empty matches step over multibyte chars.
        let mut empty = search("x*");
        empty.regex = true;
        assert_eq!(find("é", &empty), vec![0..0, 2..2]);
    }

    #[test]
    fn limits_and_line_breaks() {
        assert_eq!(
            find_all(
                &Buffer::new("aaaa"),
                &search("a"),
                &mut Compiled::default(),
                2
            )
            .unwrap(),
            vec![0..1, 1..2]
        );
        // The buffer's "\r\n" are '\n'; a query with "\r\n" still finds them.
        assert_eq!(find("a\r\nb\r\n", &search("a\r\nb")), vec![0..3]);
        assert_eq!(find("tab\there", &search("\t")), vec![3..4]);
        assert_eq!(find("end", &search("end")), vec![0..3]);
    }

    #[test]
    fn replacements() {
        let buffer = Buffer::new("let a = 1;\nlet bb = 22;");
        let mut assign = search(r"let (?P<name>\w+) = (\d+)");
        assign.regex = true;
        let matches = find_all(&buffer, &assign, &mut Compiled::default(), 10).unwrap();
        assert_eq!(matches.len(), 2);
        assert_eq!(
            replacement(
                &buffer,
                matches[1].clone(),
                &assign,
                &mut Compiled::default(),
                "const ${name}: i32 = $2 $$"
            ),
            "const bb: i32 = 22 $"
        );
        let plain = search("a");
        assert_eq!(
            replacement(&buffer, 4..5, &plain, &mut Compiled::default(), "$1"),
            "$1"
        );
        let edits = replace_all(
            &buffer,
            &matches,
            &assign,
            &mut Compiled::default(),
            "${name}=$2",
        );
        assert_eq!(
            edits,
            vec![(0..9, "a=1".to_owned()), (11..22, "bb=22".to_owned())]
        );
    }

    #[test]
    fn replacement_sees_the_line_around_the_match() {
        let buffer = Buffer::new("xfoo\nfoo bar");
        let mut start = search("^(foo)");
        start.regex = true;
        let matches = find_all(&buffer, &start, &mut Compiled::default(), 10).unwrap();
        assert_eq!(matches, vec![5..8]);
        assert_eq!(
            replacement(&buffer, 5..8, &start, &mut Compiled::default(), "[$1]"),
            "[foo]"
        );
        // A range the regex does not match (the text changed) keeps `with`.
        assert_eq!(
            replacement(&buffer, 1..4, &start, &mut Compiled::default(), "[$1]"),
            "[$1]"
        );
        let mut prefix = search("^");
        prefix.regex = true;
        let lines = find_all(&buffer, &prefix, &mut Compiled::default(), 10).unwrap();
        let edits = replace_all(&buffer, &lines, &prefix, &mut Compiled::default(), "// ");
        assert_eq!(
            edits,
            vec![(0..0, "// ".to_owned()), (5..5, "// ".to_owned())]
        );
    }

    #[test]
    fn stepping_wraps() {
        let matches = vec![2..4, 6..8, 10..12];
        assert_eq!(next_match(&matches, 0), Some(0));
        assert_eq!(next_match(&matches, 2), Some(0));
        assert_eq!(next_match(&matches, 3), Some(1));
        assert_eq!(next_match(&matches, 11), Some(0));
        assert_eq!(previous_match(&matches, 6), Some(0));
        assert_eq!(previous_match(&matches, 7), Some(1));
        assert_eq!(previous_match(&matches, 2), Some(2));
        assert_eq!(previous_match(&matches, 100), Some(2));
        assert_eq!(next_match(&[], 0), None);
        assert_eq!(previous_match(&[], 0), None);
    }

    #[test]
    fn matches_within_a_scope() {
        let matches = vec![0..2, 3..5, 6..8, 9..9, 10..12];
        let scope = [9..12, 2..6];
        assert_eq!(within(matches.clone(), &scope), vec![3..5, 9..9, 10..12]);
        assert_eq!(within(matches, &[]), Vec::<Range<usize>>::new());
    }

    #[test]
    fn preserve_case_defaults_to_false() {
        assert!(!EditorSearch::default().preserve_case);
        assert!(!EditorSearch::new("foo").preserve_case);
    }

    #[test]
    fn apply_preserve_case_patterns() {
        // ALL CAPS
        assert_eq!(apply_preserve_case("URL", "uri"), "URI");
        assert_eq!(apply_preserve_case("FOO_BAR", "baz_qux"), "BAZ_QUX");
        assert_eq!(apply_preserve_case("A", "bar"), "BAR");

        // all lower
        assert_eq!(apply_preserve_case("url", "URI"), "uri");
        assert_eq!(apply_preserve_case("foo_bar", "BAZ_QUX"), "baz_qux");
        assert_eq!(apply_preserve_case("a", "BAR"), "bar");

        // Title Case (single-word and multi-word)
        assert_eq!(apply_preserve_case("Url", "uri"), "Uri");
        assert_eq!(apply_preserve_case("Url", "URI"), "Uri");
        assert_eq!(apply_preserve_case("Button", "CARD"), "Card");
        assert_eq!(
            apply_preserve_case("Hello World", "good morning"),
            "Good Morning"
        );
        assert_eq!(
            apply_preserve_case("Hello World", "GOOD MORNING"),
            "Good Morning"
        );

        // camelCase & PascalCase
        assert_eq!(apply_preserve_case("fooBar", "BazQux"), "bazQux");
        assert_eq!(apply_preserve_case("fooBar", "bazQux"), "bazQux");
        assert_eq!(apply_preserve_case("FooBar", "bazQux"), "BazQux");
        assert_eq!(apply_preserve_case("FooBar", "BazQux"), "BazQux");
        assert_eq!(
            apply_preserve_case("getUserName", "FetchProfile"),
            "fetchProfile"
        );
        assert_eq!(
            apply_preserve_case("GetUserName", "fetchProfile"),
            "FetchProfile"
        );

        // Unicode
        assert_eq!(apply_preserve_case("ÉCOLE", "collège"), "COLLÈGE");
        assert_eq!(apply_preserve_case("école", "COLLÈGE"), "collège");
        assert_eq!(apply_preserve_case("École", "COLLÈGE"), "Collège");
        assert_eq!(apply_preserve_case("éCole", "Collège"), "collège");
        assert_eq!(apply_preserve_case("ÉCole", "collège"), "Collège");

        // Empty, digits, punctuation, and uncased scripts leave replacement unchanged
        assert_eq!(apply_preserve_case("", "Bar"), "Bar");
        assert_eq!(apply_preserve_case("URL", ""), "");
        assert_eq!(apply_preserve_case("12345", "Bar"), "Bar");
        assert_eq!(apply_preserve_case("---_...", "Bar"), "Bar");
        assert_eq!(apply_preserve_case("世界", "Bar"), "Bar");
    }

    #[test]
    fn replacement_and_replace_all_with_preserve_case() {
        let buffer = Buffer::new("URL url Url fooBar FooBar");

        // preserve_case = true on plain literal search (single replacement & replace_all)
        let mut s = search("url");
        s.preserve_case = true;
        let mut compiled = Compiled::default();
        let matches = find_all(&buffer, &s, &mut compiled, 10).unwrap();
        assert_eq!(matches, vec![0..3, 4..7, 8..11]);
        assert_eq!(
            replacement(&buffer, matches[0].clone(), &s, &mut compiled, "uri"),
            "URI"
        );
        assert_eq!(
            replacement(&buffer, matches[1].clone(), &s, &mut compiled, "URI"),
            "uri"
        );
        assert_eq!(
            replacement(&buffer, matches[2].clone(), &s, &mut compiled, "URI"),
            "Uri"
        );
        let edits = replace_all(&buffer, &matches, &s, &mut compiled, "uri");
        assert_eq!(
            edits,
            vec![
                (0..3, "URI".to_owned()),
                (4..7, "uri".to_owned()),
                (8..11, "Uri".to_owned()),
            ]
        );

        // preserve_case = true on camelCase / PascalCase
        let mut camel = search("foobar");
        camel.preserve_case = true;
        let camel_matches = find_all(&buffer, &camel, &mut compiled, 10).unwrap();
        let camel_edits = replace_all(&buffer, &camel_matches, &camel, &mut compiled, "BazQux");
        assert_eq!(
            camel_edits,
            vec![(12..18, "bazQux".to_owned()), (19..25, "BazQux".to_owned()),]
        );

        // preserve_case = false keeps exact replacement casing
        let plain = search("url");
        let plain_edits = replace_all(&buffer, &matches, &plain, &mut compiled, "Uri");
        assert_eq!(
            plain_edits,
            vec![
                (0..3, "Uri".to_owned()),
                (4..7, "Uri".to_owned()),
                (8..11, "Uri".to_owned()),
            ]
        );
    }

    #[test]
    fn regex_capture_replacement_with_preserve_case() {
        let buffer = Buffer::new("OLD_ITEM old_item Old_item");
        let mut re = search(r"old_(?P<item>\w+)");
        re.regex = true;
        re.preserve_case = true;
        let mut compiled = Compiled::default();
        let matches = find_all(&buffer, &re, &mut compiled, 10).unwrap();
        assert_eq!(matches.len(), 3);

        // Single replacement applies preserve_case after capture expansion
        assert_eq!(
            replacement(
                &buffer,
                matches[0].clone(),
                &re,
                &mut compiled,
                "new_${item}"
            ),
            "NEW_ITEM"
        );
        assert_eq!(
            replacement(
                &buffer,
                matches[1].clone(),
                &re,
                &mut compiled,
                "NEW_${item}"
            ),
            "new_item"
        );
        assert_eq!(
            replacement(
                &buffer,
                matches[2].clone(),
                &re,
                &mut compiled,
                "NEW_${item}"
            ),
            "New_item"
        );

        // Batch replace_all with regex captures + preserve_case
        let edits = replace_all(&buffer, &matches, &re, &mut compiled, "new_$1");
        assert_eq!(
            edits,
            vec![
                (0..8, "NEW_ITEM".to_owned()),
                (9..17, "new_item".to_owned()),
                (18..26, "New_item".to_owned()),
            ]
        );
    }
}
