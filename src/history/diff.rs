//! Line diff between two versions of a note (Myers' O(ND) algorithm).

use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Same,
    Added,
    Removed,
}

/// Past this many changed lines the rest is shown as one replaced block, so
/// comparing two unrelated versions of a long note stays fast and small.
const MAX_EDITS: i32 = 1000;

/// The lines of `new` and the lines of `old` it no longer has, in reading
/// order. Lines keep their endings but compare without them, so adding a line
/// after a last line that had no newline doesn't mark that line as changed.
pub fn lines<'a>(old: &'a str, new: &'a str) -> Vec<(Change, &'a str)> {
    let a: Vec<&str> = old.split_inclusive('\n').collect();
    let b: Vec<&str> = new.split_inclusive('\n').collect();
    // Compare small integers instead of strings.
    let mut ids = HashMap::new();
    let a_ids = intern(&a, &mut ids);
    let b_ids = intern(&b, &mut ids);
    let prefix = a_ids.iter().zip(&b_ids).take_while(|(x, y)| x == y).count();
    let suffix = a_ids[prefix..].iter().rev().zip(b_ids[prefix..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (a_mid, b_mid) = (&a_ids[prefix..a.len() - suffix], &b_ids[prefix..b.len() - suffix]);

    let mut out = Vec::with_capacity(a.len().max(b.len()) + 8);
    out.extend(b[..prefix].iter().map(|l| (Change::Same, *l)));
    match myers(a_mid, b_mid) {
        Some(ops) => out.extend(ops.into_iter().map(|op| match op {
            Op::Same(j) => (Change::Same, b[prefix + j]),
            Op::Removed(i) => (Change::Removed, a[prefix + i]),
            Op::Added(j) => (Change::Added, b[prefix + j]),
        })),
        None => {
            out.extend(a[prefix..a.len() - suffix].iter().map(|l| (Change::Removed, *l)));
            out.extend(b[prefix..b.len() - suffix].iter().map(|l| (Change::Added, *l)));
        }
    }
    out.extend(b[b.len() - suffix..].iter().map(|l| (Change::Same, *l)));
    out
}

fn intern<'a>(lines: &[&'a str], ids: &mut HashMap<&'a str, u32>) -> Vec<u32> {
    lines
        .iter()
        .map(|l| {
            let next = ids.len() as u32;
            *ids.entry(l.trim_end_matches(['\n', '\r'])).or_insert(next)
        })
        .collect()
}

enum Op {
    /// Index into the new lines.
    Same(usize),
    /// Index into the old lines.
    Removed(usize),
    /// Index into the new lines.
    Added(usize),
}

/// Shortest edit script from `a` to `b`, or `None` past [`MAX_EDITS`].
fn myers(a: &[u32], b: &[u32]) -> Option<Vec<Op>> {
    let n = i32::try_from(a.len()).ok()?;
    let m = i32::try_from(b.len()).ok()?;
    let limit = n.checked_add(m)?.min(MAX_EDITS);
    // `v[k]` is the furthest x reached on diagonal k = x - y, stored at k + offset.
    let offset = limit + 1;
    let mut v = vec![0i32; (2 * limit + 3) as usize];
    let at = |v: &[i32], k: i32| v[(k + offset) as usize];
    // `trace[d]` is `v` before round d, for diagonals -d..=d (round d only
    // reads the diagonals round d - 1 wrote).
    let mut trace: Vec<Vec<i32>> = Vec::new();
    for d in 0..=limit {
        trace.push(v[(offset - d) as usize..=(offset + d) as usize].to_vec());
        for k in (-d..=d).step_by(2) {
            let down = k == -d || (k != d && at(&v, k - 1) < at(&v, k + 1));
            let mut x = if down { at(&v, k + 1) } else { at(&v, k - 1) + 1 };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[(k + offset) as usize] = x;
            if x >= n && y >= m {
                return Some(backtrack(&trace, n, m));
            }
        }
    }
    None
}

fn backtrack(trace: &[Vec<i32>], n: i32, m: i32) -> Vec<Op> {
    let mut ops = Vec::with_capacity((n + m) as usize);
    let (mut x, mut y) = (n, m);
    for (d, v) in trace.iter().enumerate().rev() {
        let d = d as i32;
        let at = |k: i32| v[(k + d) as usize];
        let k = x - y;
        let (prev_x, prev_y, down) = if d == 0 {
            (0, 0, false)
        } else {
            let down = k == -d || (k != d && at(k - 1) < at(k + 1));
            let prev_k = if down { k + 1 } else { k - 1 };
            let prev_x = at(prev_k);
            (prev_x, prev_x - prev_k, down)
        };
        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            ops.push(Op::Same(y as usize));
        }
        if d > 0 {
            if down {
                y -= 1;
                ops.push(Op::Added(y as usize));
            } else {
                x -= 1;
                ops.push(Op::Removed(x as usize));
            }
        }
    }
    ops.reverse();
    ops
}

#[cfg(test)]
mod tests {
    use super::*;
    use Change::*;

    fn show(old: &str, new: &str) -> Vec<(Change, String)> {
        lines(old, new).into_iter().map(|(c, l)| (c, l.trim_end().to_string())).collect()
    }

    #[test]
    fn marks_added_and_removed_lines_in_reading_order() {
        let old = "# Cells\nMitosis\nMeiosis\nSummary\n";
        let new = "# Cells\nMitosis has four phases\nMeiosis\nQuestions\nSummary\n";
        assert_eq!(
            show(old, new),
            [
                (Same, "# Cells".into()),
                (Removed, "Mitosis".into()),
                (Added, "Mitosis has four phases".into()),
                (Same, "Meiosis".into()),
                (Added, "Questions".into()),
                (Same, "Summary".into()),
            ]
        );
    }

    #[test]
    fn edge_cases() {
        assert!(lines("", "").is_empty());
        assert_eq!(show("", "a\nb"), [(Added, "a".into()), (Added, "b".into())]);
        assert_eq!(show("a\nb", ""), [(Removed, "a".into()), (Removed, "b".into())]);
        // A newline added after the last line is not a changed line.
        assert_eq!(show("a\nb", "a\nb\nc"), [(Same, "a".into()), (Same, "b".into()), (Added, "c".into())]);
        assert_eq!(show("x\nx\nx\n", "x\nx\n"), [(Same, "x".into()), (Same, "x".into()), (Removed, "x".into())]);
    }

    #[test]
    fn applying_the_diff_rebuilds_both_versions() {
        let old: String = (0..300).map(|i| format!("line {}\n", i * 7 % 101)).collect();
        let new: String = (0..280).map(|i| format!("line {}\n", i * 5 % 97)).collect();
        let diff = lines(&old, &new);
        let rebuilt_new: String = diff.iter().filter(|(c, _)| *c != Removed).map(|(_, l)| *l).collect();
        let rebuilt_old: String = diff.iter().filter(|(c, _)| *c != Added).map(|(_, l)| *l).collect();
        assert_eq!(rebuilt_new, new);
        assert_eq!(rebuilt_old, old);
    }

    #[test]
    fn unrelated_long_versions_fall_back_to_one_block_quickly() {
        let old: String = (0..20_000).map(|i| format!("old {i}\n")).collect();
        let new: String = (0..20_000).map(|i| format!("new {i}\n")).collect();
        let started = std::time::Instant::now();
        let diff = lines(&old, &new);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(diff.len(), 40_000);
        assert!(diff[..20_000].iter().all(|(c, _)| *c == Removed));
        assert!(diff[20_000..].iter().all(|(c, _)| *c == Added));
    }
}
