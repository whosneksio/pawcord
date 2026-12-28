//! Quick CSS: the user's own colours for Phoenix, written the way they are for Discord in a browser.
//!
//! Phoenix has no CSS. Only its colours can be set, so this knows custom properties (`--name: value`) in
//! `:root`, `.theme-dark` and `.theme-light`, and nothing else. What it doesn't know is a mistake with a
//! place, so that nobody waits for a rule that never does anything.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::theme::Colour;

/// In pawcord's folder.
pub const FILE: &str = "quick.css";

/// More than anyone writes, and little enough to read again at every change.
pub const MAX_SIZE: usize = 256 << 10;

/// What the file starts with. It changes nothing.
pub const TEMPLATE: &str = "\
/* Quick CSS for Discord Phoenix. Only colours can be set here:

:root {
    --my-accent: #c45ca4;
    --background-brand: var(--my-accent);
}

.theme-dark {
    --background-base-low: #16181d;
}

.theme-light works the same way. */
";

/// How deep `var()` may go into one another.
const MAX_DEPTH: usize = 16;
/// How many `var()` one value may need, and how long it may get.
const MAX_STEPS: usize = 256;
const MAX_VALUE: usize = 4 << 10;

/// What is wrong, and where. Both numbers count from 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mistake {
    pub line: usize,
    pub column: usize,
    pub what: String,
}

impl fmt::Display for Mistake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "line {}, column {}: {}",
            self.line, self.column, self.what
        )
    }
}

impl std::error::Error for Mistake {}

/// Which kind of theme a rule is for. Darker and Midnight are dark ones too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Schemes {
    dark: bool,
    light: bool,
}

impl Schemes {
    const BOTH: Self = Self {
        dark: true,
        light: true,
    };

    fn only(scheme: Scheme) -> Self {
        Self {
            dark: scheme == Scheme::Dark,
            light: scheme == Scheme::Light,
        }
    }

    fn has(self, scheme: Scheme) -> bool {
        match scheme {
            Scheme::Dark => self.dark,
            Scheme::Light => self.light,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Declaration {
    schemes: Schemes,
    /// Without the two dashes.
    name: String,
    value: String,
    important: bool,
    line: usize,
    column: usize,
}

impl Declaration {
    fn mistake(&self, what: impl Into<String>) -> Mistake {
        Mistake {
            line: self.line,
            column: self.column,
            what: what.into(),
        }
    }
}

/// A file without mistakes in its form. Whether its values are colours is known only once Phoenix's names
/// are: see [`Sheet::resolve`].
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Sheet {
    declarations: Vec<Declaration>,
}

/// What a sheet sets in one theme.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Resolved {
    /// Phoenix's names with their new colours.
    pub colours: BTreeMap<String, Colour>,
    /// Names that Phoenix doesn't have, and that no other value uses.
    pub unknown: BTreeSet<String>,
}

pub fn parse(text: &str) -> Result<Sheet, Mistake> {
    let mut parser = Parser {
        rest: text.strip_prefix('\u{feff}').unwrap_or(text),
        line: 1,
        column: 1,
        declarations: Vec::new(),
    };
    if text.len() > MAX_SIZE {
        return Err(parser.mistake(format!("the file is larger than {} KB", MAX_SIZE >> 10)));
    }
    parser.rules(Schemes::BOTH, None)?;
    Ok(Sheet {
        declarations: parser.declarations,
    })
}

struct Parser<'a> {
    rest: &'a str,
    line: usize,
    column: usize,
    declarations: Vec<Declaration>,
}

impl Parser<'_> {
    fn mistake(&self, what: impl Into<String>) -> Mistake {
        Mistake {
            line: self.line,
            column: self.column,
            what: what.into(),
        }
    }

    fn peek(&self) -> Option<char> {
        self.rest.chars().next()
    }

    fn next(&mut self) -> Option<char> {
        let next = self.peek()?;
        self.rest = &self.rest[next.len_utf8()..];
        if next == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(next)
    }

