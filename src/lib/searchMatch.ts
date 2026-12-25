/** Whether every word of `query` appears, in any case, in one of `fields`. */
export function searchMatches(
  query: string,
  fields: readonly (string | null | undefined)[],
): boolean {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  const haystack = fields.filter((f) => f != null).map((f) => f.toLowerCase());
  return words.every((word) => haystack.some((field) => field.includes(word)));
}
