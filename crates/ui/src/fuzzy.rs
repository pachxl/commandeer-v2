//! Fuzzy matching — a port of the fzf "v2" scoring used by v1 (`fzf` npm
//! package, case-insensitive): Smith-Waterman style alignment with bonuses for
//! word boundaries, camelCase transitions and consecutive runs.
//!
//! Positions are **char** indices into the matched text (for highlighting).

const SCORE_MATCH: i32 = 16;
const SCORE_GAP_START: i32 = -3;
const SCORE_GAP_EXTENSION: i32 = -1;
const BONUS_BOUNDARY: i32 = SCORE_MATCH / 2;
const BONUS_NON_WORD: i32 = SCORE_MATCH / 2;
const BONUS_CAMEL123: i32 = BONUS_BOUNDARY + SCORE_GAP_EXTENSION;
const BONUS_CONSECUTIVE: i32 = -(SCORE_GAP_START + SCORE_GAP_EXTENSION);
const BONUS_FIRST_CHAR_MULTIPLIER: i32 = 2;

#[derive(Clone, Debug, PartialEq)]
pub struct FuzzyMatch {
    pub score: i32,
    /// Sorted char indices of the matched characters.
    pub positions: Vec<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharClass {
    NonWord,
    Lower,
    Upper,
    Letter,
    Number,
}

fn class_of(c: char) -> CharClass {
    if c.is_lowercase() {
        CharClass::Lower
    } else if c.is_uppercase() {
        CharClass::Upper
    } else if c.is_numeric() {
        CharClass::Number
    } else if c.is_alphabetic() {
        CharClass::Letter
    } else {
        CharClass::NonWord
    }
}

fn bonus_for(prev: CharClass, cur: CharClass) -> i32 {
    if prev == CharClass::NonWord && cur != CharClass::NonWord {
        BONUS_BOUNDARY
    } else if (prev == CharClass::Lower && cur == CharClass::Upper)
        || (prev != CharClass::Number && cur == CharClass::Number)
    {
        BONUS_CAMEL123
    } else if cur == CharClass::NonWord {
        BONUS_NON_WORD
    } else {
        0
    }
}

fn fold(c: char) -> char {
    // Single-char lowercase fold keeps indices aligned with the original text.
    c.to_lowercase().next().unwrap_or(c)
}

/// Match `query` against `text` (case-insensitive). `None` if `query` is not a
/// subsequence of `text`. An empty query matches everything with score 0.
pub fn fuzzy_match(query: &str, text: &str) -> Option<FuzzyMatch> {
    let q: Vec<char> = query.chars().map(fold).collect();
    if q.is_empty() {
        return Some(FuzzyMatch {
            score: 0,
            positions: Vec::new(),
        });
    }
    let orig: Vec<char> = text.chars().collect();
    let t: Vec<char> = orig.iter().copied().map(fold).collect();
    let (m, n) = (q.len(), t.len());
    if m > n {
        return None;
    }
    // Quick subsequence check; also find the first index each query char can
    // occupy, which bounds the DP below.
    let mut first = vec![0usize; m];
    let mut qi = 0;
    for (j, &c) in t.iter().enumerate() {
        if qi < m && c == q[qi] {
            first[qi] = j;
            qi += 1;
        }
    }
    if qi < m {
        return None;
    }
    // Last index the final query char can occupy.
    let last = t.iter().rposition(|&c| c == q[m - 1])?;

    let mut bonus = vec![0i32; n];
    let mut prev = CharClass::NonWord;
    for (j, &c) in orig.iter().enumerate() {
        let cls = class_of(c);
        bonus[j] = bonus_for(prev, cls);
        prev = cls;
    }

    const NEG: i32 = i32::MIN / 4;
    // h[i][j]: best score with q[0..=i] aligned inside t[0..=j].
    // c[i][j]: consecutive-run length when q[i] matched exactly at j.
    // from_match[i][j]: whether h[i][j] came from matching q[i] at j.
    let mut h = vec![vec![NEG; n]; m];
    let mut cons = vec![vec![0i32; n]; m];
    let mut from_match = vec![vec![false; n]; m];

    for i in 0..m {
        let mut in_gap = false;
        for j in first[i]..=last {
            let s2 = if j > first[i] && h[i][j - 1] > NEG {
                h[i][j - 1] + if in_gap { SCORE_GAP_EXTENSION } else { SCORE_GAP_START }
            } else {
                NEG
            };
            let mut s1 = NEG;
            let mut run = 0;
            if t[j] == q[i] {
                if i == 0 {
                    s1 = SCORE_MATCH + bonus[j] * BONUS_FIRST_CHAR_MULTIPLIER;
                    run = 1;
                } else if j > 0 && h[i - 1][j - 1] > NEG {
                    let diag = h[i - 1][j - 1];
                    let mut b = bonus[j];
                    run = cons[i - 1][j - 1] + 1;
                    if run > 1 {
                        let fb = bonus[j + 1 - run as usize];
                        if b >= BONUS_BOUNDARY && b > fb {
                            run = 1;
                        } else {
                            b = b.max(BONUS_CONSECUTIVE.max(fb));
                        }
                    }
                    if diag + SCORE_MATCH + b < s2 {
                        s1 = diag + SCORE_MATCH + bonus[j];
                        run = 0;
                    } else {
                        s1 = diag + SCORE_MATCH + b;
                    }
                }
            }
            if s1 > NEG && s1 >= s2 {
                h[i][j] = s1;
                cons[i][j] = run;
                from_match[i][j] = true;
                in_gap = false;
            } else {
                h[i][j] = s2;
                in_gap = s2 > NEG;
            }
        }
    }

    // Best cell in the last row.
    let row = &h[m - 1];
    let (mut best_j, mut best) = (0usize, NEG);
    for (j, &s) in row.iter().enumerate().take(last + 1).skip(first[m - 1]) {
        if s > best {
            best = s;
            best_j = j;
        }
    }
    if best <= NEG {
        return None;
    }

    // Backtrace: walk left until the cell that recorded a match, then diagonally up.
    let mut positions = Vec::with_capacity(m);
    let (mut i, mut j) = (m as isize - 1, best_j as isize);
    while i >= 0 && j >= 0 {
        let (iu, ju) = (i as usize, j as usize);
        if from_match[iu][ju] {
            positions.push(ju);
            i -= 1;
        }
        j -= 1;
    }
    if positions.len() != m {
        return None;
    }
    positions.reverse();
    Some(FuzzyMatch {
        score: best.max(0),
        positions,
    })
}

/// A weighted text field used for multi-field ranking.
pub struct Field<'a, T> {
    pub text: &'a dyn Fn(&T) -> Option<String>,
    pub weight: f64,
}

