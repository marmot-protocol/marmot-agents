//! Making a harness's line readable in Rust.

/// A line of JSON from a harness, with `�` in the place of each half of a character.
///
/// To JavaScript an emoji is two units, and a harness written in it can cut a text between them. It
/// writes the half that is left as an escape, such as `\ud83d`. No text in Rust can hold one, so
/// `serde_json` refuses the whole line for it. A driver mends a line as it comes in, so that
/// whatever reads it from then on reads the same text.
pub fn mended(mut line: String) -> String {
    let mut at = 0;
    // `get`, because a line can be anything, and may end in the middle of an escape.
    while let Some(next) = line.get(at..).and_then(|rest| rest.find('\\')) {
        at += next;
        at += match (unit(&line, at), unit(&line, at + 6)) {
            (Some(0xd800..=0xdbff), Some(0xdc00..=0xdfff)) => 12, // both halves: a character
            (Some(0xd800..=0xdfff), _) => {
                line.replace_range(at..at + 6, r"\ufffd");
                6
            }
            _ => 2, // the backslash and what it escapes, which can be a backslash too
        };
    }
    line
}

/// The unit that the escape at `at` stands for, when it is one of the form `\ud83d`.
fn unit(line: &str, at: usize) -> Option<u16> {
    let digits = line.get(at..at + 6)?.strip_prefix(r"\u")?;
    u16::from_str_radix(digits, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::mended;

    /// Pieces of a text as JSON writes them, with the halves of an emoji and what is easily taken
    /// for one.
    const PIECES: [&str; 9] = [
        r"\ud83d",
        r"\uDE00",
        r"\uD83D\ude00",
        "😀",
        r"\\",
        "ud83d",
        r"\n",
        r"\u00e9",
        "é",
    ];

    /// The units that JavaScript reads in a piece.
    fn units(piece: &str) -> Vec<u16> {
        match piece {
            r"\ud83d" => vec![0xd83d],
            r"\uDE00" => vec![0xde00],
            whole => {
                let text: String = serde_json::from_str(&format!("\"{whole}\"")).expect("a text");
                text.encode_utf16().collect()
            }
        }
    }

    // Every row of three pieces is read as JavaScript reads it, with `�` for each half. A row without
    // one is left as it was written.
    #[test]
    fn only_a_half_of_a_character_is_replaced() {
        let n = PIECES.len();
        for row in 0..n * n * n {
            let row = [row % n, row / n % n, row / n / n].map(|at| PIECES[at]);
            let line = format!("\"{}\"", row.concat());
            let in_javascript: Vec<u16> = row.into_iter().flat_map(units).collect();
            let mended = mended(line.clone());
            let text: String = serde_json::from_str(&mended).expect("a line that can be read");
            assert_eq!(text, String::from_utf16_lossy(&in_javascript), "{line}");
            if String::from_utf16(&in_javascript).is_ok() {
                assert_eq!(mended, line);
            }
        }
    }

    // A line that is no JSON stays as it is, wherever it ends.
    #[test]
    fn a_broken_line_is_left_alone() {
        for line in [r"\", r"\u", r"\ud83", r"\ud8é", r"\é", r"\u+83d"] {
            assert_eq!(mended(line.to_string()), line);
        }
    }
}
