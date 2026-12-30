//! Matching what is typed against names (pure, no app state).
//!
//! A [`Query`] is matched two ways and the better one counts: as one run of
//! letters in order ("gtn" finds "Go to Notes"), and word by word in any
//! order ("homework math" finds "Math homework"). [`Query::typo`] is the
//! last resort: words a letter or two off.

/// Longest query (ignoring whitespace) scored with the full algorithm.
const MAX_Q: usize = 48;
/// Longest candidate for which match positions (highlighting) are traced.
const MAX_TRACE: usize = 1024;
const NEG: i32 = i32::MIN / 4;
const SCORE_MATCH: i32 = 16;
const BONUS_BOUNDARY: i32 = 10;
const BONUS_CAMEL: i32 = 7;
const BONUS_FIRST: i32 = 8;
const BONUS_CONSECUTIVE: i32 = 6;
const GAP_START: i32 = 3;
const GAP_EXTEND: i32 = 1;
/// Leading unmatched characters cost 1 point each, up to this many.
const LEAD_MAX: usize = 9;
/// Length tie-break: `min(len, 64) / 8` points, so shorter names win ties.
const LEN_PENALTY_CAP: usize = 64;

/// Lowercase a single character, keeping a 1:1 char mapping (multi-char
/// lowercase expansions such as `İ` keep only their first char).
fn lower1(c: char) -> char {
    if c.is_ascii() {
        c.to_ascii_lowercase()
    } else {
        // Simple case folding: final sigma folds like the other lowercase sigma.
        match c.to_lowercase().next().unwrap_or(c) {
            '\u{3c2}' => '\u{3c3}',
            l => l,
        }
    }
}