/// Best weighted score of each item across `fields`; `None` = no field matched.
/// Mirrors v1 `fuzzyScoreFieldsBatch`, including the single-character fast
/// path (substring test, `weight * 100`).
pub fn score_fields<T>(items: &[T], query: &str, fields: &[Field<'_, T>]) -> Vec<Option<f64>> {
    if query.is_empty() {
        return vec![Some(0.0); items.len()];
    }
    let single = query.chars().count() == 1;
    let ql = query.to_lowercase();
    items
        .iter()
        .map(|item| {
            let mut best: Option<f64> = None;
            for f in fields {
                let Some(text) = (f.text)(item) else { continue };
                let s = if single {
                    if text.to_lowercase().contains(&ql) {
                        Some(f.weight * 100.0)
                    } else {
                        None
                    }
                } else {
                    fuzzy_match(query, &text).map(|m| m.score as f64 * f.weight)
                };
                if let Some(s) = s {
                    if best.is_none_or(|b| s > b) {
                        best = Some(s);
                    }
                }
            }
            // v1: the single-char path only records strictly positive scores.
            if single {
                best.filter(|s| *s > 0.0)
            } else {
                best
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_query_matches_everything() {
        assert_eq!(fuzzy_match("", "abc").unwrap().score, 0);
    }

    #[test]
    fn non_subsequence_fails() {
        assert!(fuzzy_match("xyz", "abc").is_none());
        assert!(fuzzy_match("abcd", "abc").is_none());
        assert!(fuzzy_match("ba", "ab").is_none());
    }

    #[test]
    fn case_insensitive_and_positions() {
        let m = fuzzy_match("vol", "Set Volume").unwrap();
        assert_eq!(m.positions, vec![4, 5, 6]);
        let m = fuzzy_match("SV", "set volume").unwrap();
        assert_eq!(m.positions, vec![0, 4]);
    }

    #[test]
    fn prefers_boundaries_and_consecutive() {
        let boundary = fuzzy_match("tm", "Toggle Mute").unwrap();
        assert_eq!(boundary.positions, vec![0, 7]);
        // A consecutive, word-start match beats a scattered one.
        let a = fuzzy_match("mute", "Mute Audio").unwrap().score;
        let b = fuzzy_match("mute", "My unused text editor").unwrap().score;
        assert!(a > b, "{a} <= {b}");
        // Prefix beats middle-of-word.
        let p = fuzzy_match("vol", "Volume").unwrap().score;
        let mid = fuzzy_match("vol", "Revolver").unwrap().score;
        assert!(p > mid);
    }

    #[test]
    fn picks_best_alignment_not_first() {
        // The greedy first 'a' is mid-word; the better alignment uses the
        // word-start "ab" later on.
        let m = fuzzy_match("ab", "xaxx ab").unwrap();
        assert_eq!(m.positions, vec![5, 6]);
    }

    #[test]
    fn camel_case_bonus() {
        let camel = fuzzy_match("fb", "FooBar").unwrap().score;
        let plain = fuzzy_match("fb", "Foobar").unwrap().score;
        assert!(camel > plain);
    }

    #[test]
    fn score_fields_weighting_and_single_char() {
        let items = vec![("Volume", "audio"), ("Notes", "volume stuff")];
        let label = |i: &(&str, &str)| Some(i.0.to_string());
        let sub = |i: &(&str, &str)| Some(i.1.to_string());
        let fields = [
            Field {
                text: &label,
                weight: 1.0,
            },
            Field {
                text: &sub,
                weight: 0.5,
            },
        ];
        let s = score_fields(&items, "vol", &fields);
        assert!(s[0].unwrap() > s[1].unwrap());
        let s = score_fields(&items, "n", &fields);
        assert_eq!(s[0], None);
        assert_eq!(s[1], Some(100.0));
        let s = score_fields(&items, "", &fields);
        assert_eq!(s, vec![Some(0.0), Some(0.0)]);
    }
}
