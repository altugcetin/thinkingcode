use crate::model::Spend;

pub const LONG_CONTEXT: u64 = 272_000;

struct Rate {
    input: f64,
    cached: f64,
    output: f64,
    long_input: f64,
    long_cached: f64,
    long_output: f64,
}

const fn r(
    input: f64,
    cached: f64,
    output: f64,
    long_input: f64,
    long_cached: f64,
    long_output: f64,
) -> Rate {
    Rate {
        input,
        cached,
        output,
        long_input,
        long_cached,
        long_output,
    }
}

fn openai(model: &str) -> Option<Rate> {
    let m = model.to_lowercase();
    Some(match m.as_str() {
        "gpt-6.3-astra" | "gpt-6.2-astra" => r(8.0, 0.40, 40.0, 16.0, 0.80, 60.0),
        "gpt-6.2-sol" | "gpt-6.1-sol" => r(2.0, 0.10, 10.0, 4.0, 0.20, 15.0),
        "gpt-6.1-terra" => r(1.0, 0.05, 5.0, 2.0, 0.10, 7.5),
        "gpt-6-astra" => r(10.0, 1.0, 50.0, 20.0, 2.0, 75.0),
        "gpt-6-sol" => r(2.0, 0.20, 10.0, 4.0, 0.40, 15.0),
        "gpt-6-luna" => r(0.10, 0.01, 0.50, 0.20, 0.02, 0.75),
        "gpt-5.6-luna" => r(0.20, 0.02, 1.20, 0.40, 0.04, 1.80),
        "gpt-5.6-sol" | "gpt-5.5" => r(5.0, 0.50, 30.0, 10.0, 1.0, 45.0),
        "gpt-5.6-terra" => r(2.0, 0.20, 12.0, 4.0, 0.40, 18.0),
        "gpt-5.4-mini" => r(0.75, 0.075, 4.5, 0.75, 0.075, 4.5),
        _ => return None,
    })
}

fn openai_write_premium(model: &str) -> f64 {
    let m = model.to_lowercase();
    if m.starts_with("gpt-6") || m.starts_with("gpt-5.6") {
        1.25
    } else {
        1.0
    }
}

fn claude(model: &str) -> Option<(f64, f64, f64)> {
    const PRICES: [(&str, f64, f64, f64); 15] = [
        ("fable-5-2", 8.0, 0.20, 40.0),
        ("mythos-5-2", 8.0, 0.20, 40.0),
        ("fable-5-1", 10.0, 0.25, 50.0),
        ("mythos-5-1", 10.0, 0.25, 50.0),
        ("fable-5", 10.0, 1.0, 50.0),
        ("mythos-5", 10.0, 1.0, 50.0),
        ("opus-5-5", 4.0, 0.20, 20.0),
        ("opus-5", 5.0, 0.50, 25.0),
        ("opus-4-1", 15.0, 1.50, 75.0),
        ("opus-4", 5.0, 0.50, 25.0),
        ("sonnet-5-5", 2.0, 0.10, 10.0),
        ("sonnet-5", 2.0, 0.20, 10.0),
        ("sonnet-4", 3.0, 0.30, 15.0),
        ("haiku-5-5", 0.10, 0.01, 0.50),
        ("haiku-4-5", 1.0, 0.10, 5.0),
    ];
    PRICES
        .iter()
        .find(|p| model.contains(p.0))
        .map(|p| (p.1, p.2, p.3))
}

pub fn claude_spend(model: &str, usage: &serde_json::Value) -> Spend {
    let n = |k: &str| {
        usage
            .pointer(k)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
    };
    let mut spend = Spend {
        input: n("/input_tokens"),
        output: n("/output_tokens"),
        cache_read: n("/cache_read_input_tokens"),
        cache_write: n("/cache_creation_input_tokens"),
        cost: 0.0,
        priced: false,
    };
    if let Some((input, cached, output)) = claude(model) {
        let hour = n("/cache_creation/ephemeral_1h_input_tokens").min(spend.cache_write);
        let short = spend.cache_write - hour;
        let prompt = spend.input + spend.cache_read + spend.cache_write;
        let scale = if model.contains("haiku-5-5") && prompt > 100_000 {
            5.0
        } else {
            1.0
        };
        spend.cost = (spend.input as f64 * input
            + spend.cache_read as f64 * cached
            + spend.output as f64 * output
            + short as f64 * input * 1.25
            + hour as f64 * input * 2.0)
            * scale
            / 1e6;
        spend.priced = true;
    }
    spend
}

