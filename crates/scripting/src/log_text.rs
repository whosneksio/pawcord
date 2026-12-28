//! What a script writes to the log. It goes to a terminal, which obeys certain characters.

/// In characters, colours included.
const LONGEST: usize = 2000;
const RESET: &str = "\x1b[0m";

/// The length of the colour code that `text` starts with, such as `ESC[1;31m`. Other codes could move the
/// cursor or change the window, and are none.
fn colour(text: &str) -> Option<usize> {
    let rest = text.strip_prefix("\x1b[")?;
    let end = rest.find(|c: char| !c.is_ascii_digit() && c != ';')?;
    rest[end..].starts_with('m').then_some(2 + end + 1)
}

/// One line, not too long, with nothing that steers the terminal but colours. Those end with the line.
pub(crate) fn clean(text: &str) -> String {
    let mut out = String::new();
    let (mut rest, mut room, mut coloured) = (text.trim_end(), LONGEST, false);
    while room > 0
        && let Some(c) = rest.chars().next()
    {
        let (part, used) = match colour(rest).filter(|len| *len <= room) {
            Some(len) => {
                coloured = true;
                out.push_str(&rest[..len]);
                (len, len)
            }
            None => {
                out.push(if c.is_control() { ' ' } else { c });
                (c.len_utf8(), 1)
            }
        };
        rest = &rest[part..];
        room -= used;
    }
    if coloured {
        out.push_str(RESET);
    }
    out
}

/// The same without colours, for files and pipes.
pub fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let len = colour(rest).unwrap_or_else(|| {
            out.push(c);
            c.len_utf8()
        });
        rest = &rest[len..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_colours_get_through() {
        for (text, cleaned, bare) in [
            ("hi", "hi", "hi"),
            (
                "\x1b[1;31mred\x1b[0m x",
                "\x1b[1;31mred\x1b[0m x\x1b[0m",
                "red x",
            ),
            ("a\nb\r\n", "a b", "a b"),
            // Clearing the screen, a title, a cursor move, a half one, and the one-byte form.
            ("\x1b[2Jx", " [2Jx", " [2Jx"),
            ("\x1b]0;t\x07x", " ]0;t x", " ]0;t x"),
            ("\x1b[1A", " [1A", " [1A"),
            ("\x1b[31", " [31", " [31"),
            ("\u{9b}31mx", " 31mx", " 31mx"),
        ] {
            assert_eq!(clean(text), cleaned, "{text:?}");
            assert_eq!(plain(&clean(text)), bare, "{text:?}");
        }
    }

    #[test]
    fn long_ones_are_cut() {
        assert_eq!(clean(&"\u{e9}".repeat(3000)).chars().count(), LONGEST);
        let colours = clean(&"\x1b[31m".repeat(3000));
        assert!(colours.len() <= LONGEST + RESET.len());
        assert_eq!(plain(&colours), "");
    }
}
