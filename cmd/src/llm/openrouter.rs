//! OpenRouter, on the Chat Completions format ([`super::chat`]).
//!
//! One key for the models of most labs and open-weight hosts: OpenRouter
//! forwards the request to whoever serves the model named (`vendor/model`, so
//! a stage is set to `openrouter:vendor/model`). The request and the reply are
//! the shared format; two things are its own.
//!
//! **The catalogue is theirs, entirely.** There are hundreds of models and
//! they change weekly, so [`Provider::models`] is empty: nothing is listed
//! from memory, and with the catalogue unreachable there is nothing to offer.
//! Not every model listed can call tools; the browsing stages need one that
//! can (OpenRouter's own model page says which).
//!
//! **The cost is theirs too.** A reply carries `usage.cost`, "the total amount
//! charged to your account", in dollars. That figure is used as our cost for
//! the call, which is why there is no price table here: a table for hundreds
//! of models would be wrong most days, and the real number is in every reply.
//!
//! Page content goes to OpenRouter and on to whichever company serves the
//! model chosen — which may be outside the US. That is the operator's choice
//! when they pick the model.

use serde_json::Value;

use super::chat::{self, Spec};
use super::{kit, LlmError, ModelInfo, Provider, Reply, Request};

pub struct OpenRouter;

const SPEC: Spec = Spec {
    id: "openrouter",
    key_setting: "OPENROUTER_API_KEY",
    base_setting: "OPENROUTER_BASE_URL",
    default_base: "https://openrouter.ai/api/v1",
    max_completion_tokens: false,
};

/// `usage.cost` (dollars charged for this call) as µUSD. Absent, negative or
/// not a number is "they did not say", never zero.
fn reported_cost(v: &Value) -> Option<i64> {
    let dollars = v.pointer("/usage/cost").and_then(Value::as_f64)?;
    (dollars.is_finite() && dollars >= 0.0).then(|| (dollars * 1_000_000.0).round() as i64)
}

#[async_trait::async_trait]
impl Provider for OpenRouter {
    fn id(&self) -> &'static str {
        SPEC.id
    }
    fn label(&self) -> &'static str {
        "OpenRouter"
    }
    fn key_setting(&self) -> &'static str {
        SPEC.key_setting
    }
    /// The shared request and parse, plus the cost only OpenRouter reports.
    async fn complete(&self, req: &Request) -> Result<Reply, LlmError> {
        let key = kit::api_key(SPEC.key_setting)?;
        let url = format!("{}/chat/completions", kit::base_url(SPEC.base_setting, SPEC.default_base));
        let body = chat::build(&SPEC, req);
        let v = kit::post_json(SPEC.id, &url, vec![("authorization", format!("Bearer {key}"))], &body).await?;
        let mut reply = chat::parse(SPEC.id, &v)?;
        reply.cost_micros = reported_cost(&v);
        Ok(reply)
    }
    async fn list_models(&self) -> Result<Vec<String>, LlmError> {
        chat::list_models(&SPEC).await
    }
    fn models(&self) -> Vec<ModelInfo> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_cost_openrouter_charged_is_read_from_the_reply() {
        let v = json!({ "usage": { "prompt_tokens": 1200, "completion_tokens": 80, "cost": 0.00123456 } });
        assert_eq!(reported_cost(&v), Some(1235));
        assert_eq!(reported_cost(&json!({ "usage": { "cost": 0 } })), Some(0));
        // Not said is not free.
        assert_eq!(reported_cost(&json!({ "usage": { "prompt_tokens": 5 } })), None);
        assert_eq!(reported_cost(&json!({ "usage": { "cost": "0.01" } })), None);
        assert_eq!(reported_cost(&json!({ "usage": { "cost": -1 } })), None);
    }

    #[test]
    fn a_model_is_named_vendor_slash_model() {
        // `openrouter:vendor/model` must survive the id gate a stage's model goes through.
        assert_eq!(
            crate::agent::normalize_model("openrouter:meta-llama/llama-3.3-70b-instruct").as_deref(),
            Some("openrouter:meta-llama/llama-3.3-70b-instruct")
        );
    }
}
