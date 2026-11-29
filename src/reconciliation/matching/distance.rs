use std::collections::HashMap;

use super::{ratio, CANDIDATE_DISTANCE, FRAGMENT_PENALTY, SCALE};

const WORD_BITS: usize = u128::BITS as usize;
const COUNT_BUCKETS: usize = 32;
const DENSE_ALPHABET_LIMIT: usize = 128;

#[derive(Default)]
pub(super) struct Alphabet(HashMap<char, usize>);

impl Alphabet {
    pub(super) fn encode(&mut self, text: &[char]) -> Vec<usize> {
        text.iter()
            .map(|&ch| {
                let next = self.0.len();
                *self.0.entry(ch).or_insert(next)
            })
            .collect()
    }

    pub(super) fn size(&self) -> usize {
        self.0.len()
    }
}

pub(super) struct TextProfile {
    symbols: Vec<usize>,
    counts: [u32; COUNT_BUCKETS],
    pattern: Pattern,
    whole_limit: usize,
    fragment_limit: usize,
    max_fragment_len: usize,
}

impl TextProfile {
    pub(super) fn new(symbols: Vec<usize>, alphabet_size: usize) -> Self {
        let len = symbols.len();
        let mut counts = [0u32; COUNT_BUCKETS];
        for &symbol in &symbols {
            let count = &mut counts[symbol % COUNT_BUCKETS];
            *count = count.saturating_add(1);
        }
        Self {
            pattern: Pattern::new(&symbols, alphabet_size),
            symbols,
            counts,
            whole_limit: edit_limit(CANDIDATE_DISTANCE, len),
            fragment_limit: edit_limit(CANDIDATE_DISTANCE - FRAGMENT_PENALTY, len),
            max_fragment_len: edit_limit(8_500, len),
        }
    }

    // The stored whole score must be exact even above the candidate threshold:
    // a fragment edge still competes on both its transport and whole scores.
    pub(super) fn scores(&self, other: &Self, scratch: &mut Scratch) -> Option<(i64, i64)> {
        let (short, long) = if self.symbols.len() <= other.symbols.len() {
            (self, other)
        } else {
            (other, self)
        };
        let short_len = short.symbols.len();
        let long_len = long.symbols.len();
        let length_ok = long_len - short_len <= long.whole_limit;
        let fragment_ok = short_len != 0 && short_len <= long.max_fragment_len;
        if !length_ok && !fragment_ok {
            return None;
        }

        // Each edit can remove at most one surplus symbol on either side.
        // Merging symbols into buckets and saturating counts can only weaken
        // the directional bound. For a substring, use the entire longer text
        // as an upper bound on available symbols.
        let mut short_surplus = 0;
        let mut long_surplus = 0;
        for (&a, &b) in short.counts.iter().zip(&long.counts) {
            short_surplus += a.saturating_sub(b) as u64;
            long_surplus += b.saturating_sub(a) as u64;
        }
        let fragment = if fragment_ok && short_surplus <= short.fragment_limit as u64 {
            short
                .pattern
                .distance::<true>(&long.symbols, short.fragment_limit, scratch)
                .map(|edits| ratio(edits, short_len) + FRAGMENT_PENALTY)
        } else {
            None
        };
        let limit = if fragment.is_some() {
            long_len
        } else if length_ok && short_surplus.max(long_surplus) <= long.whole_limit as u64 {
            long.whole_limit
        } else {
            return None;
        };
        let whole = ratio(
            short
                .pattern
                .distance::<false>(&long.symbols, limit, scratch)?,
            long_len,
        );
        Some((whole, whole.min(fragment.unwrap_or(SCALE))))
    }
}

/// Invert the same integer rounding as ratio(), including a denominator of 1
/// for empty text. The strict upper bound becomes inclusive by subtracting 1.
fn edit_limit(score: i64, len: usize) -> usize {
    let len = len.max(1) as u128;
    (((score as u128 + 1) * len - len / 2 - 1) / SCALE as u128) as usize
}

enum Masks {
    Dense(Vec<u128>),
    Sparse(HashMap<usize, Vec<(usize, u128)>>),
}

enum MaskBlocks<'a> {
    Dense(&'a [u128]),
    Sparse(&'a [(usize, u128)]),
}

impl MaskBlocks<'_> {
    #[inline]
    fn at(&mut self, block: usize) -> u128 {
        match self {
            Self::Dense(masks) => masks[block],
            Self::Sparse(masks) => match masks.split_first() {
                Some((&(index, mask), remaining)) if index == block => {
                    *masks = remaining;
                    mask
                }
                _ => 0,
            },
        }
    }
}

