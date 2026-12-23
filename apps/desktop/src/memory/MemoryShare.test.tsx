// @vitest-environment jsdom
import type { Lesson, MemoryView, SharePreview } from "@turing/contracts";
import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { MemoryPanel } from "./MemoryPanel";
import { memory } from "./memory-ipc";

vi.mock("./memory-ipc", () => ({
  memory: {
    state: vi.fn(),
    history: vi.fn(),
    sharing: vi.fn(),
    privateTerms: vi.fn(),
    sharePreview: vi.fn(),
    share: vi.fn(),
  },
}));
const ipc = vi.mocked(memory);

const lesson: Lesson = {
  id: "l1",
  kind: "rule",
  text: "Use pnpm",
  scope: { paths: [], symbols: [] },
  status: "active",
  weight: 0,
  evidence: [],
  source: "shared",
  created: 1,
  updated: 1,
};
const view: MemoryView = {
  status: "bound",
  memoryId: "m1",
  version: 1,
  brief: { sections: { purpose: "An IDE" } },
  lessons: [lesson],
  proposals: [],
  offer: null,
  boundFolders: 1,
  historyFrom: null,
  sharing: true,
  privateTerms: [],
};
const preview: SharePreview = {
  text: "# Shared\nmail me@x.io",
  memoryId: "m1",
  version: 1,
  replaces: false,
  flags: [
    { key: "k1", item: "section:purpose", kind: "email", matched: "me@x.io" },
    { key: "k2", item: "lesson:l1", kind: "path", matched: "/home/a" },
  ],
};

beforeEach(() => {
  ipc.state.mockResolvedValue(view);
  ipc.history.mockResolvedValue([]);
});
afterEach(() => {
  cleanup();
  vi.resetAllMocks();
});

const open = async () => {
  render(<MemoryPanel workspaceId="w" native />);
  return screen.findByRole("region", { name: "Team sharing" });
};
const choose = async () => {
  await open();
  await userEvent.click(screen.getByRole("checkbox", { name: "Purpose" }));
};

it("is off by default and hides choices", async () => {
  ipc.state.mockResolvedValue({ ...view, sharing: false });
  await open();
  expect(screen.getByText(/Turing never commits the shared file/)).toBeTruthy();
  expect(screen.queryByText("Choose what to share")).toBeNull();
  ipc.sharing.mockResolvedValue(view);
  await userEvent.click(
    screen.getByRole("checkbox", { name: /Share with team/ }),
  );
  expect(ipc.sharing).toHaveBeenCalledWith("w", expect.anything(), true);
});

it("previews the exact text and lists flags", async () => {
  ipc.sharePreview.mockResolvedValue(preview);
  await open();
  const button = screen.getByRole("button", { name: "Preview…" });
  expect((button as HTMLButtonElement).disabled).toBe(true);
  await userEvent.click(screen.getByRole("checkbox", { name: "Purpose" }));
  await userEvent.click(button);
  expect(ipc.sharePreview).toHaveBeenCalledWith("w", {
    sections: ["purpose"],
    lessons: [],
  });
  const pre = screen.getByLabelText("Exact file content");
  expect(pre.textContent).toBe(preview.text);
  expect(screen.getByText(/Email "me@x.io" in Purpose$/)).toBeTruthy();
  expect(
    screen.getByText(/Absolute path "\/home\/a" in Rule lesson "Use pnpm"$/),
  ).toBeTruthy();
});

it("share is disabled until every flag is kept", async () => {
  ipc.sharePreview.mockResolvedValue(preview);
  ipc.share.mockResolvedValue(view);
  await choose();
  await userEvent.click(screen.getByRole("button", { name: "Preview…" }));
  const share = screen.getByRole("button", { name: "Share…" });
  expect((share as HTMLButtonElement).disabled).toBe(true);
  const [one, two] = screen.getAllByRole("checkbox", { name: /^Keep:/ });
  await userEvent.click(one);
  expect((share as HTMLButtonElement).disabled).toBe(true);
  await userEvent.click(two);
  expect((share as HTMLButtonElement).disabled).toBe(false);
  await userEvent.click(share);
  expect(ipc.share).toHaveBeenCalledWith(
    "w",
    preview,
    { sections: ["purpose"], lessons: [] },
    ["k1", "k2"],
  );
});

it("changing the selection clears the preview", async () => {
  ipc.sharePreview.mockResolvedValue(preview);
  await choose();
  await userEvent.click(screen.getByRole("button", { name: "Preview…" }));
  await userEvent.click(
    screen.getByRole("checkbox", { name: /Lesson: Use pnpm/ }),
  );
  expect(screen.queryByLabelText("Exact file content")).toBeNull();
});

