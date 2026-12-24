import { describe, expect, test } from "bun:test";
import { llm } from "./index";

describe("llm", () => {
  test("leaves unset fields out of the manifest", () => {
    expect(llm()).toEqual({});
    expect(llm({ providers: {} })).toEqual({});
    expect(llm({ clientAccess: false })).toEqual({});
    expect(llm({ clientAccess: true })).toEqual({ client_access: true });
  });

  test("emits named providers in the shape the runtime reads", () => {
    // crates/runtime/src/llm.rs parses this same JSON in
    // `manifest_providers_parse_from_the_sdk_shape`. Change both together.
    expect(
      llm({
        defaultModel: "gemini-4-neon",
        providers: {
          gemini: {
            protocol: "openai",
            baseUrl: "https://generativelanguage.googleapis.com/v1beta/openai",
            apiKeyEnv: "GEMINI_API_KEY",
            models: ["gemini-4-neon"],
          },
        },
      }),
    ).toEqual({
      default_model: "gemini-4-neon",
      providers: [
        {
          name: "gemini",
          protocol: "openai",
          base_url: "https://generativelanguage.googleapis.com/v1beta/openai",
          api_key_env: "GEMINI_API_KEY",
          models: ["gemini-4-neon"],
        },
      ],
    });
  });
});
