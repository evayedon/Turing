import { expect, it } from "vitest";
import { askErrorMessage } from "./ask-errors";

it("names the provider the request used", () => {
  expect(askErrorMessage("CLOUD_KEY_REQUIRED", undefined, "OpenAI")).toBe(
    "Save the OpenAI API key to use this model.",
  );
  expect(
    askErrorMessage("PROVIDER_RATE_LIMITED", undefined, "Anthropic"),
  ).toMatch(/^Anthropic rate limited/);
});

it("stays provider-neutral when the provider is unknown and keeps the OpenRouter-only wording", () => {
  expect(askErrorMessage("INVALID_CLOUD_KEY")).toBe(
    "Enter a valid cloud provider API key.",
  );
  expect(askErrorMessage("PROVIDER_UNAVAILABLE")).toMatch(
    /^The cloud provider is unavailable/,
  );
  expect(
    askErrorMessage("PROVIDER_NO_PRIVATE_ROUTE", undefined, "OpenAI"),
  ).toMatch(/OpenRouter/);
});
