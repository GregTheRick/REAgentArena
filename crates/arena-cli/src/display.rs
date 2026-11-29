//! What the human sees when deciding. Plans are model output, so they must not be able to move
//! the cursor, recolour the screen or reorder text in the terminal.

/// Shows control, bidirectional and zero-width characters as escapes.
pub fn safe(text: &str) -> String {
    text.chars()
        .map(|c| {
            let hidden = matches!(c,
                '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}'
                | '\u{feff}');
            if (c.is_control() && c != '\n') || hidden {
                c.escape_unicode().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// A plain line diff (longest common subsequence). Plans are small.
pub fn diff(old: &str, new: &str) -> String {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let mut common = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            common[i][j] = if a[i] == b[j] {
                common[i + 1][j + 1] + 1
            } else {
                common[i + 1][j].max(common[i][j + 1])
            };
        }
    }
    let (mut i, mut j, mut out) = (0, 0, String::new());
    while i < a.len() || j < b.len() {
        let (mark, line) = if i < a.len() && j < b.len() && a[i] == b[j] {
            i += 1;
            j += 1;
            (' ', a[i - 1])
        } else if j == b.len() || (i < a.len() && common[i + 1][j] >= common[i][j + 1]) {
            i += 1;
            ('-', a[i - 1])
        } else {
            j += 1;
            ('+', b[j - 1])
        };
        out.push(mark);
        out.push_str(line);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_nothing_from_the_reader() {
        let shown = safe("a\u{1b}[2J\u{202e}b\r\u{9b}\nc");
        assert_eq!(shown, "a\\u{1b}[2J\\u{202e}b\\u{d}\\u{9b}\nc");
    }

    #[test]
    fn marks_changed_lines() {
        assert_eq!(diff("a\nb\nc", "a\nB\nc\nd"), " a\n-b\n+B\n c\n+d\n");
    }
}
