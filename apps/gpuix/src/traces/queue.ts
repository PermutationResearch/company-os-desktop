export interface TraceQueuedQuestion {
  id: string;
  question: string;
  queuedAt: number;
}

const TRACE_QUEUE_STORAGE_KEY = "company-os.trace-debug.queue.v1";

export function loadTraceQuestionQueue(): TraceQueuedQuestion[] {
  if (typeof globalThis.localStorage === "undefined") return [];
  try {
    return normalizeTraceQueue(JSON.parse(globalThis.localStorage.getItem(TRACE_QUEUE_STORAGE_KEY) ?? "[]"));
  } catch {
    return [];
  }
}

export function saveTraceQuestionQueue(items: TraceQueuedQuestion[]): void {
  if (typeof globalThis.localStorage === "undefined") return;
  try {
    globalThis.localStorage.setItem(TRACE_QUEUE_STORAGE_KEY, JSON.stringify(items.slice(-20)));
  } catch {
    // Locked-down/private contexts can reject storage; the active composer
    // still retains the queue for the lifetime of this app process.
  }
}

export function normalizeTraceQueue(value: unknown): TraceQueuedQuestion[] {
  if (!Array.isArray(value)) return [];
  return value
    .filter((item): item is Record<string, unknown> => Boolean(item) && typeof item === "object")
    .map((item) => ({
      id: typeof item.id === "string" && item.id ? item.id : `queued-${Date.now()}-${Math.random()}`,
      question: typeof item.question === "string" ? item.question.trim() : "",
      queuedAt: typeof item.queuedAt === "number" && Number.isFinite(item.queuedAt) ? item.queuedAt : Date.now(),
    }))
    .filter((item) => item.question.length > 0)
    .slice(-20);
}

export function moveTraceQueueItem(
  items: TraceQueuedQuestion[],
  id: string,
  direction: -1 | 1,
): TraceQueuedQuestion[] {
  const index = items.findIndex((item) => item.id === id);
  const nextIndex = index + direction;
  if (index < 0 || nextIndex < 0 || nextIndex >= items.length) return items;
  const next = items.slice();
  [next[index], next[nextIndex]] = [next[nextIndex], next[index]];
  return next;
}

export function updateTraceQueueItem(
  items: TraceQueuedQuestion[],
  id: string,
  question: string,
): TraceQueuedQuestion[] {
  const nextQuestion = question.trim();
  return items
    .map((item) => (item.id === id ? { ...item, question: nextQuestion } : item))
    .filter((item) => item.question.length > 0);
}
