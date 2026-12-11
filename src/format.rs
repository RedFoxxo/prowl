//! Paging long answers and the line diff `act_page` answers with.

use std::collections::HashMap;

use crate::js;

/// Characters per answer (~3K tokens). Longer answers are paged, never cut mid-line.
pub const PAGE_CHARS: usize = 12_000;

/// Lines from `offset` until the character budget, with a footer telling how to get the
/// rest. A single line longer than the budget is shortened.
pub fn paginate(lines: &[String], offset: usize, limit: usize, more: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut used = 0;
    let mut index = offset;
    while index < lines.len() {
        let line = js::cut(&lines[index], limit);
        let size = js::units(&line);
        if !out.is_empty() && used + size + 1 > limit {
            break;
        }
        out.push(line);
        used += size + 1;
        index += 1;
    }
    if index < lines.len() {
        out.push(format!(
            "[more: lines {}–{index} of {} shown; {more}{index}]",
            offset + 1,
            lines.len()
        ));
    }
    out.join("\n")
}

/// `paginate` with the default budget and footer.
pub fn page(lines: &[String], offset: usize) -> String {
    paginate(lines, offset, PAGE_CHARS, "call again with offset=")
}

/// What changed between two page reads, ignoring order: lines that are new, and lines that
/// are gone. Repeated lines are matched one for one.
pub fn diff_lines<'a>(before: &'a [String], after: &'a [String]) -> (Vec<&'a str>, Vec<&'a str>) {
    let mut left: HashMap<&str, usize> = HashMap::new();
    for line in before {
        *left.entry(line).or_default() += 1;
    }
    let mut added = Vec::new();
    for line in after {
        match left.get_mut(line.as_str()) {
            Some(n) if *n > 0 => *n -= 1,
            _ => added.push(line.as_str()),
        }
    }
    let mut removed = Vec::new();
    for line in before {
        if let Some(n) = left.get_mut(line.as_str()).filter(|n| **n > 0) {
            *n -= 1;
            removed.push(line.as_str());
        }
    }
    (added, removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &[&str]) -> Vec<String> {
        text.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn pages_whole_lines_and_says_where_to_go_on() {
        let all = lines(&["aaaa", "bbbb", "cccc"]);
        assert_eq!(
            paginate(&all, 0, 10, "offset="),
            "aaaa\nbbbb\n[more: lines 1–2 of 3 shown; offset=2]"
        );
        assert_eq!(paginate(&all, 2, 10, "offset="), "cccc");
        assert_eq!(paginate(&lines(&["abcdefghijkl"]), 0, 5, "x"), "abcd…");
    }

    #[test]
    fn diffs_lines_one_for_one() {
        let (before, after) = (lines(&["a", "b", "b", "c"]), lines(&["b", "c", "d"]));
        let (added, removed) = diff_lines(&before, &after);
        assert_eq!(added, ["d"]);
        assert_eq!(removed, ["a", "b"]);
    }
}
