use super::*;

// Unicode alphanumeric runs elsewhere, individual characters and overlapping
// bigrams for Han, kana and hangul. Never join across fields or punctuation.
fn segmented(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30ff | 0x3400..=0x4dbf | 0x4e00..=0x9fff |
        0xac00..=0xd7af | 0xf900..=0xfaff | 0x20000..=0x323af)
}

pub(crate) fn tokens(
    input: &str,
    budget: &Budget,
    mut accept: impl FnMut(&str, usize),
) -> Result<usize> {
    budget.tick(1 + input.len() / 32)?;
    budget.charge(input.len().saturating_mul(3))?;
    let mut count = 0;
    let mut emit = |term: &str, pos: usize| -> Result<()> {
        budget.tick(1)?;
        count += 1;
        accept(term, pos);
        Ok(())
    };
    let mut run = None;
    let mut previous = None;
    for (start, c) in input.char_indices() {
        if c.is_alphanumeric() && !segmented(c) {
            run.get_or_insert(start);
            previous = None;
            continue;
        }
        if let Some(begin) = run.take() {
            emit(&input[begin..start].to_lowercase(), begin)?;
        }
        if segmented(c) && c.is_alphanumeric() {
            let end = start + c.len_utf8();
            emit(&input[start..end], start)?;
            if let Some(begin) = previous {
                emit(&input[begin..end], begin)?;
            }
            previous = Some(start);
        } else {
            previous = None;
        }
    }
    if let Some(begin) = run {
        emit(&input[begin..].to_lowercase(), begin)?;
    }
    Ok(count)
}

// Use the same term order for scans and postings. A different order of
// floating-point additions can break exact ties even for identical bags.
pub(crate) fn query_terms(query: &str, budget: &Budget) -> Result<BTreeMap<String, usize>> {
    if query.len() > 16_384 {
        return Err(invalid("query exceeds 16 KiB"));
    }
    budget.charge(query.len() * 64)?;
    let mut terms = BTreeMap::new();
    tokens(query, budget, |s, _| {
        terms.insert(s.to_owned(), 0);
    })?;
    if terms.is_empty() {
        return Err(invalid("query contains no searchable terms"));
    }
    for (id, slot) in terms.values_mut().enumerate() {
        *slot = id;
    }
    Ok(terms)
}

pub(crate) fn idf(docs: usize, frequency: usize) -> f64 {
    ((docs as f64 + 1.0) / (frequency as f64 + 0.5)).ln()
}

pub(crate) fn bm25_term(weight: f64, tf: usize, len: usize, avg: f64) -> f64 {
    let norm = len as f64 / avg;
    weight * (tf as f64 * 2.2) / (tf as f64 + 1.2 * (0.25 + 0.75 * norm))
}

pub(super) fn score(
    hits: &mut [Hit],
    g: &Projection<'_>,
    query: &str,
    cfg: &Config<'_>,
    budget: &Budget,
) -> Result<()> {
    let terms = query_terms(query, budget)?;
    let mut freq = vec![0usize; terms.len()];
    let mut tf = vec![0usize; terms.len()];
    let mut matched = Vec::new();
    // Store postings for query terms only. Each document counts once toward df.
    let mut postings = Vec::new();
    let (mut docs, mut total_len) = (0usize, 0usize);
    for (h, hit) in hits.iter_mut().enumerate() {
        budget.tick(1)?;
        let mut len = 0;
        for (field, &key) in cfg.fields.iter().enumerate() {
            if let Some(value) = g.nodes[hit.index][key].as_str() {
                len += tokens(value, budget, |term, pos| {
                    if let Some(&t) = terms.get(term) {
                        if tf[t] == 0 {
                            matched.push(t);
                        }
                        tf[t] += 1;
                        hit.anchor.get_or_insert((field, pos));
                    }
                })?;
            }
        }
        if len > 0 {
            total_len += len;
            docs += 1;
        }
        budget.charge(matched.len() * 64)?;
        // Excerpt anchors still refer to the first match in the original text.
        matched.sort_unstable();
        for t in matched.drain(..) {
            freq[t] += 1;
            postings.push((h, t, tf[t], len));
            tf[t] = 0;
        }
    }
    if docs == 0 {
        return Ok(());
    }
    let avg = total_len as f64 / docs as f64;
    for (h, t, count, len) in postings {
        budget.tick(1)?;
        *hits[h].bm25.get_or_insert(0.0) += bm25_term(idf(docs, freq[t]), count, len, avg);
    }
    Ok(())
}
