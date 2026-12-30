//! The names and list prices of the models usage statistics count.
use super::*;
use crate::protocol::{UsageModel, UsagePrice};

impl ProviderService {
    /// Each provider and model as the management view names it, or as the
    /// bundled catalog does for a provider that is no longer configured.
    /// The price is the model's catalog metadata, else the bundled entry of
    /// its provider, else the bundled entry its id matches.
    pub(crate) async fn usage_models(
        self: &Arc<Self>,
        keys: Vec<(String, String)>,
        cancel: &CancellationToken,
    ) -> Result<Vec<UsageModel>, ProviderError> {
        let listed = self.management(None, cancel).await?;
        Ok(keys
            .into_iter()
            .map(|(provider_id, model_id)| {
                let provider = listed
                    .providers
                    .iter()
                    .find(|p| p.provider_id == provider_id);
                let configured = provider
                    .and_then(|p| p.models.as_ref())
                    .and_then(|entries| entries.iter().find(|m| m.model.model_id == model_id))
                    .map(|m| &m.model);
                let bundled = self
                    .bundled
                    .bundled_models(&provider_id)
                    .and_then(|entries| entries.iter().find(|m| m.model_id == model_id));
                let price = configured
                    .and_then(price)
                    .or_else(|| bundled.and_then(price))
                    .or_else(|| self.bundled.fallback(&model_id).as_ref().and_then(price));
                UsageModel {
                    provider_name: provider.map(|p| p.display_name.clone()).or_else(|| {
                        self.bundled
                            .provider(&provider_id)
                            .map(|p| p.display_name.clone())
                    }),
                    model_name: configured.or(bundled).map(|m| m.display_name.clone()),
                    price,
                    provider_id,
                    model_id,
                }
            })
            .collect())
    }
}

/// The catalog lists prices per million tokens; cache prices come only from
/// its raw `cost`. A price in another currency than US dollars is not one.
fn price(entry: &ModelEntry) -> Option<UsagePrice> {
    let metadata = entry.metadata.as_ref()?;
    let pricing = metadata.pricing.as_ref();
    if pricing
        .and_then(|p| p.currency.as_deref())
        .is_some_and(|c| c != "USD")
    {
        return None;
    }
    let cost = metadata.raw.get("cost").and_then(Value::as_object);
    let listed = |key: &str| {
        cost.and_then(|cost| cost.get(key))
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite() && *n >= 0.)
    };
    Some(UsagePrice {
        input: pricing
            .and_then(|p| p.input_token_price)
            .filter(|n| n.is_finite() && *n >= 0.)
            .or_else(|| listed("input"))?,
        output: pricing
            .and_then(|p| p.output_token_price)
            .filter(|n| n.is_finite() && *n >= 0.)
            .or_else(|| listed("output"))?,
        cache_read: listed("cache_read"),
        cache_write: listed("cache_write"),
        cache_write_1h: listed("cache_write_1h"),
    })
}
