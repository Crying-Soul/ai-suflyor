/** `a.b.c` lookup in nested plain objects (config fields and their keys). */
export function dotted(raw: Record<string, unknown>, field: string): unknown {
  return field.split(".").reduce<unknown>((o, k) => (o && typeof o === "object" ? (o as Record<string, unknown>)[k] : undefined), raw);
}
