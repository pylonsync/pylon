//! A bad `llm({ providers })` declaration stops the runtime from
//! opening, with the problem named; a good one opens.

use pylon_kernel::{AppManifest, LlmProviderName, ManifestLlmConfig, ManifestLlmProvider};
use pylon_runtime::Runtime;

fn manifest(providers: Vec<ManifestLlmProvider>) -> AppManifest {
    AppManifest {
        manifest_version: 1,
        name: "llmproviders".into(),
        version: "0.1.0".into(),
        llm: ManifestLlmConfig {
            providers,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn gemini(base_url: &str) -> ManifestLlmProvider {
    ManifestLlmProvider {
        name: "gemini".into(),
        protocol: LlmProviderName::Openai,
        base_url: base_url.into(),
        api_key_env: "GEMINI_API_KEY".into(),
        models: vec!["gemini-4-neon".into()],
    }
}

#[test]
fn boot_accepts_a_declared_provider() {
    Runtime::in_memory(manifest(vec![gemini(
        "https://generativelanguage.googleapis.com/v1beta/openai",
    )]))
    .expect("a valid provider declaration opens");
}

#[test]
fn boot_refuses_a_provider_that_would_send_its_key_in_the_clear() {
    let err = Runtime::in_memory(manifest(vec![gemini("http://llm.example.com/v1")]))
        .err()
        .expect("plain HTTP to a remote host is refused");
    assert_eq!(err.code, "INVALID_LLM_CONFIG");
    assert!(err.message.contains("https"), "{}", err.message);
}