/// Lowercase with [`lower1`] semantics (char count is preserved).
pub fn fold_lower(s: &str) -> String {
    s.chars().map(lower1).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CharClass {
    Space,
    Punct,
    Lower,
    Upper,
    Digit,
    /// Letters without case (CJK, …).
    Letter,
}

fn char_class(c: char) -> CharClass {
    if c.is_whitespace() {
        CharClass::Space
    } else if c.is_lowercase() {
        CharClass::Lower
    } else if c.is_uppercase() {
        CharClass::Upper
    } else if c.is_numeric() {
        CharClass::Digit
    } else if c.is_alphabetic() {
        CharClass::Letter
    } else {
        CharClass::Punct
    }
}

/// Bonus for matching a character that starts a "word".
fn boundary_bonus(prev: Option<CharClass>, cur: CharClass) -> i32 {
    use CharClass::*;
    match (prev, cur) {
        (None | Some(Space), _) => BONUS_BOUNDARY,
        (Some(Punct), Lower | Upper | Digit | Letter) => BONUS_BOUNDARY,
        (Some(Lower), Upper) => BONUS_CAMEL,
        (Some(Lower | Upper | Letter), Digit) | (Some(Digit), Lower | Upper | Letter) => BONUS_CAMEL,
        _ => 0,
    }
}

/// Greedy left-most subsequence test; fills `out` with char positions.
fn greedy_positions<I: Iterator<Item = char>>(query: I, cand: &str, mut out: Option<&mut Vec<usize>>) -> bool {
    let mut q = query.filter(|c| !c.is_whitespace()).map(lower1).peekable();
    for (i, c) in cand.chars().enumerate() {
        match q.peek() {
            None => break,
            Some(&qc) if qc == lower1(c) => {
                if let Some(o) = out.as_deref_mut() {
                    o.push(i);
                }
                q.next();
            }
            Some(_) => {}
        }
    }
    q.peek().is_none()
}

/// Core scorer. Matches at word starts (after spaces or punctuation, at
/// camelCase humps and letter/digit changes), runs of letters and prefixes
/// earn points; gaps and letters before the match cost some.
///
/// It is an affine-gap alignment over (candidate char × query char)
/// with only `O(query)` state, so scoring allocates nothing. With `trace`,
/// the best alignment's char positions are written out (for highlighting).
fn score_impl(q: &[char], cand: &str, trace: Option<&mut Vec<usize>>) -> Option<i32> {
    let m = q.len();
    if m == 0 {
        return Some(0);
    }
    // Cheap rejection before the quadratic part.
    if !greedy_positions(q.iter().copied(), cand, None) {
        return None;
    }
    let tracing = trace.is_some() && cand.chars().count() <= MAX_TRACE;
    // `ms[j]`: best score with q[j] matched exactly at the previous char.
    // `gs[j]`: best score with q[j] matched earlier and a gap running since.
    // `mb[j]`: bonus of the run `ms[j]` belongs to (inherited by consecutive chars).
    let mut ms = [NEG; MAX_Q];
    let mut gs = [NEG; MAX_Q];
    let mut mb = [0i32; MAX_Q];
    // Decisions per (i, j) when tracing: bit 0 = match came from the
    // consecutive path, bit 1 = gap state started at a match.
    let mut dec: Vec<u8> = Vec::new();
    let (mut best, mut best_i) = (NEG, 0usize);
    let mut prev = None;
    let mut n = 0usize;
    for (i, c) in cand.chars().enumerate() {
        let lc = lower1(c);
        let cls = char_class(c);
        let b = boundary_bonus(prev, cls);
        if tracing {
            dec.resize((i + 1) * m, 0);
        }
        for j in (0..m).rev() {
            let mut d = 0u8;
            let from_m = if ms[j] > NEG { ms[j] - GAP_START } else { NEG };
            let from_g = if gs[j] > NEG { gs[j] - GAP_EXTEND } else { NEG };
            let ng = if from_m > NEG && from_m >= from_g {
                d |= 2;
                from_m
            } else {
                from_g
            };
            let (nm, nb) = if lc != q[j] {
                (NEG, 0)
            } else if j == 0 {
                let lead = i.min(LEAD_MAX) as i32;
                let first = if i == 0 { BONUS_FIRST } else { 0 };
                (SCORE_MATCH + b + first - lead, b)
            } else {
                let run = b.max(mb[j - 1]).max(BONUS_CONSECUTIVE);
                let cons = if ms[j - 1] > NEG { ms[j - 1] + SCORE_MATCH + run } else { NEG };
                let gap = if gs[j - 1] > NEG { gs[j - 1] + SCORE_MATCH + b } else { NEG };
                if cons > NEG && cons >= gap {
                    d |= 1;
                    (cons, run)
                } else if gap > NEG {
                    (gap, b)
                } else {
                    (NEG, 0)
                }
            };
            ms[j] = nm;
            mb[j] = nb;
            gs[j] = ng;
            if tracing {
                dec[i * m + j] = d;
            }
        }
        if ms[m - 1] > best {
            best = ms[m - 1];
            best_i = i;
        }
        prev = Some(cls);
        n = i + 1;
    }
    if best <= NEG {
        return None;
    }
    if let Some(out) = trace {
        out.clear();
        if tracing {
            backtrack(&dec, m, best_i, out);
        } else {
            greedy_positions(q.iter().copied(), cand, Some(out));
        }
    }
    Some(best - (n.min(LEN_PENALTY_CAP) / 8) as i32)
}

/// Walk the decision table back from the best end position.
fn backtrack(dec: &[u8], m: usize, end: usize, out: &mut Vec<usize>) {
    let (mut i, mut j, mut in_match) = (end, m - 1, true);
    loop {
        let d = dec.get(i * m + j).copied().unwrap_or(0);
        if in_match {
            out.push(i);
            if j == 0 || i == 0 {
                break;
            }
            in_match = d & 1 != 0;
            i -= 1;
            j -= 1;
        } else {
            if i == 0 {
                break;
            }
            in_match = d & 2 != 0;
            i -= 1;
        }
    }
    out.reverse();
}

/// Char positions of the first case-insensitive occurrence of `needle` in `hay`.
pub fn substring_positions(hay: &str, needle: &str) -> Vec<usize> {
    let n: Vec<char> = needle.chars().map(lower1).collect();
    let h: Vec<char> = hay.chars().map(lower1).collect();
    if n.is_empty() || n.len() > h.len() {
        return Vec::new();
    }
    (0..=h.len() - n.len())
        .find(|&s| h[s..s + n.len()] == n[..])
        .map(|s| (s..s + n.len()).collect())
        .unwrap_or_default()
}

/// The least a typed word of `m` characters scores to count as found in a
/// name. A run of letters inside a word passes; letters picked from here and
/// there don't. One character finds everything that has it.
fn word_floor(m: usize) -> i32 {
    match m {
        0 | 1 => i32::MIN,
        2 => 16,
        _ => 12 * m as i32,
    }
}

/// Where a query matched, and how well.
#[derive(Clone, Debug, PartialEq)]
pub struct Match {
    pub score: i32,
    /// Char indices of the candidate, ascending.
    pub at: Vec<usize>,
}

/// A typed query, prepared once for many candidates.
pub struct Query {
    /// All of it without the spaces; empty when it is longer than [`MAX_Q`].
    whole: Vec<char>,
    words: Vec<Vec<char>>,
    /// Characters typed, without the spaces.
    pub len: usize,
}

impl Query {
    pub fn new(text: &str) -> Self {
        let text = fold_lower(text.trim());
        let mut words: Vec<Vec<char>> = Vec::new();
        for w in text.split_whitespace() {
            // Longer than the scorer reads: the start of a word is enough.
            let w: Vec<char> = w.chars().take(MAX_Q).collect();
            if !words.contains(&w) {
                words.push(w);
            }
        }
        words.truncate(12);
        let len = text.chars().filter(|c| !c.is_whitespace()).count();
        let whole = if len <= MAX_Q { text.chars().filter(|c| !c.is_whitespace()).collect() } else { Vec::new() };
        Self { whole, words, len }
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The least a match scores.
    pub fn floor(&self) -> i32 {
        word_floor(self.len.min(MAX_Q))
    }

    /// How well `name` matches, or `None`. Higher is better.
    pub fn score(&self, name: &str) -> Option<i32> {
        let whole = if self.whole.is_empty() { None } else { score_impl(&self.whole, name, None).filter(|s| *s >= self.floor()) };
        whole.max(self.by_words(name, None))
    }

    /// [`Self::score`] and the characters that matched, for highlighting.
    pub fn find(&self, name: &str) -> Option<Match> {
        let mut at = Vec::new();
        let whole = if self.whole.is_empty() { None } else { score_impl(&self.whole, name, Some(&mut at)).filter(|s| *s >= self.floor()) };
        let mut by_words = Vec::new();
        let words = self.by_words(name, Some(&mut by_words));
        let score = whole.max(words)?;
        if words > whole {
            at = by_words;
            at.sort_unstable();
            at.dedup();
        }
        Some(Match { score, at })
    }

    /// Every word somewhere in `name`, in any order.
    fn by_words(&self, name: &str, mut at: Option<&mut Vec<usize>>) -> Option<i32> {
        if self.words.len() < 2 && !self.whole.is_empty() {
            return None;
        }
        let mut sum = 0;
        let mut one = Vec::new();
        for w in &self.words {
            let score = score_impl(w, name, at.is_some().then_some(&mut one))?;
            if score < word_floor(w.len()) {
                return None;
            }
            sum += score;
            if let Some(at) = at.as_deref_mut() {
                at.append(&mut one);
            }
        }
        // Just under the same words in the order typed.
        Some(sum - 2 * self.words.len() as i32)
    }

    /// Every word starts one of `keywords` (lowercase, spaces between), or is
    /// in `name`: how commands and settings are found by other names.
    pub fn keywords(&self, name: &str, keywords: &str) -> Option<i32> {
        let mut sum = 0;
        for w in &self.words {
            let named = score_impl(w, name, None).filter(|s| *s >= word_floor(w.len()).max(12 * w.len() as i32));
            let key = keywords.split(' ').filter(|k| starts_with(k, w)).map(|k| if k.chars().count() == w.len() { 18 } else { 14 }).max();
            sum += named.max(key.map(|each| each * w.len() as i32))?;
        }
        Some(sum - 6)
    }

    /// Like [`Self::score`] for a word or two typed wrong. Always less than
    /// a match without typos.
    pub fn typo(&self, name: &str) -> Option<i32> {
        if self.words.is_empty() || self.len > 40 {
            return None;
        }
        let lower: Vec<Vec<char>> = name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(|w| w.chars().map(lower1).take(MAX_Q).collect()).collect();
        let mut sum = 0;
        for w in &self.words {
            let allowed = match w.len() {
                0..=3 => 0,
                4..=7 => 1,
                _ => 2,
            };
            let off = lower.iter().filter_map(|c| typos(w, c, allowed)).min()?;
            sum += 10 * w.len() as i32 - 12 * off as i32;
        }
        Some(sum - (name.chars().count().min(LEN_PENALTY_CAP) / 8) as i32)
    }
}

fn starts_with(word: &str, start: &[char]) -> bool {
    let mut chars = word.chars();
    start.iter().all(|c| chars.next().map(lower1) == Some(*c))
}

/// How many letters `typed` is off from `word`, or from the start of it
/// (added, left out, changed, or two swapped), if at most `max`.
fn typos(typed: &[char], word: &[char], max: usize) -> Option<usize> {
    let (n, m) = (typed.len(), word.len());
    if m + max < n {
        return None;
    }
    let m = m.min(n + max);
    let mut before = vec![0; m + 1];
    let mut last: Vec<usize> = (0..=m).collect();
    let mut row = vec![0; m + 1];
    for i in 1..=n {
        row[0] = i;
        for j in 1..=m {
            let same = typed[i - 1] == word[j - 1];
            row[j] = (last[j] + 1).min(row[j - 1] + 1).min(last[j - 1] + usize::from(!same));
            if i > 1 && j > 1 && typed[i - 1] == word[j - 2] && typed[i - 2] == word[j - 1] {
                row[j] = row[j].min(before[j - 2] + 1);
            }
        }
        if row.iter().all(|d| *d > max) {
            return None;
        }
        std::mem::swap(&mut before, &mut last);
        std::mem::swap(&mut last, &mut row);
    }
    // The end of the word may still be to come, but not letters it is short of:
    // "forum" is no typo of "formatting".
    let off = last.iter().enumerate().filter(|(j, _)| *j >= n || *j == word.len()).map(|(_, d)| *d).min()?;
    (off <= max).then_some(off)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Query chars (lowercased, whitespace removed). `None` if longer than [`MAX_Q`].
    fn prep_query(query: &str, buf: &mut [char; MAX_Q]) -> Option<usize> {
        let mut m = 0;
        for c in query.chars().filter(|c| !c.is_whitespace()) {
            if m == MAX_Q {
                return None;
            }
            buf[m] = lower1(c);
            m += 1;
        }
        Some(m)
    }

    /// Fuzzy match score of `candidate` for `query_lower`, or `None` if the
    /// query is not a (case-insensitive) subsequence of the candidate.
    ///
    /// Higher is better. Matches at word starts (after spaces/punctuation, at
    /// camelCase humps and letter/digit changes), runs of consecutive chars and
    /// prefixes earn bonuses; gaps between matched chars and leading unmatched
    /// chars cost points; shorter candidates win ties. Whitespace in the query is
    /// ignored ("go no" matches "Go to Notes"). An empty query scores `Some(0)`.
    fn fuzzy_score(query_lower: &str, candidate: &str) -> Option<i32> {
        let mut buf = [' '; MAX_Q];
        match prep_query(query_lower, &mut buf) {
            Some(m) => score_impl(&buf[..m], candidate, None),
            None => greedy_positions(query_lower.chars(), candidate, None).then_some(0),
        }
    }

    /// Like [`fuzzy_score`], also returning the matched char indices (ascending)
    /// of the best alignment, for highlighting.
    fn fuzzy_indices(query_lower: &str, candidate: &str) -> Option<(i32, Vec<usize>)> {
        let mut buf = [' '; MAX_Q];
        let mut pos = Vec::new();
        let score = match prep_query(query_lower, &mut buf) {
            Some(m) => score_impl(&buf[..m], candidate, Some(&mut pos))?,
            None => {
                if !greedy_positions(query_lower.chars(), candidate, Some(&mut pos)) {
                    return None;
                }
                0
            }
        };
        Some((score, pos))
    }

    fn s(q: &str, c: &str) -> i32 {
        fuzzy_score(q, c).unwrap_or_else(|| panic!("{q:?} should match {c:?}"))
    }

    /// Assert candidates are listed best-first for `q`.
    fn assert_order(q: &str, cands: &[&str]) {
        let scores: Vec<i32> = cands.iter().map(|c| s(q, c)).collect();
        for w in 0..cands.len() - 1 {
            assert!(
                scores[w] > scores[w + 1],
                "for {q:?}: {:?} ({}) should beat {:?} ({})",
                cands[w],
                scores[w],
                cands[w + 1],
                scores[w + 1]
            );
        }
    }

    #[test]
    fn empty_query_scores_zero() {
        assert_eq!(fuzzy_score("", "anything"), Some(0));
        assert_eq!(fuzzy_score("", ""), Some(0));
        assert_eq!(fuzzy_score("   ", "abc"), Some(0));
        assert_eq!(fuzzy_indices("", "abc"), Some((0, vec![])));
    }

    #[test]
    fn requires_ordered_subsequence() {
        assert!(fuzzy_score("abc", "a big cat").is_some());
        assert!(fuzzy_score("ba", "abc").is_none());
        assert!(fuzzy_score("abcd", "abc").is_none());
        assert!(fuzzy_score("x", "").is_none());
        assert!(fuzzy_score("zz", "z").is_none());
    }

    #[test]
    fn case_and_unicode_insensitive() {
        assert!(fuzzy_score("abc", "ABC").is_some());
        assert!(fuzzy_score("über", "Übersicht").is_some());
        assert!(fuzzy_score("straße", "STRAßE lernen").is_some());
        assert!(fuzzy_score("ελ", "Ελληνικά").is_some());
        // Mixed-case queries are folded too.
        assert_eq!(fuzzy_score("ABC", "abc"), fuzzy_score("abc", "abc"));
        // Multi-char lowercase expansions do not break indexing.
        assert!(fuzzy_score("i", "İstanbul").is_some());
    }

    #[test]
    fn query_whitespace_is_ignored() {
        assert!(fuzzy_score("go notes", "Go to Notes").is_some());
        assert_eq!(fuzzy_score("g n", "Go to Notes"), fuzzy_score("gn", "Go to Notes"));
    }

    #[test]
    fn exact_beats_prefix_beats_word_start_beats_middle() {
        assert_order("inbox", &["Inbox", "Inbox zero", "My inbox", "Jinboxes"]);
        assert_order("cal", &["Calendar", "My calendar", "Local"]);
        assert_order("not", &["Notes", "Go to Notes", "Annotate"]);
    }

    #[test]
    fn word_starts_beat_mid_word_runs() {
        // Acronym-style matches on word starts rank above buried runs.
        assert_order("gn", &["Go to Notes", "Sign"]);
        assert_order("gtn", &["Go to Notes", "gotten"]);
        // camelCase humps count as word starts.
        assert_order("gn", &["goNow", "gain"]);
        // Letter/digit changes too ("CS101").
        assert!(s("cs1", "CS101") > s("cs1", "acs-x1"));
    }

    #[test]
    fn consecutive_beats_scattered_and_small_gaps_beat_large() {
        assert_order("abc", &["abc", "a_b_c", "axbxc"]);
        assert_order("ab", &["axb", "axxxxxxb"]);
        assert_order("note", &["notebook", "n o t e"]);
    }

    #[test]
    fn prefix_bonus_and_lead_penalty() {
        assert_order("t", &["Today", "a Today", "xxxxxxxxxxxxxxxx Today"]);
        // Leading penalty is capped, so a word start late in a long title still
        // beats a mid-word match.
        assert!(s("math", "Remember to do the math homework") > s("math", "aftermath"));
    }

    #[test]
    fn shorter_wins_ties() {
        assert!(s("set", "Settings") > s("set", "Settings and more options here"));
    }

    #[test]
    fn indices_are_char_positions_of_matches() {
        let (sc, idx) = fuzzy_indices("gtn", "Go to Notes").unwrap();
        assert_eq!(Some(sc), fuzzy_score("gtn", "Go to Notes"));
        assert_eq!(idx, vec![0, 3, 6]);
        // Prefers the word-start alignment over the greedy one.
        let (_, idx) = fuzzy_indices("note", "an note").unwrap();
        assert_eq!(idx, vec![3, 4, 5, 6]);
        // Char (not byte) indices with multi-byte text.
        let (_, idx) = fuzzy_indices("ßl", "Größe lernen").unwrap();
        assert_eq!(idx, vec![3, 6]);
        let chars: Vec<char> = "Größe lernen".chars().collect();
        assert_eq!(chars[3], 'ß');
        assert_eq!(chars[6], 'l');
    }

    #[test]
    fn indices_always_valid() {
        let cases = [
            ("abc", "xaxbxcabc"),
            ("aaa", "aaaa aaa"),
            ("ts", "test strings"),
            ("cs101", "Intro to CS 101 notes"),
            ("é", "café"),
            ("hw", "Physics homework (week 3)"),
        ];
        for (q, c) in cases {
            let (_, idx) = fuzzy_indices(q, c).unwrap();
            let chars: Vec<char> = c.chars().collect();
            let qc: Vec<char> = q.chars().filter(|c| !c.is_whitespace()).collect();
            assert_eq!(idx.len(), qc.len(), "{q} in {c}");
            assert!(idx.windows(2).all(|w| w[0] < w[1]), "{q} in {c}: {idx:?}");
            for (k, &i) in idx.iter().enumerate() {
                assert_eq!(lower1(chars[i]), lower1(qc[k]), "{q} in {c}: {idx:?}");
            }
        }
    }

    #[test]
    fn long_inputs_do_not_panic() {
        let long_q = "a".repeat(MAX_Q + 10);
        let long_c = "a".repeat(5000);
        assert!(fuzzy_score(&long_q, &long_c).is_some());
        assert!(fuzzy_score(&long_q, "aaa").is_none());
        let (_, idx) = fuzzy_indices(&long_q, &long_c).unwrap();
        assert_eq!(idx.len(), long_q.len());
        // Long candidate with a normal query: scored, positions via greedy fallback.
        let big = format!("{} needle", "x".repeat(3000));
        assert!(fuzzy_score("needle", &big).is_some());
        let (_, idx) = fuzzy_indices("needle", &big).unwrap();
        assert_eq!(idx.len(), 6);
        // Scores stay well inside i32 for huge gaps.
        let gap = format!("a{}b", " ".repeat(100_000));
        assert!(fuzzy_score("ab", &gap).unwrap() > NEG);
    }

    #[test]
    fn substring_highlight_positions() {
        assert_eq!(substring_positions("The Quick fox", "quick"), vec![4, 5, 6, 7, 8]);
        assert_eq!(substring_positions("Größe", "öß"), vec![2, 3]);
        assert!(substring_positions("abc", "xyz").is_empty());
        assert!(substring_positions("ab", "abc").is_empty());
        assert!(substring_positions("abc", "").is_empty());
    }

    #[test]
    fn words_match_in_any_order_and_scattered_letters_do_not() {
        let score = |q: &str, name: &str| Query::new(q).score(name);
        assert!(score("homework math", "Math homework").is_some());
        assert!(score("math homework", "Math homework") > score("homework math", "Math homework"));
        assert!(score("not", "Annotate").is_some());
        assert_eq!(score("abc", "xxxxxxxxxxxxxxxxxxxxa xxxxxxxxxxxxx b xxxxxxxxxxxxxxxxxxxxxx c"), None);
        assert_eq!(score("math history", "Math homework"), None);
        assert!(score("a", "zzza").is_some());
        let m = Query::new("homework math").find("Math homework").unwrap();
        assert_eq!(m.at, (0..4).chain(5..13).collect::<Vec<_>>());
        // Longer than the scorer reads.
        let long = "word ".repeat(30);
        assert!(score(&long, &long).is_some());
    }

    #[test]
    fn keywords_find_what_a_name_does_not_say() {
        let q = |t: &str| Query::new(t);
        assert!(q("pomodoro").keywords("Start focus timer", "pomodoro timer concentrate").is_some());
        assert!(q("timer pomo").keywords("Start focus timer", "pomodoro concentrate").is_some());
        assert_eq!(q("timer essay").keywords("Start focus timer", "pomodoro concentrate"), None);
        assert!(q("set").score("Settings") > q("set").keywords("Keyboard", "settings keys"));
    }

    #[test]
    fn typos_are_forgiven_by_length() {
        let typo = |t: &str, name: &str| Query::new(t).typo(name);
        for (typed, name) in [("calender", "Go to Calendar"), ("setings", "Settings"), ("hoemwork", "Math homework"), ("homwrk", "homework"), ("mathh", "Math")] {
            let near = typed != "homwrk";
            assert_eq!(typo(typed, name).is_some(), near, "{typed}");
        }
        assert_eq!(typo("forum", "Formatting"), None, "a word of its own");
        assert_eq!(typo("mat", "map"), None, "short words are typed as meant");
        assert!(typo("calendar", "Calendar") > typo("calender", "Calendar"));
    }
}
