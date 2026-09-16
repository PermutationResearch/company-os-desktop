import { describe, expect, it } from "vitest";

import { moveTraceQueueItem, normalizeTraceQueue, updateTraceQueueItem } from "./queue.ts";

describe("trace question queue", () => {
  it("normalizes persisted rows and bounds the queue", () => {
    const rows = normalizeTraceQueue([
      { id: "one", question: "  first  ", queuedAt: 1 },
      { id: "empty", question: "  " },
      { id: "bad", question: 42 },
    ]);
    expect(rows).toEqual([{ id: "one", question: "first", queuedAt: 1 }]);
  });

  it("reorders only within the queue and edits by id", () => {
    const rows = [
      { id: "one", question: "first", queuedAt: 1 },
      { id: "two", question: "second", queuedAt: 2 },
      { id: "three", question: "third", queuedAt: 3 },
    ];
    expect(moveTraceQueueItem(rows, "two", -1).map((row) => row.id)).toEqual(["two", "one", "three"]);
    expect(moveTraceQueueItem(rows, "one", -1)).toBe(rows);
    expect(updateTraceQueueItem(rows, "three", "  updated  ")[2].question).toBe("updated");
    expect(updateTraceQueueItem(rows, "three", "   ")).toHaveLength(2);
  });
});
