//! The context size a user picks for a model, and what each size would mean.
//!
//! "Automatic" is the model's own maximum. A chosen size only ever lowers it:
//! requests never exceed the window the model is known to take.
use std::collections::BTreeMap;

use serde::Serialize;

use crate::provider::{DEFAULT_CONTEXT_WINDOW_TOKENS, ModelPricing, ModelPricingTier};
use crate::util::format::format_tokens_k;

/// The smallest size worth choosing: bonsai's own instructions, tools and an
/// answer need most of anything below it.
pub(crate) const SMALLEST: u32 = 32_000;

/// Sizes offered below a model's maximum.
const PRESETS: [u32; 4] = [64_000, 128_000, 200_000, 500_000];

/// Chosen sizes by `provider:model`. A model without an entry is automatic.
pub(crate) type ChosenSizes = BTreeMap<String, u32>;

/// The name a chosen size is saved under.
pub(crate) fn key(provider_id: &str, model: &str) -> String {
    format!("{provider_id}:{model}")
}

/// What picking a model does to its saved size.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum SizeChange {
    #[default]
    Keep,
    /// Save this size, or automatic for `None`.
    Set(Option<u32>),
}

/// Set or clear one model's size.
pub(crate) fn choose(sizes: &mut ChosenSizes, key: &str, size: Option<u32>) {
    match size {
        Some(size) => sizes.insert(key.to_string(), size),
        None => sizes.remove(key),
    };
}

/// Where a longer request starts to cost more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PriceRise {
    /// The largest request at the normal price.
    pub(crate) above: u32,
    /// The higher input price in percent of the normal one.
    pub(crate) percent: u64,
}

impl PriceRise {
    /// The first tier that charges more for input than `base`.
    pub(crate) fn from_tiers(base: ModelPricing, tiers: &[ModelPricingTier]) -> Option<Self> {
        let base = base.input_micros_per_million;
        if base == 0 {
            return None;
        }
        tiers
            .iter()
            .filter(|tier| tier.pricing.input_micros_per_million > base)
            .min_by_key(|tier| tier.minimum_input_tokens)
            .map(|tier| Self {
                above: tier.minimum_input_tokens.saturating_sub(1),
                percent: tier.pricing.input_micros_per_million * 100 / base,
            })
    }

    fn note(self) -> String {
        let above = size_label(self.above);
        match self.percent {
            200 => format!("input price doubles above {above}"),
            percent => format!("input costs {}% more above {above}", percent - 100),
        }
    }
}

/// What a model allows and what the user chose for it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ContextSizes {
    /// The model's window, when it is known.
    pub(crate) maximum: Option<u32>,
    /// The user's choice; `None` is automatic.
    pub(crate) chosen: Option<u32>,
    pub(crate) price_rise: Option<PriceRise>,
}

/// One size on offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SizeChoice {
    /// `None` is automatic.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tokens: Option<u32>,
    pub(crate) label: String,
    pub(crate) note: String,
    /// The note is about a cost of choosing this size.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) caution: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) chosen: bool,
    /// How large a chat gets before it is compacted at this size.
    pub(crate) compact_at: usize,
}

/// Why a typed size was not accepted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum SizeError {
    #[error("Type a size such as 200k, or automatic.")]
    NotASize,
    #[error("{} is too small. The smallest size is {}.", size_label(*.0), size_label(SMALLEST))]
    TooSmall(u32),
    #[error("{} is more than this model takes. Its maximum is {}.", size_label(*.asked), size_label(*.maximum))]
    TooLarge { asked: u32, maximum: u32 },
}

impl ContextSizes {
    /// The window requests are held to.
    pub(crate) fn effective(self) -> u32 {
        match (self.chosen, self.maximum) {
            (Some(chosen), Some(maximum)) => chosen.min(maximum),
            (Some(size), None) | (None, Some(size)) => size,
            (None, None) => DEFAULT_CONTEXT_WINDOW_TOKENS,
        }
    }