struct Pattern {
    masks: Masks,
    len: usize,
}

impl Pattern {
    fn new(symbols: &[usize], alphabet_size: usize) -> Self {
        let words = symbols.len().div_ceil(WORD_BITS);
        let masks = if alphabet_size <= DENSE_ALPHABET_LIMIT {
            let mut masks = vec![0; words * alphabet_size];
            for (i, symbol) in symbols.iter().enumerate() {
                masks[symbol * words + i / WORD_BITS] |= 1 << (i % WORD_BITS);
            }
            Masks::Dense(masks)
        } else {
            // The total number of nonzero blocks is at most the pattern length,
            // even when nearly every scalar in the pattern is distinct.
            let mut masks = HashMap::<_, Vec<(usize, u128)>>::new();
            for (i, &symbol) in symbols.iter().enumerate() {
                let blocks = masks.entry(symbol).or_default();
                let block = i / WORD_BITS;
                let bit = 1 << (i % WORD_BITS);
                if let Some((_, mask)) = blocks.last_mut().filter(|(index, _)| *index == block) {
                    *mask |= bit;
                } else {
                    blocks.push((block, bit));
                }
            }
            Masks::Sparse(masks)
        };
        Self {
            masks,
            len: symbols.len(),
        }
    }

    #[inline]
    fn masks(&self, symbol: usize, words: usize) -> MaskBlocks<'_> {
        match &self.masks {
            Masks::Dense(masks) => MaskBlocks::Dense(&masks[symbol * words..][..words]),
            Masks::Sparse(masks) => {
                MaskBlocks::Sparse(masks.get(&symbol).map_or(&[], Vec::as_slice))
            }
        }
    }

    // Myers' bit-vector formulation of the Levenshtein DP. The bits in each
    // column represent vertical score differences. Injecting a 0 instead of a
    // 1 at the low end sets the DP's top row to zero for substring matching.
    fn distance<const SUBSTRING: bool>(
        &self,
        text: &[usize],
        limit: usize,
        scratch: &mut Scratch,
    ) -> Option<usize> {
        if self.len == 0 || text.is_empty() {
            let edits = if SUBSTRING {
                self.len
            } else {
                self.len.max(text.len())
            };
            return (edits <= limit).then_some(edits);
        }
        let words = self.len.div_ceil(WORD_BITS);
        let high = 1 << ((self.len - 1) % WORD_BITS);
        let mut score = self.len;
        let mut best = score;
        if words == 1 {
            let mut positive = u128::MAX;
            let mut negative = 0;
            for (i, &symbol) in text.iter().enumerate() {
                let eq = self.masks(symbol, 1).at(0);
                let vertical = eq | negative;
                let horizontal = (((eq & positive).wrapping_add(positive)) ^ positive) | eq;
                let plus = negative | !(horizontal | positive);
                let minus = positive & horizontal;
                score = update_score(score, plus, minus, high);
                if SUBSTRING && score == 0 {
                    return Some(0);
                }
                best = best.min(score);
                if score.saturating_sub(text.len() - i - 1) > limit && (!SUBSTRING || best > limit)
                {
                    return None;
                }
                let plus = (plus << 1) | u128::from(!SUBSTRING);
                positive = (minus << 1) | !(vertical | plus);
                negative = vertical & plus;
            }
        } else {
            scratch.words.clear();
            scratch.words.resize(words, (u128::MAX, 0));
            for (i, &symbol) in text.iter().enumerate() {
                let mut masks = self.masks(symbol, words);
                // Carries and shifted bits cross block boundaries as in one wide integer.
                let mut carry = false;
                let mut plus_bit = u128::from(!SUBSTRING);
                let mut minus_bit = 0;
                for (block, (positive, negative)) in scratch.words.iter_mut().enumerate() {
                    let eq = masks.at(block);
                    let vertical = eq | *negative;
                    let (sum, carry_eq) = (eq & *positive).overflowing_add(*positive);
                    let (sum, carry_in) = sum.overflowing_add(u128::from(carry));
                    carry = carry_eq || carry_in;
                    let horizontal = (sum ^ *positive) | eq;
                    let plus = *negative | !(horizontal | *positive);
                    let minus = *positive & horizontal;
                    if block == words - 1 {
                        score = update_score(score, plus, minus, high);
                    }
                    let shifted_plus = (plus << 1) | plus_bit;
                    *positive = ((minus << 1) | minus_bit) | !(vertical | shifted_plus);
                    *negative = vertical & shifted_plus;
                    plus_bit = plus >> (WORD_BITS - 1);
                    minus_bit = minus >> (WORD_BITS - 1);
                }
                if SUBSTRING && score == 0 {
                    return Some(0);
                }
                best = best.min(score);
                // Appending a symbol can lower the bottom score by at most 1.
                // Earlier substring endpoints remain eligible through best.
                if score.saturating_sub(text.len() - i - 1) > limit && (!SUBSTRING || best > limit)
                {
                    return None;
                }
            }
        }
        let edits = if SUBSTRING { best } else { score };
        (edits <= limit).then_some(edits)
    }
}

