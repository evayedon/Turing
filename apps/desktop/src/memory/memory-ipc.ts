import { invoke } from "@tauri-apps/api/core";
import type {
  Brief,
  LearningEvidence,
  Lesson,
  MemoryLogEntry,
  MemoryView,
  ProposedChange,
} from "@turing/contracts";

export const memory = {
  evidence: (workspaceId: string, id: string) =>
    invoke<LearningEvidence>("memory_evidence", { workspaceId, id }),
  learning: (workspaceId: string, on: boolean) =>
    invoke<MemoryView>("memory_learning", { workspaceId, on }),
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
  saveBrief: (workspaceId: string, expected: number, brief: Brief) =>
    invoke<MemoryView>("memory_brief_save", { workspaceId, expected, brief }),
  saveLesson: (workspaceId: string, expected: number, lesson: Lesson) =>
    invoke<MemoryView>("memory_lesson_save", { workspaceId, expected, lesson }),
  deleteLesson: (workspaceId: string, expected: number, id: string) =>
    invoke<MemoryView>("memory_lesson_delete", { workspaceId, expected, id }),
  approveProposal: (
    workspaceId: string,
    expected: number,
    id: string,
    edited: ProposedChange | null,
  ) =>
    invoke<MemoryView>("memory_proposal_approve", {
      workspaceId,
      expected,
      id,
      edited,
    }),
  dismissProposal: (workspaceId: string, id: string) =>
    invoke<MemoryView>("memory_proposal_dismiss", { workspaceId, id }),
  history: (workspaceId: string) =>
    invoke<MemoryLogEntry[]>("memory_history", { workspaceId }),
  restore: (workspaceId: string, expected: number, to: number) =>
    invoke<MemoryView>("memory_restore", { workspaceId, expected, to }),
  proposeConventions: (workspaceId: string, text: string) =>
    invoke<MemoryView>("memory_propose_conventions", { workspaceId, text }),
  unbind: (workspaceId: string) =>
    invoke<MemoryView>("memory_unbind", { workspaceId }),
  clear: (workspaceId: string) =>
    invoke<MemoryView>("memory_clear", { workspaceId }),
  importScan: (workspaceId: string) =>
    invoke<string[]>("memory_import_scan", { workspaceId }),
  importFile: (workspaceId: string, file: string) =>
    invoke<MemoryView>("memory_import", { workspaceId, file }),
  importPick: (workspaceId: string) =>
    invoke<MemoryView>("memory_import_pick", { workspaceId }),
  exportPreview: (workspaceId: string) =>
    invoke<string>("memory_export_preview", { workspaceId }),
  exportToAgents: (workspaceId: string, expected: number) =>
    invoke<MemoryView>("memory_export", { workspaceId, expected }),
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
