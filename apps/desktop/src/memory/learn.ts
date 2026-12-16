import { loadLocalServer } from "../ask/ask-history";
import { memoryChanged } from "./memory-events";
import { memory } from "./memory-ipc";

export async function learnFrom(
  workspaceId: string,
  id: string,
  vote: boolean | null,
  note: string,
) {
  try {
    const drafted = await memory.feedback(
      workspaceId,
      id,
      vote,
      note,
      `http://${loadLocalServer().address}`,
    );
    return drafted ? "Proposal ready." : "";
  } catch (error) {
    if (error === "APPROVAL_DECLINED") return "Cloud drafting cancelled.";
    return "Couldn’t finish updating project memory.";
  } finally {
    window.dispatchEvent(new Event(memoryChanged));
    window.dispatchEvent(new Event("turing:learned"));
  }
}
