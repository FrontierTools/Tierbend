//! Token 用量规范与归一化加权。
//!
//! 规则：
//! - input_tokens 按上游口径记录（默认含 cache_read / cache_create）；
//! - reasoning_tokens 是 output_tokens 的子计数（思考算输出，不重复加）；
//! - weighted_units 按模型价格/倍率折算成统一额度点，缓存命中权重更低。

use serde_json::Value;

use crate::config::PricingRates;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_create_tokens: u64,
    pub reasoning_tokens: u64,
    pub estimated: bool,
}

fn as_u64(v: Option<&Value>) -> u64 {
    match v {
        Some(Value::Number(n)) => n.as_u64().or_else(|| n.as_f64().map(|f| f.max(0.0) as u64)).unwrap_or(0),
        Some(Value::String(s)) => s.parse::<u64>().unwrap_or(0),
        _ => 0,
    }
}

impl TokenUsage {
    pub fn from_chat_usage(usage: &Value) -> Self {
        let prompt = as_u64(usage.get("prompt_tokens"));
        let completion = as_u64(usage.get("completion_tokens"));
        let pdetails = usage.get("prompt_tokens_details");
        let cache_read = as_u64(
            pdetails.and_then(|d| d.get("cached_tokens"))
                .or_else(|| usage.get("cached_tokens")),
        );
        let cache_create = as_u64(pdetails.and_then(|d| d.get("cache_creation_tokens")));
        let reasoning = as_u64(
            usage
                .get("completion_tokens_details")
                .and_then(|d| d.get("reasoning_tokens"))
                .or_else(|| usage.get("reasoning_tokens")),
        );
        Self {
            input_tokens: prompt,
            output_tokens: completion,
            cache_read_tokens: cache_read,
            cache_create_tokens: cache_create,
            reasoning_tokens: reasoning,
            estimated: false,
        }
    }

    pub fn from_responses_usage(usage: &Value) -> Self {
        let input = as_u64(usage.get("input_tokens"));
        let output = as_u64(usage.get("output_tokens"));
        let idetails = usage.get("input_tokens_details");
        let odetails = usage.get("output_tokens_details");
        let cache_read = as_u64(idetails.and_then(|d| d.get("cached_tokens")));
        let cache_create = as_u64(
            idetails
                .and_then(|d| d.get("cache_creation_tokens"))
                .or_else(|| usage.get("cache_creation_tokens")),
        );
        let reasoning = as_u64(odetails.and_then(|d| d.get("reasoning_tokens")));
        Self {
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: cache_read,
            cache_create_tokens: cache_create,
            reasoning_tokens: reasoning,
            estimated: false,
        }
    }

    pub fn from_anthropic_usage(usage: &Value) -> Self {
        let input_excl = as_u64(usage.get("input_tokens"));
        let cache_read = as_u64(usage.get("cache_read_input_tokens"));
        let cache_create = as_u64(usage.get("cache_creation_input_tokens"));
        let output = as_u64(usage.get("output_tokens"));
        Self {
            // Anthropic input_tokens excludes cache tokens; normalize to inclusive total
            input_tokens: input_excl + cache_read + cache_create,
            output_tokens: output,
            cache_read_tokens: cache_read,
            cache_create_tokens: cache_create,
            reasoning_tokens: 0,
            estimated: false,
        }
    }

    pub fn estimate(input_chars: usize, output_chars: usize) -> Self {
        Self {
            input_tokens: ((input_chars + 3) / 4) as u64,
            output_tokens: ((output_chars + 3) / 4) as u64,
            cache_read_tokens: 0,
            cache_create_tokens: 0,
            reasoning_tokens: 0,
            estimated: true,
        }
    }

    pub fn total_tokens(&self) -> u64 {
        self.input_tokens + self.output_tokens
    }
}

/// 新增（非缓存）输入 token：input_tokens 口径包含缓存时减去缓存读写。
pub fn uncached_input(usage: &TokenUsage, input_includes_cache: bool) -> u64 {
    if input_includes_cache {
        usage
            .input_tokens
            .saturating_sub(usage.cache_read_tokens.saturating_add(usage.cache_create_tokens))
    } else {
        usage.input_tokens
    }
}

/// 按模型单价计算一次请求的成本（货币单位由 pricing.currency 决定）。
pub fn raw_cost(
    usage: &TokenUsage,
    rates: &PricingRates,
    input_includes_cache: bool,
) -> f64 {
    let uncached = uncached_input(usage, input_includes_cache) as f64;
    let value = uncached * rates.input_per_million
        + (usage.cache_read_tokens as f64) * rates.cache_read_per_million
        + (usage.cache_create_tokens as f64) * rates.cache_create_per_million
        + (usage.output_tokens as f64) * rates.output_per_million;
    value / 1_000_000.0
}

/// 计算一次请求的归一化额度点 = 原始成本 × 套餐模型倍率。
pub fn weighted_units(
    usage: &TokenUsage,
    rates: &PricingRates,
    model_multiplier: f64,
    input_includes_cache: bool,
) -> f64 {
    raw_cost(usage, rates, input_includes_cache) * model_multiplier.max(0.0)
}

/// 响应用例（SSE/JSON 通用）：把 Responses/Chat 口径的 usage 转回 Anthropic 输出格式。
///
/// 上游 `input_tokens`（或 `prompt_tokens`）是含缓存命中的总输入；Anthropic 的
/// `input_tokens` 必须是不含 cache 的新输入，`cache_read_input_tokens` /
/// `cache_creation_input_tokens` 单列。三桶互斥，否则客户端（Claude Code 等）会把
/// 命中缓存再算一遍 input，上下文占用与成本虚高。
pub fn anthropic_usage_from_responses(usage: &TokenUsage) -> Value {
    let cached = usage.cache_read_tokens;
    let cache_creation = usage.cache_create_tokens;
    let fresh_input = usage
        .input_tokens
        .saturating_sub(cached)
        .saturating_sub(cache_creation);
    let mut obj = serde_json::json!({
        "input_tokens": fresh_input,
        "output_tokens": usage.output_tokens,
    });
    if cached > 0 {
        obj["cache_read_input_tokens"] = serde_json::json!(cached);
    }
    if cache_creation > 0 {
        obj["cache_creation_input_tokens"] = serde_json::json!(cache_creation);
    }
    obj
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weights_reasoning_as_output_and_cache_discounted() {
        let u = TokenUsage {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            cache_read_tokens: 800_000,
            cache_create_tokens: 0,
            reasoning_tokens: 200_000,
            estimated: false,
        };
        let rates = PricingRates {
            input_per_million: 1.0,
            output_per_million: 4.0,
            cache_read_per_million: 0.1,
            cache_create_per_million: 1.2,
        };
        // uncached input = 200k *1 + cache read 800k*.1 + output 1M*4 = 4.28 (reasoning already in output)
        let w = weighted_units(&u, &rates, 1.0, true);
        assert!((w - 4.28).abs() < 1e-9, "w={w}");
    }
}
