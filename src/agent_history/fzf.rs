//! Finding a typed sentence in a message despite typos: a local alignment (Smith-Waterman) scored
//! the way fzf scores its matches.
//!
//! The scores and bonuses (a match, gaps, word boundaries, camelCase, consecutive chunks, the
//! first character) are fzf's `FuzzyMatchV2` (`src/algo/algo.go`), ported from Go. fzf matches
//! every character of the pattern, in order ("we do not allow omission"); here, as in the
//! original Smith-Waterman, a character of the pattern may also be left out or replaced by
//! another (for a penalty), so that a sentence with a typo in it is found too.
//!
//! fzf is under the MIT License:
//!
//! Copyright (c) 2013-2026 Junegunn Choi
//!
//! Permission is hereby granted, free of charge, to any person obtaining a copy of this software
//! and associated documentation files (the "Software"), to deal in the Software without
//! restriction, including without limitation the rights to use, copy, modify, merge, publish,
//! distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the
//! Software is furnished to do so, subject to the following conditions:
//!
//! The above copyright notice and this permission notice shall be included in all copies or
//! substantial portions of the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING
//! BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
//! NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
//! DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
//! OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

// fzf's scores
const SCORE_MATCH: i32 = 16;
const SCORE_GAP_START: i32 = -3;
const SCORE_GAP_EXTENSION: i32 = -1;
const BONUS_BOUNDARY: i32 = SCORE_MATCH / 2;
const BONUS_NON_WORD: i32 = SCORE_MATCH / 2;
const BONUS_CAMEL_123: i32 = BONUS_BOUNDARY + SCORE_GAP_EXTENSION;
const BONUS_CONSECUTIVE: i32 = -(SCORE_GAP_START + SCORE_GAP_EXTENSION);
const BONUS_FIRST_CHAR_MULTIPLIER: i32 = 2;
// (fzf's "default" scheme)
const BONUS_BOUNDARY_WHITE: i32 = BONUS_BOUNDARY + 2;
const BONUS_BOUNDARY_DELIMITER: i32 = BONUS_BOUNDARY + 1;
const DELIMITER_CHARS: &str = "/,:;|";

// not fzf's: a character of the pattern left out, or matched with another one
const SCORE_OMISSION: i32 = -(SCORE_MATCH / 2);
const SCORE_MISMATCH: i32 = -(SCORE_MATCH / 2);
// not fzf's either: in a sentence the words typed are next to each other, so a gap in the text
// costs more as it goes on than in fzf (where letters of a name spread over a path are usual)
const SCORE_TEXT_GAP_EXTENSION: i32 = -(SCORE_MATCH / 4);

/// How well a sentence must match (see `quality`) to be taken as found: a typo or two in it.
pub const MIN_QUALITY: f64 = 0.75;

/// Patterns longer than this are cut (the work grows with the pattern's length).
pub const MAX_PATTERN_CHARS: usize = 120;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CharClass {
    White,
    NonWord,
    Delimiter,
    Lower,
    Upper,
    Letter,
    Number,
}

fn class_of(c: char) -> CharClass {
    if c.is_whitespace() {
        CharClass::White
    } else if c.is_lowercase() {
        CharClass::Lower
    } else if c.is_uppercase() {
        CharClass::Upper
    } else if c.is_numeric() {
        CharClass::Number
    } else if c.is_alphabetic() {
        CharClass::Letter
    } else if DELIMITER_CHARS.contains(c) {
        CharClass::Delimiter
    } else {
        CharClass::NonWord
    }
}

/// fzf's `bonusFor`: the bonus of a character of `class` after one of `previous`.
fn bonus_for(previous: CharClass, class: CharClass) -> i32 {
    if class >= CharClass::NonWord {
        match previous {
            CharClass::White => return BONUS_BOUNDARY_WHITE,
            CharClass::Delimiter => return BONUS_BOUNDARY_DELIMITER,
            CharClass::NonWord => return BONUS_BOUNDARY,
            _ => {},
        }
    }
    if previous == CharClass::Lower && class == CharClass::Upper
        || previous != CharClass::Number && class == CharClass::Number
    {
        return BONUS_CAMEL_123;
    }
    match class {
        CharClass::NonWord | CharClass::Delimiter => BONUS_NON_WORD,
        CharClass::White => BONUS_BOUNDARY_WHITE,
        _ => 0,
    }
}

/// Where a pattern best matches a text, and how well.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Alignment {
    pub score: i32,
    // the characters of the text it covers (char indices, the end excluded)
    pub start: usize,
    pub end: usize,
}