    /// Whether there was a comment here.
    fn comment(&mut self) -> Result<bool, Mistake> {
        if !self.rest.starts_with("/*") {
            return Ok(false);
        }
        let open = self.mistake("this comment has no end, `*/` is missing");
        let end = self.rest[2..].find("*/").ok_or(open)? + 4;
        let left = self.rest.len() - end;
        while self.rest.len() > left {
            self.next();
        }
        Ok(true)
    }

    fn space(&mut self) -> Result<(), Mistake> {
        loop {
            if self.peek().is_some_and(char::is_whitespace) {
                self.next();
            } else if !self.comment()? {
                return Ok(());
            }
        }
    }

    /// Everything before one of `ends`, without comments. Leaves the end itself where it is.
    fn until(&mut self, ends: &[char]) -> Result<String, Mistake> {
        let mut text = String::new();
        while let Some(next) = self.peek().filter(|next| !ends.contains(next)) {
            if self.comment()? {
                text.push(' ');
            } else {
                text.push(next);
                self.next();
            }
        }
        Ok(text.trim().to_owned())
    }

    /// `block` is where the `@media` around these rules stands.
    fn rules(&mut self, schemes: Schemes, block: Option<Mistake>) -> Result<(), Mistake> {
        loop {
            self.space()?;
            match self.peek() {
                None => return block.map_or(Ok(()), Err),
                Some('}') if block.is_some() => {
                    self.next();
                    return Ok(());
                }
                Some('}') => return Err(self.mistake("this `}` closes nothing")),
                Some('@') => self.media(block.is_some())?,
                Some(_) => self.rule(schemes)?,
            }
        }
    }

    fn media(&mut self, nested: bool) -> Result<(), Mistake> {
        let here = self.mistake("");
        let at = |what: &str| Mistake {
            what: what.to_owned(),
            ..here.clone()
        };
        let head = self.until(&['{', '}', ';'])?;
        let condition: String = head
            .strip_prefix("@media")
            .ok_or_else(|| at("only `@media (prefers-color-scheme: …)` works here"))?
            .split_whitespace()
            .collect();
        let schemes = match condition.to_ascii_lowercase().as_str() {
            "(prefers-color-scheme:dark)" => Schemes::only(Scheme::Dark),
            "(prefers-color-scheme:light)" => Schemes::only(Scheme::Light),
            _ => {
                return Err(at(
                    "the only conditions are `(prefers-color-scheme: dark)` and `(prefers-color-scheme: light)`",
                ));
            }
        };
        if nested {
            return Err(at("an `@media` can't be inside of another"));
        }
        if self.peek() != Some('{') {
            return Err(self.mistake("a `{` is missing here"));
        }
        self.next();
        self.rules(
            schemes,
            Some(at("this `@media` has no end, a `}` is missing")),
        )
    }

    fn rule(&mut self, around: Schemes) -> Result<(), Mistake> {
        let mut schemes = Schemes {
            dark: false,
            light: false,
        };
        let open = self.mistake("this rule has no end, a `}` is missing");
        loop {
            self.space()?;
            let mut mistake = self.mistake("");
            let selector = self.until(&[',', '{', '}', ';'])?;
            let these = match selector.as_str() {
                ":root" => Schemes::BOTH,
                ".theme-dark" => Schemes::only(Scheme::Dark),
                ".theme-light" => Schemes::only(Scheme::Light),
                "" => {
                    mistake.what = "a selector such as `:root` is missing here".to_owned();
                    return Err(mistake);
                }
                other => {
                    mistake.what = format!(
                        "`{}` is not known here, only `:root`, `.theme-dark` and `.theme-light`",
                        short(other)
                    );
                    return Err(mistake);
                }
            };
            schemes.dark |= these.dark;
            schemes.light |= these.light;
            match self.peek() {
                Some(',') => self.next(),
                Some('{') => break,
                _ => return Err(self.mistake("a `{` is missing here")),
            };
        }
        self.next();
        schemes.dark &= around.dark;
        schemes.light &= around.light;
        loop {
            self.space()?;
            match self.peek() {
                None => return Err(open),
                Some('}') => {
                    self.next();
                    return Ok(());
                }
                Some(';') => {
                    self.next();
                }
                Some(_) => self.declaration(schemes)?,
            }
        }
    }