#[inline]
fn update_score(score: usize, plus: u128, minus: u128, high: u128) -> usize {
    score + usize::from(plus & high != 0) - usize::from(minus & high != 0)
}

#[derive(Default)]
pub(super) struct Scratch {
    words: Vec<(u128, u128)>,
}

pub(super) fn group_score(whole: &[char], fragments: &[&[char]]) -> Option<i64> {
    let joined = fragments.concat();
    let spaced = fragments.join(&' ');
    let mut alphabet = Alphabet::default();
    let whole = alphabet.encode(whole);
    let joined = alphabet.encode(&joined);
    let spaced = alphabet.encode(&spaced);
    let pattern = Pattern::new(&whole, alphabet.size());
    let mut scratch = Scratch::default();
    [&joined, &spaced]
        .into_iter()
        .filter_map(|text| {
            let len = whole.len().max(text.len());
            let limit = edit_limit(CANDIDATE_DISTANCE, len);
            if whole.len().abs_diff(text.len()) > limit {
                return None;
            }
            pattern
                .distance::<false>(text, limit, &mut scratch)
                .map(|edits| ratio(edits, len))
        })
        .min()
}

#[cfg(test)]
mod tests {
    use crate::performance::Rng;

    use super::super::legacy;
    use super::*;

    #[test]
    fn limits_invert_integer_rounding() {
        for len in [0, 1, 100, 10_001, 20_000, 50_003, usize::MAX] {
            for threshold in [2_500, 4_500, 5_000, 8_500] {
                let limit = edit_limit(threshold, len);
                assert!(ratio(limit, len) <= threshold);
                assert!(ratio(limit + 1, len) > threshold);
            }
        }
    }

    fn compare<const SUBSTRING: bool>(
        pattern: &Pattern,
        text: &[usize],
        exact: usize,
        scratch: &mut Scratch,
    ) {
        for limit in [0, exact.saturating_sub(1), exact, exact + 1] {
            assert_eq!(
                pattern.distance::<SUBSTRING>(text, limit, scratch),
                (exact <= limit).then_some(exact),
                "pattern length {}, text length {}, substring {SUBSTRING}, limit {limit}",
                pattern.len,
                text.len()
            );
        }
    }

    #[test]
    fn bit_vector_matches_scalar_dp_with_cuts_and_word_boundaries() {
        let mut rng = Rng(0x09d1_26ea_3fb4_2738);
        let mut scratch = Scratch::default();
        for len in [0, 1, 63, 64, 127, 128, 129, 255, 256, 257, 385] {
            for width in [2, 4, 31, 150, 300] {
                let text_len = rng.next(410);
                let mut generate = |len| {
                    (0..len)
                        .map(|_| char::from_u32(0x4e00 + rng.next(width) as u32).unwrap())
                        .collect::<Vec<_>>()
                };
                let a = generate(len);
                let mut b = generate(text_len);
                if width % 2 == 0 {
                    // An exact substring can occur after several bad endpoints.
                    b.splice(text_len / 2..text_len / 2, a.iter().copied());
                }
                let mut alphabet = Alphabet::default();
                let a_encoded = alphabet.encode(&a);
                let b_encoded = alphabet.encode(&b);
                let pattern = Pattern::new(&a_encoded, alphabet.size());
                compare::<false>(
                    &pattern,
                    &b_encoded,
                    legacy::edit_distance(&a, &b, false),
                    &mut scratch,
                );
                compare::<true>(
                    &pattern,
                    &b_encoded,
                    legacy::edit_distance(&a, &b, true),
                    &mut scratch,
                );
            }
        }
    }
}