    /// The sizes to offer, smallest first after automatic. `used` is what the
    /// open chat holds.
    pub(crate) fn choices(self, used: Option<usize>) -> Vec<SizeChoice> {
        let mut sizes = Vec::new();
        if let Some(maximum) = self.maximum.filter(|maximum| *maximum > SMALLEST) {
            sizes.extend(PRESETS.into_iter().filter(|size| *size < maximum));
            // Close neighbours tell the user nothing: keep the one that matters.
            if let Some(rise) = self.price_rise.filter(|rise| rise.above < maximum) {
                sizes.retain(|size| size.abs_diff(rise.above) > rise.above / 10);
                sizes.push(rise.above);
            }
            sizes.push(maximum);
        }
        sizes.extend(self.chosen);
        sizes.retain(|size| self.maximum.is_none_or(|maximum| *size <= maximum));
        sizes.sort_unstable();
        sizes.dedup();
        if sizes.len() > 5 {
            sizes.retain(|size| *size != PRESETS[0] || self.chosen == Some(*size));
        }
        std::iter::once(None)
            .chain(sizes.into_iter().map(Some))
            .map(|tokens| self.choice(tokens, used))
            .collect()
    }

    /// One size, described for this model and the open chat.
    pub(crate) fn choice(self, tokens: Option<u32>, used: Option<usize>) -> SizeChoice {
        let size = Self {
            chosen: tokens,
            ..self
        }
        .effective();
        let compact_at = crate::agent::automatic_compaction_at(size as usize);
        let compacts = used.is_some_and(|used| used >= compact_at);
        let rise = self.price_rise.filter(|rise| rise.above < size);
        let (note, caution) = if compacts {
            ("compacts this chat first".to_string(), true)
        } else {
            match (tokens, rise) {
                (None, None) if self.maximum.is_none() => (
                    format!("{}; this model's maximum is unknown", size_label(size)),
                    false,
                ),
                (None, _) => (format!("the model's maximum, {}", size_label(size)), false),
                (Some(_), Some(rise)) => (rise.note(), true),
                (Some(_), None) if self.price_rise.is_some_and(|rise| rise.above == size) => {
                    ("stays below the price rise".to_string(), false)
                }
                (Some(_), None) => (
                    format!("compacts at about {}", format_tokens_k(compact_at)),
                    false,
                ),
            }
        };
        SizeChoice {
            tokens,
            label: tokens.map_or_else(|| "Automatic".to_string(), size_label),
            note,
            caution,
            chosen: tokens == self.chosen,
            compact_at,
        }
    }

    /// The range a typed size must be in.
    pub(crate) fn range_label(self) -> String {
        match self.maximum {
            Some(maximum) => format!("{} to {}", size_label(SMALLEST), size_label(maximum)),
            None => format!("{} or more", size_label(SMALLEST)),
        }
    }

    /// Read a typed size: `200k`, `1m`, `200000`, or `automatic` as `None`.
    ///
    /// # Errors
    ///
    /// [`SizeError`] says what to type instead.
    pub(crate) fn parse(self, input: &str) -> Result<Option<u32>, SizeError> {
        let input = input.trim().to_ascii_lowercase().replace(['_', ','], "");
        if matches!(input.as_str(), "auto" | "automatic" | "default") {
            return Ok(None);
        }
        let (digits, unit) = match input.char_indices().last() {
            Some((end, 'k')) => (&input[..end], 1_000),
            Some((end, 'm')) => (&input[..end], 1_000_000),
            _ => (input.as_str(), 1),
        };
        let size = digits
            .parse::<u32>()
            .ok()
            .and_then(|count| count.checked_mul(unit))
            .ok_or(SizeError::NotASize)?;
        self.check(size).map(Some)
    }

    /// Accept a size this model can be held to.
    ///
    /// # Errors
    ///
    /// [`SizeError`] when it is outside the allowed range.
    pub(crate) fn check(self, size: u32) -> Result<u32, SizeError> {
        match self.maximum {
            Some(maximum) if size > maximum => Err(SizeError::TooLarge {
                asked: size,
                maximum,
            }),
            // A model smaller than the smallest preset can still take its own.
            Some(maximum) if size == maximum => Ok(size),
            _ if size < SMALLEST => Err(SizeError::TooSmall(size)),
            _ => Ok(size),
        }
    }
}

