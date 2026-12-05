//! Fuzzy matching (nucleo) shared by the file finder and command palette.

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

pub struct Fuzzy {
    matcher: Matcher,
}

#[derive(Debug, Clone)]
pub struct FuzzyMatch {
    pub index: usize,
    pub score: u32,
    /// Char indices of matched characters (for highlighting).
    pub positions: Vec<u32>,
}

impl Fuzzy {
    pub fn for_paths() -> Self {
        Fuzzy { matcher: Matcher::new(Config::DEFAULT.match_paths()) }
    }

    pub fn new() -> Self {
        Fuzzy { matcher: Matcher::new(Config::DEFAULT) }
    }

    /// Filter and rank `items` by `query`. An empty query keeps the
    /// original order. At most `limit` results are returned.
    pub fn filter<S: AsRef<str>>(&mut self, query: &str, items: &[S], limit: usize) -> Vec<FuzzyMatch> {
        if query.trim().is_empty() {
            return items
                .iter()
                .enumerate()
                .take(limit)
                .map(|(index, _)| FuzzyMatch { index, score: 0, positions: Vec::new() })
                .collect();
        }
        let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
        let mut buf = Vec::new();
        let mut out: Vec<FuzzyMatch> = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let hay = Utf32Str::new(item.as_ref(), &mut buf);
            if let Some(score) = pattern.score(hay, &mut self.matcher) {
                out.push(FuzzyMatch { index, score, positions: Vec::new() });
            }
        }
        out.sort_by(|a, b| {
            b.score.cmp(&a.score).then_with(|| items[a.index].as_ref().len().cmp(&items[b.index].as_ref().len()))
        });
        out.truncate(limit);
        for m in &mut out {
            let hay = Utf32Str::new(items[m.index].as_ref(), &mut buf);
            let mut pos = Vec::new();
            pattern.indices(hay, &mut self.matcher, &mut pos);
            pos.sort_unstable();
            pos.dedup();
            m.positions = pos;
        }
        out
    }
}

impl Default for Fuzzy {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_matches() {
        let items = ["src/main/java/UserService.java", "src/main/java/UserRepository.java", "README.md"];
        let mut f = Fuzzy::for_paths();
        let r = f.filter("usersvc", &items, 10);
        assert_eq!(r[0].index, 0);
        assert!(r.iter().all(|m| m.index != 2));
        assert!(!r[0].positions.is_empty());
    }
}