    fn declaration(&mut self, schemes: Schemes) -> Result<(), Mistake> {
        let mut start = self.mistake("");
        let name = self.until(&[':', ';', '{', '}'])?;
        let Some(name) = name.strip_prefix("--") else {
            start.what = format!(
                "`{}` can't be set, only colours such as `--background-base-low`",
                short(&name)
            );
            return Err(start);
        };
        if self.peek() != Some(':') {
            return Err(self.mistake(format!("a `:` is missing after `--{}`", short(name))));
        }
        let allowed = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_');
        if name.is_empty() || !name.chars().all(allowed) {
            start.what = format!("`--{}` is not a name", short(name));
            return Err(start);
        }
        let name = name.to_owned();
        self.next();
        self.space()?;
        let (line, column) = (self.line, self.column);
        let value = self.value(&name)?;
        let (value, important) = match value.rsplit_once('!') {
            Some((value, word)) if word.trim().eq_ignore_ascii_case("important") => {
                (value.trim_end().to_owned(), true)
            }
            _ => (value, false),
        };
        let declaration = Declaration {
            schemes,
            name,
            value,
            important,
            line,
            column,
        };
        if declaration.value.is_empty() {
            return Err(declaration.mistake(format!("`--{}` has no value", declaration.name)));
        }
        self.declarations.push(declaration);
        Ok(())
    }

    fn value(&mut self, name: &str) -> Result<String, Mistake> {
        let mut value = String::new();
        let mut open = Vec::new();
        while let Some(next) = self.peek() {
            if self.comment()? {
                value.push(' ');
                continue;
            }
            match next {
                '(' => open.push(self.mistake("this `(` has no `)`")),
                ')' if open.pop().is_none() => return Err(self.mistake("this `)` closes nothing")),
                ';' | '}' => break,
                '{' => return Err(self.mistake("a `{` can't be in a value")),
                '"' | '\'' => return Err(self.mistake("a text in quotes is not a colour")),
                ':' => {
                    return Err(
                        self.mistake(format!("a `;` is missing after the value of `--{name}`"))
                    );
                }
                _ => {}
            }
            value.push(next);
            self.next();
        }
        match open.pop() {
            Some(mistake) => Err(mistake),
            None => Ok(value.trim().to_owned()),
        }
    }
}

/// As much of a wrong word as fits into a message.
fn short(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default();
    match line.char_indices().nth(40) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    }
}

impl Sheet {
    /// The colours in one theme. `own` gives Phoenix's colour of a name, if it has one.
    pub fn resolve(
        &self,
        scheme: Scheme,
        own: &dyn Fn(&str) -> Option<Colour>,
    ) -> Result<Resolved, Mistake> {
        // The selectors all count the same, so the last one wins.
        let mut winners: BTreeMap<&str, &Declaration> = BTreeMap::new();
        for new in self.declarations.iter().filter(|d| d.schemes.has(scheme)) {
            let old = winners.get(new.name.as_str());
            if old.is_none_or(|old| new.important || !old.important) {
                winners.insert(&new.name, new);
            }
        }
        let mut resolved = Resolved::default();
        let mut used = BTreeSet::new();
        for (name, declaration) in &winners {
            let mut values = Values {
                winners: &winners,
                own,
                used: &mut used,
                within: vec![name],
                steps: 0,
            };
            if own(name).is_none() {
                // A name of the user's own. It may hold anything, such as a part of a colour.
                resolved.unknown.insert((*name).to_owned());
                continue;
            }
            let colour = values
                .expand(&declaration.value)
                .and_then(|value| colour(&value))
                .map_err(|what| declaration.mistake(what))?;
            resolved.colours.insert((*name).to_owned(), colour);
        }
        // A name used only by an unused one is not a slip either.
        for declaration in winners.values() {
            for name in variables(&declaration.value) {
                used.insert(name.to_owned());
            }
        }
        resolved.unknown.retain(|name| !used.contains(name));
        Ok(resolved)
    }
}

