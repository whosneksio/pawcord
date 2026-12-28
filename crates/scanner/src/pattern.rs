/// Bytes with gaps: `48 8B ?? 05`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    bytes: Vec<Option<u8>>,
    /// Its longest run without gaps, which is what is searched for.
    fixed: std::ops::Range<usize>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PatternError {
    #[error("{0:?} is not a byte")]
    NotAByte(String),
    #[error("a pattern needs at least one fixed byte")]
    NothingFixed,
}

impl Pattern {
    pub fn parse(text: &str) -> Result<Self, PatternError> {
        let bytes = text
            .split_whitespace()
            .map(|part| match part {
                "?" | "??" => Ok(None),
                _ if part.len() == 2 => u8::from_str_radix(part, 16)
                    .map(Some)
                    .map_err(|_| PatternError::NotAByte(part.to_owned())),
                _ => Err(PatternError::NotAByte(part.to_owned())),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut fixed = 0..0;
        let mut start = 0;
        for end in 1..=bytes.len() {
            if bytes[end - 1].is_none() {
                start = end;
            } else if end - start > fixed.len() {
                fixed = start..end;
            }
        }
        if fixed.is_empty() {
            Err(PatternError::NothingFixed)
        } else {
            Ok(Self { bytes, fixed })
        }
    }

    /// The offsets of all matches, overlapping ones too.
    pub fn matches<'a>(&'a self, code: &'a [u8]) -> impl Iterator<Item = usize> + 'a {
        let needle: Vec<u8> = self.bytes[self.fixed.clone()]
            .iter()
            .flatten()
            .copied()
            .collect();
        let finder = memchr::memmem::Finder::new(&needle).into_owned();
        let mut from = 0;
        std::iter::from_fn(move || {
            loop {
                let hit = from + finder.find(code.get(from..)?)?;
                from = hit + 1;
                let Some(start) = hit.checked_sub(self.fixed.start) else {
                    continue;
                };
                let Some(there) = code.get(start..start + self.bytes.len()) else {
                    continue;
                };
                if self
                    .bytes
                    .iter()
                    .zip(there)
                    .all(|(want, have)| want.is_none_or(|want| want == *have))
                {
                    return Some(start);
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gaps_and_edges() {
        let code = [1, 2, 3, 4, 1, 9, 3, 4, 1, 2];
        let find = |text| {
            Pattern::parse(text)
                .unwrap()
                .matches(&code)
                .collect::<Vec<_>>()
        };
        assert_eq!(find("01 ?? 03 04"), [0, 4]);
        assert_eq!(find("?? 02"), [0, 8]);
        assert_eq!(find("01 02 ??"), [0]);
        assert_eq!(find("?? 01"), [3, 7]);
        assert_eq!(find("07"), [0usize; 0]);
        let same = Pattern::parse("05 05").unwrap();
        assert_eq!(same.matches(&[5, 5, 5]).collect::<Vec<_>>(), [0, 1]);
    }

    #[test]
    fn mistakes() {
        assert_eq!(Pattern::parse("?? ??"), Err(PatternError::NothingFixed));
        assert_eq!(Pattern::parse(""), Err(PatternError::NothingFixed));
        assert!(matches!(
            Pattern::parse("48 8"),
            Err(PatternError::NotAByte(_))
        ));
        assert!(matches!(
            Pattern::parse("zz"),
            Err(PatternError::NotAByte(_))
        ));
    }
}