it("asks to preview again after a conflict and stays quiet on decline", async () => {
  ipc.sharePreview.mockResolvedValue({ ...preview, flags: [] });
  ipc.share.mockRejectedValueOnce("APPROVAL_DECLINED");
  await choose();
  await userEvent.click(screen.getByRole("button", { name: "Preview…" }));
  await userEvent.click(screen.getByRole("button", { name: "Share…" }));
  expect(await screen.findByText("Share cancelled.")).toBeTruthy();
  ipc.share.mockRejectedValueOnce("NOT_FOUND");
  await userEvent.click(screen.getByRole("button", { name: "Share…" }));
  expect(
    await screen.findByText("Memory changed; preview again."),
  ).toBeTruthy();
  expect(screen.queryByLabelText("Exact file content")).toBeNull();
});

it("shows shared-file label on shared lessons", async () => {
  render(<MemoryPanel workspaceId="w" native />);
  await userEvent.click(await screen.findByRole("tab", { name: "Lessons" }));
  expect(await screen.findByText(/Shared file/)).toBeTruthy();
});

it("drops a preview that resolves after the selection changed", async () => {
  let resolve: (value: SharePreview) => void = () => {};
  ipc.sharePreview.mockReturnValue(new Promise((r) => (resolve = r)));
  await choose();
  await userEvent.click(screen.getByRole("button", { name: "Preview…" }));
  await userEvent.click(
    screen.getByRole("checkbox", { name: /Lesson: Use pnpm/ }),
  );
  resolve({ ...preview, flags: [] });
  await new Promise((r) => setTimeout(r, 0));
  expect(screen.queryByLabelText("Exact file content")).toBeNull();
  expect(screen.queryByRole("button", { name: "Share…" })).toBeNull();
});

it("shares the selection the preview was computed from", async () => {
  ipc.sharePreview.mockResolvedValue({ ...preview, flags: [] });
  ipc.share.mockResolvedValue(view);
  await choose();
  await userEvent.click(screen.getByRole("button", { name: "Preview…" }));
  await userEvent.click(screen.getByRole("button", { name: "Share…" }));
  expect(ipc.share.mock.calls[0][2]).toEqual({
    sections: ["purpose"],
    lessons: [],
  });
});

it("names a long or missing lesson readably", async () => {
  ipc.state.mockResolvedValue({
    ...view,
    lessons: [{ ...lesson, text: "x".repeat(80) }],
  });
  ipc.sharePreview.mockResolvedValue({
    ...preview,
    flags: [
      { key: "k2", item: "lesson:l1", kind: "path", matched: "/home/a" },
      { key: "k3", item: "lesson:gone", kind: "path", matched: "/home/b" },
    ],
  });
  await choose();
  await userEvent.click(screen.getByRole("button", { name: "Preview…" }));
  expect(
    screen.getByText(
      `Keep: Absolute path "/home/a" in Rule lesson "${"x".repeat(60)}…"`,
    ),
  ).toBeTruthy();
  expect(screen.getByText(/"\/home\/b" in a lesson$/)).toBeTruthy();
});

it("typing a private term after a preview clears it", async () => {
  ipc.sharePreview.mockResolvedValue(preview);
  await choose();
  await userEvent.click(screen.getByRole("button", { name: "Preview…" }));
  await userEvent.type(
    screen.getByLabelText("Private terms (one per line)"),
    "Zephyr",
  );
  expect(screen.queryByLabelText("Exact file content")).toBeNull();
});

it("blocks preview until private terms are saved", async () => {
  ipc.privateTerms.mockResolvedValue({ ...view, privateTerms: ["Zephyr"] });
  await choose();
  const terms = screen.getByLabelText("Private terms (one per line)");
  const button = () =>
    screen.getByRole("button", { name: "Preview…" }) as HTMLButtonElement;
  await userEvent.type(terms, " Zephyr ");
  expect(button().disabled).toBe(true);
  expect(
    screen.getByText("Save private terms before previewing."),
  ).toBeTruthy();
  await userEvent.click(
    screen.getByRole("button", { name: "Save private terms" }),
  );
  expect(ipc.privateTerms).toHaveBeenCalledWith("w", expect.anything(), [
    "Zephyr",
  ]);
  expect(await screen.findByText("Private terms saved.")).toBeTruthy();
  expect(button().disabled).toBe(false);
  expect(
    screen.queryByText("Save private terms before previewing."),
  ).toBeNull();
  expect((terms as HTMLTextAreaElement).value).toBe("Zephyr");
});

it("shows saved private terms that change elsewhere", async () => {
  ipc.sharing.mockResolvedValue({ ...view, privateTerms: ["Acme"] });
  await open();
  // Any act that returns a new view stands in for a change made elsewhere.
  await userEvent.click(
    screen.getByRole("checkbox", { name: /Share with team/ }),
  );
  expect(await screen.findByDisplayValue("Acme")).toBeTruthy();
});
