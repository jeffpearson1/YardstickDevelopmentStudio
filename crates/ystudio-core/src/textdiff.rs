//! A line diff, for showing how a file on disk differs from the copy being
//! edited. Recipes are small; the common start and end are trimmed first and
//! the middle compared by longest common subsequence.

/// One line of a diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line<'a> {
    Same(&'a str),
    /// Only in the first text.
    Removed(&'a str),
    /// Only in the second text.
    Added(&'a str),
}

/// Past this many lines in the changed middle of both texts, the middle is
/// shown as removed then added instead of compared line by line.
const MAX_MIDDLE: usize = 3000;

/// The lines of `a` and `b` (split on line breaks, `\r\n` or `\n`), as a diff from `a` to `b`.
pub fn lines<'a>(a: &'a str, b: &'a str) -> Vec<Line<'a>> {
    let a: Vec<&str> = a.lines().collect();
    let b: Vec<&str> = b.lines().collect();
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let end = a[start..].iter().rev().zip(b[start..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (am, bm) = (&a[start..a.len() - end], &b[start..b.len() - end]);
    let mut out: Vec<Line> = a[..start].iter().map(|l| Line::Same(l)).collect();
    if am.len() > MAX_MIDDLE || bm.len() > MAX_MIDDLE {
        out.extend(am.iter().map(|l| Line::Removed(l)));
        out.extend(bm.iter().map(|l| Line::Added(l)));
    } else {
        // lcs[i][j]: the longest common subsequence of am[i..] and bm[j..].
        let w = bm.len() + 1;
        let mut lcs = vec![0u32; (am.len() + 1) * w];
        for i in (0..am.len()).rev() {
            for j in (0..bm.len()).rev() {
                lcs[i * w + j] = if am[i] == bm[j] { lcs[(i + 1) * w + j + 1] + 1 } else { lcs[(i + 1) * w + j].max(lcs[i * w + j + 1]) };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < am.len() || j < bm.len() {
            if i < am.len() && j < bm.len() && am[i] == bm[j] {
                out.push(Line::Same(am[i]));
                i += 1;
                j += 1;
            } else if i < am.len() && (j == bm.len() || lcs[(i + 1) * w + j] >= lcs[i * w + j + 1]) {
                // Removals first, as diffs are read.
                out.push(Line::Removed(am[i]));
                i += 1;
            } else {
                out.push(Line::Added(bm[j]));
                j += 1;
            }
        }
    }
    out.extend(a[a.len() - end..].iter().map(|l| Line::Same(l)));
    out
}

/// How many lines were removed and added.
pub fn counts(diff: &[Line]) -> (usize, usize) {
    diff.iter().fold((0, 0), |(r, a), l| match l {
        Line::Removed(_) => (r + 1, a),
        Line::Added(_) => (r, a + 1),
        Line::Same(_) => (r, a),
    })
}

#[cfg(test)]
mod tests {
    use super::Line::{Added, Removed, Same};
    use super::*;

    #[test]
    fn changed_lines_are_found_between_shared_ones() {
        let a = "id: app\nversion: 1.0\nurl: old\nnotes: x\n";
        let b = "id: app\r\nversion: 1.1\r\nurl: old\r\nnotes: x\r\nscopeTags: [A]\r\n";
        assert_eq!(
            lines(a, b),
            [Same("id: app"), Removed("version: 1.0"), Added("version: 1.1"), Same("url: old"), Same("notes: x"), Added("scopeTags: [A]")]
        );
        assert_eq!(counts(&lines(a, b)), (1, 2));
    }

    #[test]
    fn identical_empty_and_disjoint_texts() {
        assert!(lines("a\nb", "a\nb").iter().all(|l| matches!(l, Same(_))));
        assert_eq!(lines("", "x"), [Added("x")]);
        assert_eq!(lines("x", ""), [Removed("x")]);
        assert_eq!(counts(&lines("a\nb", "c\nd")), (2, 2));
    }

    #[test]
    fn a_moved_block_is_one_removal_and_one_addition() {
        let d = lines("1\n2\n3\n4", "2\n3\n4\n1");
        assert_eq!(counts(&d), (1, 1));
        assert_eq!(d.iter().filter(|l| matches!(l, Same(_))).count(), 3);
    }
}
