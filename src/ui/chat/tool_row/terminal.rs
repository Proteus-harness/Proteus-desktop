//! The shell adapter echoes a status envelope in its model-visible result.
//! Present the known envelope once, leaving the transcript and clipboard raw.
use serde_json::Value;

pub(super) struct Poll<'a> {
    pub caption: String,
    pub output: &'a str,
}

pub(super) fn poll<'a>(args: &Value, result: &'a str) -> Option<Poll<'a>> {
    let session = args.get("session_id")?.as_u64()?;
    if args.get("chars")?.as_str()? != "" {
        return None;
    }
    let (elapsed, rest) = result.split_once('\n')?;
    let secs = elapsed
        .strip_prefix("Wall time: ")?
        .strip_suffix(" seconds")?
        .parse::<f64>()
        .ok()?;
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    // Do not eat diagnostics (dropped bytes, capture handles, custom headers).
    let (status, output) = rest.split_once("\nOutput:\n")?;
    let status = if let Some(code) = status.strip_prefix("Process exited with code ") {
        format!("Код выхода {}", code.parse::<i32>().ok()?)
    } else if status == "Process terminated without exit code" {
        "Завершён без кода выхода".into()
    } else if status
        .strip_prefix("Process running with session ID ")?
        .parse::<u64>()
        .ok()?
        == session
    {
        "Выполняется".into()
    } else {
        return None;
    };
    let elapsed = match secs {
        s if s < 0.001 => "<1 мс".into(),
        s if s < 1. => format!("{:.0} мс", s * 1000.),
        s => format!("{s:.2} с"),
    };
    Some(Poll {
        caption: format!("Сессия {session} · {status} · {elapsed}"),
        output,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn only_empty_polls_with_an_intact_header_are_shortened() {
        let args = json!({"chars":"","session_id":1331});
        let raw = "Wall time: 0.0000 seconds\nProcess exited with code 0\nOutput:\n  Finished\nOutput:\n⚡\n";
        let p = poll(&args, raw).unwrap();
        assert_eq!(p.caption, "Сессия 1331 · Код выхода 0 · <1 мс");
        assert_eq!(p.output, "  Finished\nOutput:\n⚡\n");
        let wait = "Wall time: 5.0000 seconds\nProcess running with session ID 1331\nOutput:\n";
        assert_eq!(poll(&args, wait).unwrap().output, "");
        assert!(poll(&args, &wait.replace("1331", "99")).is_none());
        assert!(poll(&args, &raw.replacen("Output:", "[dropped]\nOutput:", 1)).is_none());
        for chars in [" ", "\n", "\u{3}", "ls"] {
            assert!(poll(&json!({"chars":chars, "session_id":1331}), raw).is_none());
        }
    }
}
