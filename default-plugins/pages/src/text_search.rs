//! A search in a text (`/` in a conversation of the Agents page): words (all of them, as parts
//! of words; those in quotes together), close to them (fuzzy, for typos) or a regular
//! expression, matching case or not.

use std::ops::Range;

use regex::{Regex, RegexBuilder};

/// Whether a search matches case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Case {
    // only if what is searched has a capital letter
    #[default]
    Smart,
    Sensitive,
    Insensitive,
}

impl Case {
    pub fn next(self) -> Case {
        match self {
            Case::Smart => Case::Sensitive,
            Case::Sensitive => Case::Insensitive,
            Case::Insensitive => Case::Smart,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Case::Smart => "smart case",
            Case::Sensitive => "match case",
            Case::Insensitive => "ignore case",
        }
    }
}

/// How a search is done (what <Alt z>, <Alt r> and <Alt c> change).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub fuzzy: bool,
    pub regex: bool,
    pub case: Case,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            fuzzy: false,
            regex: false,
            case: Case::Smart,
        }
    }
}

impl Options {
    /// What the options are, for a footer: eg. "fuzzy · regex · smart case".
    pub fn label(self) -> String {
        let mut parts = vec![];
        if self.regex {
            parts.push("regex");
        } else if self.fuzzy {
            parts.push("fuzzy");
        }
        if words_apart() && !self.regex {
            parts.push("split words");
        }
        parts.push(self.case.label());
        parts.join(" · ")
    }
}

// Whether the words typed are split, searched for apart (a text matches if it has each,
// anywhere), or searched for together, as one phrase (the default). Set by the Agent search
// settings (see `agents::SearchSettings::split_words`); every search follows it.
// (Per thread: the plugin has one, and each test its own.)
thread_local! {
    static WORDS_APART: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn words_apart() -> bool {
    WORDS_APART.with(|apart| apart.get())
}

pub fn set_words_apart(apart: bool) {
    WORDS_APART.with(|cell| cell.set(apart));
}

/// A search, ready to look for in texts.
pub enum Matcher {
    // what to find, each (in its case, if `case_sensitive`) - a message has to have all of them
    Words {
        terms: Vec<String>,
        case_sensitive: bool,
        fuzzy: bool,
    },
    Regex(Regex),
    // a regular expression that is not one (why)
    Invalid(String),
}

impl Matcher {
    /// The search for `typed` with `options`; None if nothing is searched.
    pub fn new(typed: &str, options: Options) -> Option<Matcher> {
        if typed.trim().is_empty() {
            return None;
        }
        let case_sensitive = match options.case {
            Case::Smart => typed.chars().any(char::is_uppercase),
            Case::Sensitive => true,
            Case::Insensitive => false,
        };
        if options.regex {
            return Some(
                match RegexBuilder::new(typed)
                    .case_insensitive(!case_sensitive)
                    .size_limit(1 << 20)
                    .build()
                {
                    Ok(regex) => Matcher::Regex(regex),
                    Err(e) => Matcher::Invalid(first_line(&e.to_string())),
                },
            );
        }
        // (together: what is typed is one phrase, but for what is in quotes)
        let terms = if words_apart() || typed.contains('"') {
            terms_of(typed)
        } else {
            vec![typed.trim().to_owned()]
        };
        let terms: Vec<String> = terms
            .into_iter()
            .map(|term| {
                if case_sensitive {
                    term
                } else {
                    term.to_lowercase()
                }
            })
            .collect();
        if terms.is_empty() {
            return None;
        }
        Some(Matcher::Words {
            terms,
            case_sensitive,
            fuzzy: options.fuzzy,
        })
    }
    /// Why it can't search, if it can't (eg. a regular expression with a mistake).
    pub fn error(&self) -> Option<&str> {
        match self {
            Matcher::Invalid(e) => Some(e),
            _ => None,
        }
    }
    /// Whether a text (eg. a message) has what is searched: all the words, or the expression.
    pub fn matches(&self, text: &str) -> bool {
        match self {
            Matcher::Words { terms, .. } => terms
                .iter()
                .all(|term| !self.term_ranges(text, term).is_empty()),
            Matcher::Regex(regex) => regex.find_iter(text).any(|m| !m.is_empty()),
            Matcher::Invalid(_) => false,
        }
    }
    /// Where in `line` what is searched is (byte ranges), to highlight.
    pub fn ranges(&self, line: &str) -> Vec<Range<usize>> {
        let mut ranges = match self {
            Matcher::Words { terms, .. } => terms
                .iter()
                .flat_map(|term| self.term_ranges(line, term))
                .collect(),
            Matcher::Regex(regex) => regex
                .find_iter(line)
                .filter(|m| !m.is_empty())
                .map(|m| m.range())
                .collect(),
            Matcher::Invalid(_) => vec![],
        };
        ranges.sort_by_key(|r: &Range<usize>| (r.start, r.end));
        ranges
    }
    fn term_ranges(&self, text: &str, term: &str) -> Vec<Range<usize>> {
        let Matcher::Words {
            case_sensitive,
            fuzzy,
            ..
        } = self
        else {
            return vec![];
        };
        let haystack = if *case_sensitive {
            text.to_owned()
        } else {
            text.to_lowercase()
        };
        // (lowercasing changed where the characters are: eg. some non-latin letters)
        if haystack.len() != text.len() {
            return vec![];
        }
        let mut ranges: Vec<Range<usize>> = haystack
            .match_indices(term)
            .map(|(at, found)| at..at + found.len())
            .collect();
        // close words too (a typo or two), for a word long enough to tell
        if *fuzzy && !term.contains(' ') && term.chars().count() >= FUZZY_MIN_CHARS {
            let allowed = if term.chars().count() < 8 { 1 } else { 2 };
            for (at, word) in words_with_positions(&haystack) {
                let range = at..at + word.len();
                if ranges
                    .iter()
                    .any(|r| r.start < range.end && r.end > range.start)
                {
                    continue;
                }
                if edit_distance_at_most(word, term, allowed) {
                    ranges.push(range);
                }
            }
        }
        ranges
    }
}

/// The shortest a word is to be matched fuzzily (shorter ones would match too much).
const FUZZY_MIN_CHARS: usize = 5;

/// The terms of a search: its words, and what is in quotes as one.
fn terms_of(typed: &str) -> Vec<String> {
    let mut terms = vec![];
    let mut rest = typed.trim_start();
    while !rest.is_empty() {
        if let Some(quoted) = rest.strip_prefix('"') {
            let (phrase, after) = match quoted.find('"') {
                Some(end) => (&quoted[..end], &quoted[end + 1..]),
                // (still being typed)
                None => (quoted, ""),
            };
            if !phrase.trim().is_empty() {
                terms.push(phrase.to_owned());
            }
            rest = after.trim_start();
            continue;
        }
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        terms.push(rest[..end].to_owned());
        rest = rest[end..].trim_start();
    }
    terms
}

/// The words of a text (letters and digits), with where each starts.
fn words_with_positions(text: &str) -> Vec<(usize, &str)> {
    let mut words = vec![];
    let mut start = None;
    for (at, c) in text.char_indices() {
        match (c.is_alphanumeric() || c == '_', start) {
            (true, None) => start = Some(at),
            (false, Some(s)) => {
                words.push((s, &text[s..at]));
                start = None;
            },
            _ => {},
        }
    }
    if let Some(s) = start {
        words.push((s, &text[s..]));
    }
    words
}

/// Whether `a` becomes `b` with at most `max` characters added, taken out, changed or swapped
/// with the next.
fn edit_distance_at_most(a: &str, b: &str, max: usize) -> bool {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.len().abs_diff(b.len()) > max {
        return false;
    }
    // (optimal string alignment distance)
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for j in 0..=b.len() {
        d[0][j] = j;
    }
    for i in 1..=a.len() {
        let mut row_min = usize::MAX;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = best;
            row_min = row_min.min(best);
        }
        if row_min > max {
            return false;
        }
    }
    d[a.len()][b.len()] <= max
}

fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .last()
        .unwrap_or("not a regular expression")
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(typed: &str, options: Options, text: &str) -> Vec<String> {
        let matcher = Matcher::new(typed, options).unwrap();
        matcher
            .ranges(text)
            .into_iter()
            .map(|r| text[r].to_owned())
            .collect()
    }

    #[test]
    fn smart_case_matches_case_only_with_a_capital() {
        let options = Options::default();
        assert_eq!(
            found("zellij", options, "Zellij and zellij"),
            ["Zellij", "zellij"]
        );
        assert_eq!(found("Zellij", options, "Zellij and zellij"), ["Zellij"]);
        let insensitive = Options {
            case: Case::Insensitive,
            ..options
        };
        assert_eq!(found("Zellij", insensitive, "Zellij and zellij").len(), 2);
        let sensitive = Options {
            case: Case::Sensitive,
            ..options
        };
        assert_eq!(found("zellij", sensitive, "Zellij and zellij"), ["zellij"]);
    }

    #[test]
    fn all_the_words_are_needed_and_quotes_go_together() {
        super::set_words_apart(true);
        let matcher = Matcher::new("dock pane", Options::default()).unwrap();
        assert!(matcher.matches("pull the pane off the dock"));
        assert!(!matcher.matches("pull it off the dock"));
        let together = Matcher::new("\"the dock\"", Options::default()).unwrap();
        assert!(together.matches("off the dock"));
        assert!(!together.matches("the left dock"));
    }

    #[test]
    fn fuzzy_finds_words_with_a_typo() {
        let fuzzy = Options {
            fuzzy: true,
            ..Options::default()
        };
        assert_eq!(
            found("palete", fuzzy, "the command palette opens"),
            ["palette"]
        );
        assert!(found("palete", Options::default(), "the command palette opens").is_empty());
        // (short words: only as they are)
        assert!(found("doc", fuzzy, "the dock").len() == 1);
        assert!(found("dcok", fuzzy, "the dock").is_empty());
    }

    #[test]
    fn a_regex_is_searched_and_a_broken_one_says_why() {
        let regex = Options {
            regex: true,
            ..Options::default()
        };
        assert_eq!(
            found(r"v\d+\.\d+", regex, "from v0.44 to v0.47"),
            ["v0.44", "v0.47"]
        );
        let broken = Matcher::new("(unclosed", regex).unwrap();
        assert!(broken.error().is_some());
        assert!(!broken.matches("(unclosed"));
    }

    #[test]
    fn the_words_typed_are_one_phrase_unless_split() {
        use super::{set_words_apart, Matcher, Options};
        set_words_apart(false);
        let matcher = Matcher::new("this is", Options::default()).unwrap();
        assert!(matcher.matches("This is recompiling every library"));
        assert!(!matcher.matches("this one is a list"), "not apart");
        assert_eq!(matcher.ranges("so this is it"), vec![3..10]);
        set_words_apart(true);
        let matcher = Matcher::new("this is", Options::default()).unwrap();
        assert!(
            matcher.matches("this one is a list"),
            "split: each anywhere"
        );
        set_words_apart(false);
        // (agent search: what was typed is a phrase too)
        let query = crate::agents::Query::parse("in:~/src this is");
        assert_eq!(query.phrases, vec!["this is".to_owned()]);
        assert_eq!(query.folders, vec!["~/src".to_owned()]);
    }
}