/// The names in the `var()`s of a value.
fn variables(value: &str) -> impl Iterator<Item = &str> {
    value.split("var(").skip(1).filter_map(|rest| {
        let name = rest.split([',', ')']).next()?;
        name.trim().strip_prefix("--")
    })
}

struct Values<'a> {
    winners: &'a BTreeMap<&'a str, &'a Declaration>,
    own: &'a dyn Fn(&str) -> Option<Colour>,
    used: &'a mut BTreeSet<String>,
    /// The names whose values are being worked out.
    within: Vec<&'a str>,
    steps: usize,
}

impl Values<'_> {
    /// Puts the values in the place of each `var()`.
    fn expand(&mut self, value: &str) -> Result<String, String> {
        let mut out = String::new();
        let mut rest = value;
        while let Some(at) = rest.find("var(") {
            let before = rest[..at].chars().next_back();
            out.push_str(&rest[..at]);
            rest = &rest[at + 4..];
            if before.is_some_and(|c| c.is_alphanumeric() || matches!(c, '-' | '_')) {
                out.push_str("var(");
                continue;
            }
            let end = closing(rest).ok_or("a `)` is missing")?;
            out.push_str(&self.variable(&rest[..end])?);
            rest = &rest[end + 1..];
            if out.len() > MAX_VALUE {
                return Err("this value gets too long".to_owned());
            }
        }
        out.push_str(rest);
        Ok(out)
    }

    fn variable(&mut self, inside: &str) -> Result<String, String> {
        self.steps += 1;
        if self.steps > MAX_STEPS || self.within.len() > MAX_DEPTH {
            return Err("too many `var()` in one another".to_owned());
        }
        let (name, fallback) = match inside.split_once(',') {
            Some((name, fallback)) => (name.trim(), Some(fallback.trim())),
            None => (inside.trim(), None),
        };
        let name = name
            .strip_prefix("--")
            .ok_or_else(|| format!("`var({})` needs a name with `--`", short(inside)))?;
        self.used.insert(name.to_owned());
        if self.within.contains(&name) {
            return Err(format!("`--{}` needs its own value", short(name)));
        }
        if let Some((name, declaration)) = self.winners.get_key_value(name) {
            self.within.push(name);
            let value = self.expand(&declaration.value);
            self.within.pop();
            return value;
        }
        if let Some(Colour([r, g, b, a])) = (self.own)(name) {
            return Ok(format!("#{r:02x}{g:02x}{b:02x}{a:02x}"));
        }
        let fallback = fallback.ok_or_else(|| format!("there is no `--{}`", short(name)))?;
        // Keeps a fallback in a fallback in a fallback from going deeper than names may.
        self.within.push("");
        let value = self.expand(fallback);
        self.within.pop();
        value
    }
}

/// Where the bracket ends that was opened just before `text`.
fn closing(text: &str) -> Option<usize> {
    let mut depth = 0_usize;
    for (at, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' if depth == 0 => return Some(at),
            ')' => depth -= 1,
            _ => {}
        }
    }
    None
}

fn colour(value: &str) -> Result<Colour, String> {
    let value = value.trim().to_ascii_lowercase();
    let wrong = || {
        format!(
            "`{}` is not a colour; hex, rgb(), hsl() and transparent work",
            short(&value)
        )
    };
    match value.as_str() {
        "transparent" => return Ok(Colour([0; 4])),
        "white" => return Ok(Colour([0xff; 4])),
        "black" => return Ok(Colour([0, 0, 0, 0xff])),
        _ => {}
    }
    if let Some(digits) = value.strip_prefix('#') {
        return hex(digits).ok_or_else(wrong);
    }
    let (function, inside) = value
        .strip_suffix(')')
        .and_then(|value| value.split_once('('))
        .ok_or_else(wrong)?;
    let parts: Vec<&str> = inside
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '/'))
        .filter(|part| !part.is_empty())
        .collect();
    let (first, second, third, alpha) = match parts[..] {
        [a, b, c] => (a, b, c, Some(1.0)),
        [a, b, c, alpha] => (a, b, c, share(alpha)),
        _ => return Err(wrong()),
    };
    let alpha = (alpha.ok_or_else(wrong)?.clamp(0.0, 1.0) * 255.0).round() as u8;
    let colour = match function.trim() {
        "rgb" | "rgba" => {
            let part = |text: &str| {
                let value = match text.strip_suffix('%') {
                    Some(percent) => number(percent)? * 2.55,
                    None => number(text)?,
                };
                Some(value.clamp(0.0, 255.0).round() as u8)
            };
            part(first)
                .zip(part(second))
                .zip(part(third))
                .map(|((r, g), b)| Colour([r, g, b, alpha]))
        }
        "hsl" | "hsla" => {
            let percent = |text: &str| Some(number(text.strip_suffix('%')?)? / 100.0);
            number(first.strip_suffix("deg").unwrap_or(first))
                .zip(percent(second))
                .zip(percent(third))
                .map(|((h, s), l)| Colour::from_hsl(h, s, l, alpha))
        }
        _ => None,
    };
    colour.ok_or_else(wrong)
}

