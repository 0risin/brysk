//! The other places a selected word turns up: the same word, and its family (`enemy` also
//! finds `Enemies`, `enemyCount` and `MAX_ENEMY`).

use std::ops::Range;

/// Marks past this many are not worth drawing.
const MOST: usize = 2000;

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The parts of an identifier, lower case and without their endings.
fn parts(word: &str) -> Vec<String> {
    let chars: Vec<char> = word.chars().collect();
    let (mut out, mut part) = (Vec::new(), String::new());
    for (i, &c) in chars.iter().enumerate() {
        let hump = c.is_uppercase()
            && i > 0
            && (chars[i - 1].is_lowercase() || (chars[i - 1].is_uppercase() && chars.get(i + 1).is_some_and(|n| n.is_lowercase())));
        if (c == '_' || hump) && !part.is_empty() {
            out.push(stem(&std::mem::take(&mut part)));
        }
        if c != '_' {
            part.extend(c.to_lowercase());
        }
    }
    if !part.is_empty() {
        out.push(stem(&part));
    }
    out
}

fn stem(word: &str) -> String {
    let n = word.len();
    let cut = |k: usize| word[..n - k].to_string();
    if n > 4 && word.ends_with("ies") {
        cut(3) + "y"
    } else if n > 5 && word.ends_with("ing") {
        cut(3)
    } else if n > 4 && ["ses", "xes", "ches", "shes"].iter().any(|e| word.ends_with(e)) {
        cut(2)
    } else if n > 4 && word.ends_with("ed") {
        cut(2)
    } else if n > 3 && word.ends_with('s') && !word.ends_with("ss") {
        cut(1)
    } else {
        word.to_string()
    }
}

/// Byte ranges in `text` of the words like `selected`; `true` marks the very same word. Empty
/// when the selection is not one word.
pub fn find(text: &str, selected: &str) -> Vec<(Range<usize>, bool)> {
    if selected.len() < 2 || !selected.chars().all(word_char) {
        return Vec::new();
    }
    let wanted = parts(selected);
    if wanted.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices().chain([(text.len(), ' ')]) {
        match (word_char(c), start) {
            (true, None) => start = Some(i),
            (false, Some(from)) => {
                start = None;
                let word = &text[from..i];
                if word == selected {
                    out.push((from..i, true));
                } else if parts(word).windows(wanted.len()).any(|w| w == wanted) {
                    out.push((from..i, false));
                }
                if out.len() >= MOST {
                    break;
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::find;

    #[test]
    fn finds_the_word_and_its_family() {
        let text = "enemy Enemies enemyCount MAX_ENEMY enemyish hp";
        let found: Vec<_> = find(text, "enemy").into_iter().map(|(r, exact)| (&text[r], exact)).collect();
        assert_eq!(found, [("enemy", true), ("Enemies", false), ("enemyCount", false), ("MAX_ENEMY", false)]);
        assert!(find(text, "enemy hp").is_empty());
        assert_eq!(find("HTTPServer server Servers", "server").len(), 3);
    }
}
