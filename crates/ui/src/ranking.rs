//! Query ranking — port of v1 `src/lib/paletteRanking.ts` (root) and the
//! in-step `fuzzyFilter` from `paletteModes.ts`.

use commandeer_core::Item;

use crate::fuzzy::{fuzzy_match, score_fields, Field};

/// Anything that can be viewed as an [`Item`] (plain or shared).
pub trait AsItem {
    fn item(&self) -> &Item;
}

impl AsItem for Item {
    fn item(&self) -> &Item {
        self
    }
}

impl AsItem for std::sync::Arc<Item> {
    fn item(&self) -> &Item {
        self
    }
}

/// The weak "everything" search text (v1 `searchTextFor`): only present when
/// the item has a section or keywords, so plain items aren't double-counted.
pub fn search_text(item: &Item) -> Option<String> {
    if item.section.is_none() && item.keywords.is_empty() {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    if let Some(s) = &item.section {
        parts.push(s);
    }
    parts.push(&item.label);
    if let Some(s) = &item.sublabel {
        parts.push(s);
    }
    parts.extend(item.keywords.iter().map(String::as_str));
    Some(parts.join(" "))
}

/// Rank root items for a non-empty query. Returns indices into `items`, best
/// first. Weighted fuzzy score (label 1.0, sublabel 0.5, search text 0.35) +
/// exact/prefix/substring label bonuses + frecency. Scripts (`script:` ids)
/// sort above everything else, as in v1. Ties keep input order.
pub fn rank_root<I: AsItem>(items: &[I], query: &str, frecency: impl Fn(&str) -> f64) -> Vec<usize> {
    let label = |i: &I| Some(i.item().label.clone());
    let sub = |i: &I| i.item().sublabel.clone();
    let text = |i: &I| search_text(i.item());
    let fields = [
        Field {
            text: &label,
            weight: 1.0,
        },
        Field {
            text: &sub,
            weight: 0.5,
        },
        Field {
            text: &text,
            weight: 0.35,
        },
    ];
    let base = score_fields(items, query, &fields);
    let q = query.trim().to_lowercase();
    let mut ranked: Vec<(usize, f64, u8)> = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        let Some(mut score) = base[idx] else { continue };
        let item = item.item();
        let l = item.label.to_lowercase();
        if l == q {
            score += 300.0;
        } else if l.starts_with(&q) {
            score += 120.0;
        } else if l.contains(&q) {
            score += 40.0;
        }
        score += frecency(&item.id);
        let tier = if item.id.starts_with("script:") { 0 } else { 1 };
        ranked.push((idx, score, tier));
    }
    // Stable sort: ties preserve input order (no row flicker).
    ranked.sort_by(|a, b| a.2.cmp(&b.2).then(b.1.total_cmp(&a.1)));
    ranked.into_iter().map(|r| r.0).collect()
}

/// Filter + sort the rows of a list step (v1 `fuzzyFilter` over
/// `searchText ?? label + ' ' + sublabel`). Empty query keeps everything in order.
pub fn filter_step<I: AsItem>(items: &[I], query: &str) -> Vec<usize> {
    if query.is_empty() {
        return (0..items.len()).collect();
    }
    let mut scored: Vec<(usize, i32, usize)> = items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| {
            let item = item.item();
            let text = search_text(item).unwrap_or_else(|| match &item.sublabel {
                Some(s) => format!("{} {}", item.label, s),
                None => item.label.clone(),
            });
            fuzzy_match(query, &text).map(|m| (idx, m.score, text.chars().count()))
        })
        .collect();
    // fzf tiebreak: score, then shorter text, then original order.
    scored.sort_by(|a, b| b.1.cmp(&a.1).then(a.2.cmp(&b.2)));
    scored.into_iter().map(|s| s.0).collect()
}

/// Char positions of `query` in `label` for highlighting (empty if none).
pub fn label_highlights(query: &str, label: &str) -> Vec<usize> {
    if query.is_empty() {
        return Vec::new();
    }
    fuzzy_match(query, label).map(|m| m.positions).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, label: &str) -> Item {
        Item::new(id, label)
    }

    #[test]
    fn exact_and_prefix_bonuses() {
        let items = vec![item("a", "Revolver"), item("b", "Volume Mixer"), item("c", "Volume")];
        let r = rank_root(&items, "volume", |_| 0.0);
        assert_eq!(r, vec![2, 1]);
        // Equal prefix matches keep input order (v1: stable sort, no flicker);
        // the mid-word match ranks last.
        let r = rank_root(&items, "vol", |_| 0.0);
        assert_eq!(r, vec![1, 2, 0]);
    }

    #[test]
    fn keywords_and_section_are_searchable_but_weaker() {
        let items = vec![
            item("a", "Toggle Mute").keywords(["sound"]),
            item("b", "Sound Settings"),
        ];
        let r = rank_root(&items, "sound", |_| 0.0);
        assert_eq!(r, vec![1, 0]);
        let items = vec![item("x", "Hello").section("Greetings")];
        assert_eq!(rank_root(&items, "greet", |_| 0.0), vec![0]);
    }

    #[test]
    fn frecency_breaks_ties() {
        let items = vec![item("a", "Notes One"), item("b", "Notes Two")];
        let r = rank_root(&items, "notes", |id| if id == "b" { 10.0 } else { 0.0 });
        assert_eq!(r, vec![1, 0]);
    }

    #[test]
    fn scripts_rank_first() {
        let items = vec![item("system:vol", "Volume"), item("script:v", "vacation log")];
        let r = rank_root(&items, "vo", |_| 0.0);
        assert_eq!(r, vec![1, 0]);
    }

    #[test]
    fn ties_keep_input_order() {
        let items = vec![item("1", "Alpha x"), item("2", "Alpha y")];
        assert_eq!(rank_root(&items, "alpha", |_| 0.0), vec![0, 1]);
    }

    #[test]
    fn step_filter() {
        let items = vec![
            item("1", "chrome.exe").sublabel("1.2 GB"),
            item("2", "code.exe"),
            item("3", "explorer.exe"),
        ];
        assert_eq!(filter_step(&items, ""), vec![0, 1, 2]);
        assert_eq!(filter_step(&items, "chr"), vec![0]);
        assert_eq!(filter_step(&items, "gb"), vec![0]);
        let r = filter_step(&items, "exe");
        assert_eq!(r.len(), 3);
        // Shorter text wins a tie.
        assert_eq!(r[0], 1);
    }

    #[test]
    fn highlights() {
        assert_eq!(label_highlights("tm", "Toggle Mute"), vec![0, 7]);
        assert!(label_highlights("zz", "Toggle Mute").is_empty());
        assert!(label_highlights("", "x").is_empty());
    }
}
