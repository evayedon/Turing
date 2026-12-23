import { Channel, invoke } from "@tauri-apps/api/core";
import type {
  Brief,
  LearningEvidence,
  Lesson,
  MeasureCandidate,
  MeasureEvent,
  MeasureReport,
  MemoryExpected,
  MemoryExportPreview,
  MemoryLogEntry,
  MemoryView,
  ProposedChange,
  ReportHeader,
  SharePreview,
  ShareSelection,
} from "@turing/contracts";

/** The viewed memory and version, as every versioned write sends them. */
const versioned = (expected: MemoryExpected) => ({
  expectedMemory: expected.memoryId,
  expected: expected.version,
});

export const memory = {
  measureCandidates: (workspaceId: string) =>
    invoke<MeasureCandidate[]>("memory_measure_candidates", { workspaceId }),
  /** Shows one native consent for the whole measurement, then resolves when it ends. */
  measureStart: (
    workspaceId: string,
    tasks: string[],
    modelId: string,
    localServer: string,
    localModel: string | null,
    onEvent: (event: MeasureEvent) => void,
  ) => {
    const events = new Channel<MeasureEvent>();
    events.onmessage = onEvent;
    return invoke<ReportHeader>("memory_measure_start", {
      workspaceId,
      tasks,
      modelId,
      localServer,
      localModel,
      events,
    });
  },
  measureStop: (workspaceId: string) =>
    invoke<void>("memory_measure_stop", { workspaceId }),
  reports: (workspaceId: string) =>
    invoke<ReportHeader[]>("memory_reports", { workspaceId }),
  report: (workspaceId: string, id: string) =>
    invoke<MeasureReport>("memory_report", { workspaceId, id }),
  evidence: (workspaceId: string, id: string) =>
    invoke<LearningEvidence>("memory_evidence", { workspaceId, id }),
  learning: (workspaceId: string, expected: MemoryExpected, on: boolean) =>
    invoke<MemoryView>("memory_learning", {
      workspaceId,
      expectedMemory: expected.memoryId,
      on,
    }),
  sharing: (workspaceId: string, expected: MemoryExpected, on: boolean) =>
    invoke<MemoryView>("memory_sharing", {
      workspaceId,
      expectedMemory: expected.memoryId,
      on,
    }),
  privateTerms: (
    workspaceId: string,
    expected: MemoryExpected,
    terms: string[],
  ) =>
    invoke<MemoryView>("memory_private_terms", {
      workspaceId,
      expectedMemory: expected.memoryId,
      terms,
    }),
  feedback: (
    workspaceId: string,
    id: string,
    vote: boolean | null,
    note: string,
    localServer: string,
  ) =>
    invoke<boolean>("memory_feedback", {
      workspaceId,
      id,
      vote,
      note,
      localServer,
    }),
  state: (workspaceId: string) =>
    invoke<MemoryView>("memory_state", { workspaceId }),
  attach: (workspaceId: string, accept: boolean) =>
    invoke<MemoryView>("memory_attach", { workspaceId, accept }),
  saveBrief: (workspaceId: string, expected: MemoryExpected, brief: Brief) =>
    invoke<MemoryView>("memory_brief_save", {
      workspaceId,
      ...versioned(expected),
      brief,
    }),
  saveLesson: (workspaceId: string, expected: MemoryExpected, lesson: Lesson) =>
    invoke<MemoryView>("memory_lesson_save", {
      workspaceId,
      ...versioned(expected),
      lesson,
    }),
  deleteLesson: (workspaceId: string, expected: MemoryExpected, id: string) =>
    invoke<MemoryView>("memory_lesson_delete", {
      workspaceId,
      ...versioned(expected),
      id,
    }),
  approveProposal: (
    workspaceId: string,
    expected: MemoryExpected,
    id: string,
    edited: ProposedChange | null,
  ) =>
    invoke<MemoryView>("memory_proposal_approve", {
      workspaceId,
      ...versioned(expected),
      id,
      edited,
    }),
  dismissProposal: (
    workspaceId: string,
    expected: MemoryExpected,
    id: string,
  ) =>
    invoke<MemoryView>("memory_proposal_dismiss", {
      workspaceId,
      expectedMemory: expected.memoryId,
      id,
    }),
  /** The log of `expectedMemory` only; a rebind is a conflict, never another log. */
  history: (workspaceId: string, expectedMemory: string) =>
    invoke<MemoryLogEntry[]>("memory_history", { workspaceId, expectedMemory }),
  restore: (workspaceId: string, expected: MemoryExpected, to: number) =>
    invoke<MemoryView>("memory_restore", {
      workspaceId,
      ...versioned(expected),
      to,
    }),
  proposeConventions: (
    workspaceId: string,
    expectedMemory: string | null,
    text: string,
  ) =>
    invoke<MemoryView>("memory_propose_conventions", {
      workspaceId,
      expectedMemory,
      text,
    }),
  unbind: (workspaceId: string) =>
    invoke<MemoryView>("memory_unbind", { workspaceId }),
  clear: (workspaceId: string) =>
    invoke<MemoryView>("memory_clear", { workspaceId }),
  importScan: (workspaceId: string) =>
    invoke<string[]>("memory_import_scan", { workspaceId }),
  importFile: (workspaceId: string, expected: MemoryExpected, file: string) =>
    invoke<MemoryView>("memory_import", {
      workspaceId,
      expectedMemory: expected.memoryId,
      file,
    }),
  importPick: (workspaceId: string, expected: MemoryExpected) =>
    invoke<MemoryView>("memory_import_pick", {
      workspaceId,
      expectedMemory: expected.memoryId,
    }),
  exportPreview: (workspaceId: string) =>
    invoke<MemoryExportPreview>("memory_export_preview", { workspaceId }),
  /** Exports exactly the previewed memory and version. */
  exportToAgents: (workspaceId: string, preview: MemoryExportPreview) =>
    invoke<MemoryView>("memory_export", {
      workspaceId,
      expectedMemory: preview.memoryId,
      expected: preview.version,
    }),
  sharePreview: (workspaceId: string, selection: ShareSelection) =>
    invoke<SharePreview>("memory_share_preview", { workspaceId, selection }),
  /** Shares exactly the previewed text, memory and version, with every flag kept. */
  share: (
    workspaceId: string,
    preview: SharePreview,
    selection: ShareSelection,
    kept: string[],
  ) =>
    invoke<MemoryView>("memory_share", {
      workspaceId,
      expectedMemory: preview.memoryId,
      expected: preview.version,
      expectedText: preview.text,
      selection,
      kept,
    }),
  draftBrief: (
    workspaceId: string,
    modelId: string,
    localServer: string,
    localModel: string | null,
  ) =>
    invoke<MemoryView>("memory_draft_brief", {
      workspaceId,
      modelId,
      localServer,
      localModel,
    }),
};
