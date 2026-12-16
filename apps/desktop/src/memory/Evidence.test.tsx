// @vitest-environment jsdom
import type { ComparisonTarget } from "@turing/contracts";
import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { Evidence } from "./Evidence";
import { memory } from "./memory-ipc";

vi.mock("./memory-ipc", () => ({ memory: { evidence: vi.fn() } }));
afterEach(cleanup);

async function open(comparison?: ComparisonTarget) {
  vi.mocked(memory.evidence).mockResolvedValue({
    id: "task",
    at: 1,
    outcome: "kept",
    request: "Fix tests",
    plan: "",
    correction: null,
    model: "local",
    files: [],
    verification: { command: null, result: null, rejected: [], comparison },
  });
  render(<Evidence workspaceId="project" id="task" />);
  await userEvent.click(screen.getByText(/View evidence/));
  await screen.findByText("Fix tests");
}

it("shows the kept diff fingerprint without claiming replay eligibility", async () => {
  await open({
    status: "recorded",
    fileCount: 2,
    diffSha256: "1234567890abcdef".repeat(4),
  });
  expect(screen.getByText(/Comparison baseline · 2 files/)).toBeTruthy();
  expect(screen.getByText("1234567890ab")).toBeTruthy();
});

it("explains why a baseline is missing", async () => {
  await open({ status: "noVerification" });
  expect(screen.getByText(/No verification command was approved/)).toBeTruthy();
});

it("makes no claim about legacy records", async () => {
  await open();
  expect(screen.queryByText(/comparison baseline/i)).toBeNull();
});
