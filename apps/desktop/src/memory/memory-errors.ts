const messages: Record<string, string> = {
  WORKSPACE_DENIED: "This folder is not approved for project memory.",
  NOT_FOUND: "That item no longer exists.",
  INVALID_INPUT: "That value is not valid.",
  TOO_LARGE: "That is too large for project memory.",
  TOO_MANY: "Project memory has reached its limit. Archive or delete lessons.",
  CONFLICT: "Memory changed in another window. Your edit was not saved.",
  NOT_BOUND: "This folder has no project memory yet.",
  IO: "Couldn't read or write project memory.",
  BUSY: "Another measurement is already running.",
  CREDENTIAL: "This text may contain a credential. Remove it before saving.",
};

/** A declined native dialog is a choice, not a failure: it returns undefined. */
export function memoryErrorMessage(error: unknown) {
  if (error === "APPROVAL_DECLINED") return undefined;
  return (
    (typeof error === "string" ? messages[error] : undefined) ??
    "Couldn't complete the memory action."
  );
}