pub fn claude_floor(model: &str, spend: &Spend) -> Option<f64> {
    let (input, cached, output) = claude(model)?;
    Some(
        (spend.input as f64 * input
            + spend.cache_read as f64 * cached
            + spend.output as f64 * output
            + spend.cache_write as f64 * input * 1.25)
            / 1e6,
    )
}

pub fn claude_window(model: &str) -> u64 {
    let name = model.to_lowercase().replace([' ', '.'], "-");
    let small = [
        "opus-4-6", "opus-4-5", "opus-4-1", "sonnet-4", "haiku-4", "sonnet-3", "haiku-3",
    ];
    if !name.contains("[1m]") && small.iter().any(|m| name.contains(m)) {
        200_000
    } else {
        1_000_000
    }
}

pub fn codex_spend(
    model: &str,
    input_total: u64,
    cached: u64,
    output: u64,
    cache_write: u64,
) -> Spend {
    let cached = cached.min(input_total);
    let written = cache_write.min(input_total - cached);
    let uncached = input_total - cached - written;
    let mut spend = Spend {
        input: uncached,
        output,
        cache_read: cached,
        cache_write: written,
        cost: 0.0,
        priced: false,
    };
    if let Some(rate) = openai(model) {
        let long = input_total > LONG_CONTEXT;
        let (i, c, o) = if long {
            (rate.long_input, rate.long_cached, rate.long_output)
        } else {
            (rate.input, rate.cached, rate.output)
        };
        let w = i * openai_write_premium(model);
        spend.cost = (uncached as f64 * i
            + cached as f64 * c
            + written as f64 * w
            + output as f64 * o)
            / 1e6;
        spend.priced = true;
    }
    spend
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_messages_are_priced_like_the_official_table() {
        let usage = serde_json::json!({
            "input_tokens": 1_000, "output_tokens": 2_000,
            "cache_read_input_tokens": 50_000, "cache_creation_input_tokens": 10_000,
            "cache_creation": {"ephemeral_5m_input_tokens": 4_000, "ephemeral_1h_input_tokens": 6_000}
        });
        let s = claude_spend("claude-opus-5-5", &usage);
        let want = 1_000.0 * 4.0 + 2_000.0 * 20.0 + 50_000.0 * 0.2 + 4_000.0 * 5.0 + 6_000.0 * 8.0;
        assert!((s.cost - want / 1e6).abs() < 1e-9);
        assert_eq!(s.tokens(), 63_000);
        let h = serde_json::json!({"input_tokens": 200_000});
        assert!((claude_spend("claude-haiku-5-5", &h).cost - 0.1).abs() < 1e-9);
        assert!((claude_spend("claude-opus-4-8", &h).cost - 1.0).abs() < 1e-9);
        assert!(!claude_spend("other", &h).priced);
    }

    #[test]
    fn windows_follow_the_model() {
        for m in [
            "Opus 5.5",
            "claude-opus-4-7",
            "Haiku 5.5",
            "Fable 5.2",
            "Opus 4.6 [1m]",
        ] {
            assert_eq!(claude_window(m), 1_000_000, "{m}");
        }
        for m in ["Opus 4.6", "claude-haiku-4-5-20251001", "Sonnet 4.6"] {
            assert_eq!(claude_window(m), 200_000, "{m}");
        }
    }

    #[test]
    fn prices_short_and_long_context() {
        let s = codex_spend("gpt-6.3-astra", 100_000, 40_000, 10_000, 0);
        assert_eq!(s.input, 60_000);
        assert!((s.cost - (60_000.0 * 8.0 + 40_000.0 * 0.4 + 10_000.0 * 40.0) / 1e6).abs() < 1e-9);
        let l = codex_spend("gpt-6.3-astra", 300_000, 0, 0, 0);
        assert!((l.cost - 300_000.0 * 16.0 / 1e6).abs() < 1e-9);
        assert!(!codex_spend("bilinmeyen", 10, 0, 0, 0).priced);
        let w = codex_spend("gpt-6.3-astra", 100_000, 40_000, 0, 10_000);
        assert_eq!((w.input, w.cache_read, w.cache_write), (50_000, 40_000, 10_000));
        assert_eq!(w.tokens(), 100_000);
        let want = 50_000.0 * 8.0 + 40_000.0 * 0.4 + 10_000.0 * 10.0;
        assert!((w.cost - want / 1e6).abs() < 1e-9);
        assert!(codex_spend("gpt-5.5", 10, 0, 0, 0).priced);
    }
}