/// `272k`, `1M`, `1.5M`: enough to recognise a size, not to bill by.
pub(crate) fn size_label(tokens: u32) -> String {
    if tokens < 1_000_000 {
        return format!("{}k", (tokens + 500) / 1_000);
    }
    let tenths = tokens / 100_000;
    match tenths % 10 {
        0 => format!("{}M", tenths / 10),
        rest => format!("{}.{rest}M", tenths / 10),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn price(input: u64) -> ModelPricing {
        ModelPricing {
            input_micros_per_million: input,
            output_micros_per_million: input * 4,
            cache_read_micros_per_million: None,
            cache_write_micros_per_million: None,
        }
    }

    fn tiered() -> ContextSizes {
        ContextSizes {
            maximum: Some(500_000),
            chosen: None,
            price_rise: PriceRise::from_tiers(
                price(2_000_000),
                &[ModelPricingTier {
                    minimum_input_tokens: 272_001,
                    pricing: price(4_000_000),
                }],
            ),
        }
    }

    fn row(sizes: ContextSizes, used: Option<usize>, label: &str) -> (String, bool) {
        let choice = sizes
            .choices(used)
            .into_iter()
            .find(|choice| choice.label == label)
            .unwrap_or_else(|| panic!("{label} is not offered"));
        (choice.note, choice.caution)
    }

    #[test]
    fn offers_sizes_up_to_the_maximum_and_marks_the_price_rise() {
        let labels = tiered()
            .choices(None)
            .into_iter()
            .map(|choice| choice.label)
            .collect::<Vec<_>>();
        assert_eq!(labels, ["Automatic", "64k", "128k", "200k", "272k", "500k"]);
        assert_eq!(
            row(tiered(), None, "272k"),
            ("stays below the price rise".into(), false)
        );
        assert_eq!(
            row(tiered(), None, "500k"),
            ("input price doubles above 272k".into(), true)
        );
        assert_eq!(
            row(tiered(), None, "Automatic").0,
            "the model's maximum, 500k"
        );
    }

    #[test]
    fn warns_when_the_open_chat_does_not_fit() {
        let (note, caution) = row(tiered(), Some(124_000), "128k");
        assert_eq!(note, "compacts this chat first");
        assert!(caution);
        assert!(!row(tiered(), Some(124_000), "200k").1);
    }

    #[test]
    fn an_unknown_maximum_offers_only_automatic_and_what_was_chosen() {
        let unknown = ContextSizes::default();
        assert_eq!(unknown.choices(None).len(), 1);
        assert_eq!(unknown.effective(), DEFAULT_CONTEXT_WINDOW_TOKENS);
        let custom = ContextSizes {
            chosen: Some(90_000),
            ..unknown
        };
        assert_eq!(custom.effective(), 90_000);
        assert!(custom.choices(None)[1].chosen);
    }

    #[test]
    fn a_choice_never_exceeds_the_maximum() {
        let shrunk = ContextSizes {
            maximum: Some(128_000),
            chosen: Some(200_000),
            price_rise: None,
        };
        assert_eq!(shrunk.effective(), 128_000);
    }

    #[test]
    fn reads_typed_sizes_and_says_what_is_wrong() {
        let sizes = tiered();
        assert_eq!(sizes.parse("200k"), Ok(Some(200_000)));
        assert_eq!(sizes.parse(" 200,000 "), Ok(Some(200_000)));
        assert_eq!(sizes.parse("Automatic"), Ok(None));
        assert_eq!(sizes.parse("lots"), Err(SizeError::NotASize));
        assert_eq!(sizes.parse(""), Err(SizeError::NotASize));
        assert_eq!(sizes.parse("8k"), Err(SizeError::TooSmall(8_000)));
        assert_eq!(
            sizes.parse("1m").unwrap_err().to_string(),
            "1M is more than this model takes. Its maximum is 500k."
        );
    }

    #[test]
    fn a_small_model_accepts_its_own_maximum() {
        let small = ContextSizes {
            maximum: Some(16_384),
            ..ContextSizes::default()
        };
        assert_eq!(small.choices(None).len(), 1);
        assert_eq!(small.check(16_384), Ok(16_384));
    }

    #[test]
    fn labels_are_short() {
        assert_eq!(
            [32_000, 131_072, 272_000, 1_000_000, 1_048_576, 1_500_000].map(size_label),
            ["32k", "131k", "272k", "1M", "1M", "1.5M"]
        );
    }
}