fn hex(digits: &str) -> Option<Colour> {
    let long = match digits.len() {
        3 | 4 => digits.chars().flat_map(|digit| [digit, digit]).collect(),
        _ => digits.to_owned(),
    };
    Colour::parse(&format!("#{long}"))
}

/// Without the words that Rust knows too, such as `inf` and `nan`, and without `1e5`.
fn number(text: &str) -> Option<f32> {
    let digit = |c: char| c.is_ascii_digit() || matches!(c, '.' | '-' | '+');
    text.chars()
        .all(digit)
        .then(|| text.parse().ok())?
        .filter(|number: &f32| number.is_finite())
}

/// `0.5` or `50%`.
fn share(text: &str) -> Option<f32> {
    match text.strip_suffix('%') {
        Some(percent) => Some(number(percent)? / 100.0),
        None => number(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn own(name: &str) -> Option<Colour> {
        match name {
            "background" => Some(Colour([1, 2, 3, 0xff])),
            "text" => Some(Colour([0xf0, 0xf0, 0xf0, 0x80])),
            "border" => Some(Colour([9, 9, 9, 9])),
            _ => None,
        }
    }

    fn resolved(text: &str, scheme: Scheme) -> Resolved {
        parse(text).unwrap().resolve(scheme, &own).unwrap()
    }

    /// The background, in the dark and in the light theme.
    fn background(text: &str) -> [Option<[u8; 4]>; 2] {
        [Scheme::Dark, Scheme::Light].map(|scheme| {
            let resolved = resolved(text, scheme);
            resolved.colours.get("background").map(|colour| colour.0)
        })
    }

    fn mistake(text: &str) -> Mistake {
        match parse(text) {
            Ok(sheet) => sheet.resolve(Scheme::Dark, &own).unwrap_err(),
            Err(mistake) => mistake,
        }
    }

    /// A value of `--background`, as a colour.
    fn value(text: &str) -> Option<[u8; 4]> {
        background(&format!(":root {{ --background: {text}; }}"))[0]
    }

    #[test]
    fn the_blocks_are_for_their_themes() {
        const ONE: Option<[u8; 4]> = Some([0x11, 0x11, 0x11, 0xff]);
        assert_eq!(background(":root { --background: #111 }"), [ONE, ONE]);
        assert_eq!(background(".theme-dark{--background:#111}"), [ONE, None]);
        assert_eq!(background(".theme-light{--background:#111;}"), [None, ONE]);
        assert_eq!(
            background(".theme-dark, .theme-light { --background: #111 }"),
            [ONE, ONE]
        );
        assert_eq!(
            background("@media (prefers-color-scheme:light) { :root { --background: #111 } }"),
            [None, ONE]
        );
        assert_eq!(
            background(
                "@media (prefers-color-scheme: dark) { .theme-light { --background: #111 } }"
            ),
            [None, None]
        );
        assert_eq!(background(""), [None, None]);
        assert_eq!(background("/* :root { */ :root {;;}"), [None, None]);
    }

    #[test]
    fn the_last_rule_wins() {
        const ONE: Option<[u8; 4]> = Some([0x11, 0x11, 0x11, 0xff]);
        const TWO: Option<[u8; 4]> = Some([0x22, 0x22, 0x22, 0xff]);
        assert_eq!(
            background(":root { --background: #111 } .theme-dark { --background: #222 }"),
            [TWO, ONE]
        );
        assert_eq!(
            background(".theme-dark { --background: #222 } :root { --background: #111 }"),
            [ONE, ONE]
        );
        assert_eq!(
            background(".theme-dark{--background:#222 !important} :root{--background:#111}"),
            [TWO, ONE]
        );
    }

    #[test]
    fn colours_in_every_form() {
        for (text, colour) in [
            ("#abc", [0xaa, 0xbb, 0xcc, 0xff]),
            ("#ABC8", [0xaa, 0xbb, 0xcc, 0x88]),
            ("#16181d", [0x16, 0x18, 0x1d, 0xff]),
            ("#16181d80", [0x16, 0x18, 0x1d, 0x80]),
            ("rgb(1, 2, 3)", [1, 2, 3, 255]),
            ("rgba(1, 2, 3, .5)", [1, 2, 3, 128]),
            ("rgb(100% 0% 50% / 50%)", [255, 0, 128, 128]),
            ("rgb(300 -5 3)", [255, 0, 3, 255]),
            ("hsl(0 100% 50%)", [255, 0, 0, 255]),
            ("hsla(120deg, 100%, 50%, 0)", [0, 255, 0, 0]),
            ("hsl(-120, 100%, 50%)", [0, 0, 255, 255]),
            ("transparent", [0, 0, 0, 0]),
            ("White", [255; 4]),
            ("/* a */ #abc /* b */", [0xaa, 0xbb, 0xcc, 0xff]),
        ] {
            assert_eq!(value(text), Some(colour), "{text}");
        }
        for bad in [
            "red",
            "#ab",
            "#abcde",
            "#ggg",
            "#ąb",
            "rgb(1, 2)",
            "rgb(1 2 3 4 5)",
            "rgb(a b c)",
            "rgb(nan 1 1)",
            "rgb(1e9 1 1)",
            "hsl(1 2 3)",
            "lab(1 2 3)",
            "calc(1)",
            "1px",
            "()",
            "#111 #222",
        ] {
            let mistake = mistake(&format!(":root {{ --background: {bad}; }}"));
            assert!(mistake.what.contains("is not a colour"), "{bad}: {mistake}");
            assert_eq!((mistake.line, mistake.column), (1, 23), "{bad}");
        }
    }

    #[test]
    fn variables_and_their_fallbacks() {
        const RED: Option<[u8; 4]> = Some([255, 0, 0, 255]);
        for text in [
            "--a: #f00; --background: var(--a)",
            "--background: var( --a ); --b: 255; --a: rgb(var(--b), 0, 0)",
            "--background: var(--nope, #f00)",
            "--background: var(--nope, rgb(255, 0, 0))",
            "--background: var(--nope, var(--neither, #f00))",
            "--a: 255 0 0; --background: rgb(var(--a) / 100%)",
        ] {
            assert_eq!(background(&format!(":root {{ {text} }}"))[0], RED, "{text}");
        }
        // Phoenix's own colours have names too.
        assert_eq!(value("var(--text)"), Some([0xf0, 0xf0, 0xf0, 0x80]));
        assert_eq!(
            background(":root { --background: var(--text); --text: #f00 }")[0],
            RED
        );
        // The value comes from the same theme.
        assert_eq!(
            background(
                ":root { --a: #f00; --background: var(--a) } .theme-light { --a: transparent }"
            ),
            [RED, Some([0; 4])]
        );
    }

    #[test]
    fn variables_that_lead_nowhere() {
        for (value, what) in [
            ("var(--nope)", "there is no `--nope`"),
            ("var(--background)", "`--background` needs its own value"),
            ("var(--a)", "`--a` needs its own value"),
            ("var(nope)", "`var(nope)` needs a name with `--`"),
            ("var()", "`var()` needs a name with `--`"),
        ] {
            let text = format!(":root {{ --a: var(--b); --b: var(--a);\n--background: {value} }}");
            let mistake = mistake(&text);
            assert_eq!(mistake.what, what);
            assert_eq!((mistake.line, mistake.column), (2, 15));
        }
    }

    #[test]
    fn values_do_not_explode() {
        let mut text = String::from(":root { --v0: #ffffff;");
        for n in 1..200 {
            text += &format!("--v{n}: var(--v{}) var(--v{});", n - 1, n - 1);
        }
        for n in [5, 14, 199] {
            mistake(&format!("{text} --background: var(--v{n}) }}"));
        }
        let deep = "var(--x,".repeat(5000) + &")".repeat(5000);
        mistake(&format!(":root {{ --background: {deep} }}"));
    }

    #[test]
    fn names_that_phoenix_does_not_have() {
        let text = ":root { --slip: #111; --a: #222; --b: var(--a); --text: var(--b); }";
        let resolved = resolved(text, Scheme::Dark);
        assert_eq!(resolved.unknown.iter().collect::<Vec<_>>(), ["slip"]);
        assert_eq!(resolved.colours.len(), 1);
    }

    #[test]
    fn mistakes_have_their_place() {
        for (text, line, column, what) in [
            (":root {\n  color: red;\n}", 2, 3, "`color` can't be set"),
            (":root { --a #111; }", 1, 17, "a `:` is missing"),
            (":root { --a: ; }", 1, 14, "`--a` has no value"),
            (":root { --: #111; }", 1, 9, "is not a name"),
            (":root { --a: #111\n--b: #222; }", 2, 4, "a `;` is missing"),
            (":root { --a: #111", 1, 1, "a `}` is missing"),
            ("\n:root", 2, 6, "a `{` is missing"),
            ("body { }", 1, 1, "`body` is not known"),
            (":root, .x { }", 1, 8, "`.x` is not known"),
            (":root, { }", 1, 8, "a selector"),
            ("{ }", 1, 1, "a selector"),
            (":root { } }", 1, 11, "closes nothing"),
            (" /* a", 1, 2, "`*/` is missing"),
            (":root { --a: rgb(1; }", 1, 17, "has no `)`"),
            (":root { --a: 1); }", 1, 15, "closes nothing"),
            (":root { --a: \"x\"; }", 1, 14, "in quotes"),
            (":root { --a: { }; }", 1, 14, "can't be in a value"),
            ("@import url(x);", 1, 1, "only `@media"),
            ("@media print { }", 1, 1, "the only conditions"),
            (
                "@media (prefers-color-scheme: dark)",
                1,
                36,
                "a `{` is missing",
            ),
            (
                "@media (prefers-color-scheme: dark) { :root { }",
                1,
                1,
                "no end",
            ),
            ("ż { }", 1, 1, "`ż` is not known"),
        ] {
            let mistake = mistake(text);
            assert_eq!((mistake.line, mistake.column), (line, column), "{text}");
            assert!(mistake.what.contains(what), "{text}: {mistake}");
        }
        assert!(mistake(&" ".repeat(MAX_SIZE + 1)).what.contains("256 KB"));
    }

    #[test]
    fn nothing_makes_it_panic() {
        let text = "\u{feff}@media (prefers-color-scheme: dark) { :root, .theme-dark { /* ż */ --a: \
            hsl(1 2% 3%); --background: rgba(var(--a, #fff), 1) !important } } \r\n .theme-light{--text:#fffż}";
        let parts: Vec<char> = text.chars().collect();
        for start in 0..parts.len() {
            for end in start..parts.len() {
                let part: String = parts[start..end].iter().collect();
                if let Ok(sheet) = parse(&part) {
                    let _ = sheet.resolve(Scheme::Dark, &own);
                    let _ = sheet.resolve(Scheme::Light, &own);
                }
            }
        }
    }

    #[test]
    fn the_template_changes_nothing() {
        assert_eq!(parse(TEMPLATE), Ok(Sheet::default()));
        // What it shows works once the comment is gone.
        let shown = TEMPLATE.split("here:").nth(1).unwrap();
        let shown = shown.split(".theme-light").next().unwrap();
        assert_eq!(parse(shown).unwrap().declarations.len(), 3);
    }
}
