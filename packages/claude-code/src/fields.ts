/**
 * How a field of a harness's message is read: the harness can leave any out, or hold any kind of value in it (D-243).
 *
 * The packages `claude-code` and `openclaw` each have this file, the same in both, as each is installed on its own.
 */

export type Json = Record<string, unknown>;

export function isObject(value: unknown): value is Json {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function object(value: unknown): Json {
  return isObject(value) ? value : {};
}

export function list(value: unknown): unknown[] {
  return Array.isArray(value) ? value : [];
}

export function text(value: unknown): string {
  return typeof value === "string" ? value : "";
}

/** A value as a part of an id or of a text, `None` when there is none. */
export function word(value: unknown): string {
  return value === null || value === undefined ? "None" : String(value);
}

/** Text as an event carries it. Nothing is cut: the core applies the size limit (D-057). */
export function plain(value: unknown): string {
  return value === null || value === undefined ? "" : String(value);
}

/**
 * A value as a text field of an event's body carries it, or nothing. The core reads no event that holds anything but text
 * in such a field (D-243), and a harness can have something else there: OpenClaw stores some settings as true or false.
 */
export function asText(value: unknown): unknown {
  return value === null || value === undefined || typeof value === "string" ? (value ?? null) : JSON.stringify(value);
}

export function nonNegInt(v: unknown): number | null {
  return typeof v === "number" && Number.isInteger(v) && v >= 0 ? v : null;
}
