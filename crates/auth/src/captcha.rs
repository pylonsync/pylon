//! CAPTCHA token verification for hCaptcha, Cloudflare Turnstile,
//! Google reCAPTCHA v3.
//!
//! Apps wire CAPTCHA into endpoints that bots love (magic-code send,
//! password register, account creation) by:
//!   1. Setting `PYLON_CAPTCHA_PROVIDER` (`hcaptcha` | `turnstile` |
//!      `recaptcha`) and `PYLON_CAPTCHA_SECRET` (server-side secret
//!      from the provider).
//!   2. Frontend includes the CAPTCHA widget; user-supplied token
//!      arrives in the `captchaToken` JSON field on the request.
//!   3. Pylon endpoints check `CaptchaConfig::from_env()` and call
//!      `verify()` before processing — failure returns 400. A server with
//!      only a part of the settings does not start.
//!
//! All three providers expose a similar shape: POST a token to a
//! verify endpoint, get back `{"success": bool, …}`. We collapse them
//! to one trait + one config so the host app decides "do I have CAPTCHA
//! enabled?" not "which CAPTCHA?"

use serde::Deserialize;

/// Which CAPTCHA service the app uses. Reads `PYLON_CAPTCHA_PROVIDER`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptchaProvider {
    HCaptcha,
    Turnstile,
    ReCaptcha,
}

