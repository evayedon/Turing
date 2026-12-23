import type { AgentVerification } from "./agent";

export type MemoryError =
  | "WORKSPACE_DENIED"
  | "NOT_FOUND"
  | "INVALID_INPUT"
  | "TOO_LARGE"
  | "TOO_MANY"
  | "CONFLICT"
  | "APPROVAL_DECLINED"
  | "NOT_BOUND"
  | "IO"
  /** A measurement is already running. */
  | "BUSY"
  /** The text may hold a key, token or password; it is never saved as memory. */
  | "CREDENTIAL";

export type BriefSection =
  "purpose" | "structure" | "decisions" | "invariants" | "conventions";

/** Absent sections are empty. */
export interface Brief {
  sections: Partial<Record<BriefSection, string>>;
}

export type LessonKind = "rule" | "fact" | "correction" | "check";
export type LessonStatus = "active" | "demoted" | "archived";

export type LessonSource =
  "hand" | "proposal" | "shared" | { import: { file: string } };

/** Paths are workspace-relative globs or folders using `/`. */
export interface MemoryScope {
  paths: string[];
  symbols: string[];
}

export interface Lesson {
  id: string;
  kind: LessonKind;
  command?: string[];
  text: string;
  scope: MemoryScope;
  evidence: string[];
  weight: number;
  status: LessonStatus;
  source: LessonSource;
  created: number;
  updated: number;
}

export type ProposedChange =
  { brief: { section: BriefSection; text: string } } | { lesson: Lesson };

export interface MemoryProposal {
  id: string;
  change: ProposedChange;
  origin: string;
  flags: string[];
  created: number;
}

export type MemoryActor =
  "outcome" | "developer" | "proposal" | "import" | "restore";

export interface MemoryLogEntry {
  version: number;
  at: number;
  actor: MemoryActor;
  target: "brief" | { lesson: string };
  before: unknown;
  after: unknown;
  proposal?: string;
}

export interface MemoryOffer {
  name: string;
  lessons: number;
  lastUsed: number;
}

export interface MemoryView {
  /** Whether this memory may be shared with a team; off by default. */
  sharing: boolean;
  /** Terms that must never be shared. */
  privateTerms: string[];
  learning?: boolean;
  /** Present and true when new Agent outcomes cannot be recorded: every kept record is cited. */
  taskHistoryFull?: boolean;
  /** "offer": a memory of the same Git project exists; nothing is bound yet. */
  status: "bound" | "offer" | "none";
  /** The bound memory; versioned writes send it back so a rebind is a conflict. */
  memoryId: string | null;
  version: number;
  brief: Brief;
  lessons: Lesson[];
  proposals: MemoryProposal[];
  offer: MemoryOffer | null;
  boundFolders: number;
  /** The oldest version a restore can still return to. */
  historyFrom: number | null;
}

/** A comparison target does not guarantee that the starting tree is available. */
export type ComparisonTarget =
  | { status: "recorded"; fileCount: number; diffSha256: string }
  | {
      status:
        | "notKept"
        | "noChanges"
        | "incompleteDiff"
        | "incompleteRequest"
        | "noVerification"
        | "incompleteCommand";
    };

/** Read-only excerpts from the caller's bound project. */
export interface LearningEvidence {
  id: string;
  at: number;
  outcome: string;
  request: string;
  plan: string;
  correction: string | null;
  model: string;
  files: {
    path: string;
    before?: string;
    after?: string;
    edited: boolean;
    change: string;
  }[];
  verification: {
    command: string | null;
    /** Every approved verification argv, in order (records from v0.5 Part 3 on). */
    commands?: string[][];
    checks?: {
      command: string;
      exitCode: number | null;
      timedOut: boolean;
      cancelled: boolean;
    }[];
    result: { status: string } | null;
    startHead?: string | null;
    comparison?: ComparisonTarget;
    rejected: string[];
  } | null;
}

/** What a write expects to change: the memory and version the developer viewed. */
export interface MemoryExpected {
  memoryId: string | null;
  version: number;
}

/** The export text, with the memory and version it was read from. */
export interface MemoryExportPreview {
  text: string;
  memoryId: string;
  version: number;
}

/** What a sensitive-data flag found before sharing. */
export type SensitiveKind =
  "credential" | "path" | "email" | "host" | "ip" | "privateTerm";

/** One finding in an item to be shared; sharing needs its `key` kept. */
export interface ShareFlag {
  key: string;
  item: string;
  kind: SensitiveKind;
  matched: string;
}

/** The brief sections and active lesson IDs to share. */
export interface ShareSelection {
  sections: BriefSection[];
  lessons: string[];
}

/** The shared file text, its flags, and the memory and version it was read from. */
export interface SharePreview {
  text: string;
  memoryId: string;
  version: number;
  flags: ShareFlag[];
  replaces: boolean;
}

/** A kept Agent task the Reports panel can offer to replay. */
export interface MeasureCandidate {
  id: string;
  at: number;
  request: string;
  replayable: boolean;
  /** Why it cannot be replayed. */
  reason: string | null;
}

export interface MeasureProgress {
  done: number;
  total: number;
  task: string;
  /** This run has memory on. */
  memory: boolean;
}

/** What the history list shows, without the per-task detail. */
export interface ReportHeader {
  id: string;
  at: number;
  model: string;
  counted: number;
  onMean: number | null;
  offMean: number | null;
  meetsMinimum: boolean;
  stopped: boolean;
}

/** Streamed while a measurement runs; the last event is `done` or `error`. */
export type MeasureEvent =
  | ({ kind: "progress" } & MeasureProgress)
  | ({ kind: "done" } & ReportHeader)
  | { kind: "error"; code: MemoryError };

export type MeasureMatch = "exact" | "filesAndVerification" | "no";

export interface MeasureRun {
  matched: MeasureMatch;
  verification: AgentVerification;
  tokens: number;
  inputTokens: number;
  outputTokens: number;
  /** Whether the verification ran in the sandbox; null if it never ran. */
  sandboxed: boolean | null;
}

export interface MeasureTask {
  id: string;
  request: string;
  /** Why the task says nothing; null when it counts. */
  inconclusive: string | null;
  on: MeasureRun[];
  off: MeasureRun[];
  onRate: number | null;
  offRate: number | null;
  correctionsAvoided: number;
}

export interface MeasureTokens {
  input: number;
  output: number;
}

export interface MeasureSummary {
  counted: number;
  onMean: number | null;
  offMean: number | null;
  /** Lowest and highest success rate over the repeats. */
  onSpread: [number, number] | null;
  offSpread: [number, number] | null;
  onTokens: MeasureTokens;
  offTokens: MeasureTokens;
  correctionsAvoided: number;
  /** Always null: Turing has no price table. */
  cost: number | null;
  costNote: string;
  meetsMinimum: boolean;
}

export interface MeasureReport {
  id: string;
  at: number;
  model: string;
  cloud: boolean;
  memoryVersion: number;
  network: string;
  /** How many of the verifying runs were sandboxed; "notRun" if no run reached verification. */
  sandboxed: "all" | "some" | "none" | "notRun";
  stopped: boolean;
  /** Per-run detail was dropped to fit the size cap. */
  runsDropped: boolean;
  tasks: MeasureTask[];
  summary: MeasureSummary;
}
