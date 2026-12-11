//! Guessing which values are credentials.

const NAME_HINTS: &[&str] = &[
    "KEY", "APIKEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "PASS", "CREDENTIAL",
    "CREDENTIALS", "AUTH", "PAT", "PRIVATE", "COOKIE", "DSN",
];

const PREFIXES: &[&str] = &[
    "sk-", "sk_", "rk_", "pk_live", "ghp_", "gho_", "ghu_", "ghs_", "github_pat_", "glpat-",
    "xoxb-", "xoxp-", "xoxa-", "xapp-", "AKIA", "ASIA", "AIza", "ya29.", "eyJ", "ntn_",
    "secret_", "lin_api_", "shpat_", "SG.", "npm_", "pypi-", "hf_", "dop_v1_", "r8_", "gsk_",
    "pplx-", "tvly-", "whsec_",
];

/// The name suggests a credential (`GITHUB_TOKEN`, `OPENAI_API_KEY`, `DB_PASSWORD`).
pub fn name_hint(name: &str) -> bool {
    name.to_ascii_uppercase()
        .split(['_', '-'])
        .any(|seg| {
            NAME_HINTS.contains(&seg)
                // Joined names like PGPASSWORD, APIKEY, BOTTOKEN, CLIENTSECRET.
                || ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD"].iter().any(|h| seg.ends_with(h))
        })
}

/// A bare host name such as `db.example.com`: an address, not a credential.
fn hostname(v: &str) -> bool {
    v.contains('.')
        && v.split('.').all(|p| !p.is_empty())
        && v.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-')
}

/// Values that are clearly settings, not credentials.
fn benign(v: &str) -> bool {
    let l = v.to_ascii_lowercase();
    if ["true", "false", "yes", "no", "on", "off"].contains(&l.as_str()) || v.parse::<f64>().is_ok()
    {
        return true;
    }
    if v.starts_with('/') || v.starts_with("~/") || hostname(v) {
        return true;
    }
    (l.starts_with("http://") || l.starts_with("https://"))
        && !v.contains('@')
        && !l.contains("token=")
        && !l.contains("key=")
}

/// `scheme://user:password@host…`
fn url_with_password(v: &str) -> bool {
    let Some((_, rest)) = v.split_once("://") else { return false };
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    auth.rsplit_once('@').is_some_and(|(cred, _)| cred.contains(':'))
}

fn entropy(v: &str) -> f64 {
    let mut counts = [0usize; 256];
    for b in v.bytes() {
        counts[b as usize] += 1;
    }
    let n = v.len() as f64;
    counts
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| {
            let p = c as f64 / n;
            -p * p.log2()
        })
        .sum()
}

fn high_entropy(v: &str) -> bool {
    v.len() >= 32
        && !v.contains(char::is_whitespace)
        && v.chars().any(|c| c.is_ascii_digit())
        && v.chars().any(|c| c.is_ascii_alphabetic())
        && entropy(v) > 4.0
}

pub fn looks_secret(name: &str, value: &str) -> bool {
    let v = value.trim();
    if v.is_empty() || benign(v) {
        return false;
    }
    if v.len() >= 12 && PREFIXES.iter().any(|p| v.starts_with(p)) {
        return true;
    }
    if url_with_password(v) {
        return true;
    }
    name_hint(name) || high_entropy(v)
}

/// `sk-a••••••• (51)`: enough to recognise a key, not enough to use it.
pub fn mask(v: &str) -> String {
    let n = v.chars().count();
    let shown: String = v.chars().take((n / 6).min(4)).collect();
    format!("{shown}•••••••• ({n})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_secrets() {
        assert!(looks_secret("GITHUB_PERSONAL_ACCESS_TOKEN", "ghp_abcdefghijklmnop1234"));
        assert!(looks_secret("OPENAI_API_KEY", "whatever"));
        assert!(looks_secret("ANYTHING", "sk-ant-api03-abcdefghijkl"));
        assert!(looks_secret("X", "a8F3kq9ZpL2mN7vB4xC6tR1yW5uE0sDh"));
        assert!(!looks_secret("PATH", "/usr/bin:/bin"));
        assert!(!looks_secret("MAX_THINKING_TOKENS", "32000"));
        assert!(!looks_secret("JAVA_HOME", "/Library/Java/Home"));
        assert!(!looks_secret("AUTH_URL", "https://example.com/auth"));
        assert!(!looks_secret("DEBUG", "true"));
        assert!(looks_secret("PGPASSWORD", "npg_short1"));
        assert!(looks_secret("CLIENTSECRET", "abc"));
        assert!(looks_secret("DATABASE_URL", "postgresql://u:a8F3kq9ZpL2mN7vB@ep-x-123.aws.neon.tech/db"));
        assert!(!looks_secret("PGHOST", "ep-weathered-dust-12345678-pooler.c-15.us-east-1.aws.neon.tech"));
    }

    #[test]
    fn masks() {
        assert_eq!(mask("abc"), "•••••••• (3)");
        assert!(mask("sk-ant-api03-abcdefghijkl").starts_with("sk-a"));
    }
}