impl CaptchaProvider {
    fn endpoint(&self) -> &'static str {
        match self {
            // hCaptcha: https://docs.hcaptcha.com/#verify-the-user-response-server-side
            Self::HCaptcha => "https://api.hcaptcha.com/siteverify",
            // Turnstile: https://developers.cloudflare.com/turnstile/get-started/server-side-validation/
            Self::Turnstile => "https://challenges.cloudflare.com/turnstile/v0/siteverify",
            // reCAPTCHA: https://developers.google.com/recaptcha/docs/verify
            Self::ReCaptcha => "https://www.google.com/recaptcha/api/siteverify",
        }
    }

    fn from_str(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "hcaptcha" => Some(Self::HCaptcha),
            "turnstile" | "cloudflare" => Some(Self::Turnstile),
            "recaptcha" | "google" => Some(Self::ReCaptcha),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CaptchaConfig {
    pub provider: CaptchaProvider,
    pub secret: String,
    /// Minimum score for reCAPTCHA v3 (range 0.0..=1.0). Other
    /// providers ignore this. Default 0.5 — Google's recommended
    /// threshold for "probably human."
    pub min_score: f64,
}

impl CaptchaConfig {
    /// Pull config from `PYLON_CAPTCHA_PROVIDER` + `PYLON_CAPTCHA_SECRET`.
    /// `Ok(None)` when none of the settings is there: the app has no CAPTCHA.
    /// `Err` names the setting that is missing or wrong.
    pub fn from_env() -> Result<Option<Self>, String> {
        let var = |name: &str| std::env::var(name).unwrap_or_default();
        Self::parse(
            var("PYLON_CAPTCHA_PROVIDER").trim(),
            var("PYLON_CAPTCHA_SECRET").trim(),
            var("PYLON_CAPTCHA_MIN_SCORE").trim(),
        )
    }

    fn parse(provider: &str, secret: &str, min_score: &str) -> Result<Option<Self>, String> {
        if [provider, secret, min_score].iter().all(|v| v.is_empty()) {
            return Ok(None);
        }
        if provider.is_empty() {
            return Err(
                "Set PYLON_CAPTCHA_PROVIDER, or remove the other PYLON_CAPTCHA settings".into(),
            );
        }
        let provider = CaptchaProvider::from_str(provider).ok_or_else(|| {
            format!(
                "PYLON_CAPTCHA_PROVIDER must be hcaptcha, turnstile or recaptcha, not {provider:?}"
            )
        })?;
        if secret.is_empty() {
            return Err("Set PYLON_CAPTCHA_SECRET, or remove PYLON_CAPTCHA_PROVIDER".into());
        }
        let min_score = match min_score {
            "" => 0.5,
            given => given
                .parse()
                .ok()
                .filter(|score| (0.0..=1.0).contains(score))
                .ok_or_else(|| {
                    format!("PYLON_CAPTCHA_MIN_SCORE must be a number from 0 to 1, not {given:?}")
                })?,
        };
        Ok(Some(Self {
            provider,
            secret: secret.to_string(),
            min_score,
        }))
    }

    /// Verify a user-supplied CAPTCHA token. Returns `Ok(())` on
    /// success; `Err(reason)` on any failure (reason is safe to
    /// surface as a generic message — don't leak it to clients).
    pub fn verify(&self, token: &str, remote_ip: Option<&str>) -> Result<(), String> {
        if token.is_empty() {
            return Err("CAPTCHA token is empty".into());
        }
        let mut body = format!(
            "secret={}&response={}",
            url_encode(&self.secret),
            url_encode(token)
        );
        if let Some(ip) = remote_ip {
            body.push_str("&remoteip=");
            body.push_str(&url_encode(ip));
        }
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(std::time::Duration::from_secs(5))
            .timeout_read(std::time::Duration::from_secs(5))
            .build();
        let resp = agent
            .post(self.provider.endpoint())
            .set("Content-Type", "application/x-www-form-urlencoded")
            .send_string(&body)
            .map_err(|e| format!("captcha network: {e}"))?
            .into_string()
            .map_err(|e| format!("captcha body: {e}"))?;
        let parsed: SiteVerifyResponse =
            serde_json::from_str(&resp).map_err(|e| format!("captcha bad JSON: {e}"))?;
        if !parsed.success {
            return Err(format!(
                "captcha rejected: {}",
                parsed.error_codes.unwrap_or_default().join(",")
            ));
        }
        if let CaptchaProvider::ReCaptcha = self.provider {
            // reCAPTCHA v3 returns a score; v2 doesn't include the
            // field at all. None → treat as v2 (any success passes).
            if let Some(score) = parsed.score {
                if score < self.min_score {
                    return Err(format!(
                        "captcha score {score:.2} below threshold {:.2}",
                        self.min_score
                    ));
                }
            }
        }
        // P3-8 (codex Wave-3 review): reject stale tokens to limit
        // captured-token replay. 2-minute window is conservative;
        // fresh sign-in flows complete in seconds.
        if let Some(ts) = parsed.challenge_ts.as_deref() {
            if let Ok(parsed_ts) = chrono::DateTime::parse_from_rfc3339(ts) {
                let age_secs = chrono::Utc::now()
                    .signed_duration_since(parsed_ts.with_timezone(&chrono::Utc))
                    .num_seconds();
                if age_secs > 120 {
                    return Err(format!("captcha token stale ({age_secs}s old)"));
                }
            }
        }
        Ok(())
    }
}

/// Common subset of fields all three providers return on success.
#[derive(Debug, Deserialize)]
struct SiteVerifyResponse {
    success: bool,
    /// reCAPTCHA v3 only.
    #[serde(default)]
    score: Option<f64>,
    /// Issued-at timestamp from the provider — present on hCaptcha
    /// + Turnstile + reCAPTCHA. ISO-8601. Used to defeat replay
    /// (an attacker who captures a token gets ~2 min to use it
    /// before pylon rejects it as stale).
    #[serde(default, rename = "challenge_ts")]
    challenge_ts: Option<String>,
    /// Provider-specific error codes — left opaque since the host
    /// app shouldn't surface them to the caller.
    #[serde(default, rename = "error-codes")]
    error_codes: Option<Vec<String>>,
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_from_str_recognizes_aliases() {
        assert_eq!(
            CaptchaProvider::from_str("hcaptcha"),
            Some(CaptchaProvider::HCaptcha)
        );
        assert_eq!(
            CaptchaProvider::from_str("HCAPTCHA"),
            Some(CaptchaProvider::HCaptcha)
        );
        assert_eq!(
            CaptchaProvider::from_str("turnstile"),
            Some(CaptchaProvider::Turnstile)
        );
        assert_eq!(
            CaptchaProvider::from_str("cloudflare"),
            Some(CaptchaProvider::Turnstile)
        );
        assert_eq!(
            CaptchaProvider::from_str("recaptcha"),
            Some(CaptchaProvider::ReCaptcha)
        );
        assert_eq!(
            CaptchaProvider::from_str("google"),
            Some(CaptchaProvider::ReCaptcha)
        );
        assert_eq!(CaptchaProvider::from_str("nope"), None);
    }

    #[test]
    fn a_part_of_the_settings_is_an_error_that_names_the_rest() {
        assert!(CaptchaConfig::parse("", "", "").unwrap().is_none());
        for (provider, secret, score, named) in [
            ("turnstyle", "s", "", "PYLON_CAPTCHA_PROVIDER"),
            ("", "s", "", "PYLON_CAPTCHA_PROVIDER"),
            ("", "", "0.7", "PYLON_CAPTCHA_PROVIDER"),
            ("turnstile", "", "", "PYLON_CAPTCHA_SECRET"),
            ("recaptcha", "s", "0,7", "PYLON_CAPTCHA_MIN_SCORE"),
            ("recaptcha", "s", "7", "PYLON_CAPTCHA_MIN_SCORE"),
            ("recaptcha", "s", "NaN", "PYLON_CAPTCHA_MIN_SCORE"),
        ] {
            let error = CaptchaConfig::parse(provider, secret, score).unwrap_err();
            assert!(error.contains(named), "{error}");
        }
        let cfg = CaptchaConfig::parse("recaptcha", "s", "0.7")
            .unwrap()
            .unwrap();
        assert_eq!(cfg.min_score, 0.7);
    }

    #[test]
    fn endpoints_are_https() {
        for p in [
            CaptchaProvider::HCaptcha,
            CaptchaProvider::Turnstile,
            CaptchaProvider::ReCaptcha,
        ] {
            assert!(
                p.endpoint().starts_with("https://"),
                "endpoint must be https"
            );
        }
    }

    #[test]
    fn empty_token_rejected_without_network() {
        let cfg = CaptchaConfig {
            provider: CaptchaProvider::HCaptcha,
            secret: "test".into(),
            min_score: 0.5,
        };
        assert!(cfg.verify("", None).is_err());
    }
}
