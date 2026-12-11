export type MemoryError =
  | "WORKSPACE_DENIED"
  | "NOT_FOUND"
  | "INVALID_INPUT"
  | "TOO_LARGE"
  | "TOO_MANY"
  | "CONFLICT"
  | "APPROVAL_DECLINED"
  | "NOT_BOUND"
  | "IO";

export type BriefSection =
  "purpose" | "structure" | "decisions" | "invariants" | "conventions";

/** Absent sections are empty. */
export interface Brief {
  sections: Partial<Record<BriefSection, string>>;
}

export type LessonKind = "rule" | "fact" | "correction" | "check";
export type LessonStatus = "active" | "demoted" | "archived";

export type LessonSource = "hand" | "proposal" | { import: { file: string } };

/** Paths are workspace-relative globs or folders using `/`. */
export interface MemoryScope {
  paths: string[];
  symbols: string[];
}

export interface Lesson {
  id: string;
  kind: LessonKind;
  text: string;
  scope: MemoryScope;
  evidence: string[];
  weight: number;
  status: LessonStatus;
  source: LessonSource;
  created: number;
  updated: number;
}
