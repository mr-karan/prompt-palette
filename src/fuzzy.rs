use crate::prompts::PromptTemplate;

/// Filter and rank prompt indices by match score (highest first).
///
/// A leading `:` or `/` (how shortcuts are typed in Pi and chat apps) is ignored. Every
/// whitespace-separated word must match somewhere, so `review git` finds a prompt named
/// "Diff Review" tagged `git`.
pub fn filter_prompts(prompts: &[PromptTemplate], query: &str) -> Vec<usize> {
    let q = query.trim();
    let q = q
        .strip_prefix([':', '/'])
        .unwrap_or(q)
        .trim()
        .to_lowercase();
    if q.is_empty() {
        return (0..prompts.len()).collect();
    }
    let words: Vec<&str> = q.split_whitespace().collect();

    let mut scored: Vec<(i32, usize)> = prompts
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let fields = Fields::of(p);
            let score = if words.len() == 1 {
                fields.score(&q)?
            } else {
                // The whole phrase (e.g. a full name) beats the same words matched separately.
                let phrase = fields.score(&q).unwrap_or(0);
                let mut total = 0;
                for w in &words {
                    total += fields.score(w)?;
                }
                phrase.max(total / words.len() as i32)
            };
            Some((score, i))
        })
        .collect();

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, i)| i).collect()
}

/// A prompt's searchable text, lowercased once per query.
struct Fields {
    shortcut: String,
    name: String,
    tags: Vec<String>,
    description: String,
    body: String,
}

impl Fields {
    fn of(p: &PromptTemplate) -> Self {
        Self {
            shortcut: p.shortcut.to_lowercase(),
            name: p.name.to_lowercase(),
            tags: p.tags.iter().map(|t| t.to_lowercase()).collect(),
            description: p.description.to_lowercase(),
            body: p.body.to_lowercase(),
        }
    }

    /// Score one lowercased needle. Short fields match as a subsequence; the description and
    /// body only as a substring, since almost any short query is a subsequence of a long body.
    fn score(&self, ql: &str) -> Option<i32> {
        let mut best: Option<i32> = None;

        if !self.shortcut.is_empty() {
            let sl = &self.shortcut;
            if sl == ql {
                best = Some(10_000);
            } else if sl.starts_with(ql) {
                best = best.max(Some(8_000 - (sl.len() as i32 - ql.len() as i32)));
            } else if let Some(s) = fuzzy_score(sl, ql) {
                best = best.max(Some(5_000 + s));
            }
        }

        let nl = &self.name;
        if nl == ql {
            best = best.max(Some(9_500));
        } else if nl.starts_with(ql) {
            best = best.max(Some(7_000 - (nl.len() as i32 - ql.len() as i32)));
        } else if let Some(s) = fuzzy_score(nl, ql) {
            best = best.max(Some(4_000 + s));
        }

        for tl in &self.tags {
            if tl == ql {
                best = best.max(Some(6_000));
            } else if let Some(s) = fuzzy_score(tl, ql) {
                best = best.max(Some(3_000 + s));
            }
        }

        if let Some(s) = substring_score(&self.description, ql) {
            best = best.max(Some(2_000 + s));
        }
        if let Some(s) = substring_score(&self.body, ql) {
            best = best.max(Some(1_000 + s));
        }

        best
    }
}

fn substring_score(haystack: &str, needle: &str) -> Option<i32> {
    let pos = haystack.find(needle)?;
    let before = haystack[..pos].chars().next_back();
    let boundary_bonus = match before {
        None => 250,
        Some(c) if c.is_whitespace() || matches!(c, '-' | '_' | '/' | '`' | '(') => 250,
        Some(_) => 100,
    };
    Some(500 + boundary_bonus - (pos as i32).min(400))
}

/// Simple subsequence scorer favoring consecutive runs and word-boundary matches.
fn fuzzy_score(haystack: &str, needle: &str) -> Option<i32> {
    if let Some(s) = substring_score(haystack, needle) {
        return Some(s);
    }

    let mut h_chars = haystack.chars().enumerate().peekable();
    let mut score = 0i32;
    let mut prev_match: Option<usize> = None;
    let mut prev_char = ' ';

    for n in needle.chars() {
        let mut found = None;
        for (idx, hc) in h_chars.by_ref() {
            if hc == n {
                found = Some((idx, prev_char));
                prev_char = hc;
                break;
            }
            prev_char = hc;
        }
        let (idx, before) = found?;
        score += 10;
        if let Some(pm) = prev_match {
            if idx == pm + 1 {
                score += 25;
            } else {
                score -= ((idx - pm) as i32).min(15);
            }
        } else if idx == 0 {
            score += 40;
        }
        if idx == 0 || before.is_whitespace() || matches!(before, '-' | '_' | '/' | ':') {
            score += 20;
        }
        prev_match = Some(idx);
    }

    Some(score)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompts::starter_prompts;

    #[test]
    fn exact_shortcut_ranks_first() {
        let prompts = starter_prompts();
        let hits = filter_prompts(&prompts, "br");
        assert!(!hits.is_empty());
        assert_eq!(prompts[hits[0]].shortcut, "br");

        let colon_hits = filter_prompts(&prompts, ":logs");
        assert_eq!(prompts[colon_hits[0]].shortcut, "logs");
    }

    #[test]
    fn fuzzy_subsequence_matches_across_words() {
        let prompts = starter_prompts();
        let hits = filter_prompts(&prompts, "dr");
        assert!(hits.iter().any(|&i| prompts[i].name == "Diff Review"));
    }

    #[test]
    fn prefixes_and_whitespace_are_ignored() {
        let prompts = starter_prompts();
        let all = filter_prompts(&prompts, "");
        assert_eq!(all.len(), prompts.len());
        assert_eq!(filter_prompts(&prompts, "  :  ").len(), prompts.len());
        assert_eq!(
            prompts[filter_prompts(&prompts, " /rev ")[0]].shortcut,
            "rev"
        );
        assert_eq!(
            prompts[filter_prompts(&prompts, ": logs")[0]].shortcut,
            "logs"
        );
        assert_eq!(prompts[filter_prompts(&prompts, "BR")[0]].shortcut, "br");
    }

    #[test]
    fn body_needs_a_substring_not_a_scattered_subsequence() {
        let prompts = starter_prompts();
        // Every starter body contains the letters z..q in order somewhere; none should match.
        assert!(filter_prompts(&prompts, "zq").is_empty());
        let hits = filter_prompts(&prompts, "leader");
        assert!(hits.is_empty());
        let hits = filter_prompts(&prompts, "earliest spike");
        assert_eq!(hits.len(), 1);
        assert_eq!(prompts[hits[0]].name, "Investigate Logs");
    }

    #[test]
    fn every_word_must_match_across_fields() {
        let prompts = starter_prompts();
        let hits = filter_prompts(&prompts, "review git");
        assert_eq!(hits.len(), 1);
        assert_eq!(prompts[hits[0]].name, "Diff Review");
        assert!(filter_prompts(&prompts, "review nix").is_empty());
    }

    #[test]
    fn unicode_queries_do_not_panic() {
        let mut prompts = starter_prompts();
        prompts[0].body = "Ünïcödé — İstanbul ✓".into();
        assert_eq!(filter_prompts(&prompts, "ünï").first(), Some(&0));
        let _ = filter_prompts(&prompts, "İ");
        let _ = filter_prompts(&prompts, "✓");
    }
}
