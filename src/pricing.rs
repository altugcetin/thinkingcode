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
        _ => return None,
    })
}

pub fn codex_spend(
    model: &str,
    input_total: u64,
    cached: u64,
    output: u64,
    cache_write: u64,
) -> Spend {
    let uncached = input_total.saturating_sub(cached);
    let mut spend = Spend {
        input: uncached,
        output,
        cache_read: cached,
        cache_write,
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
        spend.cost = (uncached as f64 * i + cached as f64 * c + output as f64 * o) / 1e6;
        spend.priced = true;
    }
    spend
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prices_short_and_long_context() {
        let s = codex_spend("gpt-6.3-astra", 100_000, 40_000, 10_000, 0);
        assert_eq!(s.input, 60_000);
        assert!((s.cost - (60_000.0 * 8.0 + 40_000.0 * 0.4 + 10_000.0 * 40.0) / 1e6).abs() < 1e-9);
        let l = codex_spend("gpt-6.3-astra", 300_000, 0, 0, 0);
        assert!((l.cost - 300_000.0 * 16.0 / 1e6).abs() < 1e-9);
        assert!(!codex_spend("bilinmeyen", 10, 0, 0, 0).priced);
    }
}