/// The best local alignment of `pattern` (lowercase, as `phrase_key` gives it) in `text`.
pub fn align(pattern: &str, text: &str) -> Option<Alignment> {
    let pattern: Vec<char> = pattern.chars().take(MAX_PATTERN_CHARS).collect();
    let m = pattern.len();
    if m == 0 {
        return None;
    }
    // the text, lowercase (a character each: one that lowercases to more is kept), and the bonus
    // of each character
    let mut chars = Vec::new();
    let mut bonuses = Vec::new();
    let mut previous = CharClass::White;
    for c in text.chars() {
        let class = class_of(c);
        bonuses.push(bonus_for(previous, class));
        previous = class;
        let mut lower = c.to_lowercase();
        let l = match (lower.next(), lower.next()) {
            (Some(l), None) => l,
            _ => c,
        };
        // (any space is a space: a sentence typed on one line matches one wrapped)
        chars.push(if l.is_whitespace() { ' ' } else { l });
    }
    let n = chars.len();
    // a column of the score matrix (H: by the character of the pattern), the length of the
    // consecutive chunk that ends there (C), the best score of a gap in the text there (E), and
    // where each alignment starts in the text
    // (the whole pattern is aligned - each character matched, replaced or left out - but it may
    // start anywhere in the text: only the text's side is local)
    const NONE: i32 = i32::MIN / 2;
    let mut h_prev = vec![NONE; m];
    let mut c_prev = vec![0i32; m];
    let mut e_prev = vec![NONE; m];
    let mut s_prev = vec![0usize; m];
    let mut h = vec![0i32; m];
    let mut c_cur = vec![0i32; m];
    let mut e = vec![0i32; m];
    let mut s = vec![0usize; m];
    let mut best: Option<Alignment> = None;
    for j in 0..n {
        let t = chars[j];
        let bonus_here = bonuses[j];
        for i in 0..m {
            // a gap in the text (the character of the text left out): fzf's gap scores
            let gap_open = h_prev[i] + SCORE_GAP_START;
            let gap_extend = e_prev[i] + SCORE_TEXT_GAP_EXTENSION;
            let (gap, gap_start) = if gap_open >= gap_extend {
                (gap_open, s_prev[i])
            } else {
                (gap_extend, s_prev[i])
            };
            e[i] = gap;
            // the character of the pattern matched with this one of the text (or another one)
            let (diag, diag_start, diag_chunk) = if i == 0 {
                (0, j, 0)
            } else {
                (h_prev[i - 1], s_prev[i - 1], c_prev[i - 1])
            };
            let (matched, matched_start, chunk) = if pattern[i] == t {
                let mut b = bonus_here;
                let mut consecutive = diag_chunk + 1;
                if consecutive > 1 {
                    // fzf: the bonus of the chunk's first character carries on in the chunk
                    let first = bonuses[j + 1 - consecutive as usize];
                    if b >= BONUS_BOUNDARY && b > first {
                        consecutive = 1;
                    } else {
                        b = b.max(BONUS_CONSECUTIVE).max(first);
                    }
                }
                if i == 0 {
                    b *= BONUS_FIRST_CHAR_MULTIPLIER;
                }
                (diag + SCORE_MATCH + b, diag_start, consecutive)
            } else {
                (diag + SCORE_MISMATCH, diag_start, 0)
            };
            // the character of the pattern left out
            let (omitted, omitted_start) = if i == 0 {
                (SCORE_OMISSION, j)
            } else {
                (h[i - 1] + SCORE_OMISSION, s[i - 1])
            };
            let (mut score, mut start, mut run) = (NONE, j, 0);
            if matched > score {
                (score, start, run) = (matched, matched_start, chunk);
            }
            if gap > score {
                (score, start, run) = (gap, gap_start, 0);
            }
            if omitted > score {
                (score, start, run) = (omitted, omitted_start, 0);
            }
            h[i] = score;
            s[i] = start;
            c_cur[i] = run;
            // (an alignment ends with the last character of the pattern, matched or not)
            if i == m - 1 && score > 0 && best.map_or(true, |b| score > b.score) {
                best = Some(Alignment {
                    score,
                    start,
                    end: j + 1,
                });
            }
        }
        std::mem::swap(&mut h_prev, &mut h);
        std::mem::swap(&mut c_prev, &mut c_cur);
        std::mem::swap(&mut e_prev, &mut e);
        std::mem::swap(&mut s_prev, &mut s);
    }
    best
}

/// The score of the pattern found as it is (where it starts a line): what an alignment is
/// compared with.
pub fn perfect_score(pattern: &str) -> i32 {
    align(pattern, pattern).map_or(0, |a| a.score)
}

/// How well an alignment of `pattern` matches, from 0 to 1 (its score against the pattern found
/// as it is), or 0 if it covers much more text than the pattern is long.
pub fn quality(pattern: &str, alignment: &Alignment, perfect: i32) -> f64 {
    let len = pattern.chars().take(MAX_PATTERN_CHARS).count();
    if perfect <= 0 || alignment.end - alignment.start > len + len / 2 + 4 {
        return 0.0;
    }
    alignment.score as f64 / perfect as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found<'a>(pattern: &str, text: &'a str) -> Option<(f64, String)> {
        let a = align(pattern, text)?;
        let covered: String = text.chars().skip(a.start).take(a.end - a.start).collect();
        Some((quality(pattern, &a, perfect_score(pattern)), covered))
    }

    #[test]
    fn a_sentence_is_found_as_it_is_or_with_typos() {
        let text = "Done. Ctrl Enter replaces Alt Enter on the Agents list and in the details.";
        let (ratio, covered) = found("ctrl enter replaces", text).unwrap();
        assert!(ratio > 0.99, "{}", ratio);
        assert_eq!(covered, "Ctrl Enter replaces");
        // a letter left out, one replaced, two swapped: still there, a little less well
        for typo in [
            "ctrl entr replaces",
            "ctrl entar replaces",
            "ctrl enetr replaces",
        ] {
            let (ratio, covered) = found(typo, text).unwrap();
            assert!(ratio > 0.7 && ratio < 1.0, "{}: {}", typo, ratio);
            assert!(
                covered.starts_with("Ctrl") && covered.ends_with("replaces"),
                "{}",
                covered
            );
        }
        // words of it apart, far from each other, are not it
        let apart =
            "Press ctrl to go on. Much later, after other things, we enter it and replace it.";
        let (ratio, covered) = found("ctrl enter replaces", apart).unwrap();
        assert!(ratio < MIN_QUALITY, "{} {:?}", ratio, covered);
    }
}
